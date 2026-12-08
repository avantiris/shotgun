//! An open project as the UI thread holds it: the document plus the handle
//! of its writer thread. Edits are applied here in memory (well under a
//! millisecond) and handed to the writer without waiting.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use sg_core::time::SAMPLE_RATE;
use sg_core::{Asset, Clip, Document, IdGen, Op, OpError, Project, TrackKind};
use sg_project::{Opened, ProjectWriter, WriterStatus};

pub struct Session {
    pub root: PathBuf,
    doc: Document,
    writer: ProjectWriter,
    ids: IdGen,
    /// One-line message about how the project was opened, if noteworthy.
    pub notice: Option<String>,
    pub apply_last_ns: u64,
    pub apply_max_ns: u64,
}

impl Session {
    pub fn new(opened: Opened) -> Session {
        let notice = if opened.history_reset {
            Some(
                "Project files were changed outside Shotgun. Loaded them; the previous undo history was set aside."
                    .to_owned(),
            )
        } else if opened.recovered_edits > 0 {
            let plural = if opened.recovered_edits == 1 { "" } else { "s" };
            Some(format!("Recovered {} unsaved edit{plural} from the journal.", opened.recovered_edits))
        } else {
            None
        };
        Session {
            root: opened.root,
            doc: opened.document,
            writer: opened.writer,
            ids: IdGen::new(opened.seed),
            notice,
            apply_last_ns: 0,
            apply_max_ns: 0,
        }
    }

    pub fn project(&self) -> &Arc<Project> {
        self.doc.project()
    }

    pub fn document(&self) -> &Document {
        &self.doc
    }

    pub fn writer_status(&self) -> &Arc<WriterStatus> {
        self.writer.status()
    }

    pub fn apply(&mut self, op: Op, group: Option<u64>) -> Result<(), OpError> {
        let start = Instant::now();
        let record = self.doc.apply(op, group)?;
        self.apply_last_ns = start.elapsed().as_nanos() as u64;
        self.apply_max_ns = self.apply_max_ns.max(self.apply_last_ns);
        self.writer.record(record, self.doc.project().clone());
        Ok(())
    }

    /// Returns false if there was nothing to undo.
    pub fn undo(&mut self) -> Result<bool, OpError> {
        let record = self.doc.undo()?;
        Ok(self.journal(record))
    }

    pub fn redo(&mut self) -> Result<bool, OpError> {
        let record = self.doc.redo()?;
        Ok(self.journal(record))
    }

    fn journal(&mut self, record: Option<sg_core::Record>) -> bool {
        let done = record.is_some();
        if let Some(record) = record {
            self.writer.record(record, self.doc.project().clone());
        }
        done
    }

    /// Ends the session. The caller closes the writer off the UI thread.
    pub fn into_writer(self) -> ProjectWriter {
        self.writer
    }
}

