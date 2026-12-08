//! Colour in two stages, as agreed in 05-color.md: a *match* that brings
//! every clip of a scenario to the same exposure, white balance, contrast
//! and saturation, then a *look*: a chain of small modules applied to the
//! whole scenario. Everything here is arithmetic on linear-light RGB; the
//! compositor's shader does the same sums (`sg-render`, composite.wgsl) and
//! a test holds the two together.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::ids::{AssetId, ScenarioId, TrackId};

/// Rec.709 luminance weights.
pub const LUMA: [f32; 3] = [0.2126, 0.7152, 0.0722];

fn luma(c: [f32; 3]) -> f32 {
    c[0] * LUMA[0] + c[1] * LUMA[1] + c[2] * LUMA[2]
}

/// What the match stage knows about an asset's picture, measured on
/// sampled frames in linear light.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct ColourStats {
    /// Mean of the natural logarithm of luminance: the exposure.
    pub log_lum: f32,
    /// Standard deviation of the same: the contrast.
    pub spread: f32,
    /// Mean ln(R/G) and ln(B/G) of the nearly grey parts: the white balance.
    pub wb: [f32; 2],
    /// Mean saturation: (max - min) / luminance per pixel, with the white
    /// balance taken out first.
    pub saturation: f32,
}

impl ColourStats {
    /// Measures linear-light RGB pixels. `None` if there is nothing to
    /// measure (black frames).
    pub fn measure(pixels: impl Iterator<Item = [f32; 3]>) -> Option<ColourStats> {
        // Clipped and nearly black pixels say nothing about the scene. A
        // channel at zero (a saturated colour) is kept, lifted just off the
        // floor so that its ratios stay finite: leaving such pixels out would
        // make two cameras be measured on different parts of the picture.
        let usable: Vec<[f32; 3]> =
            pixels.filter(|c| (0.002..=0.95).contains(&luma(*c))).map(|c| c.map(|v| v.max(0.002))).collect();
        if usable.len() < 16 {
            return None;
        }
        let n = usable.len() as f64;
        let saturation = |c: &[f32; 3]| {
            let (max, min) = (c[0].max(c[1]).max(c[2]), c[0].min(c[1]).min(c[2]));
            // Against luminance: changing saturation changes this in proportion.
            ((max - min) / luma(*c).max(1e-4)).min(4.0)
        };
        let (mut sum, mut sum_sq) = (0.0f64, 0.0f64);
        for c in &usable {
            let ln = (luma(*c) as f64).ln();
            sum += ln;
            sum_sq += ln * ln;
        }
        let mean = sum / n;
        // White balance: the average cast of the parts that are nearly grey.
        // Which parts those are depends on the cast, so it is found in
        // rounds: take the cast out, look again for what is grey now.
        let mut wb = [0.0f32; 2];
        for _ in 0..4 {
            let neutral = [(-wb[0]).exp(), 1.0, (-wb[1]).exp()];
            let (mut weight, mut cast) = (0.0f64, [0.0f64; 2]);
            for c in &usable {
                let s = saturation(&[c[0] * neutral[0], c[1], c[2] * neutral[2]]);
                // Fades out smoothly: no pixel jumps in or out between rounds.
                let w = (-(s / 0.15) * (s / 0.15)).exp() as f64 + 1e-4;
                weight += w;
                cast = [cast[0] + w * (c[0] / c[1]).ln() as f64, cast[1] + w * (c[2] / c[1]).ln() as f64];
            }
            wb = cast.map(|v| (v / weight) as f32);
        }
        // Saturation is measured with the cast taken out: a cast alone
        // would otherwise read as colour.
        let neutral = [(-wb[0]).exp(), 1.0, (-wb[1]).exp()];
        let saturation =
            usable.iter().map(|c| saturation(&[c[0] * neutral[0], c[1], c[2] * neutral[2]]) as f64).sum::<f64>() / n;
        Some(ColourStats {
            log_lum: mean as f32,
            spread: (sum_sq / n - mean * mean).max(0.0).sqrt() as f32,
            wb,
            saturation: saturation as f32,
        })
    }

    /// The middle of several measurements, value by value: one odd clip
    /// does not drag the target of a scenario with it.
    pub fn median(all: &[ColourStats]) -> Option<ColourStats> {
        let middle = |f: &dyn Fn(&ColourStats) -> f32| {
            let mut values: Vec<f32> = all.iter().map(f).collect();
            values.sort_by(f32::total_cmp);
            let n = values.len();
            if n % 2 == 1 { values[n / 2] } else { (values[n / 2 - 1] + values[n / 2]) / 2.0 }
        };
        (!all.is_empty()).then(|| ColourStats {
            log_lum: middle(&|s| s.log_lum),
            spread: middle(&|s| s.spread),
            wb: [middle(&|s| s.wb[0]), middle(&|s| s.wb[1])],
            saturation: middle(&|s| s.saturation),
        })
    }
}

/// The match stage for one clip: a small parametric correction, so it
/// cannot produce artefacts and does not flicker.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Correction {
    /// Per-channel gain: exposure and white balance.
    pub gain: [f32; 3],
    /// Contrast as an exponent around `pivot`.
    pub contrast: f32,
    pub pivot: f32,
    pub saturation: f32,
}

impl Correction {
    pub const NONE: Correction = Correction { gain: [1.0; 3], contrast: 1.0, pivot: 0.18, saturation: 1.0 };

