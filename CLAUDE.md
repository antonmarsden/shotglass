# shotglass — notes for Claude

Rust + OpenGL harness for composing short films from GLSL shaders. User docs are in
README.md (overview, quick start, index) and `docs/` (one page per topic); this file is about working on the code.

## Strategy and cross-repo work

Goals, principles, the placement rule (engine / kit / film), quality metrics and the
agent playbooks live in [shotglass-hq](https://github.com/antonmarsden/shotglass-hq)
(private; cloned beside this repo as `../shotglass-hq`). Read its `STRATEGY.md` and
`agents/` before cross-repo work; this file wins for anything local to this repo.

## Build and test

```sh
cargo build
xvfb-run -a cargo test                 # Linux without a display; plain `cargo test` on Windows/macOS
xvfb-run -a cargo run -- selftest      # just the GPU + sound checks (filter: `selftest strips`)
xvfb-run -a cargo run -- check movies/big-shadow --size 320x180 --frames 1
cargo run -- check movies/big-shadow --web --no-gpu   # strict GLSL (330 + ES 3.00), no GL needed
xvfb-run -a cargo run -- strip movies/big-shadow --count 8 --out /tmp/s.png   # look at the PNG
cargo fmt && cargo clippy --all-targets -- -D warnings
```

- `cargo test` = unit + property tests, then `tests/gpu.rs` (harness = false) runs
  `shotglass selftest` on the main thread (OpenGL windows need it), then
  `tests/golden.rs` compares strips and soundtracks (8 kHz WAVs) of the demo and the
  test films with `tests/golden/*.png` / `*.wav`. `SHOTGLASS_SKIP_GPU_TESTS=1` skips both.
- **Golden images and sound:** if a change alters what the demo or a test film looks
  or sounds like on purpose, re-bless in the same commit: `SHOTGLASS_BLESS=1 xvfb-run -a cargo test --test golden`
  (references are llvmpipe renders, as in CI; Docker recipe in CONTRIBUTING.md), then
  look at the new PNGs. Never bless to make an unexplained diff go away. A failing run
  leaves the actual strip and `<name>.diff.png` (magenta = differs), or the actual WAV
  and `<name>.diff.wav` (with the first differing time in the message), in
  `target/tmp/golden/`; CI uploads them as `golden-image-failures`. On a real GPU
  (not llvmpipe / Apple Software Renderer) the tests compare against an uncommitted
  local baseline in `target/golden-local/<renderer>-<version>/` instead (first run
  writes it; `SHOTGLASS_BLESS=1` refreshes it; `SHOTGLASS_GOLDEN=ci|local` forces a
  mode); it never replaces blessing `tests/golden/` on llvmpipe. Golden films never
  use kit GLSL: the demo keeps its shared GLSL in `movies/big-shadow/lib/` (`base`,
  `sound`, `transitions`: path libraries, no lock, nothing fetched). Keep it that way;
  the template (which follows kit `main`) has no golden.
- CI (`.github/workflows/ci.yml`) pins Rust in `RUST_TOOLCHAIN` and runs clippy with
  `-D warnings`. Upgrade the toolchain on purpose and fix new lints in the same commit.
  Linux and Windows run the GPU tests on Mesa llvmpipe, macOS on the Apple Software
  Renderer (GL 4.1, no 4.2+ entry points: glow's query getters panicked there); the
  macOS job runs only on pushes to `main` and by hand (workflow_dispatch). Skips
  are listed in CONTRIBUTING.md.
- `.github/workflows/canary.yml` (daily + by hand, never on PRs) runs `.github/canary.sh`:
  `shotglass new`'s template on kit `main`: strict check, a frame, a strip and the
  soundtrack (not compared). Red = fix the kit or the template. Nothing on PRs fetches the kit.
- Software OpenGL (llvmpipe) is slow: auto render scale drops to 30% and frame
  timings mean nothing. Judge performance only on a real GPU.
- The owner tests on Windows with a real GPU. Their working copy is
  `C:\software\shotglass` (LF: `.gitattributes` sets `eol=lf`). Push to GitHub and ask them to `git pull`.
  Don't run git commands that write in that folder from the device shell.

## Map

| file | what |
|---|---|
| `main.rs` | CLI (clap): play, still, strip, check (`--deep`: every sequence frame), quality, wav, export, conform, shaders, new, fetch, update, licenses, fonts add, bundle, freeze, unfreeze, test, selftest |
| `fonts.rs` | Google Fonts families as libraries (`[libraries] x = { google = "Family" }`): google/fonts folders (`ofl/`, `apache/`, `ufl/`) and `METADATA.pb` → `Library::google` (licence, no `library.toml`); `shotglass fonts add` writes the library and `[fonts]` entries (`toml_edit`) and fetches; tests use a local fixture repo through a `Fetcher` with its own `google_source` |
| `golden.rs` | `strip`/`wav --compare/--bless`: golden-image comparison (per-pixel tolerance, pixel budget, mean limit, diff image); soundtrack comparison (RMS/peak of the difference per 50 ms window, first differing time), WAV reader |
| `export.rs` | offline export: frame n at `frame_time(n)`, raw RGBA piped to ffmpeg (or PNGs), WAV muxed in; fails on a footage frame that didn't decode (`footage_failure`); `Format::builtin` (webm/av1 with the `webm` feature) goes to `webm::export`; `render_yuv` = the pipelined render → YUV → readback loop |
| `yuv.rs`, `glsl/yuv.glsl` | export's YUV pass (#116): final picture → one integer I420 target (BT.709, limited range, chroma sited left; R16UI 10-bit / R8UI 8-bit; Y rows, then rows of Cb + Cr), `YuvReader` = PBO ring + fences polled oldest first (`waits` counts back-pressure), `reference` = the CPU version the selftest compares against |
| `webm/` | built-in WebM (#116): `mux.rs` our WebM/Matroska writer (keyframe clusters, cues, back-patched sizes/duration, Opus CodecDelay + DiscardPadding; `read` for tests), `av1.rs` OBU/sequence header → `av1C`, TD stripping; with the `webm` feature: `encode.rs` (SVT-AV1 through `svt_shim.c`, settings by name via `svt_av1_enc_parse_parameter`; `OpusPackets`), `export.rs` (sound → Opus first, then frames → encoder thread → muxer); `ENCODER_LICENCES` for `shotglass licenses` |
| `build.rs` | vendored msdfgen core and its C++ shim (CI caches their static library via `.github/actions/cache-msdfgen`). `webm` feature: SVT-AV1 from `vendor/SVT-AV1` (submodule) / `SVT_AV1_SRC` / `SVT_AV1_DIR` with CMake (`-O2 -DNDEBUG` passed explicitly: cmake-rs drops CMake's release flags), C-only with a warning without nasm; the shim with cc |
| `footage.rs` | image sequences (#70), CPU side (a video's `Scan` comes from `scan_video`, #73: `video` holds its `video::Source`): `Pattern` (`fog_####.png`: prefix, digits, suffix; wider numbers as Blender writes), `scan` once at `Movie::load` (`first`, contiguous `count`, frame 0's size; gap / padding / case errors), `check_frames` for `check --deep`, `MIN_FRAMES` (3 per sequence in the shot budget) |
| `video.rs`, `video/decode.rs` | video footage (#73): `Source` (a clip as footage: index, `Conversion`, a pool of up to 4 `Reader`s; `planes(k)` picks the reader that decodes on to k, waiting for it rather than seeking; `check` for `check --deep`: every frame in order vs seeks), `to_rgba` (Y'CbCr → RGBA8 in f32: BT.601/709/2020, tv/pc, chroma siting; the CPU reference: the renderer uploads the planes to an R16UI staging texture in bands and converts with `glsl/ycbcr.glsl`, #215, selftest "video: frames convert on the GPU…"), `Conversion::from_tags`; `decode.rs`: `VideoDecoder` trait (hardware backends later, #161), rav1d via its dav1d API (`cfg(rav1d)`: the `video` feature on a target rav1d builds for on stable, set in build.rs), `Reader` (frame k: decode on, or seek to the keyframe at or before k) |
| `webm/demux.rs` | WebM reading for video (#73): first video track (codec, `av1C`, size, Colour), frame index from the Clusters' block headers (payloads skipped; Cues not needed), rate from DefaultDuration (`snap_fps`: whole, n·1000/1001, thousandths), constant-rate check (nearest frame, a quarter-frame tolerance) |
| `conform.rs` | `shotglass conform` (#73, `webm` feature): ffprobe → ffmpeg decodes to raw Y'CbCr at a constant rate (chroma rows re-laid as ours) → `webm::export::write_clip` (SVT-AV1 + our muxer, `ColourTags` kept when SVT-AV1 names them, else BT.709) |
| `movie/` | `mod.rs`: the serde and resolved types, `impl Movie` (load, `parse_in`, timeline); `sequence.rs`: `build_sequence`, spans, loop periods; `channels.rs`: texture/footage/font/text specs; `buffers.rs`: `build_buffers`, ranks, memory checks; `comps.rs`: comp files, the comp graph, mattes; `tests.rs`: the unit tests. Submodules `use super::*`; types stay in `mod.rs` (child modules can read their private fields). What it covers: `movie.toml` (+ its project) → `Movie`; timeline (`at(t)`), rational fps (`frame_time`/`frame_at`), cue defines, sound gains/windows, `[[layer]]` → `Movie::layers` (spans, `opacity_at`, `layers_at`), `channels`/`[textures]`/`[fonts]`/`[texts]` → `Shot::channels` (`Channel { source: Image(FileRef) \| Text(TextSource) \| Frames(Sequence) \| …, timing }`, `files()` = every single file it reads, `written()` adds a sequence's pattern, `sequence_files()` its scanned frames), footage (#70): `frames`/`texture = "…"` re-timing, `Timing` (`in`/`in_frame`, `speed`, `clock`, `end`), `scan_footage`, `FrameMap::source_frame` (the pure film frame → source frame map: exact rationals, `source_snap`, wraps loop films) and `Movie::frame_map`/`source_frame(ItemRef, c, n)`, `loop` (`loop_frames`, `loop_period`, `wrap`, `sound_samples`); comps (#74): `[comps]` → `Movie::comps` (`Comp`: a nested `Movie` from its own file via `build_sequence`/`parse_comp_file`, `size`, `loop`, `local(t)` holds or wraps), `Shot::comp`, `LayerScene::Comp`, `Source::Comp { time_offset }`, `Layer::matte` (`Matte`/`MatteSource`), `check_comp_graph` (cycles, depth ≤ `MAX_COMP_DEPTH`), `comp_cue_defines`; buffers (#134): `[[buffer]]` → `Movie::buffers` (`Buffer`: span, `start_frame`/`end_frame`, `resets` as frames, `BufferSize` fixed or scale, `BufferFormat`, `history`, `is_pure`), `Source::Buffer { index, back }` (`@prev`, `@<id>`, `frame = -k`), memory limit at parse; in comps (#138): a comp file's `[[buffer]]`s → the comp movie's `buffers`, `check_comp_buffers` (a comp with buffers, directly or through a comp it shows, is shown in one place: `comp_uses`), `check_buffer_memory` (each sequence's worst frame, summed); `loop = "warm"` → `Movie::warm` (films: `LoopFile`/`loop_mode`; `[comps]` entries), `warm_buffers` (those spanning the seam; a warning if none); `after = "<layer>"` (#138) → `Buffer::after` (a layer of its own sequence), `rank` (step order: (rank, file order)), `reads_stack` (`@input`/`@<layer>`, relaxed in `texture_spec` only up to the anchor: `LayerRefs` earlier/later split there), `stack_reads_state` (never pure then), `stack_reach` (highest anchor read) |
| `texture.rs` | iChannel textures, CPU side: PNG/JPEG → RGBA8 (flipped for `vflip`), `load_text` (layout + raster → RGBA8 + `meta`), size limits, GPU memory (`frame_bytes`: footage without mipmaps; `shot_memory` counts a sequence's minimum window), error messages (HTML page, Git LFS pointer, half-saved file) |
| `text.rs` | text (#68): fonts (read-fonts `model::Font` via skrifa: parsing, variations, metrics, outlines; no system fonts, no hinting), shaping (HarfRust, #125), bidi per paragraph, greedy UAX #14 breaking, layout → `Layout` (glyphs, size, `meta` = iChannelMeta); raster: 4×4 coverage (R, A) + exact EDT signed distance on a 2×2 grid (G); fixture fonts in `tests/films/text/fonts` |
| `msdf.rs`, `msdf/` | glyph atlases (#71): one MTSDF tile per distinct glyph (vendored msdfgen core through `msdf/msdfgen.cpp` + `msdfgen.rs`, skrifa outlines via `Pen`), shelf-packed with 1-texel gutters into a `TooDee` atlas; reference `tests/golden/msdf-atlas.png` (one-level tolerance: determinism is per stack) |
| `glyphrun.rs` | glyph runs (#71): the table texture (format 1 in the module doc: header, line, glyph and subtitle entry records; `KIND_RUN`/`KIND_SET`), `build` (a layout), `build_set` (glyph sets, by code point), `build_subtitles` (cues → one block + entries); `decode` for tests |
| `subtitles.rs` | SRT/WebVTT → cues in film ms (tags, overrides, settings, NOTE/STYLE/REGION dropped; overlaps refused) |
| `sampling.rs` | sub-frame sample sets (#187): `frame_seed(title, n)`, `subframe_samples` → `iSubframeLens` (per-frame shifted Hammersley, k·p mod N) and `iSubframePixel` (Owen-scrambled Sobol, nested index shuffle); `properties` = the contract the selftest checks (stratified, decorrelated, stable per frame) |
| `anim.rs` | constants/keyframes, eases; `glsl_fn` turns keyframes into GLSL for sound shaders |
| `shader.rs` | source assembly, `#include` (film-relative, `<lib/file>`, include-once), `#line 1 N` per file, driver-log → file:line; `Dialect` (fixed `330 core` / `300 es` baseline, `glsl` opt-in) |
| `project.rs` | projects (#59): `shotglass.toml` (engine contract + `[libraries]`), nearest one at or above a film, a project's films, film-or-project command targets, `split_fixture`/`write_fixture` for test films written as one text |
| `library.rs` | `[libraries]` specs, `library.toml`, overrides (`shotglass.local.toml`, `SHOTGLASS_LIB_*`, relative to the project), path rules, `shotglass.lock` (frozen `path` entries win over overrides), sha256, `Fetcher` (git; `download_sparse` for Google Fonts families, one folder per cache entry `<rev>-<slug>`), peer/contract checks |
| `bundle.rs` | `licenses` (libraries a film includes, SPDX licences, non-commercial flag; film-folder fonts with their `licence`), `freeze`/`unfreeze` and `bundle` (one writer: exactly the included library files in `shotglass-libs/`, a `shotglass.toml` marked frozen, lock `path` entries; `bundle` adds the film folder and `LIBRARY-LICENSES.md`) |
| `glsl_test.rs` | `shotglass test` (#63): `*.test.glsl` discovery, `test_*` scan (`Param`, `Grid`, `// samples:`), `number_assertions` (id inserted into each `expect*(` call), the test prelude (engine contract), dispatcher (pixel → test sample, RGBA32UI MRT results), banded draws, decode → first failure per test |
| `quality/` | `shotglass quality` (#96). `config.rs`: `quality.toml` → `Config` (metrics by `use`, params → `#define`s, `range`, `threshold`, limits by `Stat`: mean/min/max/over/pNN, sorted), `tighten` (the ratchet: toml_edit, only stricter, 3 significant digits). `mod.rs`: `METRIC_HEADER` (`getFrame`/`getReference`/`getPrev`/`getNext`/`getPrevReference`; temporal variants skip samples across cuts unless `cross_cuts`, #164; `value.a` = measure, `.rgb` = heatmap), a variant is rendered only if a metric calls its function (`variants_read`), `@reference` = N× render box-filtered on the CPU, `@prev`/`@next` = `neighbour` (clamped, wrapped in loop films), `run`. `gpu.rs`: RGBA32F targets, reduction (4×4 blocks, two MRT targets: (sum, max, finite, non-finite), (over, min); non-finite by exponent bits), histogram (one point per pixel, additive blend into 256 bins). `loudness.rs`: ITU-R BS.1770-4 `Meter` in Rust (K-weighting at 48 kHz, gated integrated, momentary/short-term max, sample and 4× true peak), fed by `Soundtrack::render_all` for `[sound]` (`SoundStat`, `SoundReport`). `[[sound.metric]]` (`Kind::Sound`): `SOUND_HEADER` (`getSound`, `mainSoundMetric`), samples in 2^20 blocks (`SOUND_W`×`SOUND_ROWS` map, `SOUND_HALO` context), the same reductions with a sample `count` (`sg_count`: a partial last block), `max_at` by reading back only a block that beats the max. `testing.rs`: metric tests (`*.test.toml`, run by `shotglass test`): cases bind PNG/GLSL pictures or WAV/GLSL samples, judged by the limits, `expect = "fail"`; `notMeasured()` (-Inf) is left out of every reduction (`unmeasured`). `stats.rs`: `Reduced` per frame, `Totals` (percentiles from the histogram, clamped to min/max), `judge`, `Report` (JSON schema 2 + heatmap sheets); `sources` feeds the strict check |
| `shader_export.rs` | `shotglass shaders`: assembled vertex/fragment GLSL of a film (as `check` assembles them, quality metrics included) or a `*.test.glsl` (with the test prelude and dispatcher) written to a folder with `manifest.json` (schema 1), `--web` / `--glsl` dialect; no GPU |
| `validate.rs` | strict, driver-independent check (glslang) of every assembled shader; `validate_movie(m, dialect)` is the API `check`/`check --web` and the web player use |
| `gfx/` (`mod.rs` + `textures`, `footage`, `programs`, `plan`, `draw`, `audio`, `shaders`) | `mod.rs` holds the types, `Renderer::new`, `set_movie`, `pump` and the setters; each child module adds an `impl Renderer` block for its area (`textures.rs`: uploads, eviction; `footage.rs`: `footage_order`, `frame_tex`, `resolve`; `programs.rs`: compiles, `keys_ready`/`usable`, the program cache; `plan.rs`: `plan_seq`/`plan_chans`/`plan_inst`, comp clocks; `draw.rs`: `render_at`, `draw_seq`, `draw_scene`, `composite_into`; `audio.rs`: audio blocks; `shaders.rs`: `*_source` assembly). Moved private methods are `pub(super)`. `Renderer`: lazy prioritised compiles, program cache (disk + LRU), textures (decode thread → banded uploads in `pump` → `glGenerateMipmap`; sampler objects; LRU under a 256 MB budget), off-screen targets, transitions/freeze, layers (picture → `picture`; each active layer drawn into `layer` at its scale, or its own exact-size `held[j]` when a later layer reads it, then the over pass or its blend pass (in `ShotKeys::trans`) into a `work` picture; final copy; pass keys `INPUT_TEX`/`PICTURE_TEX`/`LAYER_TEX - j`; layers follow shots in `wanted`; `set_hidden_layers` for the player's mute/solo), strips, GPU timer, audio blocks (submit → PBO + fence → poll/wait); footage (#70): a `FootageEntry` per footage channel and version (`ChanKey::footage`, `tex` = `FOOTAGE_UNRESOLVED` until `resolve(keys, n)` puts in the frame's texture or `FOOTAGE_BLACK`), frames are ordinary store textures keyed by file path + size + mtime (`frame_tex`, one stat per version and frame), `footage_order` (window `n − 2 .. n + ½ s` and heads of items starting within 2 s, by `source_frame`; shots, layers and buffers, the film's and comps'), decode pool (`Decoder`, `min(4, cores − 2)` workers), separate footage upload budget and in-flight cap, eviction every pump (passed frames first, their GL textures to `spare` for reuse), `blocking_footage_loads`, `footage_misses`, `footage_failure`; comps (#74): sequences (0 = film, 1 + c = comp c) flattened in `wanted` (`seq_base`), per-sequence scratch targets `SeqTargets` (`cur`), per frame `plan_seq`/`plan_chans`/`plan_inst` → comp instances (memoised by `InstKey`) drawn into `Which::Inst` targets before the film; comp shots/layers use the copy program as their scene; mattes in the composite (`over_matte`, `BLEND_MATTE_HEADER`, unit 2, `clear` when the source is inactive) |
| `gfx/gldebug.rs` | tests: KHR_debug output. `request(true)` before `headless::with_gl` → `install` enables synchronous debug output and a callback that records GL errors, undefined behaviour and high-severity messages (8 per check); `take`; the selftest fails the check they came from. No-op where the driver lacks KHR_debug (Apple Software Renderer) |
| `gfx/glstate.rs` | tests: `dirty` reads back the GL state the renderer promises to leave (framebuffers, pack/unpack buffers and pixel store, `ACTIVE_TEXTURE`, scissor, sampler bindings on units 0–15) and names what isn't default; `reset`; `set_audit` makes the public entry points (`render_at`, `pump`, audio calls, `read_output_into`, `fill_checkpoints`) check on return |
| `gfx/ledger.rs` | GL object ledger: `Tracked` (`new_*`/`free_*`, `new_fence`/`free_fence`) wraps every glow create/delete and counts live objects per kind in atomics; `GlObjects::live()`/`diff`; a unit test refuses raw `create_*`/`delete_*` anywhere else |
| `gfx/fold.rs` | buffers (#134): the canonical fold, one `Fold` per sequence (`Renderer::folds`: `[0]` the film, `[1 + c]` comp c, #138; methods take the sequence `q`; `buf_base[q]`, `Which::Ring(q, b, slot)`; a comp's fold is advanced in `plan_inst` to the comp frame, nested inside a film step when a film buffer reads it; `seq_out` sizes comp buffers by the comp's `size` or the film output (`fold_out`); one budget, `evict_checkpoints` scores every fold; progressive scrub and fill only on `[0]`; warm loops, #138: virtual frames 0..2p, `virt`/`real`/`act`/`reset_v`/`next_active`, `Fold::seam` kept from eviction; `after`, #138: `step_frame` steps in (rank, file order) and plans each anchor's composite (`plan_layers = (q, Some(j))`, hidden layers ignored, `SeqPlan::step` = the frame its layers read buffers at), drawn into `Fold::stacks` per (layer, size) right before the first buffer there steps (`Which::Input`, held layers from `draw_seq`'s return; `free_idle_rings` frees `stacks`/`pics` sets no active buffer uses at its current size, `step_scratch_sets` counts them); the key adds layers up to `stack_reach` from their start). `Fold` (cursor `frame`, a ring of `history + 1` targets per buffer with per-slot frames, checkpoints), `fold_key` (parts: decl, sizes, picked program keys per buffer, film keys if a buffer reads `@picture`/a comp, each with its first reading frame; `first_changed` → per-frame invalidation, #137), `make_plan` (cursor / nearest checkpoint ≤ n / cold start; pure buffers start N back), `advance_to` (sets the playhead) → `advance_buffers` (steps `STEP_BUDGET` per call when non-blocking or sliced, else all; `blocking_catchups`; progressive scrub: `preview` → `approx` frame read by `buf_pass`, or `lookback`), `fill_checkpoints` (background fill, non-blocking), `slow_seek_hint` (smoothed wall time per step), checkpoints by blit every round(fps) frames (`checkpoint_interval`: 1 for `cache = "dense"`) under `buffer_cache_budget` (setting, env, 1/8 VRAM, 512 MB), eviction by `evict_score` (distance / 2^tz(frame)), skipping a checkpoint that would be evicted first; buffer pass keys `BUF_TEX - (b·65 + back)` |
| `sound.rs` | `Soundtrack`: music / per-shot / mix tracks synthesised in cached chunks; mix inputs append cached slices directly into one buffer per bus, with shared silence when there is no music track; `chunk` blocks, `stream` never does |
| `audiofile.rs` | `[audio]` files (#32): decoding by magic bytes (WAV `hound`, FLAC `claxon`, MP3 `nanomp3` (gapless via the LAME tag), Ogg Vorbis `lewton`, Ogg Opus `ogg` + libopus with `webm`; no AAC: ADTS refused by name) → `Pcm` (interleaved stereo f32, mono duplicated, sha256-prefix `hash`), `resample` (Blackman-windowed sinc in f64, exact rational positions: deterministic), `MAX_FRAMES`/`MAX_FILES`, `DECODER_LICENCES`. `Movie::load` decodes (`load_audio`); `Soundtrack::set_movie` resamples once per (hash, rate) and `Renderer::set_audio_files` packs them into one RG32F texture (`sg_audio` on `AUDIO_FILE_UNIT`, per file `sg_audiooff_<name>`/`sg_audiolen_<name>`); `sound::audio_header` = `audio_<name>(samp)` / `audio_<name>_frames()` in every sound pass, empty without `[audio]`; design in `docs/design/audio-files.md` |
| `audiofile/streamed.rs` | Placed `[audio]` files (#199): sequential decode to seekable temporary PCM, weak cache by path and file stamp, exact resampling of source windows. `sound::FilesBus` queues playback chunks on a CPU worker, adds them to the default mix or exposes `files(samp)` to a custom mix. |
| `stage.rs`, `movie/stages.rs` | sound stages (#200): `stage.rs` = the module ABI (FAUST's interface: `init`/`setParamValue`/`compute`/`getNum*`, exported memory; `Meta` from the JSON sidecar; maths imports from libm, `MATHS`), wasmtime behind the `sound-stages` feature (stub without it), `Instance` (buffers after `size`, fuel per block, 16 MiB, `snapshot`/`restore`/`reset` = memory + exported mutable globals), optional `sg_latency_frames` and `sg_tail_seconds` (`Module::latency`/`tail(rate)`, memoised per rate); `movie/stages.rs` = `[[sound.stage]]` → `Movie::stages` (`on` = `StageOn`: music/sfx/files buses, master, or `Shot(i)` (a shot id or list: one `SoundStage` per shot, resets in shot seconds), `sidechain` = another bus (music/files for shots), `params`, `reset` cues/seconds), `load_stages` (compile, params vs metadata); the fold is `StageChain`/`Fold` in `sound.rs`, one per place or shot (`Plan::stages`, `Soundtrack::folds` keyed by `StageOn`; a `Span` = origin, length, time base `t0`: a shot's fold covers its sound window in its time and `sfx_chunk` reads it; `raw_chunk` = a place before its stages, `staged_chunk` after; `music_range`/`sfx_range`/`files_range` read staged buses); test modules `tests/films/stages/fx/*.wat` (echo, duck = side-chain, counter, trap, lag = a 100-frame delay with `sg_latency_frames` and `sg_tail_seconds`; → `*.wasm`, `SHOTGLASS_BLESS=1` rebuilds them) |
| `audio.rs` | cpal output, lock-free `fill` callback, chunk store (wraps for loop films, `wrap_span`), master `Clock` (f64, `set_loop`), WAV writer |
| `app.rs` | egui player: transport, timeline, panels, live reload, auto scale, sound streaming; control channel glue (#146: `run_control` at the top of a frame and after its render, `Op` for multi-frame commands, `stats`/`counters` with a reset base) |
| `control.rs` | player control channel (#146): JSON-lines protocol (`Command`, `parse_line`, `PROTOCOL`), transports (stdio, TCP) and `--script` read on threads, replies through a writer thread, `expect` (`judge`), `--report` |
| `headless.rs` | hidden-window GL context for CLI commands |
| `selftest/` | GPU/sound checks on fixture films written to a temp dir. `mod.rs`: the `CHECKS` registry and runner (GL debug, state audit, inexact-renderer notes); `support.rs`: shared helpers (`write`, `movie`, `renderer`, `shot`, `expect_same`, `expect_fold`, `FX`); checks by area: `render`, `tools` (quality, `shotglass test`), `buffers`, `depth`, `sound`, `loops`, `export`, `textures`, `text`, `layers`, `comps`, `footage`. Submodules `use super::*`; a new check goes in its area's file and gets a `CHECKS` entry |
| `tests/golden.rs`, `tests/golden/` | golden tests: 8-frame 320x180 strips and 8 kHz soundtrack of the demo (self-contained: its shared GLSL is in `lib/`), a strip of `tests/films/channels` (textures), a strip of `tests/films/text` (text blocks, distance field, RTL, iChannel6/7), a strip of `tests/films/layers` (spans, fades, fixed scale, `@input`), a strip of `tests/films/blends` (blend passes, `@picture`, `@<layer>`), a strip of `tests/films/footage` (image sequences: 24 in 30, re-timing, `clock = "movie"`, `end = "black"`, `iChannelTime`; tiny CC0 frames), a strip of `tests/films/footage-places` (a sequence of its own in a cut, a comp shot, a layer and a buffer: the prefetch sweep's film), a strip of `tests/films/glyphs` (a staggered glyph run, SRT subtitles on a layer, a glyph-set clock; film-local table reader), a two-period strip and the soundtrack of `tests/films/loop` (`loop = true`), a strip of `tests/films/comps` (comp shot, sized looping comp as a channel and a matted layer, luma matte from a comp), a strip of `tests/films/feedback` (a plate with a transparent element buffer over it: a decaying trail, a reaction-diffusion buffer with init and resets, history reads), a strip of `tests/films/comp-feedback` (a sized comp with a trail buffer over comp-local frames, shown as a layer from 0.3 s, crossing its reset and held past its end), a strip of `tests/films/warm-loop` (`loop = "warm"`: a trail spanning the seam is there at frame 0, one starting at 0.2 s isn't), a strip of `tests/films/layer-feedback` (`after`: zoom feedback of the composite after a grade, so a title layer below falls into a tunnel while a HUD layer above stays sharp; reset at 1 s), a strip of `tests/films/depth` (#177: a raymarched scene writing depth and velocity, a film-local fog layer on `@depth` and an inset of `@velocity` across a dissolve), a strip of `tests/films/dof` (#174: a thin lens on `iSubframeLens` (#187) over the motion-blur samples while the camera trucks and focus pulls, then the same move with `shutter = 0`: lens only, no motion blur), the soundtrack of `tests/films/sampled` (#32: the same pluck as WAV, FLAC, MP3 and Opus via `[audio]`, read by music, shot sounds and the mix, a second file at an offset in the pack, the FLAC reversed; skipped without the `webm` feature), the soundtrack of `tests/films/stages` (#200: plucks through two WebAssembly stages on the master, a keyframed lowpass and an echo that resets at a cue; knocks in a room on the sfx bus ducking the music through a side-chain, a shot stage keyed in shot time; modules checked in, skipped without `sound-stages`), and the demo's `quality` heatmaps (`tests/golden/quality/big-shadow/<metric>.png`, via `quality --compare`), vs reference PNGs / WAVs |
| `tests/cli.rs` | the binary from the command line, no GPU: `check --strict` fails on any warning check prints (subtitle styling, a font with no licence, counted together), "ok" only after the verdict |
| `glsl/copy.glsl`, `glsl/over.glsl` | the engine's internal copy pass and layer composite (premultiplied over, × opacity); not transitions films can name |
| `movies/big-shadow/` | demo film (its shared GLSL in `lib/`, path libraries); `templates/new/` is what `shotglass new` writes (follows kit `main`, checked by the canary) |

## Invariants (each was a real bug; most have a test)

- **Playback never blocks on a compile or a texture.** While playing, `render(.., blocking=false)` returns
  None and the previous frame stays up. Paused/scrubbing may block. A shot is usable
  (`keys_ready`) only when its programs *and* every bound texture are `Ready`, so playback
  never shows a half-uploaded texture. Textures decode on a worker thread and upload in
  bands (`upload_budget` per `pump`); only `usable(.., blocking=true)` loads one on the
  spot, counted in `blocking_texture_loads` (selftest: 0 while playing).
- **Render once per film frame** (`movie.fps`) while playing. The auto scale's budget is a film frame,
  and it is driven by GPU time only. Frames slowed by housekeeping (compiles, sound
  synthesis) are "stalls", not drops, and must not lower the scale.
- **No per-frame GPU→CPU syncs on the render path.** `glGetError` stalls NVIDIA's threaded
  driver for up to a refresh; `context_lost()` asks only on evidence while playing (a frame gap
  > 0.5 s or a GPU frame > 500 ms) and once a second when paused (selftest checks this). Same for `read_pixels`,
  `finish` and query results that aren't ready. Sound is no exception: while playing it goes
  through `Soundtrack::stream` (`submit_audio` → PBO + fence, `poll_audio` with
  `glClientWaitSync(.., 0)`), never `wait_audio`. Selftest counts `blocking_audio_reads`.
  Paused/scrubbing may block for the chunk under the playhead; headless commands block.
  Every glGet / query / fence poll is a driver round trip on threaded drivers: ask limits
  once at startup, poll fences oldest-first and stop at the first unpassed one. A round trip
  can wait for the previous present (a whole refresh), so `stream_sound` runs *after* the
  frame's render is queued, never before it. Readback and mix-input buffers are persistently
  mapped where GL 4.4 allows (no map/upload calls); fences are polled in batches
  (`COLLECT_AFTER`). Selftest streams with and without persistent buffers.
- **The audio callback (`fill`) never blocks or allocates.** Only atomics, `ArcSwap` and `try_lock`.
- **`Clock::time()` never decreases while playing** (except a loop film's wrap to 0 at the end of
  a period: the unwrapped f64 time underneath never decreases). Use the sound card position only
  when it agrees with the system timer (within 0.25 s); when it does, the timer estimate moves to
  it, so the timer follows the card's drift over hours of looping.
- **Loop films (`loop = true`): shaders only ever see time within one period.** The period is
  the duration, a whole number of frames (`loop_frames`); frame n of loop k is frame n of loop 0
  (`FrameInfo::at` wraps in f64, `FrameInfo::frame` by frame number; never wrap an f32 time far
  out). The player's clock wraps at `Movie::sound_samples(rate)` samples (one period, rounded),
  so picture and sound can't drift apart; the sound card position wraps at `wrap_span` (whole
  periods, ≥ 2^28 samples) so it never overflows. Sound is one period long and the mix reads it
  circularly (`circular_segments`: before 0 is the end, past the end is the start), so an echo
  rings over the seam, into the first play too. No transition across the seam; a lead on the
  first shot or a tail on the last is refused. No loop-count uniform. Selftest "loop films"
  pins all of this against a long unlooped render.
- **A broken edit keeps the last working version on screen** (per shot id fallback, which
  remembers programs and textures). Missing files (assembly errors, a missing texture)
  refuse the whole new version; a broken or half-saved image falls back per texture.
  Failed sound edits retain the previous soundtrack only when its sample rate, sample
  count and loop mode match. Otherwise the player clears its audio chunks and plays
  the new picture timing in silence until the sound compiles.
- **Sound is identical whatever the chunk size,** and banded vs single draws give the same
  output, and streamed (async) vs blocking synthesis agree bit for bit (the selftest only reports, not fails, a mismatch on
  `INEXACT_SOUND_RENDERERS`: the Apple Software Renderer is ~1e-5 off). The mix may read at most `mix_lookback` back and 50 ms ahead.
- **Deterministic frames:** a frame depends only on (movie, n, size, scale), where a buffer's state is
  the canonical fold from its last reset (below), so playback,
  `still` and `export` agree. Frame n is at `movie.frame_time(n)`; `FrameInfo::at` derives
  iFrame with `frame_at`, never `t * fps` (rounding drops frames at 30000/1001).
  The scope is **one GPU/CPU stack** (same machine, OS, driver, build): run to run
  there, output is bit-identical. Across stacks it need not be (drivers, GPUs and
  platform maths libraries differ); goldens use tolerances and per-renderer
  baselines for that. Don't pay for cross-platform bit-exactness (custom maths,
  vendored forks) unless something specific needs it; prefer reference images with
  a tolerance over cross-platform hashes.
- **Slow frames are drawn in viewport strips, never scissored ones** (the Apple Software
  Renderer leaves parts of scissored strips undrawn: stale rows from the previous frame).
  Selftest "slow frames drawn in strips" pins the count with `set_tiles(Some(n))`. Strip edges are on even rows: an odd
  origin regroups 2×2 quads there, so `dFdy`/`fwidth` and texture LOD changed with the
  (timer-driven) strip count.
- **Don't trust built-in `sin`/`cos` where an error is magnified** (the Apple Software
  Renderer's are ~5e-4 off): the demo's `rot()` uses `sincosPrecise` (common.glsl), or
  its zoomed close-up camera lands on different floor/wall points than on llvmpipe.
  macOS compares every golden against the llvmpipe references, so a new or changed
  golden film avoids magnified trig where that costs the test nothing: no
  `fract(sin(x) * 43758.5453)` hashes (use integer/PCG hashes), no large trig
  arguments (wrap phases), and `sincosPrecise` or precomputed rotations for cameras.
  Run the macOS job on the branch before asking for review (`gh workflow run
  ci.yml --ref <branch>`; it doesn't run on PRs). See "Golden images" in
  CONTRIBUTING.md.
- **Texture uploads set and restore GL unpack state** (`UNPACK_ALIGNMENT` 1 for the band, then 4;
  row length/skips 0) and unbind `PIXEL_UNPACK_BUFFER` first: the sound path binds it, and a
  client-memory upload with it bound reads a buffer offset. The scene pass unbinds its
  sampler objects after drawing (they'd override the composite pass and egui on units 0–7).
- **Every public renderer entry point returns with the GL defaults** (no framebuffer, pack or
  unpack buffer, sampler bound; pixel store at defaults; `TEXTURE0` active; scissor off). The
  selftest runner turns on `gfx::glstate` auditing for every check and fails a check whose
  entry points (or the check itself) leave anything else; a check that dirties state on purpose
  turns the audit off for itself. A new public method that touches GL gets the audit wrapper.
- **No GL errors, ever, even on expected failures.** The selftest runs with KHR_debug output on
  (`gfx::gldebug`) and fails a check that makes GL report an error, so a path that "works" by
  letting GL reject a call (a cached program binary in a format the driver doesn't list) checks
  first instead. Mesa and NVIDIA report; macOS doesn't.
- **CPU readbacks use `gfx::read_pixels_into`** to check destination bounds, unbind
  `PIXEL_PACK_BUFFER`, and restore GL pack defaults (`PACK_ROW_LENGTH`/`SKIP_*` to 0,
  alignment 4, byte swapping off on desktop GL). `glReadPixels` never sees the slice length.
  Headless renderers call `set_readback(true)` (composite drawn upside down, no CPU flip);
  the player doesn't.
- **Shaders compile as `#version 330 core` (or `300 es`) whatever the driver offers**, unless the
  film sets `glsl = "410"|"430"` (refused on drivers that can't). Selftest checks `__VERSION__`.
  Everything in this repo (demo, template, transitions, selftest fixtures) must pass
  `check --web`: the strict glslang check at 330 and as GLSL ES 3.00. The dev GPU (NVIDIA)
  accepts invalid GLSL that other drivers reject, so passing locally isn't proof.
- **The engine provides a contract, not looks.** Uniforms, entry points, the transition interface
  and cue defines are the engine's API (semver). Reusable GLSL belongs in versioned libraries
  (the shotglass-kit repo, #3–#5), not embedded in the binary. The built-in transitions
  were removed (the kit has them). Don't add built-in GLSL. The exceptions are contract,
  not looks: the `shotglass test` prelude (`glsl_test::prelude`: the `expect*`
  assertions, only test shaders get it), and, from layers (#69), the layer footer
  (premultiply), the over pass (premultiplied source-over × opacity), the blend header
  (`getBase`/`getLayer`/`opacity`), matte multiply and `SG_HAS_*` defines, which define
  what a layer at opacity o *is*. Every other blend mode and effect is kit GLSL.
- **Channel entries are classified in one place**, `movie::ChannelSource::of`, by spelling
  (`""`, `@output`, `[textures]` name, image / `####` sequence / video path); kinds not built
  yet (video) are refused with what brings them. The count is `movie::N_CHANNELS`
  (8: `iChannel0..7`, `iChannelResolution`/`iChannelTime`/`iChannelMeta[8]` in the scene
  header). Engine-internal units in the scene pass go above the channels (layers: 8–9).
  Never bake the count into a file format or data layout.
- **Layers: a frame shows only when every active layer is ready** (`usable` for each, plus the
  over program), never the picture without a layer `still` would draw (selftest "layers:
  playback waits…"). Films without layers take exactly the old path (no extra passes, same
  cues, same goldens). `@input`/`@picture` bind full-size pictures, `@<layer>` a held target of
  exactly that layer's size; a pass that isn't drawn this frame (inactive, hidden) reads black.
  Opacity is applied by the composite, not the footer, so `@<layer>` sees the layer itself
  (an `opacity = 0` helper pass works). Hidden layers are a preview-only thing: export never
  sets them (selftest "layers: hidden…").
- **Comps and mattes (#74): a frame shows only when every comp it uses is ready**, items
  included, recursively (selftest "comps: playback waits…"). A comp's time is its user's: a comp
  shot or layer its iTime, a channel the reader's iTime + `time_offset`, a matte its layer's;
  outside the comp it holds (or wraps with `loop = true`), and the comp frame is
  `frame_at` of that, so footage in comps is exact too. Comp output is opaque. A matte is
  applied in the composite with the opacity, so `@<id>` sees the layer unmatted. Films
  without comps or mattes take exactly the old path (same passes, same goldens).
- **Footage: exact frame or stall** (#70). Which source frame a channel shows is
  `FrameMap::source_frame(n)`, a pure function of the film frame (`film_frame(movie, t)` =
  `frame_at(wrap(t))`, as `iFrame`; a frozen transition's outgoing shot uses the
  transition's first frame), so playback, `still` and `export` show the same frame. A
  shot is usable only when *that* frame is `Ready` on every footage channel (or the
  fallback version has it), never a neighbour. Frames decode on the pool and upload in
  bands in `pump` with their own budget; only `usable(.., blocking=true)` loads one on the
  spot, counted in `blocking_footage_loads` (selftest: 0 while playing).
  Selftest "footage: the repo's footage films play …" plays `tests/films/footage` and
  `tests/films/footage-places` (its own sequence in a shot cut, a layer, a comp, a buffer) one try per film frame and fails on any `footage_misses`: a new
  kind of item with footage (a channel source, a place items live) must join `footage_order`. Footage entries
  are per version (`generation` in the key), so a re-rendered frame reloads and a
  half-written one falls back to the previous version's frame; a missing frame in the
  middle (a gap) refuses the version at `Movie::load`. Don't use `floor_snap` for source
  frames: its 1e-4 relative tolerance rounds frame 2000.8 up (`source_snap` is tight).
- **Built-in WebM export never syncs per frame** (#116). Frames go render → YUV pass →
  PBO + fence, collected oldest first (`export::render_yuv`); the loop waits on the GPU
  only when the ring is full and at the final drain (selftest "export YUV pass" pins
  it). Frame n's block timestamp is n·den/num seconds, rounded to the nearest
  millisecond. The decoded sound has exactly `wav`'s sample count (Opus pre-skip +
  DiscardPadding), and the YUV values follow `yuv::reference` (selftest "export writes
  every frame and sample").
- **Buffers (#134): the fold is canonical, never skipped.** A buffer's state at frame n is its state at
  the last reset r ≤ n stepped once per frame r..n; stalls step every missed frame, seeks restore the
  nearest checkpoint ≤ n (or cold-start; pure history buffers N frames back), and the result is
  bit-identical to a straight walk (selftest "buffers: …" checks). Buffers step after the picture,
  before layers; `@picture` in a buffer is rendered at the buffer's size, scale 1, never the render
  scale. While playing, catch-up is sliced (the previous frame stays up, the clock waits); no
  checkpoint ever reads back to the CPU. Films without buffers take exactly the old path.
  Buffers in comps (#138) fold over **comp-local frames**: a comp buffer's state is a function of
  the comp frame only (the comp as a film of its own), one fold per comp, advanced in `plan_inst`
  before the comp is planned; a comp with buffers is shown in one place (checked at load), and
  comp folds never preview or fill (a film step may nest one; its state must stay canonical).
  Selftest "buffers in comps" pins comp shots against the comp as a film.
  `loop = "warm"` (#138): a warm sequence's fold runs over virtual frames 0..2p (period −1 is cold
  pre-roll; v ≥ p is real frame v − p); a buffer spanning the seam doesn't reset at v = p; steps read
  inputs at v mod p; frame n's state is the fold from the start of the period before. Use the
  helpers in `fold.rs` (`act`, `reset_v`, `next_active`, `real`, `virt`), never `Buffer::active`/
  `reset_at` directly there. The seam's checkpoint is never evicted (wraps restore it). Selftest
  "buffers: loop = \"warm\"…" pins warm frame n against frame p + n of the period played twice.
  `after = "<layer>"` (#138): a buffer steps right after that layer, in (rank, file order),
  inside the same fold step; its `@input`/`@<layer>` are a composite it draws itself, at its
  size and scale 1, up to its layer, ignoring the player's hidden layers (state never depends
  on preview settings); an inactive anchor leaves the active layers below. Never the frame's
  own composite. Films without `after` take exactly the old path. Selftest "buffers: after …"
  pins paths, the composite against the frame drawn up to the layer, hidden layers, an
  inactive anchor (`@<anchor>` unbound), warm loops, comps, scratch sets across resizes, and
  edits below vs above the anchor.
  Buffer steps never draw in strips (the strip count follows the GPU timer). On the Apple
  Software Renderer folds reached by different paths differ by 1/255 (cause unknown, not dither,
  strips or feedback loops; varies run to run: "Testing on macOS" in CONTRIBUTING.md)
  and float state compounds it, so the selftest's buffer comparisons
  (`expect_fold`) note mismatches there instead of failing, as for sound. Phase 2
  (#137): approximate frames (progressive scrub, `preview_lookback`) exist only while
  the player sets `set_scrub_preview`; lookback states are never checkpointed or stepped
  on (cursor dropped). The background fill (`fill_checkpoints`) never blocks and never
  moves the playhead eviction keeps near.
- **Motion blur (#170) is headless only and never touches the fold.** With `set_motion_blur(true)`
  (`load_renderer`: still, strip, export) a film with `subframes` > 1 (film or shot) has frame n as the mean of
  `render_at_inner` at `info.t` + each of `Movie::blur_samples(n)` (#186: offsets and normalised
  `shutter_curve` weights; centred by default, `shutter_offset`; resampled inside the shot at hard cuts;
  `blur_times` = film-frame times; samples after the frame time still plan frame n), decoded to linear light and summed with their weights in an RGBA32F `accum` target, then encoded back to sRGB into `out` (#179: `glsl/to_linear.glsl`/`from_linear.glsl`, programs `Renderer::linear`). Every sample
  plans frame n (iFrame, footage, buffer state; comps at the comp time of the frame's own time: the user's
  local time minus `blur_offset`, never before its start, through its `time_scale`, #186); buffers step once per frame
  and read `@picture` sharp. A shot's `shutter` / `subframes` override the film's for the
  whole frame (`Movie::shutter_at`, interpolated over a transition; `subframes_at`, the larger over one; shutter 0 = all sub-frames at the frame's time, #174). The player sets it only for its sub-frame preview (#176, B; preview-only like hidden layers): `set_subframe_cap`
  halves frame n's count down to the cap (`Movie::blur_samples_capped`; one sub-frame = the unblurred path), the
  cap adapting to GPU time in `app::next_subframes` (lowered before the render scale, raised after it, 60–90%
  hysteresis; full count when paused idle). A blurred frame is timed as one query (`GpuTimer::begin_frame`; strips
  use time per sub-frame). Headless renders never set a cap; selftest "motion blur: the player's sub-frame
  preview…" pins caps vs the film's frame, the fold, and the controller playing non-blocking. One sub-frame everywhere is None (`Movie::subframes`), and a one-sub-frame frame takes the old path.
  Invariant layers (#185): within a blurred frame, a film layer whose linked program reads no
  clock uniform, no animated uniform and no pass (`@…`) is drawn once (`Which::Cached`, keyed by
  its `ShotKeys` and size, per frame only) and its opacity still composited per sample; the
  decision depends on (movie, n, program) only. `set_blur_cache(false)` draws everything;
  selftest "motion blur: invariant layers…" compares both and counts `scene_draws`.
  Selftest "motion blur …"; design in `docs/design/motion-blur.md`.
- **Linear HDR (#184) is opt-in and films without it take exactly the old path.** With
  `working = "linear-hdr"` (`Movie::linear_hdr`) working targets (scenes, layers, comps,
  buffers' `@picture`/`@input`, motion blur's `accum`) are RGBA16F holding linear,
  unclamped, premultiplied light; motion blur sums them without the sRGB decode; one output
  pass (`output`: a library or film transition-interface pass, else clamp + sRGB encode)
  maps to display at the end, for the player and every headless command alike. Textures
  and footage are not converted (`srgb = true` per channel). Selftest "linear-hdr: …";
  user docs `docs/hdr.md`, design `docs/design/hdr.md`.
- **Depth and velocity (#177) exist only where read; films without readers take exactly the old
  path.** `Movie::aux` per sequence (`resolve_aux` at load: its layers'/buffers' `@depth`/`@velocity`,
  `@<comp>.depth` channels, a comp shot's user). Then its scenes get `aux_header` + `SCENE_FOOTER_AUX`
  (MRT 1 = 1/d in R32F, 2 = velocity RG16F) and draw into `AuxSet::depth.fbo` beside `a`/`b`/`freeze`;
  the output copy (`AUX_COPY`, `aux_copy_into`) fills `aux_picture` from the outgoing side until
  progress 0.5, then the incoming (a freeze: velocity 0), and `inst_aux[i]` for comp instances. Layers
  and buffer steps bind `DEPTH_TEX`/`VELOCITY_TEX` (nearest, clamp). Blurred frames draw the nearest
  sample first and keep its outputs in `blur_aux`. Selftest "depth/velocity: …" (the old path by
  `composite_passes`/`aux_sets`); design `docs/design/depth-velocity.md`, user docs `docs/depth-velocity.md`.
- **Every GL object is created and deleted through `gfx::Tracked`** (glow handles are plain
  numbers: dropping one from a `Vec` leaks it silently). Selftest "GL objects: …" cycles a
  renderer through edits and resizes: after each step it holds as many framebuffers as a fresh
  renderer drawing the same film at that size, a second cycle ends on the first's counts, and a
  dropped renderer frees everything. Anything new that holds targets (a scratch set, a pool)
  frees what the current film and size don't use.
- **Sound stages (#200) are a canonical fold over fixed blocks; films without them take
  exactly the old path.** With `[[sound.stage]]`, each place has its own fold: on a bus
  the stages read the bus as it is (its raw key) and the mix or sum reads their output;
  on the master the mix output (volume and clamp left off) is cached under `pre_key`
  and the stages run over it; on a shot, its own sound (before gain and fades) over
  its sound window, in shot time, from the module's start at its first sample (a
  retimed edit moves it unchanged). A side-chain is another bus *before* its stages (acyclic
  whatever reads what). The stages run in blocks of `stage::BLOCK`
  aligned to sample 0, every stage's resets and a loop film's seam, never to chunks; a
  stage's state at a sample is its `init` state stepped from 0 (resets restore that
  state), so chunk size, seeks (restore the nearest checkpoint, else from 0) and
  streaming give the same bits. Latency (`sg_latency_frames`): a chain's sum L; the
  fold runs to its end + L and output at v is the fold's at v + L (`StageChain::latency`,
  `fold_input`: silence before 0 and past the input, a loop film's next period); a
  stage's side-chain, keyframed parameters and resets are taken at its input's time
  (the latency before it later: `StagePlan::delay`). Tails (`sg_tail_seconds`):
  only when every stage on a place promises one, a seek may reset all at the block a
  summed tail back (`Fold::seek`, `cold_starts`); no checkpoint before `exact_from`, and
  the fold as it is serves no seek before it (a seek back into an interrupted warm-up).
  `set_stage_block_limit` interrupts a `stream` pass for tests.
  Loop films fold over virtual samples 0..2·total (a warm
  period first; the seam checkpoint is never thinned, but skipped if it can't fit).
  Raw and finished audio never share a cache key. While playing the fold runs on a
  worker (`staged_async`): the main thread plans the start (`Fold::seek_from`, the pure
  half of `seek`), gathers that input from cached raw chunks, and moves the fold, its
  chain and the input to a thread for at most `STAGE_JOB_SAMPLES` (`run_job`, then
  `take`); `collect_folds` at the top of `stream` takes it back. One job per place at
  a time (`away`): its chunks only queue input meanwhile. A returning fold goes home
  only if its place still folds to its key and has no newer fold (a reload while it's
  out); blocking synthesis waits for it first. No job starts after the deadline, and
  streaming runs no block on the main thread (`stage_main_blocks`); `fill` never sees
  any of it. A failed block invalidates the fold (the next run restores a checkpoint or
  starts over).
  Checkpoints (memory + global values) are sized before copying and kept under the
  budget. Streaming starts no restore or block after the deadline. A film whose only sound
  is a stage has sound (`has_sound`). A module's state must
  be restorable: one memory (`memory.grow` fails after `init`: the store's limiter) and
  exported mutable globals; a second memory, private mutable globals and table/segment
  mutation are refused at load, and each module runs a
  trial block of silence at load. Selftests "sound stages: …" (bus stages and side-chains
  against a CPU reference).
- **Text blocks are deterministic and laid out off the render thread.** Bytes depend only on
  the font files, the `[texts]` entry and the engine (no system fonts, no hinting, plain
  IEEE maths, exact EDT; `text::tests::raster_is_pinned` pins a sha256: bump it on purpose,
  like a golden). They rasterise on the decode worker like images decode; `Movie::load`
  lays every text out once, so missing glyphs, `max_lines` and oversize blocks refuse the
  edit. A text edit never recompiles (selftest "text textures").

## Adding things

- **New transition:** it goes in the kit (shotglass-kit `transitions/`), not the engine.
  Films use it as `type = "<library>/<name>"`. A bare name (`type = "iris"`) is an
  error that names the kit replacement. No compatibility code for old films.
- **Libraries and the engine contract live in the project** (`shotglass.toml`), never in
  `movie.toml`; `shotglass.lock` and overrides sit next to `shotglass.toml`. A frozen
  film is a project of its own. Test films written as one text go through
  `project::write_fixture` / `split_fixture`.
- **Contract change** (uniform, entry point, header, transition interface, define, schema field or default; see `docs/versioning.md`): in the same PR, add a `CHANGELOG.md` entry under `[Unreleased]` (breaking ones under **Breaking**, with the replacement) and bump `Cargo.toml`'s version (minor for breaking before 1.0, patch otherwise).
- **`movie.toml` field:** add it to the serde struct (`deny_unknown_fields`) and the resolved
  struct, validate it in `Movie::parse`, add a unit test, and update `docs/movies.md` (or the topic page under `docs/`) and
  `templates/new/movie.toml`.
- **A new demo/template look, or a film-level feature worth guarding visually:** add a
  case to `tests/golden.rs` and bless its reference. Keep its shaders free of
  magnified trig (see the `sin`/`cos` invariant) and run the macOS CI job on the branch.
- **`shotglass test` behaviour:** the selftest "shotglass test" check pins the whole report
  of a fixture file; extend the fixture and its expected text. Metric tests (`*.test.toml`) have
  their own check ("metric tests") pinned the same way.
- **Renderer behaviour:** add a selftest check. Mutation-check it: break the code and make sure
  the check fails.
- Working in parallel with other sessions: see "Working with AI agents" in CONTRIBUTING.md
  (one issue per branch; `gfx/`, `sound.rs`, `audio.rs` take one change at a time).
- Keep user-facing docs in README.md (overview + index of `docs/`) and the topic pages in
  `docs/` (`docs/design/` holds design notes); a new page gets a line in the README index. Open work is in GitHub issues: #35 roadmap to 1.0,
  #66 text/layers/footage epic (video #73 done; next:
  #127 WOFF/WOFF2; later items in #75), #2 web player, #51 live mode (#53–#56), #60 real-time mode. Feedback buffers (#134–#138) are done, kit examples included (shotglass-kit `buffer/`).

## Conventions

- 2D data (images, grids) uses the owner's `toodee` crate: `gfx::Frame` is
  `TooDee<[u8; 4]>` (RGBA, top row first); use views and `CopyOps`/`TranslateOps`
  rather than hand-rolled row loops. Don't force it where data isn't really 2D.

## Commits

End commit messages with the attribution lines (Co-Authored-By, session) your agent session gives.
Run fmt, clippy and the full test suite before pushing.