impl Session {
    /// Puts the whole asset on the first video and audio track, at the
    /// playhead if there is room for it there and otherwise at the end:
    /// its picture on the video track, its sound on the audio track, both
    /// starting at the same time. Returns the frame it starts at.
    pub fn place_asset(
        &mut self,
        asset: &Asset,
        playhead: i64,
        only: Option<TrackKind>,
    ) -> Result<Option<i64>, OpError> {
        let project = self.project().clone();
        let Some(seq) = project.sequences.first() else { return Ok(None) };
        let rate = seq.rate;
        // Bounded, so that the arithmetic below cannot overflow.
        let playhead = playhead.clamp(0, 1 << 40);
        let still = (5 * rate.num() as i64 / rate.den() as i64).max(1);
        let span = asset.frames_at(rate, still).max(1);
        let free = |t: &&std::sync::Arc<sg_core::Track>| match t.kind {
            TrackKind::Video => t.clips.range(playhead, playhead + span).next().is_none(),
            TrackKind::Audio => {
                let (a0, a1) = (
                    rate.frames_to_samples(playhead, SAMPLE_RATE),
                    rate.frames_to_samples(playhead + span, SAMPLE_RATE),
                );
                t.clips.range(a0, a1).next().is_none()
            }
        };
        // The lowest video track and the highest audio track with room at
        // the playhead, so that a second asset placed at the same spot
        // stacks on the next track; the first track of each kind otherwise.
        let pick = |kind: TrackKind, from_bottom: bool| {
            // Not a camera-angle track and not a muted one (a camera's guide
            // sound): what is placed should be seen and heard.
            let open = |t: &&std::sync::Arc<sg_core::Track>| match kind {
                TrackKind::Video => !t.mix.hidden,
                TrackKind::Audio => !t.mix.mute,
            };
            let mut tracks: Vec<&std::sync::Arc<sg_core::Track>> =
                seq.tracks.iter().filter(|t| t.kind == kind).filter(open).collect();
            if tracks.is_empty() {
                tracks = seq.tracks.iter().filter(|t| t.kind == kind).collect();
            }
            if from_bottom {
                tracks.reverse();
            }
            tracks.iter().find(|t| free(t)).or(tracks.first()).copied()
        };
        let video_track =
            pick(TrackKind::Video, true).filter(|_| asset.video.is_some() && only != Some(TrackKind::Audio));
        let audio_track =
            pick(TrackKind::Audio, false).filter(|_| asset.audio.is_some() && only != Some(TrackKind::Video));
        // After everything that is already on the tracks this asset uses.
        let video_end = video_track.map_or(0, |t| t.clips.end());
        let audio_end = audio_track.map_or(0, |t| {
            let samples = t.clips.end();
            let frames = rate.samples_to_frames(samples, SAMPLE_RATE);
            if rate.frames_to_samples(frames, SAMPLE_RATE) < samples { frames + 1 } else { frames }
        });
        let at_end = video_end.max(audio_end);
        // A still gets five seconds.
        let still_frames = (5 * rate.num() as i64 / rate.den() as i64).max(1);
        let frames = asset.frames_at(rate, still_frames).max(1);
        // Room at the playhead on every track this asset needs?
        let free_at = |start: i64| {
            let video_free = video_track.is_none_or(|t| t.clips.range(start, start + frames).next().is_none());
            let (a0, a1) =
                (rate.frames_to_samples(start, SAMPLE_RATE), rate.frames_to_samples(start + frames, SAMPLE_RATE));
            video_free && audio_track.is_none_or(|t| t.clips.range(a0, a1).next().is_none())
        };
        let start = if free_at(playhead) { playhead } else { at_end };
        let mut ops = Vec::new();
        if let Some(track) = video_track {
            let clip = Clip { id: self.ids.clip(), asset: asset.id, start, len: frames, src_in: 0 };
            ops.push(Op::InsertClip { seq: seq.id, track: track.id, clip });
        }
        if let (Some(track), Some(audio)) = (audio_track, &asset.audio) {
            // The conformed audio is at the engine rate whatever the source was.
            let mut len = (audio.samples as i128 * SAMPLE_RATE as i128 / audio.sample_rate.max(1) as i128) as i64;
            if video_track.is_some() {
                len = len.min(rate.frames_to_samples(frames, SAMPLE_RATE));
            }
            let clip = Clip {
                id: self.ids.clip(),
                asset: asset.id,
                start: rate.frames_to_samples(start, SAMPLE_RATE),
                len: len.max(1),
                src_in: 0,
            };
            ops.push(Op::InsertClip { seq: seq.id, track: track.id, clip });
        }
        if ops.is_empty() {
            return Ok(None);
        }
        self.apply(Op::Batch(ops), None)?;
        Ok(Some(start))
    }
}

impl Session {
    pub fn new_clip_id(&mut self) -> sg_core::ClipId {
        self.ids.clip()
    }
}

impl Session {
    /// Names the current state (saved, committed and tagged by the writer).
    pub fn checkpoint(&self, name: String) {
        self.writer.checkpoint(name);
    }
}

impl Session {
    /// A fresh undo-group id for a gesture.
    pub fn new_group(&mut self) -> u64 {
        self.ids.next_u64()
    }
}

impl Session {
    /// An id for a plugin put on a track.
    pub fn new_plugin_id(&mut self) -> u64 {
        self.ids.next_u64()
    }

    pub fn new_track_id(&mut self) -> sg_core::TrackId {
        self.ids.track()
    }
}

impl Session {
    /// Saves and commits the current state to the project's git history.
    pub fn commit(&self) {
        self.writer.commit();
    }
}

/// The track a dropped asset's picture or sound goes to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Slot {
    /// Row of an existing track (tracks are stored top first).
    Row(usize),
    /// A track that the drop creates. Next to the track the other part of
    /// the take goes to (the sound directly under its picture); a part on
    /// its own gets video on top, audio at the bottom.
    New,
}

/// Where an asset dropped on the timeline lands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Placement {
    /// First sequence frame and length in frames.
    pub start: i64,
    pub frames: i64,
    pub video: Option<Slot>,
    pub audio: Option<Slot>,
}