    /// The correction that takes a picture measured as `own` towards
    /// `target`, `strength` of the way (0 nothing, 1 all of it).
    pub fn solve(own: &ColourStats, target: &ColourStats, strength: f32) -> Correction {
        let s = strength.clamp(0.0, 1.0);
        // White balance first; it changes luminance a little, which the
        // exposure gain then takes into account.
        let wb =
            [(target.wb[0] - own.wb[0]).clamp(-1.0, 1.0).exp(), 1.0, (target.wb[1] - own.wb[1]).clamp(-1.0, 1.0).exp()];
        let shift = luma(wb).ln();
        let exposure = (target.log_lum - own.log_lum - shift).clamp(-3.0, 3.0).exp();
        let contrast = (target.spread / own.spread.max(0.05)).clamp(0.6, 1.6);
        // Saturation as measured scales with nothing else here, so its ratio is the factor.
        let saturation = (target.saturation / own.saturation.max(0.01)).clamp(0.5, 2.0);
        Correction {
            gain: wb.map(|g| (g * exposure).powf(s)),
            contrast: contrast.powf(s),
            pivot: target.log_lum.exp().clamp(0.01, 1.0),
            saturation: saturation.powf(s),
        }
    }

    /// Applies the correction to one linear-light pixel (the shader's sums).
    pub fn apply(&self, c: [f32; 3]) -> [f32; 3] {
        let c = [c[0] * self.gain[0], c[1] * self.gain[1], c[2] * self.gain[2]];
        // Contrast acts on luminance and scales the colour with it, so it
        // does not change hue or saturation.
        let l = luma(c).max(1e-6);
        let scaled = self.pivot * (l / self.pivot).powf(self.contrast) / l;
        let l = l * scaled;
        c.map(|v| (l + (v * scaled - l) * self.saturation).max(0.0))
    }
}

/// The kinds of look module. The number is what the shader switches on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ModuleKind {
    Balance = 1,
    Tone = 2,
    Colour = 3,
    SplitTone = 4,
    Vignette = 5,
    Grain = 6,
    Sharpen = 7,
    Glow = 8,
    Lut = 9,
}

/// A knob of a module: its name, range and resting value.
pub struct Knob {
    pub name: &'static str,
    pub min: f32,
    pub max: f32,
    pub rest: f32,
    pub hint: &'static str,
}

const fn knob(name: &'static str, min: f32, max: f32, rest: f32, hint: &'static str) -> Knob {
    Knob { name, min, max, rest, hint }
}

impl ModuleKind {
    pub const ALL: [ModuleKind; 9] = [
        ModuleKind::Balance,
        ModuleKind::Tone,
        ModuleKind::Colour,
        ModuleKind::SplitTone,
        ModuleKind::Vignette,
        ModuleKind::Grain,
        ModuleKind::Sharpen,
        ModuleKind::Glow,
        ModuleKind::Lut,
    ];

    pub fn name(self) -> &'static str {
        match self {
            ModuleKind::Balance => "Balance",
            ModuleKind::Tone => "Tone",
            ModuleKind::Colour => "Colour",
            ModuleKind::SplitTone => "Split tone",
            ModuleKind::Vignette => "Vignette",
            ModuleKind::Grain => "Grain",
            ModuleKind::Sharpen => "Sharpen / soften",
            ModuleKind::Glow => "Glow",
            ModuleKind::Lut => "Film look (LUT)",
        }
    }

    /// Up to four knobs; the values live in [`Module::knobs`] in this order.
    pub fn knobs(self) -> &'static [Knob] {
        match self {
            ModuleKind::Balance => {
                const {
                    &[
                        knob("Temperature", -1.0, 1.0, 0.0, "Cooler (blue) to warmer (orange)"),
                        knob("Tint", -1.0, 1.0, 0.0, "Green to magenta"),
                        knob("Exposure", -3.0, 3.0, 0.0, "In stops: +1 doubles the light"),
                    ]
                }
            }
            ModuleKind::Tone => {
                const {
                    &[
                        knob("Contrast", -1.0, 1.0, 0.0, "Around the pivot"),
                        knob("Highlights", 0.0, 1.0, 0.0, "Rolls the brightest parts off softly"),
                        knob("Shadows", -1.0, 1.0, 0.0, "Lifts or deepens the darkest parts"),
                        knob("Pivot", 0.05, 0.5, 0.18, "The brightness contrast turns around (0.18 is middle grey)"),
                    ]
                }
            }
            ModuleKind::Colour => {
                const {
                    &[
                        knob("Saturation", 0.0, 2.0, 1.0, "0 is black and white"),
                        knob("Vibrance", -1.0, 1.0, 0.0, "Saturation for the dull colours only: skin stays as it is"),
                        knob(
                            "Hue range",
                            0.0,
                            360.0,
                            0.0,
                            "The colour the hue shift acts on: 0 red, 60 yellow, 120 green, 240 blue",
                        ),
                        knob("Hue shift", -90.0, 90.0, 0.0, "Turns colours near the hue range by this many degrees"),
                    ]
                }
            }
            ModuleKind::SplitTone => {
                const {
                    &[
                        knob(
                            "Shadow hue",
                            0.0,
                            360.0,
                            220.0,
                            "Colour pushed into the dark parts, as an angle on the colour wheel",
                        ),
                        knob("Highlight hue", 0.0, 360.0, 40.0, "Colour pushed into the bright parts"),
                        knob("Amount", 0.0, 1.0, 0.2, ""),
                        knob("Balance", -1.0, 1.0, 0.0, "Where dark ends and bright begins"),
                    ]
                }
            }
            ModuleKind::Vignette => {
                const {
                    &[
                        knob("Amount", -1.0, 1.0, 0.3, "Darkens the corners; negative brightens them"),
                        knob("Size", 0.2, 1.5, 0.8, "How far from the centre it starts"),
                        knob("Softness", 0.05, 1.0, 0.5, ""),
                    ]
                }
            }
            ModuleKind::Grain => {
                const { &[knob("Amount", 0.0, 1.0, 0.15, ""), knob("Size", 1.0, 4.0, 1.5, "In pixels of the frame")] }
            }
            ModuleKind::Sharpen => {
                const {
                    &[
                        knob("Amount", -1.0, 2.0, 0.5, "Above 0 sharpens edges, below 0 softens the picture"),
                        knob(
                            "Radius",
                            0.5,
                            6.0,
                            1.5,
                            "Width of the edges it works on, in pixels of a 1080-line picture",
                        ),
                    ]
                }
            }
            ModuleKind::Glow => {
                const {
                    &[
                        knob("Threshold", 0.0, 1.5, 0.6, "How bright a part must be to glow (1 is white)"),
                        knob("Radius", 0.5, 8.0, 3.0, "How far the glow spreads, in percent of the picture height"),
                        knob("Amount", 0.0, 2.0, 0.5, ""),
                        knob(
                            "Warmth",
                            -1.0,
                            1.0,
                            0.3,
                            "Colour of the glow: above 0 towards red, as film halation; below towards blue",
                        ),
                    ]
                }
            }
            // The file is chosen for the scenario; the module says where in
            // the chain it acts, and its mix how much.
            ModuleKind::Lut => &[],
        }
    }
}

