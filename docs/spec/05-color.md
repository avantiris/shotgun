# 05 Colour (stage 2)

The user's mental model comes from audio: first a compressor that brings every
take to the same level, then a vocal chain that shapes the sound. Colour works
the same way here.

## Scenario

A scenario is a named group of clips that should look like one place and time
(one "set-up" in a music video), regardless of camera, angle or take.

- A clip belongs to at most one scenario. Clips cut from the same asset
  inherit the asset's scenario by default.
- Scenarios are assigned by selecting clips/assets and pressing one key, shown
  as a coloured stripe on clips in the timeline.
- Stored in `scenarios/<slug>.toml`.

## Signal flow per clip

```
decode -> input transform -> MATCH (per clip) -> trim (per clip, small)
       -> LOOK CHAIN (per scenario) -> compositing -> output transform
```

Everything is computed in scene-linear floating point (RGBA16F). 8-bit sources
are promoted to float, so stacked adjustments do not band; output is dithered.

### Input transform

Uses the stream's colour tags (primaries, transfer, matrix, range) to get to
the working space. Phone HDR (HLG / Dolby Vision profile 8) is tone-mapped by
a fixed, good default. Untagged files assume Rec.709. The design leaves a slot
for camera log transforms later.

### Match ("compressor")

Goal: after this stage, all clips of a scenario have the same exposure, white
balance, contrast and saturation, so the look chain can treat them as one.

- At import (and on demand), each asset is analysed on sampled frames:
  luminance percentiles, white-balance estimate, chroma statistics in a
  perceptual space (Oklab), skin-tone cluster if present.
- Target = the hero clip's statistics if a hero is marked, otherwise a robust
  average of the scenario's members.
- Per clip, a small **parametric** correction is solved towards the target:
  exposure gain, white-balance gains, contrast around a pivot, saturation.
  Parametric (not per-pixel histogram mapping) so it cannot produce artefacts
  and stays stable over time.
- **Strength** 0-100 % (the "ratio"). Per-clip values are visible and can be
  nudged by hand; a clip can be excluded.
- Clips whose lighting changes within the take can be analysed per cut-range
  instead of per asset.

`OPEN`: whether parametric matching is enough on the user's real footage, or a
stronger statistical colour transfer is needed as an option. Decided in stage 2
with footage from the user.

### Look chain ("vocal chain")

A free, reorderable list of modules per scenario. Each module has 2-4 knobs, a
bypass and a mix amount. Initial modules:

| Module | Knobs |
|--------|-------|
| Balance | temperature, tint, exposure |
| Tone | contrast, highlights roll-off, shadows lift, pivot |
| Colour | saturation, vibrance (protects skin), hue shift of one chosen range |
| Split tone | shadow colour, highlight colour, balance |
| Film look / LUT | choose look or `.cube` from `assets/lut`, amount |
| Glow / halation | threshold, radius, amount, tint |
| Grain | amount, size, roughness |
| Vignette | amount, size, softness |
| Sharpen / soften | amount, radius |

- Chains can be saved to `looks/` and applied to other scenarios or projects.
- A/B: one key toggles the whole chain, another solos the match stage.
- The chain is compiled into as few shader passes as possible; pure colour
  modules fuse into one pass, spatial modules (glow, grain, sharpen) get their own.

### As built (M9)

- A scenario lists **assets**, not clips: every clip of an asset is in the
  asset's scenario. An asset is in one scenario at most.
- Measurement (`ColourStats`, kept in the scenario file next to each member):
  mean and deviation of log luminance, the average cast of the nearly grey
  parts (found in four rounds, taking the cast out each time), and mean
  (max - min) / luminance after the cast is removed. Twelve frames per
  asset at 160 pixels, in linear light.
- The correction (`Correction::solve`) is gain per channel, a contrast
  exponent around the target's mean luminance, and a saturation factor;
  strength scales all of them in the log domain. The shader's arithmetic is
  the model's (`Correction::apply`); a GPU test compares the two.
- The look chain is a small program in the layer's uniform (kind, mix, four
  knobs, eight slots) that the layer shader runs in order after the match,
  so reordering costs nothing and there is one pass. Vignette is on the
  picture (not the frame); grain is per frame pixel and new every frame.
- Match and look act per layer before compositing, in linear light.

