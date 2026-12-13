//! Which pictures make up a frame: pure lookup in the snapshot.

use std::sync::Arc;

use sg_core::{
    AssetId, Clip, ClipId, ClipProps, Grade, Project, Sequence, Track, TrackKind, Transfer, Transition, TransitionKind,
};

use crate::compositor::{LayerDraw, Motion};

/// Where a layer's picture comes from.
#[derive(Clone, Debug, PartialEq)]
pub enum Source {
    /// Frame `frame` of the asset, at the asset's own frame rate.
    Asset { asset: AssetId, frame: i64 },
    /// Text, drawn from the clip's properties.
    Title,
}

/// One picture of a frame.
#[derive(Clone, Debug, PartialEq)]
pub struct PlanLayer {
    pub clip: ClipId,
    pub source: Source,
    /// Sequence frames since the clip's start: the time its keyframes use.
    pub at: i64,
    pub props: Option<Arc<ClipProps>>,
    /// Colour treatment of the picture, from the scenario of its asset.
    pub grade: Option<Grade>,
    /// How the asset's stored values relate to light.
    pub transfer: Transfer,
    /// Length of the clip in frames, for its fades.
    pub len: i64,
    /// Sequence frame this layer was planned for.
    pub frame: i64,
    /// Movement during this frame, when it lies inside a transition.
    pub motion: Option<Motion>,
    /// How many pictures of the asset pass during this frame, for a clip
    /// that blends them ([`ClipProps::blend`]); 1 otherwise.
    pub passing: i64,
    /// The share of this layer in what lies under it, on top of its
    /// opacity: 1 but for the pictures blended into one frame.
    pub share: f32,
}

impl PlanLayer {
    /// How the compositor draws this layer with the given picture. The one
    /// place where properties become a drawing, for preview and export alike.
    pub fn draw<'a>(
        &'a self,
        view: &'a wgpu::TextureView,
        size: (u32, u32),
        rotation: i32,
        natural_size: bool,
    ) -> LayerDraw<'a> {
        let default = ClipProps::default();
        let props = self.props.as_deref().unwrap_or(&default);
        LayerDraw {
            view,
            size,
            rotation,
            // The fades of a clip fade its picture as they fade its sound.
            opacity: props.opacity.at(self.at)
                * ClipProps::fade_gain(self.at, self.len, props.fade_in, props.fade_out)
                * self.share,
            x: props.x.at(self.at),
            y: props.y.at(self.at),
            scale: props.scale.at(self.at),
            turn_degrees: props.rotation.at(self.at),
            crop: props.crop,
            natural_size,
            motion: self.motion,
            grade: self.grade.as_ref(),
            transfer: self.transfer,
            // Any number that is new each frame and the same in preview and export.
            seed: (self.frame.rem_euclid(4093)) as f32,
        }
    }
}

/// Reads the look-up tables the layers name and the compositor does not
/// have yet, from `assets/lut/` of the bundle at `root`. A table that cannot
/// be read is replaced by one that changes nothing (and reported once), so
/// that the frame is drawn either way. Reads files: for the preview and
/// export threads, never the UI thread.
pub fn load_luts(compositor: &mut crate::Compositor, root: &std::path::Path, layers: &[PlanLayer]) {
    for name in layers.iter().filter_map(|l| l.grade.as_ref()?.lut.as_deref()) {
        if compositor.has_lut(name) {
            continue;
        }
        // A plain file name: nothing that could lead out of the folder.
        let plain = !name.is_empty() && !name.contains(['/', '\\']) && name != "..";
        let read = if plain {
            std::fs::read_to_string(root.join("assets/lut").join(name))
                .map_err(|e| e.to_string())
                .and_then(|t| sg_core::Lut::parse(&t))
        } else {
            Err("not a file name".to_owned())
        };
        match read {
            Ok(lut) => compositor.set_lut(name, &lut),
            Err(e) => {
                log::warn!("look-up table {name}: {e}; the picture is shown without it");
                compositor.set_lut(name, &sg_core::Lut::identity(2));
            }
        }
    }
}

