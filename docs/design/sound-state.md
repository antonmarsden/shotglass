# Design: sound effects with memory (#200)

Status: **accepted; phases 1 and 2 built** (master stages: `src/stage.rs`, the fold in
`src/sound.rs`, `[[sound.stage]]` in `src/movie/stages.rs`; then stages on the music, sfx
and files buses, side-chains and per-shot stages, one fold per place or shot; user docs
in [sound.md](../sound.md#sound-stages)). Latency and the tail shortcut are next. Answers the questions in #200. Builds on the GLSL
soundtrack (`sound.rs`), the CPU files bus of #199, and the fold model of feedback buffers
([feedback.md](feedback.md)).

## Summary

- **Recommendation: a CPU stage running WebAssembly modules from libraries** (option 2c),
  with **FAUST as the first, recommended way to write them** (option 2a, compiled *by the
  library author*, never by the engine). The engine's contract is a small `process(block)`
  ABI, not a node set and not a language.
- **State is a fold over fixed blocks from a reset**, exactly like picture buffers:
  sample n's output is a pure function of (film, n). Seeks restore a checkpoint of the
  module's linear memory; nothing is approximate.
- **Stages sit on buses and on the master:** per shot sound, on the `music`, `sfx` and
  files buses before `mainMix` (so GLSL reads processed buses and can side-chain), and on
  the master after `mainMix`. GLSL never sees a stage's output in the same pass that feeds
  it: no cycles.
- **Parameters** come from the same keyframes and cues as uniforms, evaluated on the CPU
  once per block.
- Films without stages take exactly the old path.

## Why not the other options

| option | verdict |
|---|---|
| 1. GLSL audio buffers | Per-sample recursion is serial. One thread per voice wastes the GPU and adds a GPU round trip per block in the chain; parallel scans only cover linear filters, not compressors, saturating feedback or physical models. Awkward to write, and still needs the fold/checkpoint machinery below. |
| 2a. FAUST alone, compiled by the engine | The compiler is large (and LLVM for its JIT); shipping it or calling it at load is a heavy dependency. Its *output* is what we want, so we take the output (WASM) instead. |
| 2b. Data-defined node graph | Puts looks (filter shapes, reverb designs) in the engine. Violates "contract, not looks". |
| 2c. WASM modules | **Chosen.** Sandboxed, deterministic (IEEE floats; only NaN bit patterns vary, and we can canonicalise them), small runtime, and the web player (#2) runs the same bytes natively. Any language can target it: FAUST (`faust -lang wasm`), Rust, C, AssemblyScript. |
| 3. CLAP plugins | Native, not deterministic across machines, no web target. At most a preview-only monitor insert later; never in export. |

A WASM module computed with plain IEEE arithmetic gives the same bits on every stack, which
is stronger than the GPU sound path's per-stack guarantee. We don't promise it (the GPU
buses feeding a stage differ across stacks anyway), but we don't break it either.

## Spelling

```toml
# shotglass.toml: modules come from libraries like GLSL does
[libraries]
kit = { git = "https://github.com/antonmarsden/shotglass-kit", rev = "…" }

# movie.toml: an array like [[layer]] and [[buffer]], so file order is the run order
[[sound.stage]]
id = "verb"
module = "<kit/sound/zita_rev1.wasm>"   # library path, or a film-relative path
meta = "<kit/sound/zita_rev1.json>"     # optional: default <module>.json
on = "music"                            # music | sfx | files | master | <shot id> (phase 1: master)
params = { mix = 0.3, decay = { keys = [[0, 2.0], [12, 6.0]] } }   # constants or keyframes
sidechain = "sfx"                       # optional: a second input bus (ducking, gating)
reset = ["CUE_ACT2_START"]              # optional extra reset points, as cues or seconds
```

Several stages on one bus run in file order. Validation at `Movie::parse` (spelling, `on`,
resets) and `Movie::load` (the module exists, compiles,
exports the ABI, its declared parameters match `params` (unknown names refused, like
`deny_unknown_fields`), `on` and `sidechain` name existing buses/shots, no stage reads its
own bus as side-chain.

## The ABI (engine contract, semver)

A module exports FAUST's own generated interface, so FAUST modules need no wrapper; Rust
or C modules export the same functions:

```
memory                                   exported linear memory, ≤ 16 MiB
init(dsp: i32, sample_rate: i32)         state to its reset value (called once; the engine
                                         keeps that state and restores it at each reset)
setParamValue(dsp: i32, index: i32, value: f32)
compute(dsp: i32, frames: i32, ins: i32, outs: i32)     planar f32, pointer arrays
getNumInputs / getNumOutputs             2 (+2 with a side-chain, phase 2)
sidecar JSON                             FAUST's dsp-meta.json: size (bytes of state at 0),
                                         inputs, outputs, ui (shortname or label, index,
                                         init, min, max)
```

`dsp` is always 0; the engine places its pointer arrays and planar buffers after `size`
(growing memory if needed). Optional exports: `sg_latency_frames(dsp) -> i32` (read
after `init`, 0 to one second of frames; see "Where it runs") and
`sg_tail_seconds(dsp) -> f32` (after `init`, 0 to 60, rounded up to frames; see "State,
seeks and resets"); a module without them has no latency and makes no tail claim. A
module's state is its linear memory and exported mutable globals (what checkpoints copy).

- **Fixed block**: the engine always calls `compute` with at most `BLOCK` frames (128),
  aligned to film sample 0, restarting at every reset point and a loop film's seam.
  Fixed for every module (decided: modules don't choose). Chunk size, streaming and seeks never change the block
  boundaries, so "identical whatever the chunk size" holds by construction.
- **No imports** besides maths the engine supplies deterministically from `libm` (`env`,
  the C names with or without a leading `_`, f32 and f64: `stage::MATHS`) (or none: FAUST inlines
  `sin`/`exp` approximations when asked). No clock, no randomness, no host calls: a module
  can't depend on anything but its inputs.
- **Fuel limit** per block (wasmtime fuel): a runaway module fails
  (the previous soundtrack keeps playing, as for broken sound edits), never hangs the player.

## State, seeks and resets

The fold of [feedback.md](feedback.md), on samples instead of frames:

- A stage's state at block b is its `init` state at the last reset r ≤ b, stepped once per
  block from r. Resets: sample 0, the stage's `reset` points, and for a per-shot stage the
  start of the shot's sound (lead included).
- **Checkpoints** are copies of the module's linear memory (plus globals) at block
  boundaries, kept every chunk near the playhead and sparser further away, under a RAM
  budget. Most effects are small (a 2 s stereo delay is 768 KiB; a FAUST zita reverb about
  200 KiB), so dense checkpoints are cheap.
- **Seek** = restore the nearest checkpoint ≤ target, then run blocks forward. Cold seeks
  far from any checkpoint run from the reset; a "tail" bound lets a stage declare that its
  state forgets after T seconds (`sg_tail_seconds`), so the engine may start T before the
  target from `init` *only if* the stage asserts that's exact. Without the assertion the
  engine never approximates. (This mirrors pure history buffers, which start N back.)
  Implemented: a chain's tail is the sum of its stages' (a later stage's input is exact
  only once the earlier ones' output is), and exists only if every stage promises one.
  A seek whose nearest checkpoint (or the fold's position) is further back than the
  block holding target − tail resets every stage there; no checkpoint is taken before
  the target, since the state isn't exact until then, and until it is reached the fold as
  it is serves no other seek (a seek back into an interrupted warm-up starts again).
- **Scrubbing** while paused may block for the chunk under the playhead, as today.
  Playback never does: stage work happens in chunk synthesis, ahead of the playhead,
  on a worker thread, never in `fill`. Implemented: while streaming, the fold moves to
  a worker for a job of at most 32768 samples with its input gathered up front (from
  the cached raw chunks), and comes back with its output on a later `stream` pass;
  blocking synthesis (headless, paused) still folds on the calling thread.
- **Loop films**: like `loop = "warm"`. The stage runs one cold period (period −1), then the
  real period; the state at the seam is checkpointed and never evicted, so a reverb tail
  rings into the first play exactly as on every later one. The buses' circular reads stay as
  they are.

## Where it runs and in what order

```
GPU: music.glsl ──► music bus ──► [stages on music] ─┐
GPU: shot sounds ─► [per-shot stages] ─► sfx bus ─► [stages on sfx] ─┼─► mainMix (GPU) ─► [master stages] ─► out
CPU: files (#199) ─► files bus ──► [stages on files] ─┘    (or sum)
```

- Bus stages run on the CPU after the bus chunk is read back and before it is uploaded as a
  mix input, so `music(samp)`/`sfx(samp)` in `mainMix` read processed audio, and the mix's
  look-back/ahead window still works. Side-chain inputs are other buses of the same chunk.
- Master stages run after the mix readback. A limiter with look-ahead declares its latency
  (`sg_latency_frames`); the engine compensates by shifting its output, so picture sync holds.
  Implemented for every place: a chain's latency L is its stages' sum; the fold runs to
  its end + L (input past the end is silence, or the next period in a loop film) and
  output at v is the fold's at v + L. Block boundaries don't move, resets stay at input
  positions, and a stage's side-chain, parameters and resets are taken late by the
  latency of the stages before it, so they meet the delayed input in step. A pure delay that declares itself is then no
  stage at all, bit for bit (selftest "sound stages: latency …").
- GLSL can't read a master stage's output; a stage can't read a GLSL pass that reads it. The
  graph is fixed and acyclic.
- Per-shot stages run before the crossfade, so a shot's reverb tail is part of its sound and
  `sound_tail` lets it ring.

## Cost (measured)

Spike, December 2026: one film minute of 48 kHz stereo through one chain in 128-frame
blocks: a swept resonant SVF filter (`tan` per block), an RMS compressor (`log10` and
`pow` per sample) and a stereo Freeverb (16 combs, 8 all-passes). That's about what a
FAUST `zita_rev1` plus a compressor costs. FAUST wasn't installable in the container, so the
DSP is FAUST-style `no_std` Rust (plain float loops, `libm`) compiled to `wasm32` and natively.
One core of a 2.1 GHz Xeon, best of two runs:

| runtime | per film minute | real time | dependency | compile + instantiate |
|---|---|---|---|---|
| native Rust | 0.27 s | 220× | n/a | n/a |
| wasmtime 27 (Cranelift) | 0.28 s | 210× | ~90 crates | 10 ms |
| wasmi 0.40 (interpreter) | 8.9 s | 6.7× | ~15 crates | 0.5 ms |

- **Bit-exact:** both runtimes' output matched native bit for bit over all 5.76 M samples.
- **Checkpoints are cheap:** copying the module's whole linear memory (1.1 MiB here; the DSP
  state itself is 125 KiB) takes 37 µs, so a checkpoint every chunk costs nothing measurable.
- **wasmi is too slow** for the real-time budget (10× per typical film) once a film has more
  than one chain: four chains like this take about 60% of a core. That's fine for export
  but tight for the player on a laptop.
- **Decision: wasmtime**, with Cranelift and without WASI or the component model. It is
  within 5% of native. The cost is about 90 crates, so it goes behind a default-on `stages`
  feature. Fuel metering becomes epoch interruption or wasmtime fuel. wasmi stays a fallback
  for targets Cranelift can't serve.
- **Web player:** the browser's JIT is in wasmtime's class, so the web player is fine.

## Authoring: FAUST vs fundsp (measured)

The same chain (swept resonant lowpass, RMS compressor at -18 dB / 4:1, reverb, 30% wet)
written with each tool's own library parts, run through the `sg_process`-style host above
(60 s of 48 kHz stereo, cutoff set per 128-frame block). FAUST uses `fi.resonlp`,
`co.compressor_stereo` and `re.stereo_freeverb` or `re.zita_rev1_stereo`, compiled by
faustwasm 0.23 (FAUST 2.95). fundsp 0.20 uses `lowpass()`, a compressor built from `afollow`
and `map` (it has none), and its 32-line FDN `reverb_stereo`.

| module | source | .wasm | wasmtime | wasmi | imports |
|---|---|---|---|---|---|
| hand-written Rust (Freeverb) | 110 lines | 136 KB | 0.30 s/min | 8.0 s/min | none |
| FAUST, Freeverb | 7 lines | 14 KB | 0.52 s/min | 10.1 s/min | `tanf`, `expf`, `log10f`, `powf` |
| FAUST, zita_rev1 | 7 lines | 17 KB | 0.55 s/min | 12.3 s/min | the same + `cosf` |
| fundsp, FDN reverb | 39 lines | 67 KB | 1.40 s/min | 45 s/min | none |

- **Deterministic everywhere:** each module gave bit-identical output in wasmtime and wasmi
  and on a rerun. FAUST imports its maths; the host supplies Rust `libm`, so the bits don't
  depend on the platform's maths library either.
- **Speed:** all are far inside the real-time budget in wasmtime (fundsp's 1.4 s/min is
  2.3% of a core). fundsp is slower because its reverb is heavier (32 delay lines) and its
  graph runs through `dyn AudioUnit` at 64-frame blocks; not like for like on the reverb.
- **Toolchain:** FAUST needs Node and a 33 MB npm package (the compiler as a 3.8 MB wasm +
  3 MB of libraries, all LGPL-2.1+), compiles a chain in 0.3 s, no native build. fundsp
  needs only cargo and the wasm32 target: 45 crates, 15 s clean build, 1.5 s rebuild.
- **Authoring:** FAUST's libraries had every piece, including a compressor and two reverbs; the
  chain was 7 lines and parameters came with ranges and units (`dsp-meta.json`). fundsp
  lacked a compressor, had a 64-sample buffer limit to discover, and needed a small `extern
  "C"` shim.
- **The ABI:** FAUST's generated interface (`init`, `setParamValue(dsp, index, v)`,
  `compute(dsp, n, ins, outs)` with planar pointer arrays, exported memory, metadata JSON) is
  already close to what we need. Adopting it as the stage ABI, with maths imports limited to
  a fixed list the engine supplies from `libm`, means FAUST modules load with no wrapper,
  and Rust/C modules export the same five functions (a small kit crate can do that).

**Conclusion:** FAUST for the kit's effects (depth of library, smallest and among the fastest
modules), compiled in the kit with faustwasm, so no native FAUST install anywhere.
fundsp or plain Rust remain fine for authors who prefer cargo, through the same ABI.

## Synthesis: GLSL vs CPU (measured)

This section asks whether synthesis itself should move to the CPU too. The test is an
additive synth: v voices, 8 sine partials each, a decaying note every 0.25 s per voice,
over a 60 s stereo film at 48 kHz. The CPU version is the same maths in scalar Rust (`f32`,
std `sin`/`exp`). GLSL ran through `shotglass wav` on llvmpipe, Mesa's *software* GL on the
same 4 cores (AVX2, 8 lanes), with the 0.14 s startup taken off. Best of three:

| voices (sines) | GLSL, llvmpipe, 4 cores | CPU, 1 thread | CPU, 4 threads |
|---|---|---|---|
| 1 (8) | 0.06 s | 0.27 s | 0.09 s |
| 16 (128) | 0.25 s | 5.4 s | 1.4 s |
| 128 (1024) | 1.73 s | 43 s | 11.1 s |

So **the GPU-style model is faster even without a GPU**: about 6× ahead of threaded scalar
Rust here. That comes from the shape of the work: every sample is independent, so llvmpipe
runs 8 samples per instruction, with no state, no ordering and no locking to get in the way.
A real GPU is another order of magnitude or more (not measurable in the container; time
the `synth-glsl` film from the benchmark sources on #200 on one). Hand-written SIMD Rust could close the gap with llvmpipe, at the cost
of writing what the shader compiler does for free.

Effects with memory are the opposite case: each sample depends on the one before, so they
gain nothing from lanes and cost little on one core (the chain above: 0.5% of a core).

**Conclusion:** keep synthesis in GLSL, because it parallelises and shares uniforms, cues and
keyframes with the picture. Put only the stateful stages on the CPU, as proposed here.

## Plan

1. **Spike: done** (above). wasmtime chosen.
2. **Engine**: ABI, `[sound.stage]` parse + validation + unit tests, master stages first
   (simplest place: after the mix readback), the block fold with checkpoints, selftest:
   chunk sizes and streamed vs blocking agree bit for bit, seek == straight run, loop seam.
3. **Bus and per-shot stages**, side-chain; golden soundtrack film (`tests/films/stages`,
   its module checked in, not from the kit, as goldens never use kit material).
4. **Kit**: FAUST sources + built `.wasm` for filters, reverb, compressor, limiter; a build
   script in the kit (the compiler stays there).
5. Docs: `docs/sound.md` section, `templates/new` example.

## Decisions (December 2026)

- Block: 128 frames for every module.
- ABI: FAUST's generated interface only, maths imports from libm, parameters from the
  sidecar JSON, 16 MiB of memory, fuel per block.
- Runtime: wasmtime with Cranelift only, behind the default-on `sound-stages` feature.
- Spelling: `[[sound.stage]]` with an `id`, not `[sound.stage.<id>]` (TOML tables have no
  order; stages run in file order).
- Contract: additive. The version bump is left to the release that follows #29.
- Phase 1 runs the fold in `Soundtrack::stream` on the main thread, sliced by its
  deadline (the previous chunk keeps playing; the fold keeps its progress), and blocking
  for headless commands and the paused playhead. A worker thread is a later step.
- Bus stages (phase 2a) fold over the bus as it is (the music track, the faded sum of
  shot sounds, the placed files), one fold per place with its own blocks, checkpoints
  and share of the budget; the mix (or the sum) reads their output. A side-chain is
  another bus *before* its stages, so the graph stays acyclic whatever stages read
  what; modules with a side-chain have 4 inputs (FAUST's order: input L, R, then side
  L, R).
- Shot stages (phase 2b): `on` = a shot id or a list, one copy (and fold) per shot,
  over the shot's own sound window before its gain and fades, in shot time (`params`,
  `reset`), from `init` at the first sample of its sound, so a retimed edit moves the
  output unchanged. Side-chains from music or files only (sfx contains the shot).
- Per-stage resets don't make a common restart point, so a cold seek with no checkpoint
  before it runs from the film's start (block 0 resets every stage).

## Open questions (as first asked)

- Is block 128 right, or may a module choose (a power of two, fixed per module)?
- Contract version: additive, so a minor bump; settle with the other pending contract changes.
- Licences (checked December 2026, FAUST 2.95.5): the compiler is **LGPL-2.1 or later**
  (`COPYING.txt` in grame-cncm/faust), as is the faustwasm package. The libraries are
  LGPL (GRAME sections) with an explicit exception: compiled code generated from them may be
  distributed under any licence; other sections are MIT-style STK-4.3 (Julius Smith's
  filters and reverbs) and similar. So kit modules can take the kit's licence, and
  `shotglass licenses` should still list the library sections a module used. Bundling the
  compiler (faustwasm in wasmtime) would be LGPL, not GPL: possible, but not needed.