/// Decides where an asset dropped at `frame` over `row` (or outside every
/// track) goes. The track under the pointer is used for the part of the
/// asset it can hold if it is free there; otherwise the nearest free track
/// of the right kind; if there is none, a new track. A drop therefore never
/// fails for lack of room and nobody has to make tracks by hand first.
/// `only` limits the drop to the picture or the sound of the asset.
///
/// Picture and sound of one take stay together (feedback F9.1): they go
/// to a video track and the audio track directly under it, if such a pair
/// is free there, and a new track is made next to the other part's.
pub fn place_at(
    sequence: &sg_core::Sequence,
    asset: &Asset,
    frame: i64,
    row: Option<usize>,
    only: Option<TrackKind>,
) -> Placement {
    let rate = sequence.rate;
    let start = frame.clamp(0, 1 << 40);
    // A still gets five seconds.
    let still = (5 * rate.num() as i64 / rate.den() as i64).max(1);
    let frames = asset.frames_at(rate, still).max(1);
    let free = |track: &sg_core::Track| match track.kind {
        TrackKind::Video => track.clips.range(start, start + frames).next().is_none(),
        TrackKind::Audio => {
            let (a0, a1) =
                (rate.frames_to_samples(start, SAMPLE_RATE), rate.frames_to_samples(start + frames, SAMPLE_RATE));
            track.clips.range(a0, a1).next().is_none()
        }
    };
    let slot = |kind: TrackKind| {
        let usable = |index: usize| sequence.tracks.get(index).is_some_and(|t| t.kind == kind && free(t));
        if let Some(index) = row.filter(|r| usable(*r)) {
            return Slot::Row(index);
        }
        // Video stacks upwards from the bottom video track, sound downwards
        // from the top audio track: both start next to the other kind.
        // Camera-angle tracks are only used when pointed at.
        let mut rows: Vec<usize> = (0..sequence.tracks.len())
            .filter(|i| {
                let mix = &sequence.tracks[*i].mix;
                // Nor muted sound tracks (a camera's guide sound).
                usable(*i) && !mix.hidden && !(kind == TrackKind::Audio && mix.mute)
            })
            .collect();
        if kind == TrackKind::Video {
            rows.reverse();
        }
        rows.first().map_or(Slot::New, |index| Slot::Row(*index))
    };
    let (wants_video, wants_audio) = (
        asset.video.is_some() && only != Some(TrackKind::Audio),
        asset.audio.is_some() && only != Some(TrackKind::Video),
    );
    if wants_video && wants_audio {
        // A video track with an audio track right under it, both free and in use for takes.
        let pair = |upper: usize| {
            let (Some(above), Some(below)) = (sequence.tracks.get(upper), sequence.tracks.get(upper + 1)) else {
                return false;
            };
            above.kind == TrackKind::Video && below.kind == TrackKind::Audio && free(above) && free(below)
        };
        let open =
            |upper: usize| pair(upper) && !sequence.tracks[upper].mix.hidden && !sequence.tracks[upper + 1].mix.mute;
        // The pair under the pointer (either of its tracks), else the lowest free one.
        let pointed = row.and_then(|r| [Some(r), r.checked_sub(1)].into_iter().flatten().find(|upper| pair(*upper)));
        let upper = pointed.or_else(|| (0..sequence.tracks.len()).rev().find(|upper| open(*upper)));
        if let Some(upper) = upper {
            return Placement { start, frames, video: Some(Slot::Row(upper)), audio: Some(Slot::Row(upper + 1)) };
        }
    }
    Placement {
        start,
        frames,
        video: wants_video.then(|| slot(TrackKind::Video)),
        audio: wants_audio.then(|| slot(TrackKind::Audio)),
    }
}

impl Session {
    /// A move that covers other clips: `removes` takes the moving clips
    /// out, then each of `clips` is put down over what is in its place.
    /// One undo step.
    pub fn move_over(&mut self, removes: Vec<Op>, clips: Vec<(sg_core::TrackId, Clip)>) -> Result<(), OpError> {
        // Each step is planned on the state the one before leaves behind.
        let (mut project, _) = sg_core::apply(self.project(), &Op::Batch(removes.clone()))?;
        let mut ops = removes;
        for (track, clip) in clips {
            let Some(sequence) = project.sequences.first() else { break };
            let Some(op) = Op::overwrite(sequence, track, clip, self.ids.clip()) else { continue };
            project = sg_core::apply(&project, &op)?.0;
            ops.push(op);
        }
        self.apply(Op::Batch(ops), None)
    }

    /// Puts a recorded take on the timeline so that its first frame lies at
    /// timeline sample `start`, to the sample (a drop only knows frames).
    /// What was recorded before the start of the timeline is left out.
    ///
    /// Without a track to record onto: on the lowest audio track that is
    /// free there, or on a new one. `onto` names the track that takes
    /// recordings and the timeline sample the recording was asked for at:
    /// the take then goes there, over what was in its place, and begins
    /// where it was asked for (what was recorded while counting in stays
    /// in the file, in front of the clip's start). Returns the track and the clip.
    pub fn place_take(
        &mut self,
        asset: &Asset,
        start: i64,
        onto: Option<(sg_core::TrackId, i64)>,
        until: Option<i64>,
    ) -> Result<Option<(sg_core::TrackId, Clip)>, OpError> {
        let project = self.project().clone();
        let (Some(sequence), Some(info)) = (project.sequences.first(), &asset.audio) else { return Ok(None) };
        let samples = (info.samples as i128 * SAMPLE_RATE as i128 / info.sample_rate.max(1) as i128) as i64;
        let onto = onto.filter(|(id, _)| sequence.track(*id).is_some_and(|t| t.kind == TrackKind::Audio));
        // Left out in front: what lies before the timeline, or before the place it was asked for.
        let from = onto.map_or(0, |(_, asked)| asked.max(0));
        let before = (from - start).max(0);
        let (start, mut len) = (start.max(from), samples - before);
        // Left out behind: what was played on after the place the take was to end at.
        if let Some(until) = until {
            len = len.min(until - start);
        }
        if len <= 0 {
            return Ok(None);
        }
        if let Some((track, _)) = onto {
            let clip = Clip { id: self.ids.clip(), asset: asset.id, start, len, src_in: before };
            let Some(op) = Op::overwrite(sequence, track, clip, self.ids.clip()) else { return Ok(None) };
            // What the take covers is kept (`PROPOSED`, the "takes to choose
            // between" of M13): the covered stretches of recordings go
            // onto a muted track beside, "<track> takes", so that an
            // earlier take is one drag away and not only an undo.
            let mut ops = self.keep_covered(sequence, track, start, start + len);
            ops.push(op);
            self.apply(Op::Batch(ops), None)?;
            return Ok(Some((track, clip)));
        }
        let free =
            sequence.tracks.iter().rev().find(|t| {
                t.kind == TrackKind::Audio && !t.mix.mute && t.clips.range(start, start + len).next().is_none()
            });
        let mut ops = Vec::new();
        let track = match free {
            Some(track) => track.id,
            None => {
                let (op, id) = self.add_track_op(sequence, TrackKind::Audio, sequence.tracks.len());
                ops.push(op);
                id
            }
        };
        let clip = Clip { id: self.ids.clip(), asset: asset.id, start, len, src_in: before };
        ops.push(Op::InsertClip { seq: sequence.id, track, clip });
        self.apply(Op::Batch(ops), None)?;
        Ok(Some((track, clip)))
    }