/// The layers visible at `frame` of `sequence`, bottom first. Costs a few
/// O(log n) lookups per video track.
pub fn plan(project: &Project, sequence: &Sequence, frame: i64) -> Vec<PlanLayer> {
    let mut layers = Vec::new();
    // Tracks are stored top first; draw order is bottom first.
    // Hidden tracks hold camera angles for the programme track to draw on.
    for track in sequence.tracks.iter().rev().filter(|t| t.kind == TrackKind::Video && !t.mix.hidden) {
        plan_transitions(project, sequence, track, frame, &mut layers);
    }
    blended(layers)
}

/// The most pictures that are averaged into one frame.
pub const BLEND_MOST: i64 = 8;

/// A layer whose clip blends the pictures that pass during a frame is
/// drawn as several, one for each of up to [`BLEND_MOST`] of them, spread
/// evenly: the first as it is, the second over it at a half, the third at
/// a third, and so on, which leaves each with the same share. (Exact for
/// an opaque picture; one that is partly transparent is blended a little
/// more with what lies under it.)
fn blended(layers: Vec<PlanLayer>) -> Vec<PlanLayer> {
    if layers.iter().all(|layer| layer.passing <= 1) {
        return layers;
    }
    let mut out = Vec::with_capacity(layers.len() + BLEND_MOST as usize);
    for layer in layers {
        let Source::Asset { asset, frame } = layer.source else {
            out.push(layer);
            continue;
        };
        let count = layer.passing.clamp(1, BLEND_MOST);
        for nth in 0..count {
            out.push(PlanLayer {
                source: Source::Asset { asset, frame: frame + nth * layer.passing / count },
                share: 1.0 / (nth + 1) as f32,
                ..layer.clone()
            });
        }
    }
    out
}

/// What one video track shows at `frame` as a plain picture, hidden or
/// not and without transitions: for the camera-angle monitor.
pub fn plan_track(project: &Project, sequence: &Sequence, track: &Track, frame: i64) -> Option<PlanLayer> {
    layer(project, sequence, track, &track.clips.at(frame)?, frame, None)
}

/// The picture of `clip` at `frame`, which may lie a little before its
/// start or after its end (a slide shows both clips on both sides of the
/// cut): the source then runs on if there is more of it, and holds if not.
fn layer(
    project: &Project,
    sequence: &Sequence,
    track: &Track,
    clip: &Clip,
    frame: i64,
    motion: Option<Motion>,
) -> Option<PlanLayer> {
    let props = track.props_of(clip.id).cloned();
    let elapsed = frame - clip.start;
    // Keyframes are read inside the clip.
    let at = elapsed.clamp(0, (clip.len - 1).max(0));
    if props.as_ref().is_some_and(|p| p.title.is_some()) {
        return Some(PlanLayer {
            clip: clip.id,
            source: Source::Title,
            at,
            props,
            motion,
            grade: None,
            frame,
            len: clip.len,
            transfer: Transfer::Sdr,
            passing: 1,
            share: 1.0,
        });
    }
    let video = project.assets.get(&clip.asset).and_then(|a| a.video.as_ref())?;
    // Position in the source in sequence frames (speed applied),
    // converted to the asset's rate: floor(n * asset_rate / sequence_rate).
    let source_at = |elapsed: i64| {
        let n = (clip.src_in + props.as_ref().map_or(elapsed, |p| p.source_offset(elapsed))) as i128;
        let num = n * video.rate.num() as i128 * sequence.rate.den() as i128;
        let den = video.rate.den() as i128 * sequence.rate.num() as i128;
        (num.div_euclid(den) as i64).clamp(0, video.frames - 1)
    };
    let source_frame = if video.is_still() { 0 } else { source_at(elapsed) };
    // A fast clip that blends: the pictures from this frame's up to the next one's.
    let blends = !video.is_still() && props.as_ref().is_some_and(|p| p.blend);
    let passing = if blends { (source_at(elapsed + 1) - source_frame).max(1) } else { 1 };
    // The scenario's match and look, then the clip's own trim on top of the match.
    let mut grade = project.grade_for(track.id, clip.asset);
    if let Some(trim) = props.as_ref().and_then(|p| p.trim_gain()) {
        let graded = grade.get_or_insert(Grade { correction: sg_core::Correction::NONE, look: Vec::new(), lut: None });
        for (gain, by) in graded.correction.gain.iter_mut().zip(trim) {
            *gain *= by;
        }
    }
    Some(PlanLayer {
        clip: clip.id,
        source: Source::Asset { asset: clip.asset, frame: source_frame },
        at,
        props,
        motion,
        grade,
        frame,
        passing,
        share: 1.0,
        len: clip.len,
        transfer: Transfer::of(video.color_transfer.as_deref()),
    })
}