/// One module of a look chain.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Module {
    pub kind: ModuleKind,
    /// Off: bypassed, settings kept.
    pub on: bool,
    /// How much of the module's result is used, 0 to 1.
    pub mix: f32,
    pub knobs: [f32; 4],
}

impl Module {
    pub fn new(kind: ModuleKind) -> Module {
        let mut knobs = [0.0; 4];
        for (slot, knob) in knobs.iter_mut().zip(kind.knobs()) {
            *slot = knob.rest;
        }
        Module { kind, on: true, mix: 1.0, knobs }
    }

    /// Values from a file or a script, brought into range.
    pub fn clamped(mut self) -> Module {
        for (slot, knob) in self.knobs.iter_mut().zip(self.kind.knobs()) {
            *slot = if slot.is_finite() { slot.clamp(knob.min, knob.max) } else { knob.rest };
        }
        self.mix = if self.mix.is_finite() { self.mix.clamp(0.0, 1.0) } else { 1.0 };
        self
    }
}

/// Looks to begin from (feedback F19.3): whole chains by name, made of
/// the modules above only, so that they need no file and can be taken
/// apart and changed knob by knob once chosen.
pub fn built_in_looks() -> Vec<(&'static str, Vec<Module>)> {
    use ModuleKind::{Balance, Colour, Glow, Grain, Sharpen, SplitTone, Tone, Vignette};
    let m = |kind: ModuleKind, knobs: [f32; 4]| Module { kind, on: true, mix: 1.0, knobs }.clamped();
    vec![
        ("Clean", vec![m(Tone, [0.15, 0.3, 0.05, 0.18]), m(Colour, [1.08, 0.15, 0.0, 0.0])]),
        (
            "Punchy",
            vec![
                m(Tone, [0.35, 0.4, -0.1, 0.18]),
                m(Colour, [1.15, 0.25, 0.0, 0.0]),
                m(Sharpen, [0.5, 1.5, 0.0, 0.0]),
                m(Vignette, [0.2, 0.9, 0.5, 0.0]),
            ],
        ),
        (
            "Teal and orange",
            vec![
                m(Tone, [0.2, 0.35, 0.0, 0.18]),
                m(SplitTone, [195.0, 35.0, 0.35, 0.0]),
                m(Colour, [1.05, 0.2, 0.0, 0.0]),
                m(Vignette, [0.2, 0.9, 0.5, 0.0]),
            ],
        ),
        (
            "Warm film",
            vec![
                m(Balance, [0.15, 0.02, 0.0, 0.0]),
                m(Tone, [0.15, 0.5, 0.12, 0.18]),
                m(SplitTone, [30.0, 45.0, 0.15, 0.0]),
                m(Glow, [0.7, 3.0, 0.35, 0.5]),
                m(Grain, [0.18, 1.6, 0.0, 0.0]),
            ],
        ),
        (
            "Cold night",
            vec![
                m(Balance, [-0.3, -0.05, -0.5, 0.0]),
                m(Tone, [0.25, 0.3, -0.15, 0.14]),
                m(SplitTone, [220.0, 200.0, 0.3, -0.2]),
                m(Colour, [0.8, 0.0, 0.0, 0.0]),
                m(Vignette, [0.4, 0.8, 0.5, 0.0]),
            ],
        ),
        (
            "Dark and moody",
            vec![
                m(Balance, [-0.05, 0.0, -0.4, 0.0]),
                m(Tone, [0.4, 0.45, -0.25, 0.16]),
                m(SplitTone, [200.0, 30.0, 0.25, -0.1]),
                m(Colour, [0.85, 0.1, 0.0, 0.0]),
                m(Vignette, [0.5, 0.75, 0.5, 0.0]),
            ],
        ),
        (
            "Bleach",
            vec![
                m(Colour, [0.45, 0.0, 0.0, 0.0]),
                m(Tone, [0.5, 0.3, -0.1, 0.18]),
                m(Sharpen, [0.4, 1.5, 0.0, 0.0]),
                m(Grain, [0.12, 1.5, 0.0, 0.0]),
            ],
        ),
        (
            "Faded",
            vec![
                m(Tone, [-0.1, 0.5, 0.35, 0.18]),
                m(Colour, [0.8, 0.1, 0.0, 0.0]),
                m(SplitTone, [210.0, 45.0, 0.15, 0.0]),
                m(Grain, [0.12, 1.5, 0.0, 0.0]),
            ],
        ),
        (
            "Dreamy",
            vec![
                m(Glow, [0.5, 5.0, 0.8, 0.3]),
                m(Tone, [-0.05, 0.5, 0.15, 0.18]),
                m(Colour, [1.1, 0.2, 0.0, 0.0]),
                m(Sharpen, [-0.2, 2.0, 0.0, 0.0]),
            ],
        ),
        (
            "Black and white",
            vec![
                m(Colour, [0.0, 0.0, 0.0, 0.0]),
                m(Tone, [0.35, 0.35, 0.0, 0.18]),
                m(Grain, [0.2, 1.8, 0.0, 0.0]),
                m(Vignette, [0.3, 0.85, 0.5, 0.0]),
            ],
        ),
    ]
}