    /// The ops that copy what lies between `from` and `to` on an audio
    /// track onto a muted track for earlier takes, which is made if there
    /// is none with room. Recordings at their own speed only: a note clip
    /// or a stretched clip is not a take. Nothing covered: no ops.
    fn keep_covered(&mut self, sequence: &sg_core::Sequence, track: sg_core::TrackId, from: i64, to: i64) -> Vec<Op> {
        self.keep_covered_but(sequence, track, from, to, None)
    }

    /// [`Session::keep_covered`], counting the clip `leaving` (which the
    /// same step takes off its takes track) as not being in the way.
    fn keep_covered_but(
        &mut self,
        sequence: &sg_core::Sequence,
        track: sg_core::TrackId,
        from: i64,
        to: i64,
        leaving: Option<sg_core::ClipId>,
    ) -> Vec<Op> {
        let Some(lane) = sequence.track(track) else { return Vec::new() };
        let plain = |clip: &Clip| {
            clip.asset != sg_core::AssetId(0)
                && lane.props_of(clip.id).is_none_or(|props| props.speed == (1, 1) && !props.gain_db.is_animated())
        };
        // Each with the settings of the clip it is of (its volume): without
        // its fades, which belonged to the clip's ends.
        let parts: Vec<(Clip, Option<sg_core::ClipProps>)> = lane
            .clips
            .range(from, to)
            .filter(plain)
            .map(|old| {
                let start = old.start.max(from);
                let end = old.end().min(to);
                let part = Clip {
                    id: self.ids.clip(),
                    start,
                    len: end - start,
                    src_in: old.src_in + (start - old.start),
                    ..old
                };
                let props = lane.props_of(old.id).map(|props| sg_core::ClipProps {
                    fade_in: 0,
                    fade_out: 0,
                    transition: None,
                    ..sg_core::ClipProps::clone(props)
                });
                (part, props.filter(|props| *props != sg_core::ClipProps::default()))
            })
            .filter(|(part, _)| part.len > 0)
            .collect();
        if parts.is_empty() {
            return Vec::new();
        }
        let seq = sequence.id;
        let name = format!("{} takes", lane.name);
        // A takes track of this one that is free there; else a new one.
        let free = sequence.tracks.iter().find(|t| {
            t.kind == TrackKind::Audio
                && t.name.starts_with(&name)
                && t.clips.range(from, to).all(|clip| Some(clip.id) == leaving)
        });
        let mut ops = Vec::new();
        let onto = match free {
            Some(track) => track.id,
            None => {
                let count = sequence.tracks.iter().filter(|t| t.name.starts_with(&name)).count();
                let (add, id) = self.add_track_op(sequence, TrackKind::Audio, sequence.tracks.len());
                let name = if count == 0 { name } else { format!("{name} {}", count + 1) };
                let muted = sg_core::TrackSettings { mute: true, solo: false, ..lane.mix };
                ops.extend([
                    add,
                    Op::SetTrackName { seq, track: id, name },
                    // (With the settings of the track it comes from, so that it sounds the same when it is heard.)
                    Op::SetTrackMix { seq, track: id, mix: muted },
                ]);
                id
            }
        };
        for (clip, props) in parts {
            ops.push(Op::InsertClip { seq, track: onto, clip });
            if let Some(props) = props {
                ops.push(Op::SetClipProps { seq, track: onto, clip: clip.id, props: Some(Box::new(props)) });
            }
        }
        ops
    }

    /// The track an earlier take on `takes` (a track named "<name> takes")
    /// came from, if it is still there.
    pub fn takes_of(sequence: &sg_core::Sequence, takes: &sg_core::Track) -> Option<sg_core::TrackId> {
        let at = takes.name.rfind(" takes")?;
        // ("A1 takes" and "A1 takes 2" are both A1's.)
        let rest = &takes.name[at + " takes".len()..];
        if !rest.trim().chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
        let name = &takes.name[..at];
        sequence.tracks.iter().find(|t| t.kind == TrackKind::Audio && t.name == name && t.id != takes.id).map(|t| t.id)
    }

