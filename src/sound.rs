//! The soundtrack: a movie-level music track, one sound per shot, and an optional
//! mix pass — all GLSL, synthesised on the GPU in chunks as the playhead needs them.
//!
//! ```text
//! music.glsl  (movie time) ───────────────────────────► music bus ─┐
//! shot sounds (shot time, shot uniforms) × fades ─────► sfx bus  ──┼─► mix.glsl ─► out
//!                                                                  └─► (or music + sfx)
//! ```
//!
//! Everything is computed per CHUNK of samples and cached by content, so memory stays
//! bounded whatever the film's length, and editing one shot's sound only
//! re-synthesises the chunks it touches.

use crate::anim::GLSL_EASE;
use crate::gfx::{
    AUDIO_BLOCK, AudioTicket, AudioTiming, MixInputs, Renderer, ShaderError, TRACK_WIDTH,
};
use crate::movie::{Movie, StageOn};
use crate::shader::{Assembled, Builder, Dialect};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, mpsc};
use std::time::Instant;

/// Samples per chunk (≈0.68 s at 48 kHz).
pub const CHUNK: usize = 32768;

/// Interleaved stereo samples of one chunk, shared with the audio callback.
pub type Chunk = Arc<Vec<f32>>;

/// Most sound blocks queued on the GPU at once while streaming.
const MAX_IN_FLIGHT: usize = 6;

/// Streaming doesn't poll fences until the oldest queued block is this old, then
/// collects everything finished at once: a poll is a driver round trip, which on a
/// threaded driver can wait for the driver thread (up to a whole refresh), so it's
/// done in occasional batches rather than every frame.
const COLLECT_AFTER: std::time::Duration = std::time::Duration::from_millis(30);

/// How synthesis may treat the GPU.
enum Mode {
    /// Wait for each block (headless, or the chunk under a paused playhead).
    Blocking,
    /// Never wait; queue at most this many more blocks, and none after the deadline.
    Async {
        max_submits: usize,
        deadline: Instant,
    },
}

/// Where the time of the last `Soundtrack::stream` call went (for the player's
/// stall diagnostics).
#[derive(Clone, Copy, Debug, Default)]
pub struct StreamStats {
    /// Polling fences and reading finished blocks back.
    pub collect_ms: f32,
    /// Queueing blocks (draw, readback into a buffer, fence; mix input uploads).
    pub submit_ms: f32,
    /// Everything else on the CPU: fades and sums, assembling mix inputs.
    pub cpu_ms: f32,
    pub collected: usize,
    pub submitted: usize,
    /// The GL calls among the above, one by one.
    pub gl: AudioTiming,
}

/// Where a finished block goes.
enum Place {
    /// Samples a.. of the track chunk starting at global sample lo, n samples long.
    Track { lo: usize, n: usize, a: usize },
    /// The final output: scale by the movie volume and clamp; None = as it is (the
    /// input of sound stages, #200).
    Mix { volume: Option<f32> },
}

/// A block queued on the GPU, waiting to be collected.
struct InFlight {
    ticket: AudioTicket,
    since: Instant,
    name: String,
    place: Place,
}

impl InFlight {
    fn new(ticket: AudioTicket, name: String, place: Place) -> InFlight {
        InFlight {
            ticket,
            since: Instant::now(),
            name,
            place,
        }
    }
}

/// The movie volume, then clamped to the output range.
fn finish_out(mut out: Vec<f32>, volume: f32) -> Vec<f32> {
    for x in &mut out {
        *x = (*x * volume).clamp(-1.0, 1.0);
    }
    out
}

const COMMON: &str = "\
uniform float iSampleRate;
uniform int iBlockOffset;
uniform int iBlockWidth;
out vec4 shotglass_out;
";

/// The GLSL contract for `[audio]` files (#32), in every sound pass of a film that
/// has any (and nothing at all otherwise, so those films keep their programs):
/// `vec2 audio_<name>(int samp)` is sample `samp` of the file at the soundtrack rate
/// (silence outside 0 .. `audio_<name>_frames()`). The comment carries the file's
/// hash, so an edited file gets new programs and so new cache keys.
pub fn audio_header(m: &Movie) -> String {
    if m.audio.iter().all(|a| a.at.is_some()) {
        return String::new();
    }
    // All files are packed into one texture; each has its start and length.
    let mut s = format!(
        "uniform sampler2D sg_audio;
vec2 sg_audio_fetch(int start, int frames, int samp) {{
  if (samp < 0 || samp >= frames) return vec2(0.0);
  int i = start + samp;
  return texelFetch(sg_audio, ivec2(i % {w}, i / {w}), 0).rg;
}}
",
        w = TRACK_WIDTH
    );
    for a in m.audio.iter().filter(|a| a.at.is_none()) {
        let n = &a.name;
        let hash = a.pcm.as_ref().map_or("", |p| p.hash.as_str());
        s += &format!(
            "// [audio] {n} = {hash}
uniform int sg_audiooff_{n};
uniform int sg_audiolen_{n};
int audio_{n}_frames() {{ return sg_audiolen_{n}; }}
vec2 audio_{n}(int samp) {{ return sg_audio_fetch(sg_audiooff_{n}, sg_audiolen_{n}, samp); }}
"
        );
    }
    s
}

/// `[audio]` entries no sound shader reads (#32), for a warning like `[textures]`'
/// "isn't used". A file counts as read when `audio_<name>` or `audio_<name>_frames`
/// appears as a word in an assembled music, shot sound or mix source (includes and
/// libraries too; comments count, so a commented-out read doesn't warn). None when a
/// source can't be assembled: that is reported elsewhere, and nothing can be judged.
pub fn unused_audio(m: &Movie) -> Option<Vec<String>> {
    if m.audio.is_empty() {
        return Some(vec![]);
    }
    let d = Dialect::BASELINE;
    let cues = m.cue_defines();
    let header = audio_header(m);
    let mut sources = vec![];
    if let Some(p) = &m.music {
        sources.push(music_source(d, m, &cues, p).ok()?);
    }
    for (i, shot) in m.shots.iter().enumerate() {
        if shot.sound.is_some() {
            sources.push(shot_sound_source(d, m, &cues, i).ok()?);
        }
    }
    if let Some(p) = &m.mix {
        sources.push(mix_source(d, m, &cues, p).ok()?);
    }
    let mut words = HashSet::new();
    for src in &sources {
        let text = src.text.replace(&header, "");
        words.extend(
            text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .filter(|w| w.starts_with("audio_"))
                .map(str::to_string),
        );
    }
    Some(
        m.audio
            .iter()
            .filter(|a| a.at.is_none())
            .filter(|a| {
                !words.contains(&format!("audio_{}", a.name))
                    && !words.contains(&format!("audio_{}_frames", a.name))
            })
            .map(|a| a.name.clone())
            .collect(),
    )
}

const SAMPLE_INDEX: &str =
    "int s = iBlockOffset + int(gl_FragCoord.y) * iBlockWidth + int(gl_FragCoord.x);";

/// The movie-level music shader (`mainSound`, movie time).
pub fn music_source(d: Dialect, m: &Movie, cues: &str, path: &Path) -> anyhow::Result<Assembled> {
    Ok(Builder::new(d, &format!("{COMMON}{GLSL_EASE}{}{cues}", audio_header(m)), &m.root)
        .libraries(&m.libraries)
        .file(path)?
        .footer(&format!(
            "void main() {{\n  {SAMPLE_INDEX}\n  shotglass_out = vec4(mainSound(s, float(s) / iSampleRate), 0.0, 1.0);\n}}"
        ))
        .build())
}

/// The sound shader of shot `i` (`mainSound`, shot time, the shot's uniforms).
/// Panics if the shot has no sound.
pub fn shot_sound_source(d: Dialect, m: &Movie, cues: &str, i: usize) -> anyhow::Result<Assembled> {
    let shot = &m.shots[i];
    let snd = shot.sound.as_ref().expect("shot has a sound");
    let mut header = format!(
        "{COMMON}{GLSL_EASE}{}uniform float iShotStart;\nuniform float iShotDuration;\n{cues}",
        audio_header(m)
    );
    let mut assign = String::new();
    for (name, a) in &shot.uniforms {
        header += &format!("{} {name};\n", a.glsl_type());
        header += &a.glsl_fn(&format!("sg_u_{name}"));
        assign += &format!("  {name} = sg_u_{name}(t);\n");
    }
    Ok(Builder::new(d, &header, &m.root)
        .libraries(&m.libraries)
        .file(&snd.path)?
        .footer(&format!(
            "void main() {{\n  {SAMPLE_INDEX}\n  float t = float(s) / iSampleRate - iShotStart;\n{assign}  shotglass_out = vec4(mainSound(s, t), 0.0, 1.0);\n}}"
        ))
        .build())
}

pub const UNREAD_FILES_WARNING: &str =
    "[audio] placed tracks are silent because the custom mix never reads files(samp)";

const FILES_HELPER: &str =
    "uniform sampler2D sg_files;\nvec2 files(int samp) { return sg_fetch(sg_files, samp); }\n";

/// Like the unused random-access check, inspect the assembled source so calls
/// through includes count. Skip the generated declaration and comments.
pub fn unread_files_bus(m: &Movie) -> bool {
    let Some(path) = m
        .mix
        .as_ref()
        .filter(|_| m.audio.iter().any(|a| a.at.is_some()))
    else {
        return false;
    };
    let Ok(source) = mix_source(Dialect::BASELINE, m, &m.cue_defines(), path) else {
        return false;
    };
    let text = source.text.replacen(FILES_HELPER, "", 1);
    let mut code = String::with_capacity(text.len());
    let mut rest = text.as_str();
    while let Some(i) = rest.find('/') {
        code.push_str(&rest[..i]);
        rest = &rest[i..];
        if let Some(comment) = rest.strip_prefix("//") {
            rest = comment.split_once('\n').map_or("", |(_, tail)| tail);
            code.push(' ');
        } else if let Some(comment) = rest.strip_prefix("/*") {
            rest = comment.split_once("*/").map_or("", |(_, tail)| tail);
            code.push(' ');
        } else {
            code.push('/');
            rest = &rest[1..];
        }
    }
    code.push_str(rest);
    !code.match_indices("files").any(|(i, word)| {
        let ident = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
        (i == 0 || !ident(code.as_bytes()[i - 1]))
            && code[i + word.len()..].trim_start().starts_with('(')
    })
}

/// The final mix shader (`mainMix`, reading `music()` and `sfx()`).
pub fn mix_source(d: Dialect, m: &Movie, cues: &str, path: &Path) -> anyhow::Result<Assembled> {
    let files = if m.audio.iter().any(|a| a.at.is_some()) {
        FILES_HELPER
    } else {
        ""
    };
    Ok(
        Builder::new(
            d,
            &format!("{COMMON}{GLSL_EASE}{}{cues}{}{files}", audio_header(m), mix_helpers()),
            &m.root,
        )
            .libraries(&m.libraries)
            .file(path)?
            .footer(&format!(
                "void main() {{\n  {SAMPLE_INDEX}\n  shotglass_out = vec4(mainMix(s, float(s) / iSampleRate), 0.0, 1.0);\n}}"
            ))
            .build(),
    )
}