/// The transition at the start of `clip`, if it has one.
fn transition_of(track: &Track, clip: &Clip) -> Option<Transition> {
    track.props_of(clip.id)?.transition.map(Transition::clamped)
}

/// What a shown track contributes at `frame`: its clip, moved if the frame
/// lies in a transition; for a slide the clip on the other side of the cut
/// as well.
fn plan_transitions(project: &Project, sequence: &Sequence, track: &Track, frame: i64, out: &mut Vec<PlanLayer>) {
    let Some(clip) = track.clips.at(frame) else { return };
    // The cut this frame belongs to: the one at the clip's start if it has
    // a transition that still runs, else the one at its end.
    let arriving =
        transition_of(track, &clip).filter(|t| frame < clip.start + t.frames as i64 / 2).map(|t| (t, clip.start));
    let cut = arriving.or_else(|| {
        let next = track.clips.at(clip.end()).filter(|next| next.start == clip.end())?;
        let t = transition_of(track, &next)?;
        (frame >= next.start - t.frames as i64 / 2).then_some((t, next.start))
    });
    let Some((transition, at)) = cut else {
        out.extend(layer(project, sequence, track, &clip, frame, None));
        return;
    };
    let length = transition.frames as f32;
    let progress = (frame - (at - transition.frames as i64 / 2)) as f32 / length;
    // The shutter stays open for `blur` of a frame.
    let closes = progress + transition.blur / length;
    let motion = |incoming: bool| {
        Some(Motion {
            from: transition.shift(progress, incoming),
            to: transition.shift(closes, incoming),
            mirror: transition.kind != TransitionKind::Slide,
        })
    };
    let incoming = frame >= at;
    if transition.kind == TransitionKind::Slide {
        // Both pictures, side by side, all the way through.
        let (before, after) = (track.clips.at(at - 1), track.clips.at(at));
        out.extend(before.and_then(|c| layer(project, sequence, track, &c, frame, motion(false))));
        out.extend(after.and_then(|c| layer(project, sequence, track, &c, frame, motion(true))));
    } else if transition.kind == TransitionKind::Black {
        // The picture stays where it is and goes dark towards the cut. Dark,
        // not transparent: tracks underneath do not show through. A title
        // has no grade, so it fades instead.
        let light = transition.light(progress);
        out.extend(layer(project, sequence, track, &clip, frame, None).map(|mut layer| {
            if matches!(layer.source, Source::Title) {
                let mut props = layer.props.as_deref().cloned().unwrap_or_default();
                props.opacity = sg_core::Param::constant(props.opacity.at(layer.at) * light);
                layer.props = Some(Arc::new(props));
            } else {
                let grade = layer.grade.get_or_insert(Grade {
                    correction: sg_core::Correction::NONE,
                    look: Vec::new(),
                    lut: None,
                });
                grade.correction.gain = grade.correction.gain.map(|gain| gain * light);
            }
            layer
        }));
    } else {
        out.extend(layer(project, sequence, track, &clip, frame, motion(incoming)));
    }
}