    /// Puts an earlier take back where it was recorded: the clip goes
    /// from its takes track onto the track it came from, over what is
    /// there, and what it covers there takes its place among the takes.
    /// One undo step. If it cannot be done, why not.
    pub fn use_take(&mut self, takes: sg_core::TrackId, clip: Clip) -> Result<Option<&'static str>, OpError> {
        const GONE: &str = "The track this take came from is gone.";
        let project = self.project().clone();
        let Some(sequence) = project.sequences.first() else { return Ok(Some(GONE)) };
        let Some(home) = sequence.track(takes).and_then(|track| Session::takes_of(sequence, track)) else {
            return Ok(Some(GONE));
        };
        // What lies there now is kept among the takes as far as it is a
        // plain recording. Anything else (a note clip, a stretched clip, one
        // whose volume moves) would only be removed: then nothing is done.
        let lost = sequence.track(home).is_some_and(|lane| {
            lane.clips.range(clip.start, clip.end()).any(|there| {
                there.asset == sg_core::AssetId(0)
                    || lane.props_of(there.id).is_some_and(|props| props.speed != (1, 1) || props.gain_db.is_animated())
            })
        });
        if lost {
            return Ok(Some(
                "In this take's place lies a note clip, or a clip that is stretched or has a moving volume: \
                 move that away first.",
            ));
        }
        let props = sequence
            .track(takes)
            .and_then(|track| track.props_of(clip.id))
            .map(|props| sg_core::ClipProps::clone(props));
        let back = Clip { id: self.ids.clip(), ..clip };
        let Some(overwrite) = Op::overwrite(sequence, home, back, self.ids.clip()) else { return Ok(Some(GONE)) };
        let mut ops = vec![Op::RemoveClip { seq: sequence.id, track: takes, start: clip.start }];
        ops.extend(self.keep_covered_but(sequence, home, clip.start, clip.end(), Some(clip.id)));
        ops.push(overwrite);
        if let Some(props) = props {
            ops.push(Op::SetClipProps { seq: sequence.id, track: home, clip: back.id, props: Some(Box::new(props)) });
        }
        self.apply(Op::Batch(ops), None)?;
        Ok(None)
    }

    /// Adds a track: video on top, audio at the bottom.
    pub fn add_track(&mut self, kind: TrackKind) -> Result<(), OpError> {
        let project = self.project().clone();
        let Some(sequence) = project.sequences.first() else { return Ok(()) };
        let op = self.add_track_op(sequence, kind, sequence.tracks.len());
        self.apply(op.0, None)
    }

    /// The op adding a track of `kind` to a sequence that has `len` tracks
    /// by then, and the new track's id.
    fn add_track_op(&mut self, sequence: &sg_core::Sequence, kind: TrackKind, len: usize) -> (Op, sg_core::TrackId) {
        let count = sequence.tracks.iter().filter(|t| t.kind == kind).count();
        let (index, name) = match kind {
            TrackKind::Video => (0, format!("V{}", count + 1)),
            TrackKind::Audio => (len, format!("A{}", count + 1)),
        };
        let id = self.ids.track();
        (Op::AddTrack { seq: sequence.id, index, track: sg_core::TrackHeader { id, kind, name } }, id)
    }

    /// Puts an asset where [`place_at`] says, creating the tracks it needs,
    /// as one undo step. Returns the frame it starts at.
    pub fn drop_asset(
        &mut self,
        asset: &Asset,
        frame: i64,
        row: Option<usize>,
        only: Option<TrackKind>,
    ) -> Result<Option<i64>, OpError> {
        let project = self.project().clone();
        let Some(sequence) = project.sequences.first() else { return Ok(None) };
        let placement = place_at(sequence, asset, frame, row, only);
        self.apply_placement(asset, placement, None)
    }

    /// Carries out a placement: makes the tracks it asks for and inserts
    /// the clips, as one operation.
    fn apply_placement(
        &mut self,
        asset: &Asset,
        placement: Placement,
        group: Option<u64>,
    ) -> Result<Option<i64>, OpError> {
        let project = self.project().clone();
        let Some(sequence) = project.sequences.first() else { return Ok(None) };
        let rate = sequence.rate;
        let mut ops = Vec::new();
        // A new track goes next to the other part of the take: the sound
        // directly under its picture. A part on its own: video on top,
        // audio at the bottom.
        let (video_at, audio_at) = match (placement.video, placement.audio) {
            (Some(Slot::New), Some(Slot::New)) => (Some(0), Some(1)),
            (Some(Slot::New), Some(Slot::Row(sound))) => (Some(sound), None),
            (Some(Slot::Row(picture)), Some(Slot::New)) => (None, Some(picture + 1)),
            _ => (None, None),
        };
        let mut len = sequence.tracks.len();
        let mut track_of =
            |session: &mut Session, slot: Slot, kind: TrackKind, at: Option<usize>, ops: &mut Vec<Op>| match slot {
                Slot::Row(index) => sequence.tracks.get(index).map(|t| t.id),
                Slot::New => {
                    let (mut op, id) = session.add_track_op(sequence, kind, len);
                    if let (Some(at), Op::AddTrack { index, .. }) = (at, &mut op) {
                        *index = at;
                    }
                    len += 1;
                    ops.push(op);
                    Some(id)
                }
            };
        let video = placement.video.and_then(|slot| track_of(self, slot, TrackKind::Video, video_at, &mut ops));
        let audio = placement.audio.and_then(|slot| track_of(self, slot, TrackKind::Audio, audio_at, &mut ops));
        if let Some(track) = video {
            let clip =
                Clip { id: self.ids.clip(), asset: asset.id, start: placement.start, len: placement.frames, src_in: 0 };
            ops.push(Op::InsertClip { seq: sequence.id, track, clip });
        }
        if let (Some(track), Some(info)) = (audio, &asset.audio) {
            // The conformed audio is at the engine rate whatever the source was.
            let mut samples = (info.samples as i128 * SAMPLE_RATE as i128 / info.sample_rate.max(1) as i128) as i64;
            if video.is_some() {
                samples = samples.min(rate.frames_to_samples(placement.frames, SAMPLE_RATE));
            }
            let clip = Clip {
                id: self.ids.clip(),
                asset: asset.id,
                start: rate.frames_to_samples(placement.start, SAMPLE_RATE),
                len: samples.max(1),
                src_in: 0,
            };
            ops.push(Op::InsertClip { seq: sequence.id, track, clip });
        }
        if ops.is_empty() {
            return Ok(None);
        }
        self.apply(Op::Batch(ops), group)?;
        Ok(Some(placement.start))
    }
}