/// Modules a chain can hold (the shader's uniform has room for this many).
pub const MAX_MODULES: usize = 8;

/// An asset's place in a scenario.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Member {
    /// Its measurements, once analysed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stats: Option<ColourStats>,
}

/// A group of clips that should look like one place and time.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Scenario {
    pub id: ScenarioId,
    pub name: String,
    /// Which of the stripe colours marks its clips.
    #[serde(default)]
    pub colour: u8,
    /// Strength of the match, 0 to 1.
    pub strength: f32,
    /// The asset every other one is matched to; without one, the middle of
    /// all members.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hero: Option<AssetId>,
    /// A/B switches: with one off, that stage is skipped (in export too).
    pub match_on: bool,
    pub look_on: bool,
    /// File name of the look-up table in `assets/lut/` that the "Film look"
    /// module applies; empty for none. (Declared before the tables below:
    /// TOML wants plain values first.)
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub lut: String,
    /// Whole tracks that belong to it (feedback F19.4): every clip on such
    /// a track has this scenario's look, whatever asset it shows. A track
    /// is in one scenario at most, and comes before the asset's own.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub tracks: BTreeSet<TrackId>,
    /// The look chain, in the order it is applied.
    #[serde(default)]
    pub look: Vec<Module>,
    /// The assets that belong to it, with their measurements once analysed.
    #[serde(default)]
    pub members: BTreeMap<AssetId, Member>,
}

impl Scenario {
    pub fn new(id: ScenarioId, name: impl Into<String>, colour: u8) -> Scenario {
        Scenario {
            id,
            name: name.into(),
            colour,
            strength: 1.0,
            hero: None,
            match_on: true,
            look_on: true,
            look: Vec::new(),
            members: BTreeMap::new(),
            lut: String::new(),
            tracks: BTreeSet::new(),
        }
    }

    /// What the members are matched to: the hero if it is measured, else
    /// the middle of all measured members.
    pub fn target(&self) -> Option<ColourStats> {
        if let Some(stats) = self.hero.and_then(|hero| self.members.get(&hero)?.stats) {
            return Some(stats);
        }
        let measured: Vec<ColourStats> = self.members.values().filter_map(|m| m.stats).collect();
        ColourStats::median(&measured)
    }

    /// Everything the renderer needs for a picture of `asset`.
    pub fn grade(&self, asset: AssetId) -> Grade {
        let correction = match (self.match_on, self.members.get(&asset).and_then(|m| m.stats), self.target()) {
            (true, Some(own), Some(target)) => Correction::solve(&own, &target, self.strength),
            _ => Correction::NONE,
        };
        let look = if self.look_on {
            self.look.iter().filter(|m| m.on && m.mix > 0.0).take(MAX_MODULES).map(|m| m.clamped()).collect()
        } else {
            Vec::new()
        };
        // Named only when a module in the chain will use it.
        let lut =
            (!self.lut.is_empty() && look.iter().any(|m: &Module| m.kind == ModuleKind::Lut)).then(|| self.lut.clone());
        Grade { correction, look, lut }
    }

    /// Values from a file brought into range.
    pub fn clamped(mut self) -> Scenario {
        self.strength = if self.strength.is_finite() { self.strength.clamp(0.0, 1.0) } else { 1.0 };
        self.look = self.look.into_iter().take(MAX_MODULES).map(Module::clamped).collect();
        self
    }
}

/// The colour treatment of one layer: match, then look.
#[derive(Clone, Debug, PartialEq)]
pub struct Grade {
    pub correction: Correction,
    pub look: Vec<Module>,
    /// File name of the look-up table for a "Film look" module in the chain.
    pub lut: Option<String>,
}

