# Audio files

Recorded sound can be read sample by sample by sound shaders or placed on the film timeline.

[README](../README.md) · [Movies](movies.md) · [Channels](channels.md) · [Layers and blends](layers.md) · [Feedback buffers](buffers.md) · [Linear HDR](hdr.md) · [Motion blur](motion-blur.md) · [Sound](sound.md) · [Audio files](audio-files.md) · [Loop films](loop-films.md) · [The player](player.md) · [Player control channel](control.md) · [Projects and libraries](libraries.md) · [Testing GLSL and quality metrics](testing-and-quality.md) · [Command line and export](cli.md) · [Testing shotglass](testing.md)

## Naming files

Name each file in `[audio]` in `movie.toml`, like `[textures]`:

```toml
[audio]
voice = "audio/line-01.flac"
hit = { file = "audio/hit.wav" }
```

Names are GLSL identifiers. Paths are relative to the film folder (library files come later).
The random-access pack holds up to 256 files and 32 Mi sample frames in all
(about 11 minutes at 48 kHz). A film with audio files needs
`shotglass = "0.1.13"` in `shotglass.toml`.

Formats, all patent-free and royalty-free:

| format | notes |
|---|---|
| WAV | 8/16/24/32-bit PCM, 32-bit float |
| FLAC | any bit depth |
| MP3 | also MP1/MP2; gapless when the file has a LAME tag (most encoders write one) |
| Ogg Vorbis | |
| Ogg Opus | with the `webm` build feature (on by default) |

AAC (`.m4a`, `.aac`) isn't read, because it is still patent-licensed: convert it (`ffmpeg -i in.m4a out.flac`). An MP3 without a LAME tag starts with about 12 ms of decoder delay (529 samples); if exact timing matters, convert it to FLAC with a tool that trims it. Files must be mono or
stereo. Mono is played on both sides. Downmix surround files first.

## Reading samples in GLSL

Every sound shader of the film (music, shot sounds and the mix) gets, for each file:

```glsl
vec2 audio_voice(int samp);     // sample samp of the file, at the soundtrack rate
int  audio_voice_frames();      // its length in samples at that rate
```

Outside `0 .. audio_voice_frames() - 1` it returns silence. Files are resampled to the
soundtrack rate (the output device's rate when playing, often 48 or 44.1 kHz; `wav --rate` or export's rate otherwise) once, when the
film loads, so sample `k` of the file lines up with sample `k` of the soundtrack whatever its
original rate.

`shotglass check` (and the player, in its terminal) warns about a file no sound shader reads,
like an unused texture. A read inside a comment counts, and so does one in an included file.

Play a line at a cue:

```glsl
vec2 mainSound(int samp, float time) {
  int at = int(floor(CUE_HALL_START * iSampleRate + 0.5));   // round, never truncate
  return audio_voice(samp - at) * 0.9;
}
```

Work out file positions from `samp` in whole samples, rounding a start time once, not
from `time`: float time can put a read one sample off on some GPUs, and on a sharp attack
that is clearly audible in a comparison.

In a shot sound, `samp` is still the film's sample index, so use `iShotStart`:
`audio_hit(samp - int(floor(iShotStart * iSampleRate + 0.5)))`. Because the read is a lookup,
the mix can echo, reverse or re-pitch a file too (`audio_voice(k / 2)` is an octave down,
held). Smoother varispeed, granular playback and samplers are GLSL that belongs in a library,
such as shotglass-kit.

## Loop films and editing

In a loop film the soundtrack is one period long and the mix reads it circularly, as for
synthesised sound. A file is just data: wrap it yourself if it should loop
(`audio_bed(samp % audio_bed_frames())`).

Editing a file while the player runs reloads it: the new version is heard as soon as it
decodes. A missing or half-saved file refuses the new version, so the last one keeps
playing, with the error in the status bar.

Design notes: [design/audio-files.md](design/audio-files.md).

## Place long audio on the timeline

Add `at` in seconds to play a file on the film clock. Positions round to the
nearest soundtrack sample. `gain` is a linear multiplier and defaults to 1.

```toml
[audio]
score = { file = "music/score.flac", at = 12.0, gain = 0.8 }
```

Placed tracks are summed on the CPU. The default soundtrack adds them to music
and shot sounds. In a film with placed tracks and a custom mix, add
`files(samp)` to `mainMix`. It uses the same lookback and 50 ms lookahead as
`music(samp)` and `sfx(samp)`. The player and `check` warn when the
custom mix has no `files()` call. In a loop, placement wraps around the seam,
the engine uses at most one period of each file, and mix reads wrap too.
Outside a non-looping film's duration, placed audio is silent.

Placed files support the same codecs and channel layouts as the shader files
above. They have no engine frame limit and only the mix's window reaches the GPU.
On load, the engine writes decoded PCM to temporary storage (eight bytes per
source frame), validates it, then reads and resamples windows as needed. Allow
time and free temporary disk space for the first load of a long file. The player
loads on a background thread and keeps playing the last accepted movie while an
edit is decoded. An accepted movie retains its snapshot through file edits. A broken replacement refuses
the reload.