/// Rows of the camera-angle tracks (hidden video tracks), top to bottom.
/// Angle `n` of the switching keys is the n-th of them.
pub fn angle_rows(sequence: &sg_core::Sequence) -> Vec<usize> {
    (0..sequence.tracks.len())
        .filter(|row| sequence.tracks[*row].kind == TrackKind::Video && sequence.tracks[*row].mix.hidden)
        .collect()
}

/// Row of the programme track: the visible video track nearest above the
/// angle tracks (the lowest visible video track if there are none).
pub fn program_row(sequence: &sg_core::Sequence) -> Option<usize> {
    let limit = angle_rows(sequence).first().copied().unwrap_or(sequence.tracks.len());
    (0..limit).rev().find(|row| sequence.tracks[*row].kind == TrackKind::Video && !sequence.tracks[*row].mix.hidden)
}

/// The clip of the song on the timeline: the first clip of the song's asset
/// on an audio track.
pub fn song_clip(sequence: &sg_core::Sequence) -> Option<Clip> {
    let song = sequence.song?;
    sequence
        .tracks
        .iter()
        .filter(|t| t.kind == TrackKind::Audio)
        .find_map(|t| t.clips.iter().find(|c| c.asset == song.asset))
}

/// Why a synchronised take could not be laid on the timeline.
#[derive(Debug, thiserror::Error)]
pub enum SyncError {
    #[error("no song is set")]
    NoSong,
    #[error("the song is not on the timeline: put it on an audio track first")]
    SongNotPlaced,
    #[error("the take has no picture")]
    NoPicture,
    #[error("the take lies outside the song")]
    Outside,
    #[error("{0}")]
    Op(#[from] OpError),
}

impl Session {
    /// Makes `asset` the song of the sequence and puts its sound on an audio
    /// track at the start if it is not on the timeline yet. One undo step.
    pub fn set_song(&mut self, asset: &Asset) -> Result<(), OpError> {
        let project = self.project().clone();
        let Some(sequence) = project.sequences.first() else { return Ok(()) };
        let group = Some(self.new_group());
        let song = sg_core::Song { asset: asset.id, tempo: 0 };
        self.apply(Op::SetSong { id: sequence.id, song: Some(song) }, group)?;
        let placed =
            sequence.tracks.iter().any(|t| t.kind == TrackKind::Audio && t.clips.iter().any(|c| c.asset == asset.id));
        if !placed {
            let placement = place_at(sequence, asset, 0, None, Some(TrackKind::Audio));
            self.apply_placement(asset, placement, group)?;
        }
        Ok(())
    }