impl Grade {
    pub fn is_neutral(&self) -> bool {
        // (The pivot alone changes nothing.)
        let c = &self.correction;
        c.gain == [1.0; 3] && c.contrast == 1.0 && c.saturation == 1.0 && self.look.is_empty()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_built_in_looks_are_tables_that_keep_black_dark_and_white_light() {
        for (look, (file, title)) in super::BUILTIN_LOOKS.iter().enumerate() {
            let table = super::Lut::parse(&super::builtin_cube(look)).unwrap_or_else(|e| panic!("{title}: {e}"));
            assert_eq!((table.size, table.data.len()), (17, 17 * 17 * 17), "{title}");
            assert!(file.ends_with(".cube") && file.starts_with("builtin-"));
            // Black stays dark, white light, and grey goes up with the input:
            // a look may tint and bend, it does not turn the picture over.
            let grey = |v: f32| super::builtin_look(look, [v; 3]);
            let luma = |c: [f32; 3]| super::LUMA[0] * c[0] + super::LUMA[1] * c[1] + super::LUMA[2] * c[2];
            assert!(luma(grey(0.0)) < 0.1 && luma(grey(1.0)) > 0.85, "{title}: {:?} {:?}", grey(0.0), grey(1.0));
            let steps: Vec<f32> = (0..=20).map(|n| luma(grey(n as f32 / 20.0))).collect();
            assert!(steps.windows(2).all(|w| w[1] >= w[0] - 1e-4), "{title}: {steps:?}");
            // No colour leaves the range a table can hold.
            assert!(table.data.iter().all(|c| c.iter().all(|v| (0.0..=1.0).contains(v))), "{title}");
        }
        // The black-and-white one has no colour; the others keep a red red.
        let red = [0.8, 0.2, 0.2];
        let grey = super::builtin_look(5, red);
        assert!(grey[0] == grey[1] && grey[1] == grey[2]);
        for look in 0..5 {
            let out = super::builtin_look(look, red);
            assert!(out[0] > out[1] && out[0] > out[2], "{look}: {out:?}");
        }
    }

    use super::*;

    /// A picture with a range of brightness and some colour, deterministic.
    fn scene() -> Vec<[f32; 3]> {
        (0..4000)
            .map(|i| {
                let t = i as f32 / 4000.0;
                let l = 0.02 + 0.6 * t * t;
                let hue = (i % 37) as f32 / 37.0 * std::f32::consts::TAU;
                let colourful = if i % 3 == 0 { 0.5 } else { 0.08 };
                [l * (1.0 + colourful * hue.cos()), l, l * (1.0 + colourful * (hue + 2.0).cos())]
            })
            .collect()
    }

    #[test]
    fn a_darker_cooler_flatter_take_is_brought_back() {
        let hero = scene();
        // Another camera: a stop darker, cooler, less contrast, less colour.
        let spoil = Correction { gain: [0.42, 0.5, 0.61], contrast: 0.8, pivot: 0.1, saturation: 0.7 };
        let other: Vec<[f32; 3]> = hero.iter().map(|c| spoil.apply(*c)).collect();
        let (a, b) =
            (ColourStats::measure(hero.iter().copied()).unwrap(), ColourStats::measure(other.iter().copied()).unwrap());
        assert!(
            b.log_lum < a.log_lum - 0.5
                && b.wb[1] > a.wb[1] + 0.05
                && b.spread < a.spread
                && b.saturation < a.saturation,
            "{a:?} {b:?}"
        );
        let fix = Correction::solve(&b, &a, 1.0);
        let fixed: Vec<[f32; 3]> = other.iter().map(|c| fix.apply(*c)).collect();
        let after = ColourStats::measure(fixed.iter().copied()).unwrap();
        assert!((after.log_lum - a.log_lum).abs() < 0.03, "{after:?} vs {a:?}");
        assert!((after.wb[0] - a.wb[0]).abs() < 0.02 && (after.wb[1] - a.wb[1]).abs() < 0.02, "{after:?} vs {a:?}");
        assert!((after.spread - a.spread).abs() < 0.05 * a.spread, "{after:?} vs {a:?}");
        assert!((after.saturation - a.saturation).abs() < 0.1 * a.saturation, "{after:?} vs {a:?}");
        // Pixel by pixel the picture is close to the hero again.
        let worst = hero
            .iter()
            .zip(&fixed)
            .map(|(x, y)| (0..3).map(|k| (x[k] - y[k]).abs() / (x[k] + 0.02)).fold(0.0, f32::max))
            .fold(0.0, f32::max);
        assert!(worst < 0.2, "largest relative difference {worst}");
        // No strength, no change; half strength, half the way (in stops).
        assert_eq!(Correction::solve(&b, &a, 0.0).gain, [1.0; 3]);
        let half = Correction::solve(&b, &a, 0.5);
        assert!((half.gain[1].ln() * 2.0 - fix.gain[1].ln()).abs() < 1e-4);
    }

    #[test]
    fn a_scenario_matches_to_its_hero_or_to_the_middle() {
        let stats = |log_lum: f32| ColourStats { log_lum, spread: 1.0, wb: [0.0, 0.0], saturation: 0.2 };
        let mut scenario = Scenario::new(ScenarioId(1), "Stage", 0);
        for (id, lum) in [(1u128, -2.0f32), (2, -1.0), (3, -3.5)] {
            scenario.members.insert(AssetId(id), Member { stats: Some(stats(lum)) });
        }
        scenario.members.insert(AssetId(4), Member::default());
        assert_eq!(scenario.target().unwrap().log_lum, -2.0);
        // The brightest is brought down a stop-and-a-bit, the unmeasured one is left alone.
        assert!((scenario.grade(AssetId(2)).correction.gain[1] - (-1.0f32).exp()).abs() < 1e-4);
        assert!(scenario.grade(AssetId(4)).is_neutral() && scenario.grade(AssetId(1)).is_neutral());
        scenario.hero = Some(AssetId(3));
        assert_eq!(scenario.target().unwrap().log_lum, -3.5);
        scenario.match_on = false;
        assert!(scenario.grade(AssetId(2)).is_neutral());
        // The look: only what is switched on, and not when the chain is bypassed.
        scenario.look = vec![Module::new(ModuleKind::Tone), Module { on: false, ..Module::new(ModuleKind::Grain) }];
        assert_eq!(scenario.grade(AssetId(2)).look.len(), 1);
        scenario.look_on = false;
        assert!(scenario.grade(AssetId(2)).is_neutral());
    }

    #[test]
    fn modules_start_at_rest_and_stay_in_range() {
        for kind in ModuleKind::ALL {
            let module = Module::new(kind);
            assert!(kind.knobs().len() <= 4 && module.on && module.mix == 1.0);
            let wild = Module { knobs: [99.0, -99.0, f32::NAN, 0.0], mix: 7.0, ..module }.clamped();
            for (value, knob) in wild.knobs.iter().zip(kind.knobs()) {
                assert!((knob.min..=knob.max).contains(value), "{} {}", kind.name(), knob.name);
            }
            assert_eq!(wild.mix, 1.0);
        }
        assert_eq!(ColourStats::measure([[0.0; 3]; 100].into_iter()), None);
    }
}

/// Film looks that come with the program (M9's "built-in film looks to
/// choose from", built in the night of 2026-11-22; `PROPOSED`, not judged
/// by eye on real footage): the file each is written as, and its title.
/// They are made by sums, not taken from any film stock.
pub const BUILTIN_LOOKS: [(&str, &str); 6] = [
    ("builtin-teal-orange.cube", "Teal and orange"),
    ("builtin-bleach.cube", "Bleach bypass"),
    ("builtin-warm.cube", "Warm film"),
    ("builtin-cold-night.cube", "Cold night"),
    ("builtin-faded.cube", "Faded"),
    ("builtin-black-white.cube", "Black and white"),
];

/// One of [`BUILTIN_LOOKS`] at a display-referred colour (red, green,
/// blue from 0 to 1), as a table holds it.
pub fn builtin_look(look: usize, rgb: [f32; 3]) -> [f32; 3] {
    let luma = |c: [f32; 3]| LUMA[0] * c[0] + LUMA[1] * c[1] + LUMA[2] * c[2];
    // More contrast around the middle (`amount` above 0) or less (below).
    let curve = |v: f32, amount: f32| {
        let v = v.clamp(0.0, 1.0);
        let s = v * v * (3.0 - 2.0 * v);
        v + (s - v) * amount
    };
    let saturate = |c: [f32; 3], amount: f32| {
        let y = luma(c);
        c.map(|v| y + (v - y) * amount)
    };
    let mix = |a: [f32; 3], b: [f32; 3], t: f32| [0, 1, 2].map(|n| a[n] + (b[n] - a[n]) * t);
    let y = luma(rgb);
    let out = match look {
        // Shadows towards teal, lights towards orange, a little more contrast.
        0 => {
            let c = rgb.map(|v| curve(v, 0.35));
            let shadows = [c[0] * 0.90, c[1] * 1.00 + 0.012, c[2] * 1.06 + 0.02];
            let lights = [c[0] * 1.05, c[1] * 1.00, c[2] * 0.90];
            saturate(mix(shadows, lights, y.clamp(0.0, 1.0)), 1.08)
        }
        // Silver left in the film: half the colour, hard contrast.
        1 => saturate(rgb, 0.5).map(|v| curve(v, 0.75)),
        // Warm, with soft lights and blacks that are not quite black.
        2 => {
            let c = rgb.map(|v| curve(v, 0.15));
            let warm = [c[0] * 1.04 + 0.015, c[1] * 1.0 + 0.008, c[2] * 0.92];
            saturate(warm, 0.94).map(|v| 0.025 + v * (0.965 - 0.025))
        }
        // Night: darker in the middle, blue in the shadows, less colour.
        3 => {
            let c = rgb.map(|v| curve(v.clamp(0.0, 1.0).powf(1.15), 0.3));
            let cold = [c[0] * 0.90, c[1] * 0.98, c[2] * 1.08 + 0.02 * (1.0 - y)];
            saturate(cold, 0.8)
        }
        // A print that has lost its blacks: low contrast, a green cast below, magenta above.
        4 => {
            let c = rgb.map(|v| curve(v, -0.25));
            let cast = [c[0] + 0.012 * y, c[1] + 0.012 * (1.0 - y), c[2] + 0.006 * y];
            saturate(cast, 0.82).map(|v| 0.07 + v * (0.95 - 0.07))
        }
        // As through a red filter: skin light, skies dark; with contrast.
        _ => {
            let grey = curve(0.45 * rgb[0] + 0.45 * rgb[1] + 0.10 * rgb[2], 0.5);
            [grey; 3]
        }
    };
    out.map(|v| v.clamp(0.0, 1.0))
}

/// The text of the `.cube` file of one of [`BUILTIN_LOOKS`] (17 steps a channel).
pub fn builtin_cube(look: usize) -> String {
    const SIZE: usize = 17;
    let title = BUILTIN_LOOKS.get(look).map_or("look", |(_, title)| title);
    let mut text = format!("TITLE \"{title}\"\nLUT_3D_SIZE {SIZE}\n");
    let at = |n: usize| n as f32 / (SIZE - 1) as f32;
    for blue in 0..SIZE {
        for green in 0..SIZE {
            for red in 0..SIZE {
                let [r, g, b] = builtin_look(look, [at(red), at(green), at(blue)]);
                text.push_str(&format!("{r:.5} {g:.5} {b:.5}\n"));
            }
        }
    }
    text
}

/// A 3D look-up table as read from a `.cube` file: `size` steps per
/// channel, red changing fastest.
#[derive(Clone, Debug, PartialEq)]
pub struct Lut {
    pub size: usize,
    pub data: Vec<[f32; 3]>,
}

impl Lut {
    /// Reads the text of a `.cube` file (the common 3D form, input from 0 to 1).
    pub fn parse(text: &str) -> Result<Lut, String> {
        let mut size = 0usize;
        let mut data = Vec::new();
        for (number, line) in text.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let mut words = line.split_ascii_whitespace();
            let first = words.next().unwrap_or("");
            match first {
                "LUT_3D_SIZE" => {
                    size = words
                        .next()
                        .and_then(|w| w.parse().ok())
                        .filter(|n| (2..=129).contains(n))
                        .ok_or("bad LUT_3D_SIZE")?;
                    data.reserve(size * size * size);
                }
                "LUT_1D_SIZE" => return Err("one-dimensional tables are not supported".to_owned()),
                "DOMAIN_MIN" | "DOMAIN_MAX" => {
                    let expected = if first == "DOMAIN_MIN" { 0.0 } else { 1.0 };
                    if words.any(|w| w.parse::<f32>().ok() != Some(expected)) {
                        return Err("only tables for input from 0 to 1 are supported".to_owned());
                    }
                }
                // TITLE and other keywords carry nothing the picture needs.
                word if word.chars().next().is_some_and(|c| c.is_ascii_alphabetic()) => {}
                _ => {
                    let value = |word: Option<&str>| word.and_then(|w| w.parse::<f32>().ok()).filter(|v| v.is_finite());
                    match (value(Some(first)), value(words.next()), value(words.next())) {
                        (Some(r), Some(g), Some(b)) => data.push([r, g, b]),
                        _ => return Err(format!("line {}: three numbers expected", number + 1)),
                    }
                }
            }
        }
        if size == 0 {
            return Err("no LUT_3D_SIZE line".to_owned());
        }
        if data.len() != size * size * size {
            return Err(format!(
                "{} entries for a table of {size} steps ({} expected)",
                data.len(),
                size * size * size
            ));
        }
        Ok(Lut { size, data })
    }

