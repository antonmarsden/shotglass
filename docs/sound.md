# Sound

Music, per-shot sound and the mix pass, all synthesised on the GPU in GLSL.

[README](../README.md) · [Movies](movies.md) · [Channels](channels.md) · [Layers and blends](layers.md) · [Feedback buffers](buffers.md) · [Linear HDR](hdr.md) · [Motion blur](motion-blur.md) · [Sound](sound.md) · [Audio files](audio-files.md) · [Loop films](loop-films.md) · [The player](player.md) · [Player control channel](control.md) · [Projects and libraries](libraries.md) · [Testing GLSL and quality metrics](testing-and-quality.md) · [Command line and export](cli.md) · [Testing shotglass](testing.md)

## Sound

All sound is GLSL, synthesised on the GPU when the movie loads. It comes in three layers:

```
music.glsl   movie time, runs across cuts ───────────────► music() ─┐
shot sounds  shot time + shot uniforms, faded per transition ► sfx() ─┼─► mix.glsl ─► speakers
                                                                     (or music + sfx)
```

**Music** (`[sound] music`) is `vec2 mainSound(int samp, float time)` with `time` in
movie seconds. Use the cue `#define`s to place it against the edit:

```glsl
vec2 mainSound(int samp, float time) {
    float k = smoothstep(CUE_MOON_START, CUE_MOON_SETTLED, time);   // follow the fade
    float s = 0.2 * sin(6.2831 * mix(110.0, 146.8, k) * time);
    return vec2(s);
}
```

**Shot sounds** (`sound = "sfx/candle.glsl"` on a shot) use the same signature, but
`time` is shot-local (like `iTime`) and the shot's uniforms are available, evaluated
at that time, as are `iShotStart` and `iShotDuration` (the shot's start in film time and
its length, seconds). A candle's sound that multiplies by the `uLight` its scene uses dies
exactly when the flame does. Shot sounds move with their shot when you retime the
edit. During a transition the outgoing and incoming sounds crossfade, using the
transition's ease and equal-power gains. `sound_lead` starts a sound before its
shot (a J-cut; `time` is negative during the lead), and `sound_tail` lets it ring
on after the shot. In both cases the sound skips the fade on that side.
`sound_gain` scales it.

**The mix** (`[sound] mix`) is optional: `vec2 mainMix(int samp, float time)` runs
after everything else and can read any sample of the two buses. That makes
delays, echoes and multi-tap reverbs cheap lookups, which a single `mainSound`
can't do:

```glsl
vec2 mainMix(int samp, float time) {
    int ms = int(iSampleRate * 0.001);
    vec2 echo = music(samp - 310 * ms) * 0.35;                       // 310 ms echo
    float duck = 1.0 - 0.7 * smoothstep(0.12, 0.35, sfxLevel(samp)); // music dips under loud effects
    return (music(samp) + echo) * duck + sfx(samp);
}
```

The mix can read up to `mix_lookback` seconds back (default 1) and 50 ms ahead.
Reads outside that range return silence. For ready-made effects (multi-tap delay,
reverb, smoothed ducking, a look-ahead limiter and soft clip), include shotglass-kit's
`<sound/mix.glsl>`.

Recorded sound comes in through [audio files](audio-files.md): `[audio]` in `movie.toml`,
read in any of these shaders as `audio_<name>(samp)`.