fn mix_helpers() -> String {
    format!(
        "\
uniform sampler2D sg_music;
uniform sampler2D sg_sfx;
uniform int sg_base;
uniform int sg_len;
vec2 sg_fetch(sampler2D t, int i) {{
  i -= sg_base;
  if (i < 0 || i >= sg_len) return vec2(0.0);
  return texelFetch(t, ivec2(i % {w}, i / {w}), 0).rg;
}}
// The music track and the sum of all shot sounds (already faded for transitions).
// Readable up to [sound] mix_lookback seconds back and 50 ms ahead.
vec2 music(int samp) {{ return sg_fetch(sg_music, samp); }}
vec2 sfx(int samp) {{ return sg_fetch(sg_sfx, samp); }}
// Peak level of the sfx bus around samp (30 ms back, 10 ms ahead): for ducking.
float sfxLevel(int samp) {{
  int ms = int(iSampleRate * 0.001);
  float m = 0.0;
  for (int k = -30; k <= 10; k += 2) {{
    vec2 v = sfx(samp + k * ms);
    m = max(m, max(abs(v.x), abs(v.y)));
  }}
  return m;
}}
",
        w = TRACK_WIDTH
    )
}

/// One synthesised track: a program run over a window of global samples.
#[derive(Clone)]
struct TrackDef {
    name: String,
    prog: u64,
    first: usize,
    count: usize,
    shot: (f32, f32),
    key: u64,
}

struct Plan {
    movie: Movie,
    sr: u32,
    total: usize,
    music: Option<TrackDef>,
    shots: Vec<(usize, TrackDef)>,
    mix: Option<TrackDef>,
    lookback: usize,
    lookahead: usize,
    /// A loop film: the buses repeat every `total` samples, and the mix reads them
    /// circularly (sample x is sample x mod total), so an echo rings over the seam.
    wrap: bool,
    sfx_key: u64,
    files: Option<FilesBus>,
    /// Sound stages (#200), by `StageOn::index`: on a bus they read the bus as it is
    /// (its raw key) and the mix reads their output; on the master they read the mix
    /// output, cached under `pre_key`, and their output is `out_key`.
    /// …and on a shot, its own sound before its gain and fades (the sfx bus reads
    /// their output).
    stages: BTreeMap<StageOn, Arc<StageChain>>,
    pre_key: u64,
    out_key: u64,
}

struct PlacedFile {
    source: crate::audiofile::Streamed,
    first: usize,
    gain: f32,
}

struct FilesBus {
    tracks: Arc<Vec<PlacedFile>>,
    key: u64,
}

type PendingFiles = ((u64, usize), mpsc::Receiver<Result<Vec<f32>, String>>);

fn placed_start(at: f64, rate: u32, total: usize, wrap: bool) -> usize {
    let rate_f64 = f64::from(rate);
    let samples = (at * rate_f64).round();
    if !wrap || total == 0 {
        return samples as usize;
    }
    if samples < (1u64 << 53) as f64 {
        return (samples as u64 % total as u64) as usize;
    }
    // Reduce integral seconds before multiplying by rate. The modulus here is
    // an integer, so a fractional-second film period cannot amplify rounding error.
    let seconds = at.trunc().rem_euclid(total as f64) as u128;
    let fraction = (at.fract() * rate_f64).round() as u128;
    ((seconds * u128::from(rate) + fraction) % total as u128) as usize
}

fn render_files(
    tracks: &[PlacedFile],
    lo: usize,
    hi: usize,
    rate: u32,
    total: usize,
    wrap: bool,
) -> Result<Vec<f32>, String> {
    let mut mixed = vec![0.0; (hi - lo) * 2];
    for track in tracks {
        let first = track.first;
        let frames = track.source.frames_at(rate).min(total as u64) as usize;
        let end = first.saturating_add(frames);
        let head = (first, end.min(total), 0);
        let tail = (
            0,
            if wrap { end.saturating_sub(total) } else { 0 },
            total.saturating_sub(first),
        );
        for (a, b, offset) in [head, tail] {
            let start = lo.max(a);
            let end = hi.min(b);
            if start >= end {
                continue;
            }
            let src = ((start - a) + offset) as u64..((end - a) + offset) as u64;
            let samples = track
                .source
                .read(rate, src)
                .map_err(|e| format!("reading streamed audio: {e:#}"))?;
            for (dst, sample) in mixed[(start - lo) * 2..].iter_mut().zip(samples) {
                *dst += sample * track.gain;
            }
        }
    }
    Ok(mixed)
}

pub struct Soundtrack {
    plan: Option<Plan>,
    /// Samples per chunk (CHUNK by default; tests vary it).
    chunk_size: usize,
    /// (track or bus key, chunk index) → interleaved stereo for that chunk.
    chunks: HashMap<(u64, usize), Arc<Vec<f32>>>,
    /// Shared zero PCM for films without a music track.
    music_silence: Option<Chunk>,
    /// The mix's effects bus, reused from block to block (#215).
    mix_scratch: Vec<f32>,
    pending_files: Option<PendingFiles>,
    /// Names of tracks synthesised since the last call to `take_rendered`.
    rendered: Vec<String>,
    /// Blocks queued on the GPU by `stream`, keyed like `chunks`.
    in_flight: HashMap<(u64, usize), InFlight>,
    stats: StreamStats,
    /// `[audio]` files at the soundtrack rate (#32), by (file hash, rate).
    resampled: HashMap<(String, u32), Arc<Vec<f32>>>,
    /// The sound stages' folds (#200), one per place (`StageOn::index`), each for its
    /// chain's `out_key`.
    folds: HashMap<StageOn, Fold>,
    /// Folds out on a worker (streaming), by place: one job each at a time. While a
    /// place's fold is away its chunks only queue their inputs.
    away: HashMap<StageOn, Away>,
    /// RAM for the stages' checkpoints (`STAGE_CHECKPOINT_BUDGET`; tests lower it).
    stage_budget: usize,
    /// Tests: the most stage blocks one worker job runs (a stopped job, reproducibly).
    stage_block_limit: Option<usize>,
    /// Stage blocks run on this thread (blocking synthesis): streaming runs none.
    main_blocks: usize,
}

impl Default for Soundtrack {
    fn default() -> Self {
        Self::new()
    }
}

impl Soundtrack {
    pub fn new() -> Soundtrack {
        Self::with_chunk(CHUNK)
    }

    /// A soundtrack synthesised in chunks of `chunk` samples (≤ AUDIO_BLOCK).
    pub fn with_chunk(chunk: usize) -> Soundtrack {
        assert!(chunk > 0 && chunk <= AUDIO_BLOCK);
        Soundtrack {
            plan: None,
            chunk_size: chunk,
            chunks: HashMap::new(),
            music_silence: None,
            mix_scratch: vec![],
            pending_files: None,
            rendered: vec![],
            in_flight: HashMap::new(),
            stats: StreamStats::default(),
            resampled: HashMap::new(),
            folds: HashMap::new(),
            away: HashMap::new(),
            stage_budget: STAGE_CHECKPOINT_BUDGET,
            stage_block_limit: None,
            main_blocks: 0,
        }
    }

    pub fn chunk_size(&self) -> usize {
        self.chunk_size
    }

    /// Identifies the audible result; changes whenever anything that affects it does.
    pub fn version(&self) -> Option<u64> {
        self.plan.as_ref().map(|p| p.out_key)
    }

    pub fn total_chunks(&self) -> usize {
        self.total_samples().div_ceil(self.chunk_size)
    }

    pub fn total_samples(&self) -> usize {
        self.plan.as_ref().map_or(0, |p| p.total)
    }

    /// Tracks synthesised since last asked (for status messages).
    pub fn take_rendered(&mut self) -> Vec<String> {
        let mut v = std::mem::take(&mut self.rendered);
        let mut seen = HashSet::new();
        v.retain(|n| seen.insert(n.clone()));
        v
    }

    /// Prepare a movie version: assemble and compile its sound shaders. On error the
    /// previous version stays if its sample rate, length and loop mode still
    /// match. Synthesis happens later, chunk by chunk.
    pub fn set_movie(
        &mut self,
        r: &mut Renderer,
        m: &Movie,
        sr: u32,
    ) -> Result<(), Vec<ShaderError>> {
        let total = m.sound_samples(sr);
        let wrap = m.loop_frames.is_some();
        let result = self.compile_movie(r, m, sr, total, wrap);
        if result.is_err()
            && self
                .plan
                .as_ref()
                .is_some_and(|p| (p.sr, p.total, p.wrap) != (sr, total, wrap))
        {
            self.release(r);
            *self = Self::with_chunk(self.chunk_size);
        }
        result
    }