    /// The table that changes nothing, `size` steps per channel.
    pub fn identity(size: usize) -> Lut {
        let step = |i: usize| i as f32 / (size - 1).max(1) as f32;
        let data =
            (0..size * size * size).map(|i| [step(i % size), step(i / size % size), step(i / (size * size))]).collect();
        Lut { size, data }
    }
}

#[cfg(test)]
mod lut_tests {
    use super::*;

    #[test]
    fn cube_files_are_read_and_bad_ones_refused() {
        let text = "TITLE \"test\"\n# comment\nLUT_3D_SIZE 2\nDOMAIN_MIN 0 0 0\nDOMAIN_MAX 1 1 1\n\
                    0 0 0\n1 0 0\n0 1 0\n1 1 0\n0 0 1\n1 0 1\n0 1 1\n1 1 1\n";
        let lut = Lut::parse(text).unwrap();
        assert_eq!(lut, Lut::identity(2));
        // Red changes fastest.
        assert_eq!((lut.data[1], lut.data[2], lut.data[4]), ([1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]));
        assert!(Lut::parse("LUT_3D_SIZE 2\n0 0 0\n").unwrap_err().contains("8 expected"));
        assert!(Lut::parse("0 0 0\n").is_err());
        assert!(Lut::parse("LUT_1D_SIZE 16\n").is_err());
        assert!(Lut::parse("LUT_3D_SIZE 2\nDOMAIN_MAX 2 2 2\n").is_err());
        assert!(Lut::parse("LUT_3D_SIZE 2\n0 0 x\n").unwrap_err().contains("line 2"));
    }