/// Length of the sequence in frames: the end of its last clip. Audio
/// tracks count in samples and are converted.
pub fn sequence_frames(sequence: &Sequence, sample_rate: u32) -> i64 {
    sequence
        .tracks
        .iter()
        .map(|t| match t.kind {
            TrackKind::Video => t.clips.end(),
            TrackKind::Audio => {
                let samples = t.clips.end();
                // Round up so the last partial frame of audio is inside.
                let frames = sequence.rate.samples_to_frames(samples, sample_rate);
                if sequence.rate.frames_to_samples(frames, sample_rate) < samples { frames + 1 } else { frames }
            }
        })
        .max()
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use sg_core::{Asset, AssetKind, IdGen, Op, Rate, SequenceHeader, TrackHeader, TrackId, VideoInfo, apply};

    use super::*;

    const TRACK: TrackId = TrackId(1);

    /// Two takes of 300 frames each, cut together at frame 100: the first
    /// shows its frames 0..100, the second its frames 50..150 from there.
    fn cut(transition: Option<Transition>) -> Arc<Project> {
        let mut ids = IdGen::new(1);
        let mut project = Arc::new(Project::new(ids.project(), "t"));
        let seq = ids.sequence();
        let header = SequenceHeader { id: seq, name: "s".into(), rate: Rate::FPS_60, width: 1920, height: 1080 };
        let mut ops = vec![
            Op::AddSequence { index: 0, sequence: header },
            Op::AddTrack { seq, index: 0, track: TrackHeader { id: TRACK, kind: TrackKind::Video, name: "V".into() } },
        ];
        for (id, start, src_in) in [(1u128, 0i64, 0i64), (2, 100, 50)] {
            let video = VideoInfo {
                codec: "h264".into(),
                width: 1920,
                height: 1080,
                rate: Rate::FPS_60,
                frames: 300,
                pix_fmt: "yuv420p".into(),
                bit_depth: 8,
                rotation: 0,
                alpha: false,
                header_vfr: false,
                color_primaries: None,
                color_transfer: None,
                color_space: None,
                color_range: None,
            };
            let asset = Asset {
                id: AssetId(id),
                blake3: format!("{id:064x}"),
                size: 1,
                file: format!("assets/video/{id}.mp4"),
                kind: AssetKind::Video,
                label: format!("take {id}"),
                tags: vec![],
                source: sg_core::Source { origin: "test".into(), imported: 0, uploader: None },
                video: Some(video),
                audio: None,
            };
            ops.push(Op::AddAsset { asset: Box::new(asset) });
            let clip = Clip { id: ClipId(id as u64), asset: AssetId(id), start, len: 100, src_in };
            ops.push(Op::InsertClip { seq, track: TRACK, clip });
        }
        if let Some(transition) = transition {
            let props = ClipProps { transition: Some(transition), ..ClipProps::default() };
            ops.push(Op::SetClipProps { seq, track: TRACK, clip: ClipId(2), props: Some(Box::new(props)) });
        }
        for op in ops {
            project = apply(&project, &op).unwrap().0;
        }
        project
    }

    fn sources(project: &Project, frame: i64) -> Vec<(u128, i64)> {
        plan(project, &project.sequences[0], frame)
            .iter()
            .map(|l| match l.source {
                Source::Asset { asset, frame } => (asset.0, frame),
                Source::Title => (0, 0),
            })
            .collect()
    }

    #[test]
    fn a_fast_clip_that_blends_shows_the_pictures_it_passes_in_equal_shares() {
        let plain = cut(None);
        let seq = plain.sequences[0].id;
        // The second clip (from frame 100, source from 50) twelve times as fast, blending.
        let clip = plain.sequences[0].tracks[0].clips.at(100).unwrap();
        let fast = ClipProps { speed: (12, 1), blend: true, ..ClipProps::default() };
        let op = Op::SetClipProps { seq, track: TRACK, clip: clip.id, props: Some(Box::new(fast.clone())) };
        let (blending, _) = apply(&plain, &op).unwrap();
        // Frame 102 covers the source pictures 74 to 85: eight of them, evenly spread.
        let layers = plan(&blending, &blending.sequences[0], 102);
        let frames: Vec<i64> = sources(&blending, 102).iter().map(|(_, frame)| *frame).collect();
        assert_eq!(frames, [74, 75, 77, 78, 80, 81, 83, 84]);
        // Stacked at 1, 1/2, 1/3, ...: each ends with an eighth.
        let shares: Vec<f32> = layers.iter().map(|l| l.share).collect();
        assert_eq!(shares, (1..=8).map(|n| 1.0 / n as f32).collect::<Vec<_>>());
        let mut left = 1.0f32;
        let ends_with: Vec<f32> = shares
            .iter()
            .rev()
            .map(|share| {
                let mine = share * left;
                left *= 1.0 - share;
                mine
            })
            .collect();
        assert!(ends_with.iter().all(|share| (share - 0.125).abs() < 1e-6), "{ends_with:?}");
        // The first clip is as it was: one picture, whole.
        assert_eq!(plan(&blending, &blending.sequences[0], 50).iter().map(|l| l.share).collect::<Vec<_>>(), [1.0]);
        // Without the blur the fast clip shows one sharp picture per frame.
        let sharp = ClipProps { blend: false, ..fast };
        let op = Op::SetClipProps { seq, track: TRACK, clip: clip.id, props: Some(Box::new(sharp)) };
        let (stutter, _) = apply(&plain, &op).unwrap();
        assert_eq!(sources(&stutter, 102), [(2, 74)]);
        // At the source's end there is nothing more to pass: one picture.
        let slow_end = plan(&blending, &blending.sequences[0], 130);
        assert!(slow_end.iter().all(|l| matches!(l.source, Source::Asset { frame, .. } if frame <= 299)));
    }

    #[test]
    fn a_clip_that_stands_still_shows_the_picture_it_begins_on() {
        let plain = cut(None);
        let seq = plain.sequences[0].id;
        // The second clip (from frame 100, source from 50), fast and blending, then held.
        let clip = plain.sequences[0].tracks[0].clips.at(100).unwrap();
        let held = ClipProps { hold: true, speed: (3, 1), blend: true, ..ClipProps::default() };
        let op = Op::SetClipProps { seq, track: TRACK, clip: clip.id, props: Some(Box::new(held)) };
        let (still, _) = apply(&plain, &op).unwrap();
        for frame in [100, 101, 150, 199] {
            assert_eq!(sources(&still, frame), [(2, 50)], "at {frame}");
        }
        assert_eq!(sources(&plain, 150), [(2, 100)]);
    }

    #[test]
    fn a_whip_shows_one_picture_per_frame_and_moves_it() {
        let plain = cut(None);
        let whip = cut(Some(Transition::default()));
        let seq = &whip.sequences[0];
        // The same pictures as a plain cut, on every frame.
        for frame in [0, 97, 98, 99, 100, 101, 102, 150] {
            assert_eq!(sources(&whip, frame), sources(&plain, frame), "frame {frame}");
        }
        // Outside the four frames around the cut nothing moves.
        assert_eq!(plan(&whip, seq, 97)[0].motion, None);
        assert_eq!(plan(&whip, seq, 102)[0].motion, None);
        // Inside: out to the left before the cut, in from the right after
        // it, each frame starting where the one before stopped.
        let motions: Vec<Motion> = (98..102).map(|f| plan(&whip, seq, f)[0].motion.unwrap()).collect();
        assert_eq!(motions[0].from.x, 0.0);
        assert!(motions[0].to.x < 0.0 && motions[1].to.x < motions[0].to.x);
        assert_eq!(motions[0].to, motions[1].from);
        assert!((motions[1].to.x + 1.5).abs() < 1e-4, "{:?}", motions[1]);
        assert!((motions[2].from.x - 1.5).abs() < 1e-4 && motions[3].to.x == 0.0, "{:?}", motions[2]);
        assert!(motions.iter().all(|m| m.mirror));
    }

    #[test]
    fn a_slide_shows_both_pictures_and_runs_them_past_the_cut() {
        let slide = cut(Some(Transition::of(TransitionKind::Slide)));
        let seq = &slide.sequences[0];
        // Eight frames, 96..104. Before the cut the second take is shown
        // from before its in-point; after it the first take runs on.
        assert_eq!(sources(&slide, 95), vec![(1, 95)]);
        assert_eq!(sources(&slide, 96), vec![(1, 96), (2, 46)]);
        assert_eq!(sources(&slide, 103), vec![(1, 103), (2, 53)]);
        assert_eq!(sources(&slide, 104), vec![(2, 54)]);
        let layers = plan(&slide, seq, 100);
        let (out, arriving) = (layers[0].motion.unwrap(), layers[1].motion.unwrap());
        assert!(!out.mirror && (arriving.from.x - out.from.x - 1.0).abs() < 1e-5);
        // No transition without a clip before it to come from.
        let lonely = apply(&slide, &Op::RemoveClip { seq: seq.id, track: TRACK, start: 0 }).unwrap().0;
        assert_eq!(sources(&lonely, 100), vec![(2, 50)]);
    }

    #[test]
    fn a_dip_to_black_darkens_one_picture_at_a_time_around_the_cut() {
        // (Eight frames, all of them fading: a dip.)
        let dip = Transition { frames: 8, amount: 1.0, ..Transition::of(TransitionKind::Black) };
        let black = cut(Some(dip));
        let seq = &black.sequences[0];
        // How bright the one layer of a frame is (1 where nothing is done to it).
        let light = |frame: i64| {
            let layers = plan(&black, seq, frame);
            assert_eq!(layers.len(), 1, "frame {frame}");
            assert!(layers[0].motion.is_none());
            layers[0].grade.as_ref().map_or(1.0, |g| g.correction.gain[0])
        };
        // Eight frames, 96..104, around the cut at 100: the first take goes
        // dark, the second comes up; each shows its own frames as without it.
        assert_eq!((light(95), light(104)), (1.0, 1.0));
        assert!(light(97) < 1.0 && light(99) < light(97));
        assert_eq!(light(100), 0.0);
        assert!(light(101) > 0.0 && light(103) > light(101) && light(103) < 1.0);
        assert_eq!((sources(&black, 99), sources(&black, 100)), (vec![(1, 99)], vec![(2, 50)]));
        // As it comes it is hard: six frames of black, 97..103, the pictures untouched outside them.
        let hard = cut(Some(Transition::of(TransitionKind::Black)));
        let light =
            |frame: i64| plan(&hard, &hard.sequences[0], frame)[0].grade.as_ref().map_or(1.0, |g| g.correction.gain[0]);
        assert_eq!([96, 97, 99, 100, 102, 103].map(light), [1.0, 0.0, 0.0, 0.0, 0.0, 1.0]);
    }

    #[test]
    fn a_clip_trim_becomes_a_grade_even_without_a_scenario() {
        let plain = cut(None);
        let seq = plain.sequences[0].id;
        assert_eq!(plan(&plain, &plain.sequences[0], 150)[0].grade, None);
        let props = ClipProps { exposure: 1.0, warmth: 1.0, ..ClipProps::default() };
        let op = Op::SetClipProps { seq, track: TRACK, clip: ClipId(2), props: Some(Box::new(props)) };
        let trimmed = apply(&plain, &op).unwrap().0;
        let gain = plan(&trimmed, &trimmed.sequences[0], 150)[0].grade.as_ref().unwrap().correction.gain;
        // One stop brighter, and warmer: more red than green, less blue.
        assert!((gain[1] - 2.0).abs() < 1e-5 && gain[0] > 2.5 && gain[2] < 1.6, "{gain:?}");
        // The other clip is untouched.
        assert_eq!(plan(&trimmed, &trimmed.sequences[0], 50)[0].grade, None);
    }
}
