# Changelog

All notable changes to shotglass. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/); versions follow the
[versioning policy](docs/versioning.md): the crate version *is* the engine contract
version (`library::CONTRACT`), which films declare as `shotglass = "…"` in
`shotglass.toml` and libraries as `requires_shotglass`.

**Breaking** marks a change to the contract that can make an existing film or library
fail to compile, be refused, or look or sound different. Entries before this file
existed were reconstructed from git history; versions were bumped in `Cargo.toml`
without tags, so the dates are those of the bump.

## [Unreleased]

## [0.2.0] - 2026-12-05

The first breaking contract change: films and libraries that say `shotglass = "0.1"` /
`requires_shotglass = "0.1…"` are refused by 0.2 (and 0.2 films by 0.1 engines).

**Upgrading a film:** set `shotglass = "0.2"` in `shotglass.toml`, replace
`iSubframeJitter` (below), and re-check motion-blurred shots, whose shutter is now
centred and accumulated in linear light. Use a shotglass-kit release that says
`requires_shotglass = "0.2"`.

### Breaking
- `iSubframeJitter` removed; use `iSubframeLens` / `iSubframePixel` (#193, #187).
- Motion blur's shutter is centred on the frame time by default (was trailing);
  `shutter_offset` restores the old placement (#186).
- A closed shutter (`shutter = 0`) keeps its sub-frames (lens without motion blur);
  `motion_blur` split into `subframes` and `shutter`, both per shot (#174).
- Sub-frames are accumulated in linear light, so blurred frames look different (#179).

### Added
- Sub-frame uniforms `iSubframe`, `iSubframeCount` (#174); sample sets
  `iSubframeLens`, `iSubframePixel` (#187).
- `shutter_offset` and `shutter_curve` (#186).
- `working = "linear-hdr"`: linear HDR working space and an output pass (#184).
- `[audio]`: audio files readable from sound shaders (`audio_<name>()`), WAV, FLAC, MP3,
  Ogg Vorbis/Opus (#32); timeline-placed audio mixed on the CPU (#199).
- `[[sound.stage]]`: sound stages, WebAssembly effects with memory (FAUST's ABI) on the
  master after the mix, with keyframed `params` and `reset` points; a deterministic
  fold over fixed blocks. Behind the `sound-stages` feature (on by default) (#200).
  On the master, on the music, sfx and files buses before the mix, or on shots (a copy
  per listed shot, in the shot's time, before its fades); `sidechain` keys a stage by
  another bus (4-input modules). A module may export `sg_latency_frames` (frames its
  output lags, up to a second): the engine compensates, so a look-ahead limiter stays
  in sync, and a later stage's side-chain is delayed to match. `sg_tail_seconds` (0 to
  60 s) promises the output forgets everything older: when every stage on a place
  promises, a far seek starts that far back instead of from a checkpoint or the start.
- Depth and velocity outputs: scene MRT, `@depth` / `@velocity` (#177).
- Player: sub-frame preview with an adaptive count (#176); control channel (#146).
- `shotglass quality`: temporal metrics, `@prev_reference`, cuts skipped (#164).

### Fixed
- wasmtime 51.0.0 → 51.0.1 for sound stages: 13 RustSec advisories (sandbox
  escapes, host panics, fuel amplification) fixed upstream.
- Frozen transitions draw the freeze with the transition start's sample state (#202, #203).
- A footage failure in any shutter sample fails the frame (#201).

## [0.1.13] - 2026-11-30
### Added
- Motion blur by temporal supersampling, headless (`still`, `strip`, `export`) (#170).

## [0.1.12] - 2026-11-29
### Added
- Video footage (WebM + AV1) as channels, and `shotglass conform` (#73).

## [0.1.11] - 2026-11-28
### Added
- `after = "<layer>"`: buffers that step inside the layer stack (#138).
- `loop = "warm"`: buffers carry their state over a loop's seam (#138).

## [0.1.10] - 2026-11-27
### Added
- Buffers in comps, folded over comp-local frames (#138).

## [0.1.9] - 2026-11-27
### Added
- Feedback buffers: `[[buffer]]`, `@prev`, `@<buffer>`, `frame = -k` (#134);
  faster scrubbing (#137).

## [0.1.8] - 2026-11-26
### Added
- Glyph runs in `[texts]` and channels, glyph sets, SRT/WebVTT subtitles (#71).
### Changed
- Text shaped with HarfRust and read with fontations; the text raster changed (#125).

## [0.1.7] - 2026-11-25
### Added
- Comps and mattes (#74). Built-in WebM export without ffmpeg (#116).
- `shotglass quality` (#96).

## [0.1.6] - 2026-11-23
### Added
- Image sequences (footage) on iChannels (#70).

## [0.1.5] - 2026-11-22
### Added
- Blend passes, `@picture` and `@<layer>`, mute/solo in the player (#72).

## [0.1.4] - 2026-11-22
### Added
- `[[layer]]`: spans, `@input`, per-layer scale, source-over composite (#69).

## [0.1.3] - 2026-11-22
### Added
- Text as an iChannel texture; 8 channels (`iChannel0..7`) (#68).
- `shotglass test`: GLSL unit and property tests (#63).

## [0.1.2] - 2026-11-21
### Added
- `loop = true`: films that play forever, seamlessly (#49).
- Projects (`shotglass.toml`) and `freeze` (#59); `licenses` and `bundle` (#3).

## [0.1.1] - 2026-11-21
### Added
- iChannel textures (#22).
- Library transitions by name (`type = "<library>/<name>"`) (#3).
### Removed
- **Breaking:** the built-in transitions; a bare name (`type = "iris"`) is an error
  naming the kit replacement (#43).

## [0.1.0] - 2026-11-20
First version: films of GLSL shots with transitions and sound shaders, the player,
`still`, `strip`, `check`, `export`; libraries by name and version with the engine
contract, `[libraries]` and `shotglass.lock` (#3).