Sound is synthesised in chunks of about 0.7 s, just ahead of the playhead (see
[Long films](player.md#long-films)). Each chunk of each track is cached by its source and
timing. Editing one shot's sound re-synthesises only that shot (and the mix), and
picture-only edits don't touch the sound. Until the new chunks are ready, the
previous version keeps playing. Recursive filters (resonant sweeps, feedback reverb,
compressors) can't be written in GLSL, where every sample is computed on its own: for
those, use sound stages (below).

## Sound stages

A sound stage is an effect with memory (a filter, a reverb, a compressor or limiter) that
runs on the CPU, on one shot's sound, on a bus before the mix or on the master after
it, as a WebAssembly module. Modules come from libraries (the
kit) or the film folder; the engine doesn't compile them. [FAUST](https://faust.grame.fr)
is the easiest way to write one (`faust2wasm`, from the faustwasm package), and Rust or
C work too.

```toml
[[sound.stage]]
id = "verb"
module = "<kit/sound/zita_rev1.wasm>"   # or a film path, "fx/verb.wasm"
on = "master"                           # or "music", "sfx", "files", a shot id or a list
params = { mix = 0.3, decay = { keys = [[0, 2.0], [12, 6.0]] } }
reset = ["CUE_ACT2_START", 30]          # optional: back to its start state here
```

- `on` is where it runs. `"music"`, `"sfx"` (every shot sound, faded) and `"files"`
  (audio files placed with `at`) are the buses, before the mix: `music(samp)`,
  `sfx(samp)` and `files(samp)` in `mainMix` read them processed (or, without a mix
  shader, their sum is). `"master"` is after the mix. `"music"` needs a music track and
  `"files"` placed audio files.
- **On shots:** `on = "door"` or `on = ["door", "hall"]` runs the stage on each listed
  shot's own sound, before its `gain` and transition fades, so a reverb tail is part of
  the shot's sound (let it ring with `sound_tail`). Each shot gets its own copy, starting
  from the module's start state at the first sample of its sound (`sound_lead`
  included), so one shot's tail never leaks into another's and retiming the edit moves
  the processed sound with the shot. `params` keyframes and `reset` numbers are in the
  shot's seconds (the shot sound's `time`; cues are converted), and the stage stops where
  the shot's sound ends. A shot stage's side-chain is `"music"` or `"files"` (the sfx bus
  includes the shot itself). For one effect on every shot sound together, put a stage on
  `"sfx"` instead.
- Stages on one place run in file order, each reading the one before. The film's
  `volume` and the final clamp come after the last master stage.
- **Side-chain:** `sidechain = "sfx"` (or `"music"`, `"files"`) gives the stage a second
  input, another bus as it is before its own stages: ducking music under effects,
  gating, keyed compression. The module then has 4 inputs (its own left and right, then
  the side-chain's); a stage on the master can be keyed by a bus too.

```toml
[[sound.stage]]
id = "duck"
module = "fx/duck.wasm"
on = "music"
sidechain = "sfx"                       # the music drops while effects play
```

- `params` are the module's parameters by name, as constants or keyframes (like
  `uniforms`), evaluated once per block of 128 samples. A name the module doesn't have,
  or a value outside its range, refuses the film.
- The module's parameters come from a JSON file next to it: `<module>.json` by default,
  or `meta = "…"` (faust2wasm calls it `dsp-meta.json`).
- **Deterministic:** a stage's state at a sample is the result of running it from the
  start of the film (or its last `reset`) in blocks of 128 samples. Chunk sizes,
  seeking, scrubbing and export all give the same samples. Seeks restore a checkpoint of
  the module's memory, so they don't replay the whole film.
- **Latency:** a module with look-ahead (a limiter, say) exports
  `sg_latency_frames(dsp) -> i32`, the frames its output lags its input, read after
  `init` (0 to one second). The engine runs the stages that far ahead, so their output
  stays in step with the picture and with every other bus; a later stage's side-chain,
  parameter keyframes and resets are delayed by the latency of the stages before it, so
  they meet the audio they were written against. Past the end the stages read silence
  (a loop film: the next period), so the last samples come out too.
- **Tail:** a module whose output depends only on its last T seconds of input (a
  delay, an FIR filter, a look-ahead window) may export `sg_tail_seconds(dsp) -> f32`
  (0 to 60). It's a promise: started from `init` at any block, its output T seconds on
  is exactly what it would have been. When every stage on a place promises, a seek far
  from a checkpoint starts the sum of their tails back instead of from the start. A
  reverb or IIR filter never quite forgets, so it shouldn't export it (a wrong promise
  makes seeks sound different).
- **Loop films:** stages run one warm-up period before the first play, like
  `loop = "warm"` buffers, so a reverb tail rings over the seam into the first play too.
- A module may only import maths functions (`sinf`, `expf`, `powf`, …) and has 16 MiB
  of memory. Its state must be in its one memory or in exported globals, so checkpoints
  can copy it. Memory can grow only in `init` (afterwards `memory.grow` fails). A second
  memory, a private mutable global, or changing tables or dropping segments is refused (FAUST modules are fine; for Rust, export
  `__stack_pointer`). One that runs away (an endless loop) or breaks the interface refuses the
  edit, and the previous soundtrack keeps playing.
- A stage can make sound on its own (a synth or noise module reading silence): a film
  whose only sound is a stage still has a soundtrack.
- Stages need the `sound-stages` feature (on by default; it brings wasmtime).

For the module interface, see the module docs in `src/stage.rs` and
[design/sound-state.md](design/sound-state.md).