    fn compile_movie(
        &mut self,
        r: &mut Renderer,
        m: &Movie,
        sr: u32,
        total: usize,
        wrap: bool,
    ) -> Result<(), Vec<ShaderError>> {
        let dialect = r.dialect_for(m).map_err(|e| {
            vec![ShaderError {
                what: "movie.toml".into(),
                messages: vec![e],
            }]
        })?;
        let cues = m.cue_defines();
        let mut errors = vec![];
        let mut progs = vec![];
        let mut compile =
            |r: &mut Renderer, what: String, src: anyhow::Result<Assembled>| -> Option<u64> {
                let src = match src {
                    Ok(s) => s,
                    Err(e) => {
                        errors.push(ShaderError {
                            what,
                            messages: vec![format!("{e:#}")],
                        });
                        return None;
                    }
                };
                match r.audio_program(&src, &what) {
                    Ok(k) => {
                        progs.push(k);
                        Some(k)
                    }
                    Err(e) => {
                        errors.push(e);
                        None
                    }
                }
            };
        let track =
            |name: &str, prog: u64, first: usize, count: usize, shot: (f32, f32)| TrackDef {
                name: name.to_string(),
                prog,
                first,
                count,
                shot,
                key: hash(&format!("{prog} {first} {count} {sr} {shot:?}")),
            };

        let music = m.music.as_ref().and_then(|path| {
            let what = format!("music ({})", rel(path, &m.root));
            let src = music_source(dialect, m, &cues, path);
            compile(r, what, src).map(|k| track("music", k, 0, total, (0.0, m.duration)))
        });

        let mut shots = vec![];
        for (i, shot) in m.shots.iter().enumerate() {
            let (Some(snd), Some((from, to))) = (&shot.sound, m.sound_window(i)) else {
                continue;
            };
            let first = (from * sr as f32).floor() as usize;
            let last = ((to * sr as f32).ceil() as usize).min(total);
            let what = format!("sound for \"{}\" ({})", shot.id, rel(&snd.path, &m.root));
            let src = shot_sound_source(dialect, m, &cues, i);
            if let Some(k) = compile(r, what, src) {
                let name = format!("sound for \"{}\"", shot.id);
                shots.push((
                    i,
                    track(
                        &name,
                        k,
                        first,
                        last.saturating_sub(first),
                        (shot.start, shot.duration),
                    ),
                ));
            }
        }

        let mix = m.mix.as_ref().and_then(|path| {
            let what = format!("mix ({})", rel(path, &m.root));
            let src = mix_source(dialect, m, &cues, path);
            compile(r, what, src).map(|k| track("mix", k, 0, total, (0.0, m.duration)))
        });

        if !errors.is_empty() {
            return Err(errors);
        }
        self.set_audio_files(r, m, sr)?;
        let files = files_bus(m, sr, total, wrap)?;
        let stage_err = |e: String| {
            vec![ShaderError {
                what: "[[sound.stage]]".into(),
                messages: vec![e],
            }]
        };
        let (music_key, files_key) = (music.as_ref().map(|t| t.key), files.as_ref().map(|f| f.key));
        // A bus as it is, before its stages: a stage's side-chain (music or files only for
        // a shot stage, so the sfx key isn't needed yet).
        let side_key = |on: StageOn| match on {
            StageOn::Music => music_key.unwrap_or(0),
            StageOn::Files => files_key.unwrap_or(0),
            _ => unreachable!("not a shot stage's side-chain"),
        };
        let mut stages: BTreeMap<StageOn, Arc<StageChain>> = BTreeMap::new();
        // Shot stages: over the shot's own sound, from its first sample, in its time.
        for (i, t) in &shots {
            let on = StageOn::Shot(*i);
            if m.stages.iter().any(|s| s.on == on) {
                let span = Span {
                    len: t.count,
                    wrap: false,
                    origin: t.first,
                    t0: t.first as f64 / f64::from(sr) - f64::from(m.shots[*i].start),
                };
                let input = hash(&format!("shot {} {total}", t.key));
                let chain =
                    StageChain::new(m, sr, span, on, input, &side_key).map_err(stage_err)?;
                stages.insert(on, Arc::new(chain));
            }
        }
        // The sfx bus depends on each shot track and on the fades (transition timing).
        let mut sfx_parts = vec![hash(&cues)];
        for (i, t) in &shots {
            let snd = m.shots[*i].sound.as_ref().unwrap();
            sfx_parts.push(stages.get(&StageOn::Shot(*i)).map_or(t.key, |c| c.out_key));
            sfx_parts.push(hash(&format!(
                "{} {} {} {}",
                snd.gain, snd.lead, snd.tail, i
            )));
        }
        for s in &m.shots {
            if let Some(t) = &s.transition_in {
                sfx_parts.push(hash(&format!("{} {:?}", t.duration, t.ease)));
            }
        }
        let sfx_key = hash(&format!("sfx {sfx_parts:?}"));
        let lookback = (m.mix_lookback.max(0.0) * sr as f32).ceil() as usize;
        let lookahead = (0.05 * sr as f32).ceil() as usize;
        let out_key = hash(&format!(
            "out {:?} {sfx_key} {:?} {} {lookback} {total} {wrap}",
            music.as_ref().map(|t| t.key),
            mix.as_ref().map(|t| t.key),
            m.volume
        ));
        let out_key = files
            .as_ref()
            .map_or(out_key, |f| hash(&format!("{out_key} {}", f.key)));
        // A bus as it is, before its stages: a bus stage's input, and any side-chain.
        let raw_key = |on: StageOn| match on {
            StageOn::Sfx => sfx_key,
            StageOn::Master | StageOn::Shot(_) => unreachable!("not a bus"),
            b => side_key(b),
        };
        let film = Span {
            len: total,
            wrap,
            origin: 0,
            t0: 0.0,
        };
        for on in [StageOn::Music, StageOn::Sfx, StageOn::Files] {
            if m.stages.iter().any(|s| s.on == on) {
                let chain =
                    StageChain::new(m, sr, film, on, raw_key(on), &raw_key).map_err(stage_err)?;
                stages.insert(on, Arc::new(chain));
            }
        }
        // The mix reads the buses' stages' output.
        let bus_keys: Vec<u64> = [StageOn::Music, StageOn::Sfx, StageOn::Files]
            .iter()
            .filter_map(|b| stages.get(b).map(|c| c.out_key))
            .collect();
        let out_key = if bus_keys.is_empty() {
            out_key
        } else {
            hash(&format!("{out_key} buses {bus_keys:?}"))
        };
        // Raw (the stages' input) and finished (volume, clamp) audio never share a key,
        // queued blocks included, so adding or removing a stage can't reuse the other.
        let pre_key = hash(&format!("pre {out_key}"));
        let mut out_key = out_key;
        if m.stages.iter().any(|s| s.on == StageOn::Master) {
            let chain = StageChain::new(m, sr, film, StageOn::Master, pre_key, &raw_key)
                .map_err(stage_err)?;
            out_key = chain.out_key;
            stages.insert(StageOn::Master, Arc::new(chain));
        }
        // Every new fold is made before any is replaced: a module that fails to start
        // (at this device rate, say) leaves the previous version's folds as they were.
        let share = self.stage_budget / stages.len().max(1);
        let mut fresh = HashMap::new();
        for (&on, chain) in &stages {
            let away = self.away.get(&on).map(|a| a.job.out_key);
            if self.folds.get(&on).is_none_or(|f| f.key != chain.out_key)
                && away != Some(chain.out_key)
            {
                fresh.insert(on, Fold::new(chain, sr, share).map_err(stage_err)?);
            }
        }
        // A resident fold for another version goes (A → B → A while A's fold is away:
        // B's fold must not stand in for A's, which comes home when it returns).
        self.folds
            .retain(|on, f| stages.get(on).is_some_and(|c| c.out_key == f.key));
        self.folds.extend(fresh);
        // A job for another version is retired: its receiver goes, so the worker's
        // answer (fold, output or error) is dropped there, and the current fold runs
        // at once, blocking or streaming, instead of waiting for it.
        self.away
            .retain(|on, a| stages.get(on).is_some_and(|c| c.out_key == a.job.out_key));
        for f in self.folds.values_mut() {
            f.set_budget(share);
        }
        progs.sort();
        progs.dedup();
        r.retain_audio(&progs);
        self.plan = Some(Plan {
            movie: m.clone(),
            sr,
            total,
            music,
            shots,
            mix,
            lookback,
            lookahead,
            wrap,
            sfx_key,
            files,
            stages,
            pre_key,
            out_key,
        });
        self.forget_stale();
        // Blocks queued for the old version that this one doesn't share.
        let live = self.live_keys();
        let stale: Vec<_> = self
            .in_flight
            .keys()
            .filter(|(k, _)| !live.contains(k))
            .copied()
            .collect();
        for key in stale {
            r.cancel_audio(self.in_flight.remove(&key).unwrap().ticket);
        }
        Ok(())
    }

    /// Resample the film's `[audio]` files to `sr` (once per file and rate: kept
    /// while the film uses them) and hand them to the renderer.
    fn set_audio_files(
        &mut self,
        r: &mut Renderer,
        m: &Movie,
        sr: u32,
    ) -> Result<(), Vec<ShaderError>> {
        let err = |what: String, e: String| {
            vec![ShaderError {
                what,
                messages: vec![e],
            }]
        };
        let mut files = vec![];
        for a in m.audio.iter().filter(|a| a.at.is_none()) {
            let Some(p) = &a.pcm else {
                return Err(err(
                    format!("[audio] {}", a.name),
                    "the file wasn't loaded".into(),
                ));
            };
            let d = self
                .resampled
                .entry((p.hash.clone(), sr))
                .or_insert_with(|| Arc::new(crate::audiofile::resample(&p.data, p.rate, sr)))
                .clone();
            files.push((a.name.clone(), hash(&format!("{} {sr}", p.hash)), d));
        }
        let frames: usize = files.iter().map(|(_, _, d)| d.len() / 2).sum();
        if let Some(e) = too_many_frames(frames, sr) {
            return Err(err("[audio]".into(), e));
        }
        let live: HashSet<(String, u32)> = m
            .audio
            .iter()
            .filter_map(|a| a.pcm.as_ref().map(|p| (p.hash.clone(), sr)))
            .collect();
        let refs: Vec<(String, u64, &[f32])> = files
            .iter()
            .map(|(n, k, d)| (n.clone(), *k, d.as_slice()))
            .collect();
        r.set_audio_files(&refs)
            .map_err(|e| err("[audio]".into(), e))?;
        self.resampled.retain(|k, _| live.contains(k));
        Ok(())
    }

    /// The final output for chunk `c` (interleaved stereo, ≤ chunk_size frames), made
    /// now: waits for the GPU (headless use, or the chunk under a paused playhead).
    pub fn chunk(&mut self, r: &mut Renderer, c: usize) -> Result<Arc<Vec<f32>>, String> {
        Ok(self
            .out_chunk(r, c, &mut Mode::Blocking)?
            .expect("blocking synthesis always finishes"))
    }

    /// Advance synthesis of the output chunks `wanted` (most urgent first) without ever
    /// waiting for the GPU: collect blocks the GPU has finished, then queue at most
    /// `max_submits` new ones (and never more than MAX_IN_FLIGHT at once). Stops early
    /// at `deadline` (CPU work: fades, sums). Returns the chunks that are now complete.
    /// Called once per frame while playing; the output is identical to `chunk`'s.
    pub fn stream(
        &mut self,
        r: &mut Renderer,
        wanted: &[usize],
        max_submits: usize,
        deadline: Instant,
    ) -> Result<Vec<(usize, Chunk)>, String> {
        let start = Instant::now();
        self.stats = StreamStats::default();
        r.audio_timing = AudioTiming::default();
        self.collect(r, deadline)?;
        self.collect_folds(None)?;
        self.stats.collect_ms = start.elapsed().as_secs_f32() * 1000.0;
        let mut mode = Mode::Async {
            max_submits,
            deadline,
        };
        let mut done = vec![];
        for &c in wanted {
            if let Some(d) = self.out_chunk(r, c, &mut mode)? {
                done.push((c, d));
            }
            if Instant::now() > deadline {
                break;
            }
        }
        let total = start.elapsed().as_secs_f32() * 1000.0;
        self.stats.cpu_ms = (total - self.stats.collect_ms - self.stats.submit_ms).max(0.0);
        self.stats.gl = r.audio_timing;
        Ok(done)
    }

    /// Bytes of memory the stages' checkpoints may take (#200; tests lower it).
    pub fn set_stage_checkpoint_budget(&mut self, bytes: usize) {
        self.stage_budget = bytes;
        let each = self.fold_budget();
        for f in self.folds.values_mut() {
            f.set_budget(each);
        }
    }

    /// Each fold's share of the checkpoint budget.
    /// Counted by the plan's chains, so a fold away on a worker keeps its share.
    fn fold_budget(&self) -> usize {
        let n = self
            .plan
            .as_ref()
            .map_or(self.folds.len(), |p| p.stages.len())
            .max(1);
        self.stage_budget / n
    }

    /// Bytes the stages' checkpoints hold now, every place together.
    pub fn stage_checkpoint_bytes(&self) -> usize {
        self.folds.values().map(|f| f.checkpoint_bytes).sum()
    }

    /// Blocks the sound stages' folds have run (#200), every place together.
    pub fn stage_blocks(&self) -> usize {
        self.folds.values().map(|f| f.blocks).sum()
    }

    /// Bytes the checkpoints of the stages on `on` hold now.
    pub fn stage_checkpoint_bytes_on(&self, on: StageOn) -> usize {
        self.folds.get(&on).map_or(0, |f| f.checkpoint_bytes)
    }

    /// Blocks run by the fold of the stages on `on`.
    pub fn stage_blocks_on(&self, on: StageOn) -> usize {
        self.folds.get(&on).map_or(0, |f| f.blocks)
    }

    /// Stage blocks run on the calling thread (blocking synthesis); streaming runs none.
    pub fn stage_main_blocks(&self) -> usize {
        self.main_blocks
    }

    /// Folds out on a worker now (#200).
    pub fn stage_jobs_away(&self) -> usize {
        self.away.len()
    }

    /// Wait for every fold out on a worker to come back (dispatching nothing).
    pub fn finish_stage_jobs(&mut self) -> Result<(), String> {
        let mut first = Ok(());
        for on in self.away.keys().copied().collect::<Vec<_>>() {
            let r = self.collect_folds(Some(on));
            if first.is_ok() {
                first = r;
            }
        }
        first
    }

    /// Tests: stop each worker job after this many stage blocks (an interrupted
    /// catch-up, reproducibly). Blocking synthesis ignores it.
    pub fn set_stage_block_limit(&mut self, blocks: Option<usize>) {
        self.stage_block_limit = blocks;
    }

    /// Seeks that started a fold from `init` a tail back (`sg_tail_seconds`, #200).
    pub fn stage_cold_starts(&self) -> usize {
        self.folds.values().map(|f| f.cold_starts).sum()
    }

    /// Times the sound stages' folds went back to a checkpoint or the start (#200).
    pub fn stage_restarts(&self) -> usize {
        self.folds.values().map(|f| f.restarts).sum()
    }