    #[test]
    fn a_scenario_names_its_table_only_when_a_module_uses_it() {
        let mut scenario = Scenario::new(ScenarioId(1), "s", 0);
        scenario.members.insert(AssetId(1), Member::default());
        scenario.lut = "film.cube".to_owned();
        assert_eq!(scenario.grade(AssetId(1)).lut, None);
        scenario.look.push(Module::new(ModuleKind::Lut));
        assert_eq!(scenario.grade(AssetId(1)).lut.as_deref(), Some("film.cube"));
        scenario.look_on = false;
        assert_eq!(scenario.grade(AssetId(1)).lut, None);
        // It survives the scenario file.
        let text = toml::to_string(&scenario).unwrap();
        assert_eq!(toml::from_str::<Scenario>(&text).unwrap(), scenario);
    }
}

/// How a source's stored values relate to light: the input transform of
/// 05-color.md. Standard video goes through the sRGB curve as before;
/// phone HDR is brought to the same footing by a fixed tone map.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Transfer {
    #[default]
    Sdr = 0,
    /// Hybrid log-gamma with BT.2020 primaries (iPhone "HDR video", many Android phones).
    Hlg = 1,
    /// SMPTE ST 2084 "PQ" with BT.2020 primaries (HDR10).
    Pq = 2,
}