### Scenarios by track, looks to begin from (feedback F19.3, F19.4, 2026-12-08)

Agreed in F19.4: a scenario is given whole tracks, and a change to it
shows on everything at once. The details are `PROPOSED`.

- A scenario lists video tracks besides assets (`Scenario::tracks`).
  Every clip on such a track has the scenario's look, whatever asset it
  shows (so also parts made by a model, cut-outs and takes that were
  never put into the scenario). A track is in one scenario at most, and
  the track's scenario comes before the asset's.
- The match needs measurements, which only member assets have: a clip
  that is in a scenario through its track alone gets the look without the
  match.
- The Colour panel does all of it: "New scenario", a switch per video
  track ("For the tracks"), and ten looks to begin from (Clean, Punchy,
  Teal and orange, Warm film, Cold night, Dark and moody, Bleach, Faded,
  Dreamy, Black and white). A look is a whole chain of the modules
  above (`built_in_looks`), so it needs no file and can be changed knob
  by knob once chosen. The film looks from files ("Add the built-in
  looks" in the Film look module) stay as they were.


## Changing angle: two effects (feedback F19.2, F19.6, 2026-12-08)

Agreed in F19.6: both are built, as two separate effects. How each
works is `PROPOSED`.

How the videos he means do it (one was looked at frame by frame): the
camera really travels from one place to the next while filming, and
that stretch is played ten to twenty times faster.

- **A camera move in a few frames** (Clip panel, "Camera move": "Play
  this clip in N frames"). For footage with the move in it: the move is
  cut out as a clip of its own, and is then N frames long and plays all
  it played before, with "Blur of motion" on: each picture is the
  average of up to eight of the source pictures that pass during it
  (`ClipProps::blend`; the plan draws them as layers at 1, 1/2, 1/3, ...,
  which is their mean, in preview and export alike). Its sound goes
  along. "What follows moves up" (on by default) moves later clips
  earlier on every track; a song lying under everything as one clip
  stays, so what follows is then earlier against the song. Off: the
  clip sits at the end of where it was and a gap opens before it, to be
  filled with another angle. "Blur of motion" is also a switch of its
  own for any fast clip.
- **A push between two fixed cameras** (transition kind "Push"). Two
  fixed cameras have no pictures in between. The outgoing picture is
  moved and enlarged so that the person travels towards where they
  stand, and how large, in the incoming picture; at the cut both show
  the person at the same place and size; the incoming picture settles
  from there. One picture per frame, blurred by its movement, as the
  whip. Where the person is comes from the matting model (one picture
  on each side of the cut, on this machine, a few seconds), asked for
  when the push is put on the cut and again with "Find the person
  again" after the cut was moved. Nobody found: through the middle of
  both pictures. It imitates a move and reads as an effect.

## Whip-pan transition

Placed on a cut between two clips that have handles (spare frames past the cut).

- Duration 2-8 frames (default 4), centred on the cut by default.
- Direction (angle), default left/right alternating with the cut.
- Outgoing clip accelerates out, incoming decelerates in; easing is adjustable.
- Directional motion blur proportional to per-frame velocity, computed with
  multiple samples along the motion vector (true sub-frame accumulation, not a
  post blur), edges mirrored so no black borders appear.
- Optional: slight scale and rotation overshoot, chromatic split amount.
- Variants (slide, zoom punch) are the same engine with other parameters.

As built (M8): the transition is a property of the incoming clip
(`ClipProps::transition`), so it moves, copies and undoes with the clip. A
whip or zoom never shows two pictures at once: the outgoing picture is on
screen up to the cut and the incoming one from it, each displaced and blurred
by `Transition::shift`, which is why no handles are needed. The blur is 48
samples per pixel between the picture's place when the frame's shutter opens
and when it closes (dithered from pixel to pixel), averaged in linear light,
with the picture mirrored beyond its edges. The slide is the one kind that
draws both clips. Overshoot and chromatic split are not built.

## Other music-video quality defaults

- Sequence frame rate follows the footage; mixed rates are conformed without
  frame blending unless the user asks (blending ruins sharp cuts).
- Export masters: 10-bit by default even from 8-bit sources (grading creates
  in-between values), high bitrate, correct colour tags, loudness reported.
- Stabilisation and speed ramps are per clip and cached by the render cache.