    /// Lays a take whose sound was found `lag` samples into the song: on a
    /// new hidden camera track, in time with the song's clip, and on the
    /// programme track too where that is still empty. Returns the frame the
    /// take starts at. One undo step.
    pub fn place_synced(&mut self, asset: &Asset, lag: i64) -> Result<i64, SyncError> {
        let project = self.project().clone();
        let sequence = project.sequences.first().ok_or(SyncError::NoSong)?;
        sequence.song.ok_or(SyncError::NoSong)?;
        let song = song_clip(sequence).ok_or(SyncError::SongNotPlaced)?;
        if asset.video.is_none() {
            return Err(SyncError::NoPicture);
        }
        let rate = sequence.rate;
        // Timeline sample of the take's first sample, then the nearest frame.
        let at = song.start + lag - song.src_in;
        let per_frame = rate.den() as i128 * SAMPLE_RATE as i128;
        let first = ((at as i128 * rate.num() as i128 * 2 + per_frame).div_euclid(per_frame * 2)) as i64;
        let total = asset.frames_at(rate, 1).max(1);
        // A take that starts before the timeline does loses its beginning.
        let (start, src_in) = (first.max(0), (-first).max(0));
        let len = total - src_in;
        if len <= 0 {
            return Err(SyncError::Outside);
        }
        let mut ops = Vec::new();
        let angles = angle_rows(sequence);
        let mut program = program_row(sequence).map(|row| sequence.tracks[row].clone());
        // Rows shift by one if a programme track has to be made on top.
        let mut shift = 0;
        let program_id = match &program {
            Some(track) => track.id,
            None => {
                let id = self.ids.track();
                let header = sg_core::TrackHeader { id, kind: TrackKind::Video, name: "Program".to_owned() };
                ops.push(Op::AddTrack { seq: sequence.id, index: 0, track: header });
                shift = 1;
                id
            }
        };
        // Below the angles there are; below every video track if this is the first.
        let below = angles
            .last()
            .copied()
            .or_else(|| (0..sequence.tracks.len()).rev().find(|r| sequence.tracks[*r].kind == TrackKind::Video));
        let index = below.map_or(0, |row| row + 1) + shift;
        let camera = self.ids.track();
        let header =
            sg_core::TrackHeader { id: camera, kind: TrackKind::Video, name: format!("Cam {}", angles.len() + 1) };
        ops.push(Op::AddTrack { seq: sequence.id, index, track: header });
        let hidden = sg_core::TrackSettings { hidden: true, ..Default::default() };
        ops.push(Op::SetTrackMix { seq: sequence.id, track: camera, mix: hidden });
        let clip = Clip { id: self.ids.clip(), asset: asset.id, start, len, src_in };
        ops.push(Op::InsertClip { seq: sequence.id, track: camera, clip });
        let free = program.take().is_none_or(|track| track.clips.range(start, start + len).next().is_none());
        if free {
            let clip = Clip { id: self.ids.clip(), ..clip };
            ops.push(Op::InsertClip { seq: sequence.id, track: program_id, clip });
        }
        self.apply(Op::Batch(ops), None)?;
        Ok(start)
    }

    /// Lays a take at `frame` as a camera angle to be put in time by hand:
    /// its picture on a new hidden camera track and, if it has sound, that
    /// on a new muted audio track, so that its waveform can be lined up
    /// with the song's (picture and sound move together). Nothing goes on
    /// the programme track: the angle is cut to once it sits right.
    /// One undo step.
    pub fn place_angle_by_hand(&mut self, asset: &Asset, frame: i64) -> Result<(), SyncError> {
        let project = self.project().clone();
        let sequence = project.sequences.first().ok_or(SyncError::NoSong)?;
        if asset.video.is_none() {
            return Err(SyncError::NoPicture);
        }
        let rate = sequence.rate;
        let start = frame.max(0);
        let len = asset.frames_at(rate, 1).max(1);
        let mut ops = Vec::new();
        let angles = angle_rows(sequence);
        // A programme track on top, if there is none yet, for the cuts to come.
        let mut shift = 0;
        if program_row(sequence).is_none() {
            let header =
                sg_core::TrackHeader { id: self.ids.track(), kind: TrackKind::Video, name: "Program".to_owned() };
            ops.push(Op::AddTrack { seq: sequence.id, index: 0, track: header });
            shift = 1;
        }
        let below = angles
            .last()
            .copied()
            .or_else(|| (0..sequence.tracks.len()).rev().find(|r| sequence.tracks[*r].kind == TrackKind::Video));
        let index = below.map_or(0, |row| row + 1) + shift;
        let name = format!("Cam {}", angles.len() + 1);
        let camera = self.ids.track();
        ops.push(Op::AddTrack {
            seq: sequence.id,
            index,
            track: sg_core::TrackHeader { id: camera, kind: TrackKind::Video, name: name.clone() },
        });
        let hidden = sg_core::TrackSettings { hidden: true, ..Default::default() };
        ops.push(Op::SetTrackMix { seq: sequence.id, track: camera, mix: hidden });
        let picture = Clip { id: self.ids.clip(), asset: asset.id, start, len, src_in: 0 };
        ops.push(Op::InsertClip { seq: sequence.id, track: camera, clip: picture });
        if asset.audio.is_some() {
            let sound = self.ids.track();
            // At the bottom: two tracks were added above at most.
            let bottom = sequence.tracks.len() + shift + 1;
            ops.push(Op::AddTrack {
                seq: sequence.id,
                index: bottom,
                track: sg_core::TrackHeader { id: sound, kind: TrackKind::Audio, name: format!("{name} sound") },
            });
            let muted = sg_core::TrackSettings { mute: true, ..Default::default() };
            ops.push(Op::SetTrackMix { seq: sequence.id, track: sound, mix: muted });
            let samples = |frames: i64| rate.frames_to_samples(frames, SAMPLE_RATE);
            let clip =
                Clip { id: self.ids.clip(), asset: asset.id, start: samples(start), len: samples(len), src_in: 0 };
            ops.push(Op::InsertClip { seq: sequence.id, track: sound, clip });
        }
        self.apply(Op::Batch(ops), None)?;
        Ok(())
    }