    /// Where the time of the last `stream` call went.
    pub fn stats(&self) -> StreamStats {
        self.stats
    }

    /// Sound blocks queued on the GPU and not yet collected.
    pub fn in_flight(&self) -> usize {
        self.in_flight.len()
    }

    /// Let go of everything this soundtrack holds on the renderer (queued blocks,
    /// sound programs, the audio file texture): before dropping it for a film with no
    /// sound, or replacing it. One soundtrack drives a renderer's sound at a time.
    pub fn release(&mut self, r: &mut Renderer) {
        self.cancel_all(r);
        r.retain_audio(&[]);
        // An empty set never fails (nothing to fit).
        let _ = r.set_audio_files(&[]);
    }

    /// Drop every queued block (before replacing this soundtrack).
    pub fn cancel_all(&mut self, r: &mut Renderer) {
        for (_, j) in self.in_flight.drain() {
            r.cancel_audio(j.ticket);
        }
    }

    /// Store the blocks the GPU has finished. Never waits. Fences pass in submission
    /// order, so this polls oldest first and stops at the first that hasn't passed:
    /// usually one poll per frame (each is a driver round trip).
    fn collect(&mut self, r: &mut Renderer, deadline: Instant) -> Result<(), String> {
        let mut order: Vec<(AudioTicket, (u64, usize))> =
            self.in_flight.iter().map(|(k, f)| (f.ticket, *k)).collect();
        order.sort();
        match order.first() {
            Some((_, k)) if self.in_flight[k].since.elapsed() >= COLLECT_AFTER => {}
            _ => return Ok(()),
        }
        for (ticket, key) in order {
            let Some(res) = r.poll_audio(ticket) else {
                break;
            };
            let job = self.in_flight.remove(&key).unwrap();
            self.store(key, job, res?);
            self.stats.collected += 1;
            if Instant::now() > deadline {
                break;
            }
        }
        Ok(())
    }

    /// Turn a finished block into its cached chunk.
    fn store(&mut self, key: (u64, usize), job: InFlight, d: Vec<f32>) -> Arc<Vec<f32>> {
        self.rendered.push(job.name);
        let out = match job.place {
            // The block is the chunk, padded with silence in place (#215): usually it
            // covers the whole chunk and nothing is copied.
            Place::Track { lo, n, a } => {
                let mut out = d;
                let lead = (a - lo) * 2;
                if lead > 0 {
                    out.splice(0..0, std::iter::repeat_n(0.0, lead));
                }
                out.resize(n * 2, 0.0);
                out
            }
            Place::Mix { volume: Some(v) } => finish_out(d, v),
            Place::Mix { volume: None } => d,
        };
        let d = Arc::new(out);
        self.chunks.insert(key, d.clone());
        d
    }

    /// The result of the block for cache entry `key`: cached, collected now, or (if
    /// the mode allows) queued with `job`. None = not ready yet.
    fn block(
        &mut self,
        r: &mut Renderer,
        key: (u64, usize),
        mode: &mut Mode,
        job: impl FnOnce(&mut Renderer) -> Result<InFlight, String>,
    ) -> Result<Option<Arc<Vec<f32>>>, String> {
        if let Some(d) = self.chunks.get(&key) {
            return Ok(Some(d.clone()));
        }
        if let Some(f) = self.in_flight.get(&key) {
            // Streaming: `collect` picks it up once its fence has passed.
            let Mode::Blocking = mode else {
                return Ok(None);
            };
            let res = r.wait_audio(f.ticket);
            let f = self.in_flight.remove(&key).unwrap();
            return Ok(Some(self.store(key, f, res?)));
        }
        match mode {
            Mode::Blocking => {
                let f = job(r)?;
                let d = r.wait_audio(f.ticket)?;
                Ok(Some(self.store(key, f, d)))
            }
            Mode::Async { .. } => {
                if self.can_submit(mode) {
                    if let Mode::Async { max_submits, .. } = mode {
                        *max_submits -= 1;
                    }
                    let t = Instant::now();
                    let f = job(r)?;
                    self.stats.submit_ms += t.elapsed().as_secs_f32() * 1000.0;
                    self.stats.submitted += 1;
                    self.in_flight.insert(key, f);
                }
                Ok(None)
            }
        }
    }

    /// May another block be queued now?
    fn can_submit(&self, mode: &Mode) -> bool {
        match mode {
            Mode::Blocking => true,
            Mode::Async {
                max_submits,
                deadline,
            } => {
                *max_submits > 0
                    && self.in_flight.len() < MAX_IN_FLIGHT
                    && Instant::now() < *deadline
            }
        }
    }

    fn out_chunk(
        &mut self,
        r: &mut Renderer,
        c: usize,
        mode: &mut Mode,
    ) -> Result<Option<Arc<Vec<f32>>>, String> {
        let p = self.plan.as_ref().ok_or("no soundtrack")?;
        if p.stages.contains_key(&StageOn::Master) {
            return self.staged_chunk(r, c, mode, StageOn::Master);
        }
        let key = p.out_key;
        self.mixed_chunk(r, c, mode, key, true)
    }

    /// The mix (or music + sfx + files) for chunk `c`, cached under `key`: the final
    /// output when `finish` (volume, clamp), else as it is (the stages' input).
    fn mixed_chunk(
        &mut self,
        r: &mut Renderer,
        c: usize,
        mode: &mut Mode,
        key: u64,
        finish: bool,
    ) -> Result<Option<Arc<Vec<f32>>>, String> {
        let p = self.plan.as_ref().ok_or("no soundtrack")?;
        let key = (key, c);
        if let Some(d) = self.chunks.get(&key) {
            return Ok(Some(d.clone()));
        }
        let lo = c * self.chunk_size;
        let hi = ((c + 1) * self.chunk_size).min(p.total);
        if lo >= hi {
            return Ok(Some(Arc::new(vec![])));
        }
        let (mix, lookback, lookahead, total, volume, sr, dur, wrap) = (
            p.mix.clone(),
            p.lookback,
            p.lookahead,
            p.total,
            p.movie.volume,
            p.sr,
            p.movie.duration,
            p.wrap,
        );
        let has_files = p.files.is_some();
        match mix {
            Some(mix) => {
                // A mix block can only be queued once its inputs have arrived; until
                // then this just keeps them coming.
                if !self.in_flight.contains_key(&key) {
                    // A loop film's mix reads across the seam: before sample 0 is the
                    // end of the period, after the end is its start.
                    let (in_lo, in_hi) = if wrap {
                        (lo as i64 - lookback as i64, (hi + lookahead) as i64)
                    } else {
                        (
                            lo.saturating_sub(lookback) as i64,
                            (hi + lookahead).min(total) as i64,
                        )
                    };
                    let segs = circular_segments(in_lo, in_hi, total);
                    let music = self.segments(&segs, |s, a, b| s.music_range(r, a, b, mode))?;
                    let sfx = self.segments(&segs, |s, a, b| s.sfx_range(r, a, b, mode))?;
                    let files = if has_files {
                        let Some(parts) =
                            self.segments(&segs, |s, a, b| s.files_range(r, a, b, mode))?
                        else {
                            return Ok(None);
                        };
                        Some(parts)
                    } else {
                        None
                    };
                    let (Some(music), Some(sfx)) = (music, sfx) else {
                        return Ok(None);
                    };
                    // Copying the inputs out costs; only do it to queue the block.
                    if !self.can_submit(mode) {
                        return Ok(None);
                    }
                    let files = files.map(|parts| self.splice_segments(&segs, &parts));
                    let music = self.splice_segments(&segs, &music);
                    let sfx = self.splice_segments(&segs, &sfx);
                    return self.block(r, key, mode, |r| {
                        let t = r.submit_audio(
                            mix.prog,
                            lo,
                            hi - lo,
                            sr,
                            (0.0, dur),
                            Some(MixInputs {
                                music: &music,
                                sfx: &sfx,
                                files: files.as_deref(),
                                base: in_lo,
                            }),
                        )?;
                        let volume = finish.then_some(volume);
                        Ok(InFlight::new(t, mix.name, Place::Mix { volume }))
                    });
                }
                self.block(r, key, mode, |_| unreachable!("already queued"))
            }
            None => {
                let music = self.music_range(r, lo, hi, mode)?;
                let sfx_chunks = self.sfx_range(r, lo, hi, mode)?;
                let files = if has_files {
                    let Some(files) = self.files_range(r, lo, hi, mode)? else {
                        return Ok(None);
                    };
                    Some(files)
                } else {
                    None
                };
                let (Some(music), Some(sfx_chunks)) = (music, sfx_chunks) else {
                    return Ok(None);
                };
                let mut o = Vec::with_capacity((hi - lo) * 2);
                // The effects bus goes through a reused buffer (#215).
                let mut sfx = std::mem::take(&mut self.mix_scratch);
                sfx.clear();
                self.append_range(&mut o, &music, lo, hi);
                self.append_range(&mut sfx, &sfx_chunks, lo, hi);
                for (a, b) in o.iter_mut().zip(&sfx) {
                    *a += b;
                }
                if let Some(files) = files {
                    sfx.clear();
                    self.append_range(&mut sfx, &files, lo, hi);
                    for (dst, src) in o.iter_mut().zip(&sfx) {
                        *dst += src;
                    }
                }
                self.mix_scratch = sfx;
                let d = Arc::new(if finish { finish_out(o, volume) } else { o });
                self.chunks.insert(key, d.clone());
                Ok(Some(d))
            }
        }
    }

    /// The files bus chunks covering lo..hi, through its stages if it has any.
    fn files_range(
        &mut self,
        r: &mut Renderer,
        lo: usize,
        hi: usize,
        mode: &mut Mode,
    ) -> Result<Option<Vec<Chunk>>, String> {
        if self.has_stages(StageOn::Files) {
            return self.range(lo, hi, |s, c| s.staged_chunk(r, c, mode, StageOn::Files));
        }
        self.range(lo, hi, |s, c| s.files_chunk(c, mode))
    }

    fn has_stages(&self, on: StageOn) -> bool {
        self.plan
            .as_ref()
            .is_some_and(|p| p.stages.contains_key(&on))
    }

    /// Chunk `c` of a place as it is before its stages: a bus, or the mix output
    /// for the master.
    fn raw_chunk(
        &mut self,
        r: &mut Renderer,
        on: StageOn,
        c: usize,
        mode: &mut Mode,
    ) -> Result<Option<Chunk>, String> {
        let p = self.plan.as_ref().ok_or("no soundtrack")?;
        match on {
            StageOn::Music => {
                let t = p.music.clone().ok_or("no music track")?;
                self.track_chunk(r, &t, c, mode)
            }
            StageOn::Sfx => self.sfx_chunk(r, c, mode),
            StageOn::Files => self.files_chunk(c, mode),
            StageOn::Master => {
                let key = p.pre_key;
                self.mixed_chunk(r, c, mode, key, false)
            }
            StageOn::Shot(i) => {
                let t = p
                    .shots
                    .iter()
                    .find(|(j, _)| *j == i)
                    .map(|(_, t)| t.clone())
                    .ok_or("no such shot sound")?;
                self.track_chunk(r, &t, c, mode)
            }
        }
    }