impl Transfer {
    /// From the transfer tag ffprobe reports for a stream.
    pub fn of(tag: Option<&str>) -> Transfer {
        match tag {
            Some("arib-std-b67") => Transfer::Hlg,
            Some("smpte2084") => Transfer::Pq,
            _ => Transfer::Sdr,
        }
    }

    /// Stored R'G'B' (0 to 1) to linear light with BT.709 primaries, where
    /// 1 is the white of a standard display. The shader does the same sums
    /// (`decode` in composite.wgsl).
    pub fn decode(self, c: [f32; 3]) -> [f32; 3] {
        if self == Transfer::Sdr {
            return c.map(|v| if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) });
        }
        // Light as a display of the HDR kind would show it, in units of
        // 203 nits: the level HDR video puts ordinary white at.
        let nits = match self {
            Transfer::Hlg => {
                let scene = c.map(|v| {
                    if v <= 0.5 {
                        v * v / 3.0
                    } else {
                        (((v - 0.559_910_7) / 0.178_832_77).exp() + 0.284_668_92) / 12.0
                    }
                });
                // On a 1000 nit display, brighter scenes are shown with more contrast.
                let y = 0.2627 * scene[0] + 0.678 * scene[1] + 0.0593 * scene[2];
                let gain = y.max(1e-6).powf(0.2) * 1000.0;
                scene.map(|v| v * gain)
            }
            _ => c.map(|v| {
                let p = v.max(0.0).powf(1.0 / 78.843_75);
                10_000.0 * ((p - 0.835_937_5).max(0.0) / (18.851_562 - 18.6875 * p)).powf(1.0 / 0.159_301_76)
            }),
        };
        let wide = nits.map(|v| v / 203.0);
        // BT.2020 primaries to BT.709.
        let narrow = [
            1.6605 * wide[0] - 0.5876 * wide[1] - 0.0728 * wide[2],
            -0.1246 * wide[0] + 1.1329 * wide[1] - 0.0083 * wide[2],
            -0.0182 * wide[0] - 0.1006 * wide[1] + 1.1187 * wide[2],
        ]
        .map(|v| v.max(0.0));
        // Highlights above three quarters of white are rolled off towards
        // white instead of clipping; colours keep their hue.
        const KNEE: f32 = 0.75;
        let peak = narrow[0].max(narrow[1]).max(narrow[2]);
        if peak <= KNEE {
            return narrow;
        }
        let rolled = KNEE + (1.0 - KNEE) * (1.0 - (-(peak - KNEE) / (1.0 - KNEE)).exp());
        narrow.map(|v| v * rolled / peak)
    }
}

#[cfg(test)]
mod transfer_tests {
    use super::*;

    #[test]
    fn hdr_white_and_grey_land_where_sdr_has_them() {
        // HLG puts ordinary white at 75 % of its signal: 203 nits.
        let white = Transfer::Hlg.decode([0.75; 3]);
        assert!(white.iter().all(|v| (v - 0.908).abs() < 0.01), "{white:?}");
        // Below the knee nothing is rolled off: 38 % signal is 18 % grey or so.
        let grey = Transfer::Hlg.decode([0.38; 3]);
        assert!(grey.iter().all(|v| *v > 0.1 && *v < 0.2), "{grey:?}");
        // The brightest HLG signal stays just under white instead of clipping.
        let peak = Transfer::Hlg.decode([1.0; 3]);
        assert!(peak.iter().all(|v| *v > 0.99 && *v <= 1.0), "{peak:?}");
        // PQ: 203 nits is at about 58 % of the signal.
        let pq_white = Transfer::Pq.decode([0.58; 3]);
        assert!(pq_white.iter().all(|v| (v - 0.908).abs() < 0.03), "{pq_white:?}");
        assert_eq!(Transfer::Pq.decode([0.0; 3]), [0.0; 3]);
        // A pure BT.2020 red is outside BT.709: it comes out as the reddest red there is, not as an error.
        let red = Transfer::Hlg.decode([0.6, 0.0, 0.0]);
        assert!(red[0] > 0.3 && red[1] == 0.0 && red[2] == 0.0, "{red:?}");
        assert_eq!(Transfer::of(Some("arib-std-b67")), Transfer::Hlg);
        assert_eq!(Transfer::of(Some("smpte2084")), Transfer::Pq);
        assert_eq!(Transfer::of(Some("bt709")), Transfer::Sdr);
        assert_eq!(Transfer::of(None), Transfer::Sdr);
    }
}