    /// Cuts the programme to camera angle `angle` (0 is the first) from
    /// `frame` to the next cut of the programme, or to the end of that
    /// angle's take if that comes first or no cut follows: cuts made
    /// later in the programme stay. `Ok(false)` if there is no
    /// such angle or it has no picture at this time. Switches made with
    /// the same `group` undo together.
    pub fn switch_angle(&mut self, angle: usize, frame: i64, group: Option<u64>) -> Result<bool, OpError> {
        let project = self.project().clone();
        let Some(sequence) = project.sequences.first() else { return Ok(false) };
        let Some(source) = angle_rows(sequence).get(angle).and_then(|row| sequence.tracks[*row].clips.at(frame)) else {
            return Ok(false);
        };
        let program = program_row(sequence).map(|row| &sequence.tracks[row]);
        let next_cut = program.and_then(|p| p.clips.first_at_or_after(frame + 1)).map_or(i64::MAX, |c| c.start);
        let clip = Clip {
            id: self.ids.clip(),
            asset: source.asset,
            start: frame,
            len: source.end().min(next_cut) - frame,
            src_in: source.src_in + (frame - source.start),
        };
        let mut ops = Vec::new();
        match program {
            Some(program) => {
                // Already showing this angle from here on: nothing to cut.
                let showing = program.clips.at(frame).is_some_and(|c| {
                    c.asset == clip.asset && c.src_in - c.start == clip.src_in - clip.start && c.end() >= clip.end()
                });
                if showing {
                    return Ok(true);
                }
                ops.extend(Op::overwrite(sequence, program.id, clip, self.ids.clip()));
            }
            None => {
                let id = self.ids.track();
                let header = sg_core::TrackHeader { id, kind: TrackKind::Video, name: "Program".to_owned() };
                ops.push(Op::AddTrack { seq: sequence.id, index: 0, track: header });
                ops.push(Op::InsertClip { seq: sequence.id, track: id, clip });
            }
        }
        self.apply(Op::Batch(ops), group)?;
        Ok(true)
    }
}

/// Which scenario an asset should belong to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScenarioChoice {
    None,
    Existing(sg_core::ScenarioId),
    /// A new scenario made for it.
    New,
}

impl Session {
    /// A new, empty scenario; returns it.
    pub fn add_scenario(&mut self) -> Result<sg_core::ScenarioId, OpError> {
        let number = self.project().scenarios.len() + 1;
        let scenario =
            sg_core::Scenario::new(self.ids.scenario(), format!("Scenario {number}"), (number - 1) as u8 % 8);
        let id = scenario.id;
        self.apply(Op::SetScenario { id, scenario: Some(Box::new(scenario)) }, None)?;
        Ok(id)
    }

    /// Gives a whole track to a scenario, or (`None`) to none: every clip
    /// on it then has that scenario's look. A track is in one at most. One undo step.
    pub fn assign_track_scenario(
        &mut self,
        track: sg_core::TrackId,
        scenario: Option<sg_core::ScenarioId>,
    ) -> Result<(), OpError> {
        let project = self.project().clone();
        let mut ops = Vec::new();
        for other in project.scenarios.values() {
            let (had, wanted) = (other.tracks.contains(&track), scenario == Some(other.id));
            if had != wanted {
                let mut edited = sg_core::Scenario::clone(other);
                if wanted {
                    edited.tracks.insert(track);
                } else {
                    edited.tracks.remove(&track);
                }
                ops.push(Op::SetScenario { id: edited.id, scenario: Some(Box::new(edited)) });
            }
        }
        if ops.is_empty() {
            return Ok(());
        }
        self.apply(Op::Batch(ops), None)
    }

    /// Moves an asset into a scenario (an asset is in one at most), making
    /// the scenario if asked. Returns the scenario it is in now and the
    /// undo group of the change, so that its measurement can join it.
    pub fn assign_scenario(
        &mut self,
        asset: sg_core::AssetId,
        choice: ScenarioChoice,
    ) -> Result<Option<(sg_core::ScenarioId, u64)>, OpError> {
        use sg_core::{Member, Scenario};
        let project = self.project().clone();
        let current = project.scenario_of(asset).cloned();
        let target = match choice {
            ScenarioChoice::None => None,
            ScenarioChoice::Existing(id) => project.scenarios.get(&id).map(|s| Scenario::clone(s)),
            ScenarioChoice::New => {
                let number = project.scenarios.len() + 1;
                Some(Scenario::new(self.ids.scenario(), format!("Scenario {number}"), (number - 1) as u8 % 8))
            }
        };
        if current.as_ref().map(|s| s.id) == target.as_ref().map(|s| s.id) {
            return Ok(None);
        }
        let mut ops = Vec::new();
        if let Some(old) = current {
            let mut old = Scenario::clone(&old);
            old.members.remove(&asset);
            if old.hero == Some(asset) {
                old.hero = None;
            }
            ops.push(Op::SetScenario { id: old.id, scenario: Some(Box::new(old)) });
        }
        let placed = target.map(|mut new| {
            new.members.insert(asset, Member::default());
            let id = new.id;
            ops.push(Op::SetScenario { id, scenario: Some(Box::new(new)) });
            id
        });
        let group = self.new_group();
        self.apply(Op::Batch(ops), Some(group))?;
        Ok(placed.map(|id| (id, group)))
    }
}