    fn files_chunk(&mut self, c: usize, mode: &Mode) -> Result<Option<Chunk>, String> {
        if let Some((key, rx)) = &self.pending_files {
            match rx.try_recv() {
                Ok(result) => {
                    let key = *key;
                    self.pending_files = None;
                    if self
                        .plan
                        .as_ref()
                        .and_then(|p| p.files.as_ref())
                        .is_some_and(|f| f.key == key.0)
                    {
                        self.chunks.insert(key, Arc::new(result?));
                    }
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.pending_files = None;
                    return Err("streamed audio worker stopped".into());
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        let p = self.plan.as_ref().unwrap();
        let files = p.files.as_ref().unwrap();
        let key = (files.key, c);
        if let Some(d) = self.chunks.get(&key) {
            return Ok(Some(d.clone()));
        }
        let (rate, total, wrap) = (p.sr, p.total, p.wrap);
        let lo = c * self.chunk_size;
        let hi = (lo + self.chunk_size).min(total);
        let tracks = files.tracks.clone();
        let render = move || render_files(&tracks, lo, hi, rate, total, wrap);
        if matches!(mode, Mode::Blocking) {
            let chunk = Arc::new(render()?);
            self.chunks.insert(key, chunk.clone());
            return Ok(Some(chunk));
        }
        if self.pending_files.is_none()
            && matches!(mode, Mode::Async { deadline, .. } if Instant::now() < *deadline)
        {
            let (tx, rx) = mpsc::channel();
            std::thread::Builder::new()
                .name("shotglass-files".into())
                .spawn(move || {
                    let _ = tx.send(render());
                })
                .map_err(|e| format!("starting streamed audio worker: {e}"))?;
            self.pending_files = Some((key, rx));
        }
        Ok(None)
    }

    /// The music chunks covering global samples lo..hi (None: not all ready).
    fn music_range(
        &mut self,
        r: &mut Renderer,
        lo: usize,
        hi: usize,
        mode: &mut Mode,
    ) -> Result<Option<Vec<Chunk>>, String> {
        let Some(t) = self.plan.as_ref().and_then(|p| p.music.clone()) else {
            let silence = self
                .music_silence
                .get_or_insert_with(|| Arc::new(vec![0.0; self.chunk_size * 2]));
            return Ok(Some(
                (lo / self.chunk_size..hi.div_ceil(self.chunk_size))
                    .map(|_| silence.clone())
                    .collect(),
            ));
        };
        if self.has_stages(StageOn::Music) {
            return self.range(lo, hi, |s, c| s.staged_chunk(r, c, mode, StageOn::Music));
        }
        self.range(lo, hi, |s, c| s.track_chunk(r, &t, c, mode))
    }

    /// The sfx bus (all shot sounds × their fades) chunks covering lo..hi.
    fn sfx_range(
        &mut self,
        r: &mut Renderer,
        lo: usize,
        hi: usize,
        mode: &mut Mode,
    ) -> Result<Option<Vec<Chunk>>, String> {
        if self.has_stages(StageOn::Sfx) {
            return self.range(lo, hi, |s, c| s.staged_chunk(r, c, mode, StageOn::Sfx));
        }
        self.range(lo, hi, |s, c| s.sfx_chunk(r, c, mode))
    }

    /// The chunks covering lo..hi. Asks for every one (so the missing ones are all
    /// queued) before saying None.
    fn range(
        &mut self,
        lo: usize,
        hi: usize,
        mut chunk: impl FnMut(&mut Self, usize) -> Result<Option<Chunk>, String>,
    ) -> Result<Option<Vec<Chunk>>, String> {
        let mut parts = vec![];
        let mut c = lo / self.chunk_size;
        while c * self.chunk_size < hi {
            parts.push(chunk(self, c)?);
            c += 1;
        }
        Ok(parts.into_iter().collect())
    }

    /// The chunks of each segment (from `circular_segments`), all asked for before
    /// saying None, so the missing ones are all queued together.
    fn segments(
        &mut self,
        segs: &[(usize, usize)],
        mut range: impl FnMut(&mut Self, usize, usize) -> Result<Option<Vec<Chunk>>, String>,
    ) -> Result<Option<Vec<Vec<Chunk>>>, String> {
        let mut parts = vec![];
        for &(a, b) in segs {
            parts.push(range(self, a, b)?);
        }
        Ok(parts.into_iter().collect())
    }

    /// The samples of every segment, one after the other.
    fn splice_segments(&self, segs: &[(usize, usize)], parts: &[Vec<Chunk>]) -> Vec<f32> {
        let samples: usize = segs.iter().map(|&(a, b)| b - a).sum();
        let mut out = Vec::with_capacity(samples * 2);
        for (&(a, b), p) in segs.iter().zip(parts) {
            self.append_range(&mut out, p, a, b);
        }
        out
    }

    /// Append samples lo..hi from the cached chunks covering them.
    fn append_range(&self, out: &mut Vec<f32>, parts: &[Chunk], lo: usize, hi: usize) {
        let first = lo / self.chunk_size;
        for (i, d) in parts.iter().enumerate() {
            let c = first + i;
            let a = lo.max(c * self.chunk_size) - c * self.chunk_size;
            let b = hi.min((c + 1) * self.chunk_size) - c * self.chunk_size;
            out.extend_from_slice(&d[a * 2..b * 2]);
        }
    }

    /// One chunk of one track; zero outside the track's window.
    fn track_chunk(
        &mut self,
        r: &mut Renderer,
        t: &TrackDef,
        c: usize,
        mode: &mut Mode,
    ) -> Result<Option<Arc<Vec<f32>>>, String> {
        let p = self.plan.as_ref().unwrap();
        let (sr, total) = (p.sr, p.total);
        let lo = c * self.chunk_size;
        let n = ((c + 1) * self.chunk_size).min(total).saturating_sub(lo);
        let a = lo.max(t.first);
        let b = (lo + n).min(t.first + t.count);
        // A cached chunk made when the soundtrack had another length (a track's key
        // doesn't change with it) has the wrong size for the last chunk.
        if self
            .chunks
            .get(&(t.key, c))
            .is_some_and(|d| d.len() != n * 2)
        {
            self.chunks.remove(&(t.key, c));
        }
        if a >= b {
            if let Some(d) = self.chunks.get(&(t.key, c)) {
                return Ok(Some(d.clone()));
            }
            let d = Arc::new(vec![0f32; n * 2]);
            self.chunks.insert((t.key, c), d.clone());
            return Ok(Some(d));
        }
        self.block(r, (t.key, c), mode, |r| {
            let tk = r.submit_audio(t.prog, a, b - a, sr, t.shot, None)?;
            Ok(InFlight::new(tk, t.name.clone(), Place::Track { lo, n, a }))
        })
    }

    fn sfx_chunk(
        &mut self,
        r: &mut Renderer,
        c: usize,
        mode: &mut Mode,
    ) -> Result<Option<Arc<Vec<f32>>>, String> {
        let p = self.plan.as_ref().unwrap();
        if let Some(d) = self.chunks.get(&(p.sfx_key, c)) {
            return Ok(Some(d.clone()));
        }
        let (sr, total, sfx_key) = (p.sr, p.total, p.sfx_key);
        let lo = c * self.chunk_size;
        let n = ((c + 1) * self.chunk_size).min(total).saturating_sub(lo);
        let shots = p.shots.clone();
        // Ask for every shot's block first, so they're all queued together.
        let mut parts = vec![];
        for (i, t) in shots {
            if lo + n <= t.first || lo >= t.first + t.count {
                continue;
            }
            let d = if self.has_stages(StageOn::Shot(i)) {
                self.staged_chunk(r, c, mode, StageOn::Shot(i))?
            } else {
                self.track_chunk(r, &t, c, mode)?
            };
            parts.push((i, d));
        }
        if parts.iter().any(|(_, d)| d.is_none()) {
            return Ok(None);
        }
        let mut out = vec![0f32; n * 2];
        let m = &self.plan.as_ref().unwrap().movie;
        for (i, d) in parts {
            let d = d.unwrap();
            for k in 0..n {
                let g = m.sound_gain(i, (lo + k) as f32 / sr as f32);
                if g != 0.0 {
                    out[k * 2] += d[k * 2] * g;
                    out[k * 2 + 1] += d[k * 2 + 1] * g;
                }
            }
        }
        let d = Arc::new(out);
        self.chunks.insert((sfx_key, c), d.clone());
        Ok(Some(d))
    }

    /// Drop cached chunks outside `keep` (chunk indices), plus any from old versions.
    pub fn evict(&mut self, keep: std::ops::Range<usize>) {
        self.evict_where(|c| keep.contains(&c));
    }

    /// Drop cached chunks `keep` says no to, plus any from old versions.
    pub fn evict_where(&mut self, keep: impl Fn(usize) -> bool) {
        self.chunks.retain(|(_, c), _| keep(*c));
        self.forget_stale();
    }

    fn forget_stale(&mut self) {
        let live = self.live_keys();
        self.chunks.retain(|(k, _), _| live.contains(k));
    }

    /// Cache keys of the current version.
    fn live_keys(&self) -> HashSet<u64> {
        let Some(p) = &self.plan else {
            return HashSet::new();
        };
        let mut live: HashSet<u64> = [p.out_key, p.pre_key, p.sfx_key].into();
        live.extend(p.stages.values().map(|c| c.out_key));
        live.extend(p.files.iter().map(|f| f.key));
        live.extend(p.music.iter().chain(p.mix.iter()).map(|t| t.key));
        live.extend(p.shots.iter().map(|(_, t)| t.key));
        live
    }

    /// Synthesise the whole soundtrack chunk by chunk, handing each to `sink`.
    /// Memory stays bounded: chunks behind the mix's lookback are dropped as it goes.
    pub fn render_all(
        &mut self,
        r: &mut Renderer,
        mut sink: impl FnMut(&[f32]),
    ) -> Result<(), String> {
        let n = self.total_chunks();
        let back = self
            .plan
            .as_ref()
            .map_or(0, |p| p.lookback.div_ceil(self.chunk_size) + 1);
        for c in 0..n {
            let d = self.chunk(r, c)?;
            sink(&d);
            self.evict(c.saturating_sub(back)..n);
        }
        Ok(())
    }
}

/// The film's placed `[audio]` files as the files bus (#199), or None.
fn files_bus(
    m: &Movie,
    sr: u32,
    total: usize,
    wrap: bool,
) -> Result<Option<FilesBus>, Vec<ShaderError>> {
    let mut tracks = vec![];
    for a in m.audio.iter().filter(|a| a.at.is_some()) {
        let Some(source) = a.stream.clone() else {
            return Err(vec![ShaderError {
                what: format!("[audio] {}", a.name),
                messages: vec!["the streamed file wasn't loaded".into()],
            }]);
        };
        tracks.push(PlacedFile {
            source,
            first: placed_start(a.at.unwrap(), sr, total, wrap),
            gain: a.gain,
        });
    }
    Ok((!tracks.is_empty()).then(|| {
        let parts: Vec<_> = tracks
            .iter()
            .map(|a| (a.source.identity(), a.first, a.gain.to_bits()))
            .collect();
        FilesBus {
            tracks: Arc::new(tracks),
            key: hash(&format!("files {sr} {total} {wrap} {parts:?}")),
        }
    }))
}

/// Global samples lo..hi as pieces within one soundtrack of `total` samples: sample x
/// is sample x mod total. Without wrapping (0 <= lo <= hi <= total) it's lo..hi itself.
fn circular_segments(lo: i64, hi: i64, total: usize) -> Vec<(usize, usize)> {
    let total = total.max(1) as i64;
    let mut v = vec![];
    let mut x = lo;
    while x < hi {
        let base = x.div_euclid(total) * total;
        let end = hi.min(base + total);
        v.push(((x - base) as usize, (end - base) as usize));
        x = end;
    }
    v
}

/// `[audio]` at the soundtrack rate must fit `MAX_FRAMES` too: an 8 kHz file is six
/// times larger at 48 kHz than when it was checked at load.
fn too_many_frames(frames: usize, sr: u32) -> Option<String> {
    (frames > crate::audiofile::MAX_FRAMES).then(|| {
        format!(
            "{frames} sample frames in all at {sr} Hz, more than the {} limit; shorten or \
             split the files",
            crate::audiofile::MAX_FRAMES
        )
    })
}

fn rel(p: &Path, root: &Path) -> String {
    p.strip_prefix(root)
        .unwrap_or(p)
        .to_string_lossy()
        .replace('\\', "/")
}

fn hash(s: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    s.hash(&mut h);
    h.finish()
}

/// The sound stages on one place (#200), as one soundtrack version runs them.
///
/// Positions are *virtual* samples: the real sample x itself, or in a loop film
/// `total + x`, after one cold period (−1) of pre-roll, like `loop = "warm"` buffers.
/// Blocks of `stage::BLOCK` frames start at 0 and restart at every reset point and at
/// the seam, so chunk size, streaming and seeks never move a block boundary.
struct StageChain {
    stages: Vec<StagePlan>,
    /// The global sample at virtual sample 0 (a shot's first sound sample; else 0).
    origin: usize,
    /// The stage's time (seconds) at virtual sample 0: a shot's sound `time` there
    /// (−lead); 0 for a place. Parameters and resets are in this time.
    t0: f64,
    /// Block grid restarts, sorted: 0, every stage's resets, the seam, the end of the
    /// input and the end of the fold (`latency` past it).
    grid: Vec<u64>,
    /// Virtual samples of input: the span (two periods in a loop film). Past it the
    /// input is silence, or the next period in a loop film.
    len: u64,
    /// The stages' latency in all (`sg_latency_frames`, summed): the fold runs this far
    /// ahead, so output at v is the fold's at v + latency, in step with its input.
    latency: u64,
    /// The stages' tail promise (`sg_tail_seconds`) in all, frames, if every stage makes
    /// one: started from `init` at a block, the fold's output is exact this far on.
    tail: Option<u64>,
    /// A loop film's period (the seam is at virtual `total`).
    wrap: Option<u64>,
    sr: u32,
    on: StageOn,
    /// The cache key of the output: from the input, modules, parameters, resets and
    /// side-chains.
    out_key: u64,
    /// The side-chains the stages read, each once: (bus, delay), the delay being the
    /// latency of the stages before the reader, so the bus reaches it in step with the
    /// (delayed) input.
    sides: Vec<(StageOn, u64)>,
}

struct StagePlan {
    loaded: Arc<crate::movie::LoadedStage>,
    /// (index for `setParamValue`, value over film time).
    params: Vec<(i32, crate::anim::Anim)>,
    /// Where this stage restarts from its `init` state (virtual samples, sorted).
    resets: Vec<u64>,
    /// Its side-chain: an index into `StageChain::sides`.
    side: Option<usize>,
    /// The latency of the stages before it: its input at fold position v is the place's
    /// input at v − delay, so its parameters and resets are taken at that time.
    delay: u64,
}

/// What a chain folds over: `len` virtual samples from global sample `origin` (a loop
/// film's places: `wrap`, two periods), in a time that is `t0` at its start.
#[derive(Clone, Copy)]
struct Span {
    len: usize,
    wrap: bool,
    origin: usize,
    t0: f64,
}

/// The most samples one worker job folds (about 0.7 s at 48 kHz): a long catch-up goes
/// in several jobs, never one input buffer the length of the film.
const STAGE_JOB_SAMPLES: u64 = 32768;

/// A staged chunk being made: chunk `c` of the place's output `out_key`, its window
/// (`a..b` of `lo..hi` holds the fold's output) and the fold's span for it.
struct Job {
    c: usize,
    out_key: u64,
    window: (usize, usize, usize, usize),
    lo_v: u64,
    hi_v: u64,
}

/// A fold out on a worker, and what comes back: the fold, and the job's output (None:
/// the job stopped short of `hi_v`, so the next pass goes on).
struct Away {
    job: Job,
    label: String,
    rx: mpsc::Receiver<JobDone>,
}

/// A worker job's answer: the fold, and its output for the chunk (None: stopped short).
type JobDone = (Fold, Result<Option<Vec<f32>>, String>);

/// Checkpoint the fold at the first block boundary at or after each multiple of this.
const STAGE_CHECKPOINT_EVERY: u64 = 32768;

/// RAM for stage checkpoints; beyond it, far ones are thinned out.
const STAGE_CHECKPOINT_BUDGET: usize = 128 << 20;

impl StageChain {
    /// The stages on `on`, in file order, over `span`. `raw_key` names a bus as it is
    /// (for side-chains).
    fn new(
        m: &Movie,
        sr: u32,
        span: Span,
        on: StageOn,
        input_key: u64,
        raw_key: &dyn Fn(StageOn) -> u64,
    ) -> Result<StageChain, String> {
        let Span {
            len: total,
            wrap,
            origin,
            t0,
        } = span;
        let total = total as u64;
        let end = if wrap { 2 * total } else { total };
        let at = |t: f64| ((t - t0) * f64::from(sr)).round().max(0.0) as u64;
        let mut stages = vec![];
        let mut grid = vec![0, end];
        let mut key = format!("{sr} {total} {wrap} {origin} {t0}");
        let mut sides = vec![];
        let mut latency = 0u64;
        let mut tail = Some(0u64);
        for s in m.stages.iter().filter(|s| s.on == on) {
            let loaded = s
                .loaded
                .clone()
                .ok_or_else(|| format!("{}: the module wasn't loaded", s.id))?;
            let delay = latency;
            latency += u64::from(
                loaded
                    .module
                    .latency(sr)
                    .map_err(|e| format!("{}: {e:#}", s.id))?,
            );
            let t = loaded
                .module
                .tail(sr)
                .map_err(|e| format!("{}: {e:#}", s.id))?;
            tail = tail.zip(t).map(|(a, b)| a + b);
            let meta = &loaded.module.meta;
            let mut params = vec![];
            for (name, a) in &s.params {
                let p = meta
                    .param(name)
                    .ok_or_else(|| format!("{}: no parameter {name}", s.id))?;
                params.push((p.index, a.clone()));
            }
            // In fold positions: the input at reset time reaches this stage `delay` later.
            let mut resets = vec![0];
            for &t in &s.resets {
                let x = at(t);
                if x < total {
                    resets.push(x + delay);
                    if wrap {
                        resets.push(total + x + delay);
                    }
                }
            }
            resets.sort();
            resets.dedup();
            grid.extend(&resets);
            let side = s.sidechain.map(|b| {
                key += &format!(" side {} {}", b.name(), raw_key(b));
                match sides.iter().position(|&x| x == (b, delay)) {
                    Some(i) => i,
                    None => {
                        sides.push((b, delay));
                        sides.len() - 1
                    }
                }
            });
            key += &format!(" {} {:?} {resets:?}", loaded.hash, s.params);
            stages.push(StagePlan {
                loaded,
                params,
                resets,
                side,
                delay,
            });
        }
        if wrap {
            grid.push(total);
        }
        grid.push(end + latency);
        grid.sort();
        grid.dedup();
        Ok(StageChain {
            stages,
            origin,
            t0,
            grid,
            len: end,
            latency,
            tail,
            wrap: wrap.then_some(total),
            sr,
            on,
            out_key: hash(&format!("stages {} {input_key} {key}", on.name())),
            sides,
        })
    }

    /// The end of the block that starts at `v`.
    fn block_end(&self, v: u64) -> u64 {
        let i = self.grid.partition_point(|&g| g <= v);
        let (start, next) = (self.grid[i - 1], self.grid[i]);
        let e = start + ((v - start) / crate::stage::BLOCK as u64 + 1) * crate::stage::BLOCK as u64;
        e.min(next)
    }

    /// The start of the block that holds `v`.
    fn block_start(&self, v: u64) -> u64 {
        let i = self.grid.partition_point(|&g| g <= v);
        let start = self.grid[i - 1];
        start + (v - start) / crate::stage::BLOCK as u64 * crate::stage::BLOCK as u64
    }

    /// The real sample at virtual sample `v`.
    fn real(&self, v: u64) -> u64 {
        self.wrap.map_or(v, |t| v % t)
    }

    /// The end of the fold: the input's, plus the latency.
    fn end(&self) -> u64 {
        *self.grid.last().unwrap()
    }
}

/// The state of the stages on one place: the canonical fold over blocks from the start
/// (#200). Output at a sample is a pure function of the film and that sample, whatever
/// path got here.
struct Fold {
    /// The `out_key` this fold makes.
    key: u64,
    /// A loop film's seam (`StageChain::wrap`): its checkpoint is thinned out last.
    seam: Option<u64>,
    inst: Vec<crate::stage::Instance>,
    /// The state is after every block before `at`.
    at: u64,
    /// Output of the blocks just before `at`: samples `carry_start..at`, interleaved.
    carry: Vec<f32>,
    carry_start: u64,
    /// States at block boundaries; the seam's is never thinned out.
    checkpoints: std::collections::BTreeMap<u64, Vec<crate::stage::Snapshot>>,
    checkpoint_bytes: usize,
    /// The most bytes checkpoints may take.
    budget: usize,
    /// Times the fold went back (restored a checkpoint or started over): seeks only.
    restarts: usize,
    /// Seeks that started from `init` a tail before the target (`sg_tail_seconds`).
    cold_starts: usize,
    /// After such a start the state is exact only from here: no checkpoint before it.
    exact_from: u64,
    /// Blocks run so far (each through every stage).
    blocks: usize,
    /// False after a block failed: some stages may have stepped and others not, so the
    /// next run starts from a checkpoint (or the start), never from here.
    valid: bool,
    input: Vec<f32>,
    output: Vec<f32>,
    /// The block's side-chain inputs, by `StageChain::sides`.
    sides: Vec<Vec<f32>>,
}

impl Fold {
    fn new(chain: &StageChain, sr: u32, budget: usize) -> Result<Fold, String> {
        let mut inst = vec![];
        for s in &chain.stages {
            inst.push(
                crate::stage::Instance::new(&s.loaded.module, sr).map_err(|e| format!("{e:#}"))?,
            );
        }
        Ok(Fold {
            key: chain.out_key,
            seam: chain.wrap,
            inst,
            at: 0,
            carry: vec![],
            carry_start: 0,
            checkpoints: Default::default(),
            checkpoint_bytes: 0,
            budget,
            restarts: 0,
            cold_starts: 0,
            exact_from: 0,
            blocks: 0,
            valid: true,
            input: vec![],
            output: vec![],
            sides: vec![vec![]; chain.sides.len()],
        })
    }

    /// Move to the best starting point for output from `lo`: here if the fold can go on
    /// from where it is, else the nearest checkpoint at or before `lo`, else the start.
    /// Where `seek(chain, lo)` leaves the fold to step from, without moving it.
    fn seek_from(&self, chain: &StageChain, lo: u64) -> u64 {
        let usable = self.valid && lo >= self.exact_from;
        if usable && self.carry_start <= lo && lo <= self.at {
            return self.at;
        }
        let from = self
            .checkpoints
            .range(..=lo)
            .next_back()
            .map_or(0, |(k, _)| *k);
        let cold = chain
            .tail
            .and_then(|t| lo.checked_sub(t))
            .map(|x| chain.block_start(x))
            .filter(|&c| c > from && !(usable && self.at <= lo && self.at >= c));
        match cold {
            Some(c) => c,
            None if usable && self.at <= lo && self.at >= from => self.at,
            None => from,
        }
    }

    /// A worker job: seek for `lo_v`, then step blocks over `input` (and `sides`), the
    /// input for `start..end` (`start` = `seek_from`). True once output reaches `hi_v`.
    #[allow(clippy::too_many_arguments)]
    fn run_job(
        &mut self,
        chain: &StageChain,
        lo_v: u64,
        hi_v: u64,
        start: u64,
        end: u64,
        input: &[f32],
        sides: &[Vec<f32>],
    ) -> Result<bool, String> {
        self.seek(chain, lo_v)?;
        if self.at != start {
            return Err(format!(
                "the stage worker's fold started at {}, not {start}",
                self.at
            ));
        }
        while self.at < hi_v && self.at < end {
            let e = chain.block_end(self.at).min(chain.end());
            let (x, y) = (((self.at - start) * 2) as usize, ((e - start) * 2) as usize);
            self.input.clear();
            self.input.extend_from_slice(&input[x..y]);
            for (dst, src) in self.sides.iter_mut().zip(sides) {
                dst.clear();
                dst.extend_from_slice(&src[x..y]);
            }
            self.step(chain)?;
            if self.carry_start < lo_v {
                let drop = ((lo_v.min(self.at) - self.carry_start) * 2) as usize;
                self.carry.drain(..drop);
                self.carry_start = lo_v.min(self.at);
            }
        }
        Ok(self.at >= hi_v)
    }

    /// The output for `lo_v..hi_v` (the fold is at or past `hi_v`), dropped from the carry.
    fn take(&mut self, lo_v: u64, hi_v: u64) -> Vec<f32> {
        let x = ((lo_v - self.carry_start) * 2) as usize;
        let y = ((hi_v - self.carry_start) * 2) as usize;
        let d = self.carry[x..y].to_vec();
        self.carry.drain(..y);
        self.carry_start = hi_v;
        d
    }

    fn seek(&mut self, chain: &StageChain, lo: u64) -> Result<(), String> {
        // After a cold start the state is exact only from `exact_from`: before it, the
        // fold as it is can't serve (a backward seek during the warm-up).
        let usable = self.valid && lo >= self.exact_from;
        if usable && self.carry_start <= lo && lo <= self.at {
            return Ok(());
        }
        let cp = self.checkpoints.range(..=lo).next_back().map(|(k, _)| *k);
        let from = cp.unwrap_or(0);
        // With every stage's tail promise, `init` at the block a tail back is exact
        // from lo on: better than a checkpoint or going on from further back.
        let cold = chain
            .tail
            .and_then(|t| lo.checked_sub(t))
            .map(|x| chain.block_start(x))
            .filter(|&c| c > from && !(usable && self.at <= lo && self.at >= c));
        if let Some(c) = cold {
            self.restarts += 1;
            self.cold_starts += 1;
            for i in &mut self.inst {
                i.reset();
            }
            self.at = c;
            self.exact_from = lo;
            self.carry.clear();
            self.carry_start = c;
            self.valid = true;
            return Ok(());
        }
        if usable && self.at <= lo && self.at >= from {
            self.carry.clear();
            self.carry_start = self.at;
            return Ok(());
        }
        self.restarts += 1;
        self.exact_from = 0;
        // Without a checkpoint the fold starts over: block 0 resets every stage.
        if let Some(k) = cp {
            for (i, s) in self.inst.iter_mut().zip(&self.checkpoints[&k]) {
                i.restore(s).map_err(|e| format!("{e:#}"))?;
            }
        }
        self.at = from;
        self.carry.clear();
        self.carry_start = from;
        self.valid = true;
        Ok(())
    }

    /// Run the block starting at `at` on `self.input` (its samples), append the output.
    fn step(&mut self, chain: &StageChain) -> Result<(), String> {
        let v = self.at;
        let n = self.input.len() / 2;
        for (inst, s) in self.inst.iter_mut().zip(&chain.stages) {
            if s.resets.binary_search(&v).is_ok() {
                inst.reset();
            }
            // Its input's time: `delay` before the fold's (before virtual 0, earlier
            // still; a loop film's the period before).
            let u = v as i64 - s.delay as i64;
            let real = match chain.wrap {
                Some(p) => u.rem_euclid(p as i64),
                None => u,
            };
            let t = real as f64 / f64::from(chain.sr) + chain.t0;
            for (index, a) in &s.params {
                inst.set_param(*index, a.eval(t as f32)[0])
                    .map_err(|e| format!("{e:#}"))?;
            }
        }
        self.output.resize(n * 2, 0.0);
        let mut first = true;
        for (inst, s) in self.inst.iter_mut().zip(&chain.stages) {
            if !first {
                std::mem::swap(&mut self.input, &mut self.output);
            }
            first = false;
            let side = s.side.map(|i| &self.sides[i][..]);
            inst.process_side(&self.input, side, &mut self.output)
                .map_err(|e| format!("{e:#}"))?;
        }
        self.carry.extend_from_slice(&self.output);
        self.blocks += 1;
        self.at = v + n as u64;
        let boundary = v / STAGE_CHECKPOINT_EVERY != self.at / STAGE_CHECKPOINT_EVERY;
        if (boundary || Some(self.at) == chain.wrap)
            && self.at >= self.exact_from
            && !self.checkpoints.contains_key(&self.at)
        {
            // Sized before copying: a checkpoint that can't fit (with the seam's) is
            // skipped; a seek then runs from an earlier one, still exact.
            let need = self.inst.iter().map(|i| i.state_bytes()).sum();
            if self.make_room(need) {
                let snaps: Vec<_> = self.inst.iter_mut().map(|i| i.snapshot()).collect();
                self.checkpoint_bytes += need;
                self.checkpoints.insert(self.at, snaps);
            }
        }
        Ok(())
    }

    /// Make room for a checkpoint of `need` bytes under the budget: drop the one far
    /// from the fold whose position is least round (distance / 2^trailing zeros of its
    /// interval number), never the seam. False if it can't fit even so.
    fn make_room(&mut self, need: usize) -> bool {
        while self.checkpoint_bytes + need > self.budget {
            let at = self.at;
            let victim = self
                .checkpoints
                .keys()
                .filter(|&&k| Some(k) != self.seam)
                .max_by_key(|&&k| {
                    let n = (k / STAGE_CHECKPOINT_EVERY).max(1);
                    (k.abs_diff(at) >> n.trailing_zeros().min(40), k)
                })
                .copied();
            let Some(k) = victim else { return false };
            let s = self.checkpoints.remove(&k).unwrap();
            self.checkpoint_bytes -= s.iter().map(|s| s.bytes()).sum::<usize>();
        }
        true
    }

    /// A new budget (a smaller share when another place gains stages): checkpoints
    /// over it go now, the seam's too if it alone doesn't fit (seeks stay exact, from
    /// an earlier checkpoint or the start).
    fn set_budget(&mut self, budget: usize) {
        self.budget = budget;
        if !self.make_room(0) {
            self.checkpoints.clear();
            self.checkpoint_bytes = 0;
        }
    }
}

impl Soundtrack {
    /// Chunk `c` of a place through its stages (#200): the fold runs over the place's
    /// raw chunks (a bus as it is, or the mix output under `pre_key`) block by block.
    /// The master's comes out finished (volume, clamp). In streaming mode it keeps
    /// whatever it has done and says None when an input isn't ready or the deadline
    /// passes.
    fn staged_chunk(
        &mut self,
        r: &mut Renderer,
        c: usize,
        mode: &mut Mode,
        on: StageOn,
    ) -> Result<Option<Arc<Vec<f32>>>, String> {
        let p = self.plan.as_ref().ok_or("no soundtrack")?;
        let chain = p.stages.get(&on).cloned().ok_or("no stages there")?;
        let (out_key, total) = (chain.out_key, p.total);
        let label = match on {
            StageOn::Shot(i) => format!("shot \"{}\"", p.movie.shots[i].id),
            o => o.name().to_string(),
        };
        if let Some(d) = self.chunks.get(&(out_key, c)) {
            return Ok(Some(d.clone()));
        }
        let lo = c * self.chunk_size;
        let hi = ((c + 1) * self.chunk_size).min(total);
        if lo >= hi {
            return Ok(Some(Arc::new(vec![])));
        }
        // A shot's stages cover its sound's window (zero around it, like its track).
        let (a, b) = match on {
            StageOn::Shot(_) => (
                lo.max(chain.origin),
                hi.min(chain.origin + chain.len as usize),
            ),
            _ => (lo, hi),
        };
        if a >= b {
            let d = Arc::new(vec![0.0; (hi - lo) * 2]);
            self.chunks.insert((out_key, c), d.clone());
            return Ok(Some(d));
        }
        let off = chain.wrap.unwrap_or(0) as i64 - chain.origin as i64;
        // The fold's output runs `latency` behind its input: read it that far ahead.
        let (lo_v, hi_v) = (
            (a as i64 + off) as u64 + chain.latency,
            (b as i64 + off) as u64 + chain.latency,
        );
        let job = Job {
            c,
            out_key,
            window: (a, b, lo, hi),
            lo_v,
            hi_v,
        };
        if let Mode::Async { deadline, .. } = *mode {
            return self.staged_async(r, &chain, on, job, mode, deadline, &label);
        }
        // Blocking: a fold out on a worker comes back first.
        if self.away.contains_key(&on) {
            self.collect_folds(Some(on))?;
            if let Some(d) = self.chunks.get(&(out_key, c)) {
                return Ok(Some(d.clone()));
            }
        }
        let mut fold = self.folds.remove(&on).ok_or("no stage fold")?;
        let res = self.run_fold(r, &mut fold, &chain, mode, lo_v, hi_v);
        let out = match res {
            Ok(_) => {
                let d = fold.take(lo_v, hi_v);
                Ok(Some(self.finish_staged(on, &job, d)))
            }
            Err(e) => {
                fold.valid = false;
                Err(format!("[[sound.stage]] on {label}: {e}"))
            }
        };
        self.folds.insert(on, fold);
        out
    }

    /// The chunk of `job` from the fold's output for `lo_v..hi_v`: zero around a shot's
    /// window, finished (volume, clamp) on the master; cached.
    fn finish_staged(&mut self, on: StageOn, job: &Job, d: Vec<f32>) -> Arc<Vec<f32>> {
        let (a, b, lo, hi) = job.window;
        let d = if (a, b) == (lo, hi) {
            d
        } else {
            let mut z = vec![0.0; (hi - lo) * 2];
            z[(a - lo) * 2..(b - lo) * 2].copy_from_slice(&d);
            z
        };
        let volume = self.plan.as_ref().map_or(1.0, |p| p.movie.volume);
        let d = Arc::new(if on == StageOn::Master {
            finish_out(d, volume)
        } else {
            d
        });
        self.chunks.insert((job.out_key, job.c), d.clone());
        d
    }

    /// Streaming: send the fold to a worker for `job` once its input is here (from where
    /// the fold will start, up to the job's end); None until the chunk comes back.
    #[allow(clippy::too_many_arguments)]
    fn staged_async(
        &mut self,
        r: &mut Renderer,
        chain: &Arc<StageChain>,
        on: StageOn,
        job: Job,
        mode: &mut Mode,
        deadline: Instant,
        label: &str,
    ) -> Result<Option<Arc<Vec<f32>>>, String> {
        if self.away.contains_key(&on) {
            // Keep the GPU busy with this chunk's inputs meanwhile.
            self.raw_chunk(r, on, job.c, mode)?;
            for &(b, _) in &chain.sides {
                self.raw_chunk(r, b, job.c, mode)?;
            }
            return Ok(None);
        }
        // Nothing starts after the deadline (a job may restore every stage's memory).
        if Instant::now() > deadline {
            return Ok(None);
        }
        let fold = self.folds.get(&on).ok_or("no stage fold")?;
        let start = fold.seek_from(chain, job.lo_v);
        let cap = self
            .stage_block_limit
            .map_or(STAGE_JOB_SAMPLES, |b| (b * crate::stage::BLOCK) as u64);
        let job_hi = job.hi_v.min(start + cap);
        let mut end = start;
        while end < job_hi {
            end = chain.block_end(end).min(chain.end());
        }
        let mut wants = vec![(chain.on, 0)];
        wants.extend(&chain.sides);
        let mut got = vec![];
        for &(bus, delay) in &wants {
            got.push(self.fold_input(r, chain, bus, start, end, delay, mode)?);
        }
        let Some(mut inputs) = got.into_iter().collect::<Option<Vec<_>>>() else {
            return Ok(None);
        };
        if Instant::now() > deadline {
            return Ok(None);
        }
        let input = inputs.remove(0);
        let mut fold = self.folds.remove(&on).unwrap();
        let worker_chain = chain.clone();
        let (tx, rx) = mpsc::channel();
        let (lo_v, hi_v) = (job.lo_v, job.hi_v);
        let spawned = std::thread::Builder::new()
            .name("shotglass-stages".into())
            .spawn(move || {
                let res = fold
                    .run_job(&worker_chain, lo_v, hi_v, start, end, &input, &inputs)
                    .map(|done| done.then(|| fold.take(lo_v, hi_v)));
                if res.is_err() {
                    fold.valid = false;
                }
                let _ = tx.send((fold, res));
            });
        if let Err(e) = spawned {
            // The fold went with the closure: start over so the next request can retry.
            self.restore_fold(on);
            return Err(format!("starting the sound stage worker: {e}"));
        }
        self.away.insert(
            on,
            Away {
                job,
                label: label.to_string(),
                rx,
            },
        );
        Ok(None)
    }

    /// Take back folds whose worker job finished (`only`: that place's, waiting for it;
    /// else every finished one, never waiting). A fold returns home if its place still
    /// folds to its key and has no newer fold; its chunk is cached if still wanted.
    fn collect_folds(&mut self, only: Option<StageOn>) -> Result<(), String> {
        let places: Vec<StageOn> = match only {
            Some(on) => vec![on],
            None => self.away.keys().copied().collect(),
        };
        let mut first_err = None;
        for on in places {
            let Some(away) = self.away.get(&on) else {
                continue;
            };
            let msg = if only.is_some() {
                away.rx.recv().map_err(|_| ())
            } else {
                match away.rx.try_recv() {
                    Ok(m) => Ok(m),
                    Err(mpsc::TryRecvError::Empty) => continue,
                    Err(mpsc::TryRecvError::Disconnected) => Err(()),
                }
            };
            let away = self.away.remove(&on).unwrap();
            let current = self
                .plan
                .as_ref()
                .and_then(|p| p.stages.get(&on))
                .map(|c| c.out_key);
            // A superseded job's answer (an error included) concerns no current film.
            let live = current == Some(away.job.out_key) && !self.folds.contains_key(&on);
            let Ok((mut fold, res)) = msg else {
                if live {
                    // The fold went with the worker: start over so synthesis can retry.
                    self.restore_fold(on);
                    first_err.get_or_insert(format!(
                        "[[sound.stage]] on {}: the stage worker stopped",
                        away.label
                    ));
                }
                continue;
            };
            let home = live && current == Some(fold.key);
            match res {
                Ok(Some(d)) if home => {
                    self.finish_staged(on, &away.job, d);
                }
                Ok(_) => {}
                Err(e) if home => {
                    first_err.get_or_insert(format!("[[sound.stage]] on {}: {e}", away.label));
                }
                Err(_) => {}
            }
            if home {
                fold.set_budget(self.fold_budget());
                self.folds.insert(on, fold);
            }
        }
        first_err.map_or(Ok(()), Err)
    }

    /// A fresh fold for `on`'s current chain, if it has none (a lost worker's fold).
    fn restore_fold(&mut self, on: StageOn) {
        if self.folds.contains_key(&on) || self.away.contains_key(&on) {
            return;
        }
        let budget = self.fold_budget();
        let Some(p) = self.plan.as_ref() else { return };
        let Some(chain) = p.stages.get(&on) else {
            return;
        };
        if let Ok(f) = Fold::new(chain, p.sr, budget) {
            self.folds.insert(on, f);
        }
    }

    /// Fold until `hi_v` (blocking synthesis; streaming sends the fold to a worker).
    fn run_fold(
        &mut self,
        r: &mut Renderer,
        fold: &mut Fold,
        chain: &StageChain,
        mode: &mut Mode,
        lo_v: u64,
        hi_v: u64,
    ) -> Result<bool, String> {
        fold.seek(chain, lo_v)?;
        while fold.at < hi_v {
            let end = chain.block_end(fold.at).min(chain.end());
            let mut wants = vec![(chain.on, 0)];
            wants.extend(&chain.sides);
            let mut got = vec![];
            for &(bus, delay) in &wants {
                got.push(self.fold_input(r, chain, bus, fold.at, end, delay, mode)?);
            }
            let Some(mut got) = got.into_iter().collect::<Option<Vec<_>>>() else {
                return Ok(false);
            };
            fold.input = got.remove(0);
            for (dst, p) in fold.sides.iter_mut().zip(got) {
                *dst = p;
            }
            fold.step(chain)?;
            self.main_blocks += 1;
            // Output before lo_v is only state.
            if fold.carry_start < lo_v {
                let drop = ((lo_v.min(fold.at) - fold.carry_start) * 2) as usize;
                fold.carry.drain(..drop);
                fold.carry_start = lo_v.min(fold.at);
            }
        }
        Ok(true)
    }

    /// `bus` as the fold reads it for virtual samples `v0..v1`, `delay` samples late:
    /// virtual u = v − delay; before virtual 0 silence, past the input's end silence
    /// (or the next period in a loop film). None = not ready (streaming), every chunk
    /// asked for first.
    #[allow(clippy::too_many_arguments)]
    fn fold_input(
        &mut self,
        r: &mut Renderer,
        chain: &StageChain,
        bus: StageOn,
        v0: u64,
        v1: u64,
        delay: u64,
        mode: &mut Mode,
    ) -> Result<Option<Vec<f32>>, String> {
        // Pieces: Err(n) = n samples of silence, Ok((a, b)) = global samples a..b.
        let mut pieces: Vec<Result<(usize, usize), u64>> = vec![];
        let (mut u, end) = (v0 as i64 - delay as i64, v1 as i64 - delay as i64);
        if u < 0 {
            let n = (-u).min(end - u) as u64;
            pieces.push(Err(n));
            u += n as i64;
        }
        while u < end {
            let x = u as u64;
            let stop = match chain.wrap {
                Some(t) => (x / t + 1) * t,
                None if x < chain.len => chain.len,
                None => {
                    pieces.push(Err(end as u64 - x));
                    break;
                }
            }
            .min(end as u64);
            let a = chain.real(x) as usize + chain.origin;
            pieces.push(Ok((a, a + (stop - x) as usize)));
            u = stop as i64;
        }
        let mut parts = vec![];
        for p in &pieces {
            if let Ok((a, b)) = *p {
                parts.push(self.range(a, b, |s, c| s.raw_chunk(r, bus, c, mode))?);
            }
        }
        let Some(parts) = parts.into_iter().collect::<Option<Vec<_>>>() else {
            return Ok(None);
        };
        let mut out = Vec::with_capacity(((v1 - v0) * 2) as usize);
        let mut parts = parts.iter();
        for p in pieces {
            match p {
                Err(n) => out.resize(out.len() + n as usize * 2, 0.0),
                Ok((a, b)) => self.append_range(&mut out, parts.next().unwrap(), a, b),
            }
        }
        Ok(Some(out))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_limit_is_checked_at_the_soundtrack_rate() {
        let max = crate::audiofile::MAX_FRAMES;
        assert!(too_many_frames(max, 48000).is_none());
        let e = too_many_frames(max + 1, 48000).unwrap();
        assert!(e.contains("48000 Hz"), "{e}");
    }

    /// Two files whose names extend each other (`a`, `a_n`) get distinct uniforms; the
    /// header is valid GLSL 330 and ES 3.00; a film without [audio] gets no header.
    #[test]
    fn audio_header_names_never_collide_and_validate() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        let wav = crate::audiofile::wav_bytes(8000, 1, &[0.25; 16]);
        std::fs::write(d.join("a.wav"), &wav).unwrap();
        std::fs::write(
            d.join("s.glsl"),
            "void mainImage(out vec4 c, in vec2 f) { c = vec4(1.0); }",
        )
        .unwrap();
        std::fs::write(
            d.join("music.glsl"),
            "vec2 mainSound(int samp, float time) {\n  return audio_a(samp) + audio_a_n(samp) * float(audio_a_frames() + audio_a_n_frames());\n}\n",
        )
        .unwrap();
        let toml = "[sound]\nmusic = \"music.glsl\"\n[[shot]]\nid = \"x\"\nscene = \"s.glsl\"\nduration = 1\n";
        std::fs::write(
            d.join("movie.toml"),
            format!("{toml}[audio]\na = \"a.wav\"\na_n = \"a.wav\"\n"),
        )
        .unwrap();
        let m = Movie::load(d).unwrap();
        let h = audio_header(&m);
        for u in [
            "uniform sampler2D sg_audio;",
            "uniform int sg_audiooff_a;",
            "uniform int sg_audiolen_a;",
            "uniform int sg_audiooff_a_n;",
            "uniform int sg_audiolen_a_n;",
        ] {
            assert_eq!(h.matches(u).count(), 1, "{u} in\n{h}");
        }
        // No uniform is declared twice (the old `sg_audio_<name>_n` made a_n's sampler
        // and a's length the same name).
        let decls: Vec<&str> = h
            .lines()
            .filter(|l| l.starts_with("uniform "))
            .map(|l| l.rsplit(' ').next().unwrap())
            .collect();
        let mut uniq = decls.clone();
        uniq.sort();
        uniq.dedup();
        assert_eq!(uniq.len(), decls.len(), "{decls:?}");
        if crate::validate::AVAILABLE {
            for dl in [Dialect::BASELINE, Dialect::WEB] {
                let errors = crate::validate::validate_movie(&m, dl);
                assert!(
                    errors.is_empty(),
                    "{dl}: {}",
                    crate::gfx::join_errors(&errors)
                );
            }
        }
        std::fs::write(d.join("movie.toml"), toml).unwrap();
        assert_eq!(audio_header(&Movie::load(d).unwrap()), "");
    }

    #[test]
    fn loop_placement_reduces_large_offsets_before_narrowing() {
        let at = (1u128 << 100) as f64;
        let rate = 48000;
        let total = 32123;
        let expected = (((1u128 << 100) * u128::from(rate)) % total as u128) as usize;
        assert_eq!(placed_start(at, rate, total, true), expected);
        assert_eq!(placed_start(0.749999, rate, 36000, true), 0);
        assert_eq!(placed_start(0.875, rate, 36000, true), 6000);
        assert_eq!(placed_start(at, rate, total, false), usize::MAX);
    }

    #[test]
    fn circular_segments_wrap_around_the_period() {
        assert_eq!(circular_segments(10, 50, 100), vec![(10, 50)]);
        assert_eq!(circular_segments(0, 100, 100), vec![(0, 100)]);
        assert_eq!(circular_segments(-30, 20, 100), vec![(70, 100), (0, 20)]);
        assert_eq!(circular_segments(90, 130, 100), vec![(90, 100), (0, 30)]);
        // Longer than the period: whole periods in between.
        assert_eq!(
            circular_segments(-150, 120, 100),
            vec![(50, 100), (0, 100), (0, 100), (0, 20)]
        );
        assert!(circular_segments(5, 5, 100).is_empty());
    }
}
