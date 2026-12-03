# Design: audio files for sound shaders (#32, first slice)

Status: **implemented**. The first section covers random access. See Placed files (#199) below for timeline playback. Builds on the GLSL soundtrack (`sound.rs`) and follows
the `[textures]` pattern of [ichannel.md](ichannel.md). Clip audio from video (#75) and voices
(#34) are later slices; see the end.

## Principle

GLSL stays the composition language. An audio file is an input that sound shaders read, the
way a texture is an input that scenes read. The engine decodes, resamples and exposes samples;
playback logic (start times, varispeed, envelopes, samplers, granular, ducking) is GLSL, and
anything reusable belongs in shotglass-kit, not in the binary.

## Spelling

`movie.toml`, next to `[textures]` and `[fonts]`:

```toml
[audio]
voice = "audio/line-01.flac"       # or { file = "audio/line-01.flac" }
```

- Names are GLSL identifiers (they become `audio_<name>`).
- Paths are film-relative and pass `library::check_rel_path`. `<lib/…>` is refused for now
  ("not supported yet"): the table form leaves room for `{ file = "<pack/…>" }` once asset
  packs (#32's storage part) exist, with sha256 in `shotglass.lock` like libraries.
- The random-access table takes only `file`. The table with `at` and optional
  `gain` is described under Placed files below.
- Nothing goes in `shotglass.toml`: the engine contract version is the only project-level
  part. Films with `[audio]` need `shotglass = "0.1.13"` (`contract_warning`).
- Up to 256 files per film (`audiofile::MAX_FILES`). They are packed into one texture (one
  unit in a sound pass, unit 2; 0 and 1 are the mix's bus inputs), so the real limit is the
  total length (below); 256 keeps the two `int` uniforms per file a pass reads well inside
  GL's guaranteed minimum. A sound-effects library can name many short files.

## Codecs (patent-free / royalty-free only)

| format | decoder | licence |
|---|---|---|
| WAV (PCM 8–32 bit, float) | `hound` (pure Rust) | Apache-2.0 |
| FLAC | `claxon` (pure Rust) | Apache-2.0 |
| MP3 (and MP1/MP2) | `nanomp3` (pure Rust port of minimp3) | MIT OR Apache-2.0 |
| Ogg Vorbis | `lewton` + `ogg` (pure Rust) | MIT OR Apache-2.0, BSD-3-Clause |
| Ogg Opus | `ogg` demux + `libopus` decoder (`webm` feature) | BSD-3-Clause |

- **Symphonia was considered and not used**: it is MPL-2.0 (file-level copyleft), and the
  task asked for MIT/Apache/BSD. The small crates here cover the same formats.
- **Opus** reuses the libopus the `webm` feature already links for export, so it adds no
  dependency. Without that feature an Opus file is refused with a message pointing at FLAC or
  Vorbis. Pre-skip is dropped and the end trimmed to the last granule position, so decoded
  length equals the encoded input's; the OpusHead output gain is applied.
- **MP3**: supported. Its patents expired in 2017 (Technicolor and Fraunhofer ended their
  licensing programme that year), and much free sound-effect and music material comes as MP3.
  `nanomp3` skips ID3/APE tags and trims the encoder delay and padding when the LAME/Lavc tag
  gives them, so a LAME-encoded file decodes to exactly its input's length (unit test).
  Without that tag the decoder delay (about 529 samples) stays at the start; the docs say to
  re-encode or convert if exact timing matters. A stream that changes rate or channel count
  part way is refused.
- **AAC**: not supported. Some of its patents (HE-AAC's SBR and PS, at least) are probably
  still in force and the Via LA pool still licenses decoders. ADTS streams are spotted and the
  error says to convert to FLAC, Opus or WAV. AAC in MP4/M4A isn't recognised at all
  ("not a WAV, FLAC, MP3, …").
- AIFF is a possible addition later (PCM, no patent question); not in this slice.
- Format is chosen from the file's contents (magic bytes; for MP3, `nanomp3::detect`: an ID3 tag or consecutive valid frames), never its extension.

The decoders are listed by `shotglass licenses` for films with `[audio]`
(`audiofile::DECODER_LICENCES`).

## Decoding and caching

- `Movie::load` decodes every file (`audiofile::load`) into interleaved stereo f32 at the file's
  own rate (`Pcm`, held in an `Arc`), with a sha256 prefix of the bytes as its identity. Like
  text layout, this is done once per version, so a broken file is reported by `check` and
  refuses the edit.
  Decodes are cached per path by (size, mtime), so a live reload after a shader edit
  doesn't decode the film's audio again. The cache holds at most twice `MAX_FRAMES`,
  dropping the oldest files first, so files a session stopped using don't stay in memory.
- A file longer than `MAX_FRAMES` is refused from its header (WAV, FLAC) or as soon as
  decoding passes the limit (Vorbis, Opus), so it costs an error, not gigabytes.
- Ogg files are trimmed to the last page's granule position (Vorbis pads its final packet;
  Opus also drops pre-skip), so they decode to exactly the encoder's input length.
- The player releases the audio texture with the soundtrack (`Soundtrack::release`) when
  a film has no sound or the sample rate changes. One soundtrack drives a renderer's
  sound at a time.
- `Soundtrack::set_movie` resamples each file to the soundtrack rate, cached by
  (file hash, rate) for as long as the film uses it, and hands the result to
  `Renderer::set_audio_files`, which packs them one after another into **one** RG32F texture
  (`TRACK_WIDTH` samples per row, like the mix inputs), with each file's start and length.
  It uploads again only when the set of files or their contents change (editing one file
  uploads the pack again: fine while the total is minutes). This happens on load or edit,
  never on the playback path: no per-frame uploads, no GPU→CPU sync.
- The GLSL header for a file carries its hash in a comment, so a changed file means new
  sound programs, so new track keys, so no stale chunk is ever reused. Files that don't
  change keep their chunks.

## Unused files

`sound::unused_audio` warns, as `[textures]` does, about an entry no sound shader reads:
`audio_<name>` or `audio_<name>_frames` must appear as a word in an assembled music,
shot sound or mix source (includes and libraries included, the generated header left
out). It is a text scan, so a read in a comment counts (no false warning for a line
commented out for a moment), and a name built with `##` in a macro isn't seen. If a
source can't be assembled, nothing is judged (the missing file is reported anyway).
`check --strict` fails on it like any warning.

## Channel layouts

Mono is copied to both channels; stereo is kept. More channels are refused ("downmix it
first"): which downmix (ITU, LFE or not, centre level) is a creative choice, so it belongs to
the film until there is a reason to standardise one. A later `channels = …` key can pick
channels or name a downmix.

## Resampling

`audiofile::resample`: a Blackman-windowed sinc with 32 zero crossings each side and a
cutoff at 0.97 of the lower Nyquist. Each output frame is an f64 dot product at an exact
rational position (`j · from / to` reduced by the gcd), with per-phase taps tabulated when
there are at most 4096 phases. Frames past either end of the input read as silence. The
output has `ceil(frames · to / from)` frames.

It is deterministic by construction: the result depends only on the samples and the two
rates (threads split the output, but each frame is computed the same way), so `wav`,
`export` and the player agree. It runs once per file and rate. Unit tests check a sine through 44.1→48, 48→44.1, 22.05→48 and 48→8 kHz
(error < 2e-3 away from the ends), that content above the new Nyquist is removed, and
determinism.

## The GLSL contract

For each file, every sound pass of the film (music, shot sounds, mix) gets:

```glsl
uniform sampler2D sg_audio;        // once: every file, packed
uniform int sg_audiooff_<name>;    // where the file starts in it
uniform int sg_audiolen_<name>;
int audio_<name>_frames();         // length at the soundtrack rate
vec2 audio_<name>(int samp);       // texelFetch; silence outside 0 .. frames - 1
```

That is the whole contract: an integer-indexed lookup, the same shape as `music()`/`sfx()` in
the mix. Fractional reads (varispeed with interpolation), envelopes, and samplers are kit GLSL
built on it. Films without `[audio]` get no header at all, so their programs, cache keys,
sound and goldens are unchanged. Both GLSL 330 and ES 3.00 accept it (`check --web`).

Sample reads are pure functions of the sample index, so the soundtrack invariants hold as
they are: identical output for any chunk size, banded or single draws, streamed or blocking
synthesis (the selftest checks each bit for bit), and `fill` is untouched.

## Loop films

Nothing special: a loop film's soundtrack is one period and the mix reads its buses
circularly (`circular_segments`). An audio file is data addressed by sample index, so a
shader that wants it to repeat wraps the index itself (`samp % audio_x_frames()`), and a
file that should ring over the seam is read from the mix with an index that wraps. A file
longer than the period is fine; only the part the shaders read is heard.

## Memory limits

- At most 32 Mi sample frames in all (`audiofile::MAX_FRAMES`: about 11.6 minutes at 48 kHz,
  256 MB as stereo f32 on the CPU and the same again on the GPU). Checked at load at the
  files' own rates, and again at the soundtrack rate after resampling (an 8 kHz file is six
  times larger at 48 kHz).
- A file's texture must fit `MAX_TEXTURE_SIZE` rows of 4096 samples (16384 rows on desktop
  GPUs: 67 M samples); checked for the packed total before anything is uploaded, so a
  refused edit keeps the old texture.
- Chunk caching and eviction are unchanged: chunks of tracks that read a file are cached
  like any other track's.
- Long material can use timeline placement and the files bus described below.

## Live reload and broken files

`referenced_files` includes every `[audio]` path, so the player reloads on an edit. A missing,
truncated or unreadable file makes `Movie::load` fail, so the edit is refused and the last
working version (pictures, sound and the decoded audio it holds) stays, as for a missing
`#include`. A version whose shaders call a file the film no longer names fails to compile and
is refused the same way. Unlike images, there is no per-file fallback: a sound that silently
plays an old take is worse than an error in the status bar.

## Later slices

- **Clip audio from video (#75):** a video channel's audio track (Opus in WebM, which
  `webm/demux.rs` can index) decodes through the same path into a `Pcm`, exposed as
  `audio_<channel name>` and placed by the channel's timing (`in`, `speed`, `clock`). The
  `FrameMap` that picks a video frame gives the sample offset, so picture and sound stay
  locked. Automatic placement (play the clip's sound with the shot) could be a kit helper on
  top of the lookup, or an engine-mixed bus if that proves common.
- **Voices / TTS (#34):** generated speech is an audio file produced by a tool and cached by
  its text and voice; the film reads it as `[audio] line1 = { tts = "…", voice = "…" }`
  (a new source kind in the table form) through exactly this contract.
- **Asset packs:** `{ file = "<pack/…>" }` once packs are fetched and locked like libraries.
- **Web player (#2):** decoding is pure Rust (Opus aside), and the GLSL is WebGL 2-compatible.

## Placed files (#199)

`{ file = "score.flac", at = 12.0, gain = 0.8 }` selects the CPU path.
`Movie::load` validates the source and creates an anonymous, seekable stereo
PCM snapshot. Decode advances once in source order with bounded working memory.
This retains the complete codec state for MP3, Vorbis and Opus and preserves the
exact samples from a sequential whole-file decode. The cost is initial decode
time and temporary disk use proportional to source duration. A weak cache
reuses live snapshots by path and file stamp. Rejected edits leave the accepted
movie's snapshot available. The player runs `Movie::load` on a worker and applies
the result on the UI thread. Edits arriving during a load coalesce into a fresh
load before the player adopts a result.

The soundtrack reads the input range spanned by the resampler's taps, derives
its phase from the absolute output index, and caches the summed files chunks.
Playback queues a bounded CPU job and polls it on the synthesis side.
Blocking rendering computes identical chunks directly. Volume and clipping
remain at final output. In a loop, a file can cross the seam once and the mix
uses circular bus segments, as it does for music and shot audio.

Only the custom mix receives the files bus, on texture unit 3. Unit 2 still
holds the random-access pack. Without a mix the CPU adds the files bus after
music and shot sounds. Films without placed files keep their shader headers
and two-input mix upload.
