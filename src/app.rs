//! The player window: viewer, timeline, transport controls, live reload, performance.

use crate::audio::{AudioOut, Clock};
use crate::control::{self, Command, Control, Request, Until};
use crate::gfx::{FrameInfo, Renderer, ShaderError};
use crate::movie::{At, Movie};
use crate::sound::Soundtrack;
use eframe::egui::{self, Color32, Key, Modifiers, Pos2, Rect, RichText, Sense, Stroke, Vec2};
use eframe::glow;
use notify::{RecommendedWatcher, RecursiveMode, Watcher};
use serde_json::{Value, json};
use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};
use toodee::TooDeeOps;

/// Seconds of sound synthesised ahead of the playhead while playing.
const SOUND_AHEAD: f32 = 6.0;

/// The control channel's settings for `run` (#146).
#[derive(Default)]
pub struct ControlOptions {
    pub transport: Option<control::Transport>,
    pub script: Option<PathBuf>,
    pub report: Option<PathBuf>,
}

impl ControlOptions {
    fn wanted(&self) -> bool {
        self.transport.is_some() || self.script.is_some() || self.report.is_some()
    }
}

pub fn run(
    path: PathBuf,
    start: f32,
    scale: Option<f32>,
    control: ControlOptions,
) -> anyhow::Result<()> {
    let failed = Arc::new(AtomicBool::new(false));
    let flag = failed.clone();
    // Start the channel before the window opens, so a bad script or an address
    // that can't be bound fails at once. Lines that arrive before the first frame
    // wait in the queue; the repaint hook is set once egui exists.
    let ctx_slot: Arc<std::sync::OnceLock<egui::Context>> = Arc::default();
    let mut control = if control.wanted() {
        let slot = ctx_slot.clone();
        Some(Control::start(
            control.transport,
            control.script.as_deref(),
            control.report,
            move || {
                if let Some(ctx) = slot.get() {
                    ctx.request_repaint();
                }
            },
        )?)
    } else {
        None
    };
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1360.0, 860.0])
            .with_title("shotglass"),
        renderer: eframe::Renderer::Glow,
        ..Default::default()
    };
    eframe::run_native(
        "shotglass",
        options,
        Box::new(move |cc| {
            let mut app = Player::new(cc, path, start, scale).map_err(|e| format!("{e:#}"))?;
            let _ = ctx_slot.set(cc.egui_ctx.clone());
            if let Some(c) = control.take() {
                app.control = Some(c);
                app.control_failed = flag.clone();
            }
            Ok(Box::new(app))
        }),
    )
    .map_err(|e| anyhow::anyhow!("{e}"))?;
    if failed.load(Ordering::Relaxed) {
        anyhow::bail!("control: a command or expectation failed");
    }
    Ok(())
}

/// A control command that takes more than one frame (#146).
enum Op {
    Reload {
        req: Request,
        started: Instant,
    },
    Wait {
        req: Request,
        started: Instant,
        until: Option<Until>,
        frame: Option<u64>,
        /// When a `seconds` wait ends, or a `until` wait times out.
        deadline: Instant,
        reloads: u32,
        /// The clock's loop count when the wait started (a loop film's wrap).
        loops: u64,
    },
    Scrub {
        req: Request,
        started: Instant,
        from: f64,
        to: f64,
        duration: f64,
    },
    Screenshot {
        req: Request,
        started: Instant,
        path: PathBuf,
    },
}

/// Counters `stats` reports since its last `reset` (#146).
const COUNTERS: [&str; 12] = [
    "frames_rendered",
    "drops",
    "stalls",
    "stalls_sound",
    "blocking_texture_loads",
    "blocking_footage_loads",
    "blocking_audio_reads",
    "blocking_catchups",
    "footage_misses",
    "underruns",
    "scrub_preview_frames",
    "scrub_exact_frames",
];

#[derive(Clone, Copy, PartialEq)]
enum ScaleMode {
    Auto,
    Fixed(f32),
}

/// Slow housekeeping in one frame, and where its time went.
#[derive(Clone, Copy)]
struct Stall {
    sound_ms: f32,
    compile_ms: f32,
    sound: crate::sound::StreamStats,
}

impl Stall {
    fn worse(a: Option<Stall>, b: Option<Stall>) -> Option<Stall> {
        match (a, b) {
            (Some(a), Some(b)) => Some(if b.sound_ms + b.compile_ms > a.sound_ms + a.compile_ms {
                b
            } else {
                a
            }),
            (a, b) => a.or(b),
        }
    }
}

/// What a frame did besides drawing the UI, for the frame graph. Sound work runs
/// after a frame's render, so it lands in the next frame's interval, and is
/// recorded there.
#[derive(Clone, Copy, Default)]
struct Marks {
    rendered: bool,
    film_ms: Option<f32>,
    gpu_ms: Option<f32>,
    /// Housekeeping in `pump`: compiles and texture uploads.
    compile_ms: f32,
    /// ... of which texture work (collecting decodes, uploading bands).
    texture_ms: f32,
    sound_ms: f32,
    sound: crate::sound::StreamStats,
}

struct Perf {
    last: Option<Instant>,
    frame_ms: VecDeque<f32>,
    /// What happened in each frame of `frame_ms` (same length, same order).
    marks: VecDeque<Marks>,
    /// Work since the last measured frame, pushed with its frame time.
    pending: Marks,
    gpu_ms: VecDeque<f32>,
    skipped: u64,
    /// Render gaps with slow compile, upload or sound work.
    stalled: u32,
    /// ... of which sound took most of the housekeeping time.
    stalled_sound: u32,
    /// The slowest sound housekeeping among those stalls.
    worst_sound: Option<Stall>,
    /// This frame did slow housekeeping work.
    stall: Option<Stall>,
    last_render: Option<(u64, Instant)>,
    stall_since_render: Option<Stall>,
    /// GPU times since the last scale change (for the scaler).
    gpu_recent: VecDeque<f32>,
    misses: u32,
    cooldown: u32,
    calm: u32,
}

impl Perf {
    fn push(q: &mut VecDeque<f32>, v: f32) {
        if q.len() >= 240 {
            q.pop_front();
        }
        q.push_back(v);
    }
    fn reset_render_timing(&mut self) {
        self.last_render = None;
        self.stall_since_render = None;
    }

    /// Estimated display refresh interval: a low percentile of recent frame times.
    fn vsync_ms(&self) -> f32 {
        if self.frame_ms.len() < 20 {
            return 1000.0 / 60.0;
        }
        let mut v: Vec<f32> = self.frame_ms.iter().copied().collect();
        v.sort_by(f32::total_cmp);
        v[v.len() / 10].clamp(4.0, 34.0)
    }
}

struct LiveReload {
    tx: Sender<()>,
    ctx: egui::Context,
    watcher: Option<RecommendedWatcher>,
    desired: BTreeMap<PathBuf, RecursiveMode>,
    active: BTreeMap<PathBuf, RecursiveMode>,
    warning: Option<String>,
}

impl LiveReload {
    fn new(root: &Path, tx: Sender<()>, ctx: egui::Context) -> Self {
        Self {
            tx,
            ctx,
            watcher: None,
            desired: BTreeMap::from([(Self::absolute(root), RecursiveMode::Recursive)]),
            active: BTreeMap::new(),
            warning: None,
        }
    }

    fn absolute(path: &Path) -> PathBuf {
        // A bare movie.toml has an empty parent, meaning the current directory.
        let path = if path.as_os_str().is_empty() {
            Path::new(".")
        } else {
            path
        };
        std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
    }

    fn follow_movie(&mut self, movie: &Movie) {
        let film = Self::absolute(&movie.root);
        let project = Self::absolute(&movie.project);
        self.desired.clear();
        if project != film {
            // Watch the project manifest and lockfile without following sibling films.
            self.desired.insert(project, RecursiveMode::NonRecursive);
        }
        for library in &movie.libraries {
            let root = Self::absolute(&library.root);
            if !root.starts_with(&film) {
                self.desired.insert(root, RecursiveMode::Recursive);
            }
        }
        self.desired.insert(film, RecursiveMode::Recursive);
    }

    fn sync(&mut self) {
        let warning = self.sync_watches().err();
        if warning != self.warning {
            if let Some(message) = &warning {
                eprintln!("warning: live reload is limited ({message}). Press R to retry.");
            }
            self.warning = warning;
        }
    }

    fn sync_watches(&mut self) -> Result<(), String> {
        if self.watcher.is_none() {
            self.watcher = Some(
                Self::create_watcher(self.tx.clone(), self.ctx.clone())
                    .map_err(|e| format!("couldn't start file watcher: {e}"))?,
            );
        }
        let watcher = self.watcher.as_mut().unwrap();
        self.active.retain(|path, mode| {
            if self.desired.get(path) == Some(mode) {
                true
            } else {
                let _ = watcher.unwatch(path);
                false
            }
        });
        let mut errors = Vec::new();
        for (path, mode) in &self.desired {
            if self.active.contains_key(path) {
                continue;
            }
            match watcher.watch(path, *mode) {
                Ok(()) => {
                    self.active.insert(path.clone(), *mode);
                }
                Err(e) => errors.push(format!("couldn't watch {}: {e}", path.display())),
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors.join("\n"))
        }
    }

    fn create_watcher(tx: Sender<()>, ctx: egui::Context) -> notify::Result<RecommendedWatcher> {
        notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
            if let Ok(ev) = res {
                use notify::EventKind::*;
                let relevant = matches!(ev.kind, Modify(_) | Create(_) | Remove(_))
                    && ev.paths.iter().any(|p| {
                        matches!(
                            p.extension().and_then(|e| e.to_str()),
                            Some(
                                "glsl"
                                    | "toml"
                                    | "lock"
                                    | "frag"
                                    | "inc"
                                    | "h"
                                    | "png"
                                    | "jpg"
                                    | "jpeg"
                                    | "PNG"
                                    | "JPG"
                                    | "JPEG"
                                    | "webm"
                                    | "WEBM"
                                    | "ttf"
                                    | "otf"
                                    | "ttc"
                                    | "TTF"
                                    | "OTF"
                                    | "TTC"
                                    | "txt"
                                    | "srt"
                                    | "vtt"
                                    | "SRT"
                                    | "VTT"
                            )
                        )
                    });
                if relevant {
                    let _ = tx.send(());
                    ctx.request_repaint();
                }
            }
        })
    }
}

/// Only one load may read or decode assets at a time. Further requests coalesce
/// into one fresh load so an older result never replaces a newer edit.
#[derive(Default)]
struct MovieLoader {
    result: Option<Receiver<anyhow::Result<Movie>>>,
    superseded: bool,
    /// Keep weak-cached audio snapshots alive until the replacement load finishes.
    retained: Option<Movie>,
}

enum LoadOutcome {
    Retry,
    Ready(Box<anyhow::Result<Movie>>),
}

impl MovieLoader {
    fn request(&mut self, start: impl FnOnce(Sender<anyhow::Result<Movie>>)) {
        if self.pending() {
            self.superseded = true;
            return;
        }
        let (tx, rx) = channel();
        self.result = Some(rx);
        start(tx);
    }

    fn pending(&self) -> bool {
        self.result.is_some()
    }

    fn poll(&mut self) -> Option<LoadOutcome> {
        let result = match self.result.as_ref()?.try_recv() {
            Ok(result) => result,
            Err(std::sync::mpsc::TryRecvError::Empty) => return None,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                Err(anyhow::anyhow!("movie loader stopped"))
            }
        };
        self.result = None;
        if std::mem::take(&mut self.superseded) {
            if let Ok(movie) = result {
                self.retained = Some(movie);
            }
            return Some(LoadOutcome::Retry);
        }
        self.retained = None;
        Some(LoadOutcome::Ready(Box::new(result)))
    }
}

struct Player {
    path: PathBuf,
    movie: Option<Arc<Movie>>,
    load_error: Option<String>,
    /// Errors assembling sources (missing files): the movie isn't switched.
    shader_errors: Vec<ShaderError>,
    sound_errors: Vec<ShaderError>,
    renderer: Renderer,
    clock: Clock,
    last_synth: String,
    /// The driver reset the GPU (usually a shader that ran for seconds).
    gpu_lost: bool,
    /// When the last frame started (a long gap hints at a driver reset).
    last_ui: Option<Instant>,
    /// Seconds of sound ready ahead of the playhead.
    buffered: f32,
    perf_frame: u64,
    soundtrack: Soundtrack,
    sound_info: String,
    live_reload: LiveReload,
    rx: Receiver<()>,
    reload_at: Option<Instant>,
    loader: MovieLoader,
    reloads: u32,
    status: Option<(String, Instant)>,
    tex: Option<(glow::Texture, egui::TextureId)>,
    rendered_key: Option<(u32, i32, i32, i32, u32, u64, u32)>,
    /// The clock is held while buffers catch up after a seek during playback (#134).
    catchup_paused: bool,
    /// Paused, the background fill is taking buffer checkpoints (#137).
    filling: bool,
    /// The player's checkpoint budget setting in MB (#137; None: the detected one).
    cache_mb: Option<usize>,
    generation: u64,
    scale_mode: ScaleMode,
    auto_scale: f32,
    /// Sub-frame preview (#176): show motion blur and lens sub-frames while playing.
    /// Preview only (like muted layers): export, still and strip use the film's count.
    subframe_preview: bool,
    /// The adaptive cap on sub-frames per frame while playing (#176): a power of two
    /// (64 = the film's count, `MAX_SUBFRAMES`), lowered first when frames go over the
    /// GPU budget, raised last; see `next_subframes`.
    subframe_cap: u32,
    perf: Perf,
    loop_region: Option<(f32, f32)>,
    /// "repeat movie": on by default for `loop = true` films, which then loop
    /// seamlessly (the clock and sound card wrap); other films seek back to 0.
    loop_all: bool,
    /// The film loaded last was a `loop = true` film (to switch `loop_all` on when
    /// a film starts looping).
    loop_film: bool,
    volume: f32,
    muted: bool,
    /// Layers left out of the preview (#72): muted ones, or all but the soloed one.
    /// Export and the CLI never hide anything; the transport warns while any is.
    layer_mute: std::collections::HashSet<String>,
    layer_solo: Option<String>,
    last_input: Instant,
    show_panel: bool,
    scrub_resume: Option<bool>,
    /// The control channel (#146), when `--control`/`--script` is on.
    control: Option<Control>,
    control_failed: Arc<AtomicBool>,
    op: Option<Op>,
    quitting: bool,
    /// Counter values at the last `stats` reset.
    base: [u64; COUNTERS.len()],
    frames_rendered: u64,
    compile_failures: u32,
    scrub_preview_frames: u64,
    scrub_exact_frames: u64,
    /// When the last scrub was released, until an exact frame is up.
    scrub_release: Option<Instant>,
    time_to_exact_ms: Vec<f32>,
    /// GPU and wall frame times while playing, since the last `stats` reset.
    gpu_samples: Vec<f32>,
    frame_samples: Vec<f32>,
    /// (seconds since start, scale) at every auto scale change.
    scale_history: Vec<(f32, f32)>,
    started: Instant,
}

impl Player {
    fn new(
        cc: &eframe::CreationContext<'_>,
        path: PathBuf,
        start: f32,
        scale: Option<f32>,
    ) -> anyhow::Result<Player> {
        let gl = cc
            .gl
            .clone()
            .ok_or_else(|| anyhow::anyhow!("eframe didn't give us an OpenGL context"))?;
        let mut renderer = Renderer::new(gl)?;
        // Buffers (#134) catch up in budgeted slices, so a seek never freezes the UI.
        renderer.set_catchup_slices(true);
        let (audio, sound_info) = match AudioOut::open() {
            Ok(a) => {
                let s = format!("{} | {} Hz", a.device_name, a.sample_rate);
                (Some(a), s)
            }
            Err(e) => (
                None,
                format!("no audio output ({e}); using the system clock"),
            ),
        };
        let mut clock = Clock::new(audio);
        clock.seek(start);

        let (tx, rx) = channel();
        let root = if path.is_dir() {
            path.clone()
        } else {
            path.parent().map(PathBuf::from).unwrap_or_default()
        };
        let mut p = Player {
            path,
            movie: None,
            load_error: None,
            shader_errors: vec![],
            sound_errors: vec![],
            renderer,
            clock,
            last_synth: String::new(),
            gpu_lost: false,
            last_ui: None,
            buffered: 0.0,
            perf_frame: 0,
            soundtrack: Soundtrack::new(),
            sound_info,
            live_reload: LiveReload::new(&root, tx, cc.egui_ctx.clone()),
            rx,
            reload_at: None,
            loader: MovieLoader::default(),
            reloads: 0,
            status: None,
            tex: None,
            rendered_key: None,
            catchup_paused: false,
            filling: false,
            cache_mb: None,
            generation: 0,
            scale_mode: scale.map_or(ScaleMode::Auto, ScaleMode::Fixed),
            auto_scale: 1.0,
            subframe_preview: false,
            subframe_cap: crate::movie::MAX_SUBFRAMES,
            perf: Perf {
                last: None,
                frame_ms: VecDeque::new(),
                marks: VecDeque::new(),
                pending: Marks::default(),
                gpu_ms: VecDeque::new(),
                skipped: 0,
                stalled: 0,
                stalled_sound: 0,
                worst_sound: None,
                stall: None,
                last_render: None,
                stall_since_render: None,
                gpu_recent: VecDeque::new(),
                misses: 0,
                cooldown: 0,
                calm: 0,
            },
            loop_region: None,
            loop_all: false,
            loop_film: false,
            volume: 0.8,
            muted: false,
            layer_mute: Default::default(),
            layer_solo: None,
            last_input: Instant::now(),
            show_panel: true,
            scrub_resume: None,
            control: None,
            control_failed: Arc::default(),
            op: None,
            quitting: false,
            base: [0; COUNTERS.len()],
            frames_rendered: 0,
            compile_failures: 0,
            scrub_preview_frames: 0,
            scrub_exact_frames: 0,
            scrub_release: None,
            time_to_exact_ms: vec![],
            gpu_samples: vec![],
            frame_samples: vec![],
            scale_history: vec![],
            started: Instant::now(),
        };
        p.clock.set_gain(p.volume);
        p.reload(&cc.egui_ctx);
        Ok(p)
    }

    // ------------------------------------------------------------ loading

    fn reload(&mut self, ctx: &egui::Context) {
        let path = self.path.clone();
        let ctx = ctx.clone();
        self.loader.request(move |tx| {
            std::thread::spawn(move || {
                let _ = tx.send(Movie::load(&path));
                ctx.request_repaint();
            });
        });
    }

    fn apply_reload(&mut self, loaded: anyhow::Result<Movie>) {
        if let Ok(m) = &loaded {
            self.live_reload.follow_movie(m);
        }
        self.live_reload.sync();
        let m = match loaded {
            Ok(m) => m,
            Err(e) => {
                self.load_error = Some(format!("{e:#}"));
                self.compile_failures += 1;
                if let Some(c) = &self.control {
                    c.event("compile_failed", json!({ "errors": [format!("{e:#}")] }));
                }
                return;
            }
        };
        self.load_error = None;
        for w in &m.warnings {
            eprintln!("warning: {w}");
        }
        match self.renderer.set_movie(&m) {
            Ok(()) => {
                self.renderer.set_hidden_layers(self.hidden_in(&m));
                self.shader_errors.clear();
                self.sound_errors.clear();
                // Compile what's on screen right now; the rest follows in the background.
                let t = self.clock.time();
                self.renderer.pump(&m, t, false);
                let snd = self.update_sound(&m);
                self.reloads += 1;
                if self.reloads > 1 {
                    let mut msg = "reloaded".to_string();
                    if let Some(s) = snd {
                        msg += &format!(" | {s}");
                    }
                    self.say(msg);
                }
                if let Some(c) = &self.control
                    && self.reloads > 1
                {
                    c.event("reloaded", json!({ "reloads": self.reloads - 1 }));
                }
                let looping = m.loop_frames.is_some();
                if looping != self.loop_film {
                    self.loop_film = looping;
                    self.loop_all = looping;
                }
                self.movie = Some(Arc::new(m));
                self.generation += 1;
                self.perf.reset_render_timing();
                self.sync_loop();
                if let Some((a, b)) = self.loop_region {
                    let d = self.duration();
                    self.loop_region = Some((a.min(d), b.min(d)));
                }
            }
            Err(errors) => {
                self.compile_failures += 1;
                if let Some(c) = &self.control {
                    let e: Vec<String> = errors.iter().map(|e| e.to_string()).collect();
                    c.event("compile_failed", json!({ "errors": e }));
                }
                self.shader_errors = errors;
                self.say("shader error | showing the last working version".into());
            }
        }
    }

    /// Rebuild the soundtrack (cached per track). Returns a note about what was re-synthesized.
    /// Prepare the new soundtrack version. Chunks are synthesised as the playhead
    /// needs them (see `stream_sound`); compatible old chunks can play until then.
    fn update_sound(&mut self, m: &Movie) -> Option<String> {
        if !m.has_sound() {
            self.soundtrack.release(&mut self.renderer);
            self.soundtrack = Soundtrack::new();
            self.clock.clear_chunks();
            return None;
        }
        match self
            .soundtrack
            .set_movie(&mut self.renderer, m, self.clock.sample_rate())
        {
            Ok(()) => None,
            Err(errors) => {
                if self.soundtrack.version().is_none() {
                    self.clock.clear_chunks();
                    self.buffered = 0.0;
                }
                self.sound_errors = errors;
                None
            }
        }
    }

    /// Synthesise sound chunks around the playhead, nearest first, within a small
    /// time budget per frame, and forget chunks far from it. While playing this never
    /// waits for the GPU (see `Soundtrack::stream`).
    fn stream_sound(&mut self) {
        let Some(version) = self.soundtrack.version() else {
            return;
        };
        if !self.clock.has_audio() {
            return;
        }
        let sr = self.clock.sample_rate() as f32;
        let n = self.soundtrack.total_chunks();
        if n == 0 {
            return;
        }
        let t = self.clock.time();
        let c0 = ((t * sr) as usize / self.soundtrack.chunk_size()).min(n - 1);
        let playing = self.clock.playing();
        // A seamless loop: the chunks after the last are the first ones again.
        let looping = self.clock.looping();
        let wrap = |c: usize| if looping { c % n } else { c };
        let chunk = self.soundtrack.chunk_size();
        let per_s = sr / chunk as f32;
        let ahead = if playing {
            (SOUND_AHEAD * per_s).ceil() as usize
        } else {
            1
        };
        let total = self.soundtrack.total_samples();
        // Paused or scrubbing, the chunk under the playhead is made at once (this may
        // wait for the GPU, like a blocking compile). While playing, nothing waits:
        // blocks are queued on the GPU and collected on later frames.
        if !playing && self.clock.chunk_version(c0) != Some(version) {
            match self.soundtrack.chunk(&mut self.renderer, c0) {
                Ok(d) => self.clock.put_chunk(chunk, total, c0, version, d),
                Err(e) => {
                    self.sound_errors = vec![ShaderError {
                        what: "sound".into(),
                        messages: vec![e],
                    }];
                    return;
                }
            }
        }
        let mut wanted: Vec<usize> = if looping {
            (c0..c0 + ahead.min(n - 1) + 1).map(wrap).collect()
        } else {
            (c0..(c0 + ahead + 1).min(n)).collect()
        };
        wanted.retain(|&c| self.clock.chunk_version(c) != Some(version));
        // A block or two per frame; more right after a seek, when the playhead's
        // chunk is missing.
        let blocks = if wanted.first() == Some(&c0) { 4 } else { 2 };
        // Well under the 3 ms that counts as a stall.
        let deadline = Instant::now() + Duration::from_micros(1500);
        match self
            .soundtrack
            .stream(&mut self.renderer, &wanted, blocks, deadline)
        {
            Ok(done) => {
                for (c, d) in done {
                    self.clock.put_chunk(chunk, total, c, version, d);
                }
            }
            Err(e) => {
                self.sound_errors = vec![ShaderError {
                    what: "sound".into(),
                    messages: vec![e],
                }];
            }
        }
        let made = self.soundtrack.take_rendered();
        if !made.is_empty() {
            self.last_synth = made.join(", ");
        }
        let ahead_of_playhead = if looping { c0 + n } else { n };
        self.buffered = (c0..ahead_of_playhead)
            .take_while(|c| self.clock.chunk_version(wrap(*c)) == Some(version))
            .count() as f32
            / per_s;
        if self.perf_frame.is_multiple_of(30) {
            let back = (3.0 * per_s).ceil() as usize;
            let fwd = ahead + (4.0 * per_s).ceil() as usize;
            // Chunks from `back` behind the playhead to `fwd` ahead of it (across the
            // seam of a loop).
            let keep = move |c: usize| {
                if !looping {
                    return c + back >= c0 && c < c0 + fwd;
                }
                let behind = (c0 + n - c) % n;
                let ahead = (c + n - c0) % n;
                behind <= back || ahead < fwd
            };
            self.soundtrack.evict_where(keep);
            self.clock.drop_chunks_where(keep);
        }
    }

    fn say(&mut self, s: String) {
        self.status = Some((s, Instant::now()));
    }

    fn duration(&self) -> f32 {
        self.movie.as_ref().map_or(0.0, |m| m.duration)
    }

    fn fps(&self) -> f32 {
        self.movie.as_ref().map_or(30.0, |m| m.fps)
    }

    // ------------------------------------------------------------ transport

    fn seek(&mut self, t: f32) {
        self.seek_precise(f64::from(t));
    }

    fn seek_precise(&mut self, t: f64) {
        self.clock
            .seek_precise(t.clamp(0.0, f64::from(self.duration())));
        self.perf.reset_render_timing();
        self.last_input = Instant::now();
    }

    fn step(&mut self, frames: i64) {
        self.clock.pause();
        self.catchup_paused = false;
        if let Some(m) = &self.movie {
            let index = m.frame_at_precise(self.clock.time_precise());
            let next = index
                .saturating_add_signed(frames)
                .min(m.frame_count().saturating_sub(1));
            self.seek_precise(m.frame_time_precise(next));
        }
    }

    fn shot_starts(&self) -> Vec<f32> {
        self.movie
            .as_ref()
            .map_or(vec![], |m| m.shots.iter().map(|s| s.start).collect())
    }

    fn jump_shot(&mut self, dir: i32) {
        let t = self.clock.time();
        let mut starts = self.shot_starts();
        starts.push(self.duration());
        let target = if dir < 0 {
            starts
                .iter()
                .rev()
                .find(|&&s| s < t - 0.25)
                .copied()
                .unwrap_or(0.0)
        } else {
            starts
                .iter()
                .find(|&&s| s > t + 0.001)
                .copied()
                .unwrap_or(self.duration())
        };
        self.seek(target);
    }

    fn jump_transition(&mut self, dir: i32) {
        let Some(m) = &self.movie else { return };
        let t = self.clock.time();
        let pre: Vec<f32> = m
            .shots
            .iter()
            .filter(|s| s.transition_in.is_some())
            .map(|s| (s.start - 0.5).max(0.0))
            .collect();
        let target = if dir < 0 {
            pre.iter().rev().find(|&&s| s < t - 0.25).copied()
        } else {
            pre.iter().find(|&&s| s > t + 0.001).copied()
        };
        if let Some(t) = target {
            self.seek(t);
        }
    }

    fn toggle_loop(&mut self) {
        if self.loop_region.is_some() {
            self.loop_region = None;
            self.say("loop off".into());
        } else if let Some(m) = &self.movie {
            let r = m.region_at(self.clock.time());
            self.loop_region = Some(r);
            self.say(format!("looping {:.2}s – {:.2}s", r.0, r.1));
        }
    }

    fn handle_keys(&mut self, ctx: &egui::Context) {
        let k = |m: Modifiers, key: Key| ctx.input_mut(|i| i.consume_key(m, key));
        let none = Modifiers::NONE;
        let shift = Modifiers::SHIFT;
        if k(none, Key::Space) {
            self.toggle_play();
        }
        if k(shift, Key::ArrowLeft) {
            let t = self.clock.time() - 1.0;
            self.seek(t);
        }
        if k(shift, Key::ArrowRight) {
            let t = self.clock.time() + 1.0;
            self.seek(t);
        }
        if k(none, Key::ArrowLeft) {
            self.step(-1);
        }
        if k(none, Key::ArrowRight) {
            self.step(1);
        }
        if k(none, Key::Home) {
            self.seek(0.0);
        }
        if k(none, Key::End) {
            let d = self.duration();
            self.seek(d);
        }
        if k(none, Key::OpenBracket) || k(none, Key::PageUp) {
            self.jump_shot(-1);
        }
        if k(none, Key::CloseBracket) || k(none, Key::PageDown) {
            self.jump_shot(1);
        }
        if k(none, Key::Comma) {
            self.jump_transition(-1);
        }
        if k(none, Key::Period) {
            self.jump_transition(1);
        }
        if k(none, Key::L) {
            self.toggle_loop();
        }
        if k(none, Key::M) {
            self.muted = !self.muted;
            self.clock
                .set_gain(if self.muted { 0.0 } else { self.volume });
        }
        if k(none, Key::H) || k(none, Key::Tab) {
            self.show_panel = !self.show_panel;
        }
        if k(none, Key::R) {
            self.reload(ctx);
        }
        if k(none, Key::B) {
            self.subframe_preview = !self.subframe_preview;
            self.rendered_key = None;
        }
        if k(none, Key::Q) {
            self.scale_mode = match self.scale_mode {
                ScaleMode::Auto => ScaleMode::Fixed(1.0),
                ScaleMode::Fixed(s) if s > 0.9 => ScaleMode::Fixed(0.5),
                _ => ScaleMode::Auto,
            };
        }
        for (key, rate) in [(Key::Num1, 0.25), (Key::Num2, 0.5), (Key::Num3, 1.0)] {
            if k(none, key) {
                self.clock.set_rate(rate);
                self.say(format!("speed {rate}x"));
            }
        }
    }

    fn toggle_play(&mut self) {
        let was_catching_up = std::mem::replace(&mut self.catchup_paused, false);
        if playback_state(self.clock.playing(), was_catching_up) {
            // Held for a buffer catch-up (#134) counts as playing: pause stays paused.
            self.clock.pause();
        } else {
            if self.clock.time() >= self.duration() - 1e-3 {
                self.clock.seek(self.loop_region.map_or(0.0, |r| r.0));
            }
            self.resume_playback();
        }
        self.last_input = Instant::now();
    }

    fn resume_playback(&mut self) {
        self.catchup_paused = false;
        let previous_rate = self.clock.sample_rate();
        match self.clock.reconnect_audio() {
            Ok(Some(a)) => {
                self.sound_info = format!("{} | {} Hz", a.device_name, a.sample_rate);
                eprintln!("audio: reopened output ({})", self.sound_info);
                self.clock
                    .set_gain(if self.muted { 0.0 } else { self.volume });
                self.clock.set_loop(self.desired_loop_samples());
                if self.clock.sample_rate() != previous_rate
                    && let Some(m) = self.movie.clone()
                {
                    self.update_sound(&m);
                }
            }
            Ok(None) => {}
            Err(e) => {
                eprintln!("audio: could not reopen output: {e}");
                self.sound_info = format!("no audio output ({e}); using the system clock");
            }
        }
        self.clock.play();
    }

    // ------------------------------------------------------------ frame logic

    /// Loop the clock (seamless: the sound card plays across the wrap) when a loop
    /// film plays with "repeat movie" on and no shot loop.
    fn desired_loop_samples(&self) -> Option<usize> {
        match &self.movie {
            Some(m) if m.loop_frames.is_some() && self.loop_all && self.loop_region.is_none() => {
                Some(m.sound_samples(self.clock.sample_rate()))
            }
            _ => None,
        }
    }

    fn sync_loop(&mut self) {
        let want = self.desired_loop_samples();
        if want != self.clock.loop_samples() {
            self.clock.set_loop(want);
        }
    }

    fn advance_clock(&mut self) {
        self.sync_loop();
        if !self.clock.playing() {
            return;
        }
        if self.clock.looping() {
            return; // wraps by itself
        }
        let t = self.clock.time();
        if let Some((a, b)) = self.loop_region {
            if t >= b || t < a - 0.5 {
                self.clock.seek(a);
                self.perf.reset_render_timing();
            }
        } else if t >= self.duration() {
            if self.loop_all {
                self.clock.seek(0.0);
                self.perf.reset_render_timing();
            } else {
                self.clock.pause();
                self.clock.seek(self.duration());
                if let Some(c) = &self.control {
                    c.event("end", json!({ "t": self.duration() }));
                }
            }
        }
    }

    /// The sub-frame cap handed to the renderer (#176): None (the film's count) when
    /// paused and idle, as the render scale goes back to full; the adaptive cap while
    /// playing or scrubbing; one sub-frame without a GPU timer to adapt by.
    fn effective_subframes(&self) -> Option<u32> {
        let idle = !self.clock.playing() && self.last_input.elapsed() > Duration::from_millis(250);
        if idle {
            None
        } else if self.renderer.has_gpu_timer() {
            Some(self.subframe_cap)
        } else {
            Some(1)
        }
    }

    fn effective_scale(&self) -> f32 {
        match self.scale_mode {
            ScaleMode::Fixed(s) => s,
            ScaleMode::Auto => {
                // Paused and idle: render at full quality, there is no deadline.
                if !self.clock.playing() && self.last_input.elapsed() > Duration::from_millis(250) {
                    1.0
                } else {
                    self.auto_scale
                }
            }
        }
    }

    fn measure(&mut self, rendered: Option<u64>) {
        let now = Instant::now();
        let dt = self.perf.last.map(|l| (now - l).as_secs_f32() * 1000.0);
        self.perf.last = Some(now);
        let gpu = self.renderer.gpu_ms();
        // Any housekeeping stall since the last rendered frame excuses its lateness.
        self.perf.stall_since_render =
            Stall::worse(self.perf.stall_since_render, self.perf.stall.take());
        if !self.clock.playing() {
            self.perf.last = None;
            self.perf.pending = Marks::default();
            self.perf.reset_render_timing();
            return;
        }
        let mut film_ms = None;
        let mut skipped = 0;
        let stall = self.perf.stall_since_render;
        if let Some(index) = rendered
            && self.perf.last_render.is_none_or(|(last, _)| last != index)
        {
            if let Some((last, at)) = self.perf.last_render {
                film_ms = Some((now - at).as_secs_f32() * 1000.0);
                skipped = index.saturating_sub(last).saturating_sub(1);
            }
            self.perf.last_render = Some((index, now));
            self.perf.stall_since_render = None;
        }
        let Some(dt) = dt else { return };
        Perf::push(&mut self.perf.frame_ms, dt);
        if self.control.is_some() && self.frame_samples.len() < 1 << 20 {
            self.frame_samples.push(dt);
            self.gpu_samples.extend(gpu);
        }
        let mut mk = std::mem::take(&mut self.perf.pending);
        mk.rendered = rendered.is_some();
        mk.film_ms = film_ms;
        mk.gpu_ms = gpu;
        if self.perf.marks.len() >= 240 {
            self.perf.marks.pop_front();
        }
        self.perf.marks.push_back(mk);
        if let Some(g) = gpu {
            Perf::push(&mut self.perf.gpu_ms, g);
            Perf::push(&mut self.perf.gpu_recent, g);
            if g > 500.0 {
                self.say(format!("a frame took {g:.0} ms on the GPU; drawing it in strips to keep the driver happy"));
            }
        }
        let vsync = self.perf.vsync_ms();
        let frame_ms = 1000.0 / self.fps();
        let late = film_ms.is_some_and(|ms| ms > frame_ms.max(vsync) * 1.5);
        self.perf.skipped += skipped;
        if (late || skipped > 0)
            && let Some(st) = stall
        {
            self.perf.stalled += 1;
            if st.sound_ms >= st.compile_ms {
                self.perf.stalled_sound += 1;
                if self
                    .perf
                    .worst_sound
                    .is_none_or(|w| st.sound_ms > w.sound_ms)
                {
                    self.perf.worst_sound = Some(st);
                }
            }
        }
        let adapting = self.scale_mode == ScaleMode::Auto || self.subframes_adapt();
        if !adapting {
            return;
        }
        if self.perf.cooldown > 0 {
            self.perf.cooldown -= 1;
            return;
        }
        // Each film frame may take up to one film-frame interval of GPU time
        // (but not less than a display refresh). Aim for 80% of it.
        let budget = frame_ms.max(vsync);
        // Sub-frames (#176) give way first and come back last: see `next_subframes`.
        if self.adapt_subframes(gpu, budget) || self.scale_mode != ScaleMode::Auto {
            return;
        }
        let scale = self.auto_scale;
        if self.renderer.has_gpu_timer() {
            // Only GPU time decides, averaged over recent frames so one spike
            // (a compile, the OS) can't change the resolution.
            let recent: Vec<f32> = self.perf.gpu_recent.iter().rev().take(8).copied().collect();
            if recent.len() < 8 || gpu.is_none() {
                return;
            }
            let avg = recent.iter().sum::<f32>() / recent.len() as f32;
            if let Some(next) = next_scale(scale, avg, budget) {
                self.auto_scale = next;
                self.note_scale();
                self.perf.gpu_recent.clear(); // measure afresh at the new scale
                self.perf.cooldown = 10;
            }
        } else if film_ms.is_some() {
            // No GPU timer: go by late film frames, ignoring ones we stalled ourselves.
            if late && stall.is_none() {
                self.perf.misses += 1;
                if self.perf.misses >= 3 {
                    self.auto_scale = (scale * 0.85).max(0.3);
                    self.note_scale();
                    self.perf.misses = 0;
                    self.perf.calm = 0;
                    self.perf.cooldown = 30;
                }
            } else {
                self.perf.calm += 1;
                if self.perf.calm > 60 && scale < 1.0 {
                    self.auto_scale = (scale * 1.1).min(1.0);
                    self.note_scale();
                    self.perf.calm = 0;
                    self.perf.misses = 0;
                }
            }
        }
    }

    /// Whether the sub-frame preview (#176) has a count to adapt: on, a GPU timer, and
    /// the last frame was a blurred film's.
    fn subframes_adapt(&mut self) -> bool {
        self.subframe_preview
            && self.renderer.has_gpu_timer()
            && self.renderer.last_subframes().1 > 1
    }

    /// Adapt the sub-frame cap to the GPU budget (#176), from the same averaged GPU time
    /// as the auto scale. True if it changed (the scale then waits for fresh timings).
    fn adapt_subframes(&mut self, gpu: Option<f32>, budget: f32) -> bool {
        if !self.subframes_adapt() {
            return false;
        }
        let recent: Vec<f32> = self.perf.gpu_recent.iter().rev().take(8).copied().collect();
        if recent.len() < 8 || gpu.is_none() {
            return false;
        }
        let avg = recent.iter().sum::<f32>() / recent.len() as f32;
        let (drawn, full) = self.renderer.last_subframes();
        let full_res = match self.scale_mode {
            ScaleMode::Auto => self.auto_scale >= 1.0,
            ScaleMode::Fixed(_) => true,
        };
        let Some(cap) = next_subframes(drawn, full, avg, budget, full_res) else {
            return false;
        };
        self.subframe_cap = cap;
        self.perf.gpu_recent.clear();
        self.perf.cooldown = 10;
        true
    }

    /// Has the GPU driver reset (a shader ran too long)? Asking is a driver round trip
    /// that can cost a whole refresh, so while playing it's only asked after a long
    /// gap between frames (or a very slow GPU frame); paused, about once a second.
    /// Runs at the end of the frame, after the render and sound are queued.
    fn check_gpu(&mut self, gap: Option<Duration>) {
        if self.gpu_lost || self.movie.is_none() {
            return;
        }
        let suspicious = gap.is_some_and(|g| g > Duration::from_millis(500));
        if self
            .renderer
            .context_lost(!self.clock.playing(), suspicious)
        {
            self.gpu_lost = true;
            self.clock.pause();
            self.catchup_paused = false;
            if let Some(c) = &self.control {
                c.event("context_lost", Value::Null);
            }
        }
    }

    fn render_view(&mut self, frame: &mut eframe::Frame, w: i32, h: i32) -> Option<u64> {
        if self.gpu_lost {
            return None;
        }
        let m = self.movie.as_ref()?;
        // Held for a buffer catch-up (#134) is still playing: same frames, never blocking.
        let playing = playback_state(self.clock.playing(), self.catchup_paused);
        // While playing, render each film frame once (fps from movie.toml) and keep it
        // up until the next: a 30 fps film needs half the GPU work of a 60 Hz redraw,
        // and playback shows exactly the frames `still` would.
        let t = self.clock.time_precise();
        let index = m.frame_at_precise(t).min(m.frame_count().saturating_sub(1));
        // Paused at (or past) the last frame's time, e.g. at the end, show that frame:
        // the end time itself isn't a film frame, and layers and buffers have ended there.
        let last = index + 1 >= m.frame_count() && t >= m.frame_time(index) as f64;
        let mut info = if playing || last {
            FrameInfo::frame(m, index)
        } else {
            FrameInfo::at(m, t as f32)
        };
        info.frame = index.min(i32::MAX as u64) as i32;
        let index = self.clock.loops() * m.loop_frames.unwrap_or(0) + index;
        info.scale = self.effective_scale();
        let cap = self.effective_subframes();
        self.renderer.set_motion_blur(self.subframe_preview);
        self.renderer.set_subframe_cap(cap);
        let key = (
            info.t.to_bits(),
            info.frame,
            w,
            h,
            info.scale.to_bits(),
            self.generation,
            // Playing, a new cap waits for the next film frame (render once per frame);
            // paused, the full count replaces a capped frame.
            match (self.subframe_preview, playing) {
                (false, _) => 0,
                (true, true) => 1,
                (true, false) => cap.unwrap_or(0) + 2,
            },
        );
        // Progressive scrub (#137): while dragging, buffers show the nearest ready
        // state; once the drag stops, the same frame is drawn again, exact.
        let scrubbing = self.scrub_resume.is_some();
        if skip_render(
            self.rendered_key,
            key,
            scrubbing,
            self.renderer.buffer_approximate(),
        ) {
            return None;
        }
        self.renderer.set_scrub_preview(scrubbing);
        // Paused or scrubbing: compile on the spot if needed. Playing: never stall,
        // keep the previous frame up until the shot's program is ready.
        let blocking = !playing;
        let Some(tex) = self.renderer.render(m, w, h, &info, blocking) else {
            // Nothing new on screen: draw again on the next repaint. A catch-up after a
            // progressive scrub (#159) clears the approximate flag before its first
            // slice returns None; a kept key would stop the remaining slices.
            self.rendered_key = None;
            // Buffers catching up after a seek while playing (#134): the clock waits (a
            // stall, not a drop), then playback resumes.
            if self.clock.playing() && self.renderer.catchup_progress().is_some() {
                self.clock.pause();
                self.catchup_paused = true;
            }
            return None;
        };
        if self.catchup_paused && self.renderer.catchup_progress().is_none() {
            self.catchup_paused = false;
            self.resume_playback();
        }
        let tex = Some(tex);
        self.rendered_key = Some(key);
        self.frames_rendered += 1;
        if scrubbing {
            if self.renderer.buffer_approximate() {
                self.scrub_preview_frames += 1;
            } else {
                self.scrub_exact_frames += 1;
            }
        }
        if let Some(tex) = tex
            && self.tex.map(|(t, _)| t) != Some(tex)
        {
            let id = frame.register_native_glow_texture(tex);
            self.tex = Some((tex, id));
        }
        Some(index)
    }

    // ------------------------------------------------------------ ui pieces

    fn transport(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            let b = |ui: &mut egui::Ui, s: &str, tip: &str| ui.add(egui::Button::new(RichText::new(s).size(15.0)).min_size(Vec2::new(30.0, 24.0))).on_hover_text(tip).clicked();
            if b(ui, "|<", "start (Home)") {
                self.seek(0.0);
            }
            if b(ui, "<<", "previous shot ([)") {
                self.jump_shot(-1);
            }
            if b(ui, "<", "previous frame (Left)") {
                self.step(-1);
            }
            let play = if self.clock.playing() { "Pause" } else { "Play" };
            if b(ui, play, "play / pause (Space)") {
                self.toggle_play();
            }
            if b(ui, ">", "next frame (Right)") {
                self.step(1);
            }
            if b(ui, ">>", "next shot (])") {
                self.jump_shot(1);
            }
            if b(ui, ">|", "end (End)") {
                let d = self.duration();
                self.seek(d);
            }
            ui.separator();
            let looping = self.loop_region.is_some();
            if ui.selectable_label(looping, "Loop").on_hover_text("loop the shot or transition under the playhead (L, or double-click the timeline)").clicked() {
                self.toggle_loop();
            }
            let tip = if self.loop_film {
                "loop = true: play forever, seamlessly (sound included)"
            } else {
                "start again from the beginning at the end"
            };
            ui.checkbox(&mut self.loop_all, "repeat movie").on_hover_text(tip);
            ui.separator();
            let mut rate = self.clock.rate();
            egui::ComboBox::from_id_salt("rate")
                .width(64.0)
                .selected_text(format!("{rate}x"))
                .show_ui(ui, |ui| {
                    for r in [0.25, 0.5, 1.0] {
                        ui.selectable_value(&mut rate, r, format!("{r}x"));
                    }
                });
            if rate != self.clock.rate() {
                self.clock.set_rate(rate);
            }
            ui.separator();
            let t = self.clock.time_precise();
            let index = self.movie.as_ref().map_or(0, |m| {
                m.frame_at_precise(t).min(m.frame_count().saturating_sub(1))
            });
            let loops = if self.clock.looping() {
                format!("   loop {}", self.clock.loops() + 1)
            } else {
                String::new()
            };
            ui.label(
                RichText::new(format!("{}  /  {}   frame {index}{loops}", clock_text(t as f32), clock_text(self.duration())))
                    .monospace()
                    .size(14.0),
            );
            let (drawn, full) = self.renderer.last_subframes();
            if self.subframe_preview && drawn < full {
                ui.separator();
                ui.label(RichText::new(format!("sub-frames {drawn}/{full}")).color(Color32::from_rgb(255, 190, 90)))
                    .on_hover_text("the sub-frame preview draws fewer sub-frames than the film to fit the GPU budget: still and export use all of them");
            }
            if !self.hidden_layers().is_empty() {
                ui.separator();
                ui.label(RichText::new("layers muted").color(Color32::from_rgb(255, 190, 90)))
                    .on_hover_text("some layers are muted or another is soloed: the preview differs from still and export");
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let mut vol = self.volume;
                ui.add(egui::Slider::new(&mut vol, 0.0..=1.0).show_value(false)).on_hover_text("volume");
                if vol != self.volume {
                    self.volume = vol;
                    self.muted = false;
                    self.clock.set_gain(vol);
                }
                let icon = if self.muted { "Unmute" } else { "Mute" };
                if ui.button(icon).on_hover_text("mute (M)").clicked() {
                    self.muted = !self.muted;
                    self.clock.set_gain(if self.muted { 0.0 } else { self.volume });
                }
            });
        });
    }

    /// The layers left out of the preview: all but the soloed one, else the muted ones.
    fn hidden_layers(&self) -> std::collections::HashSet<String> {
        match &self.movie {
            Some(m) => self.hidden_in(m),
            None => Default::default(),
        }
    }

    fn hidden_in(&self, m: &Movie) -> std::collections::HashSet<String> {
        match &self.layer_solo {
            Some(solo) if m.layers.iter().any(|l| &l.id == solo) => m
                .layers
                .iter()
                .filter(|l| &l.id != solo)
                .map(|l| l.id.clone())
                .collect(),
            _ => m
                .layers
                .iter()
                .filter(|l| self.layer_mute.contains(&l.id))
                .map(|l| l.id.clone())
                .collect(),
        }
    }

    fn timeline(&mut self, ui: &mut egui::Ui) {
        let Some(m) = self.movie.clone() else { return };
        let rows = m.layers.len() as f32;
        let (rect, resp) = ui.allocate_exact_size(
            Vec2::new(ui.available_width(), 86.0 + 16.0 * rows),
            Sense::click_and_drag(),
        );
        let p = ui.painter_at(rect);
        let d = m.duration.max(1e-3);
        // With layers, a left column holds each layer's mute/solo buttons, on its row.
        let gutter = if m.layers.is_empty() { 8.0 } else { 46.0 };
        let span = rect.width() - gutter - 8.0;
        let x_of = |t: f32| rect.left() + gutter + span * (t / d);
        let t_of = |x: f32| ((x - rect.left() - gutter) / span * d).clamp(0.0, d);
        p.rect_filled(rect, 4.0, Color32::from_gray(22));

        // ruler
        let px_per_s = (rect.width() - 16.0) / d;
        let step = [0.5, 1.0, 2.0, 5.0, 10.0, 30.0, 60.0]
            .into_iter()
            .find(|s| s * px_per_s >= 48.0)
            .unwrap_or(120.0);
        let mut s = 0.0;
        while s <= d + 1e-3 {
            let x = x_of(s);
            p.line_segment(
                [
                    Pos2::new(x, rect.top() + 2.0),
                    Pos2::new(x, rect.top() + 8.0),
                ],
                Stroke::new(1.0, Color32::from_gray(90)),
            );
            p.text(
                Pos2::new(x + 2.0, rect.top() + 1.0),
                egui::Align2::LEFT_TOP,
                format!("{s}s"),
                egui::FontId::monospace(10.0),
                Color32::from_gray(120),
            );
            s += step;
        }

        // shots
        let palette = [
            Color32::from_rgb(74, 98, 140),
            Color32::from_rgb(118, 84, 128),
            Color32::from_rgb(70, 120, 104),
            Color32::from_rgb(140, 104, 66),
            Color32::from_rgb(120, 74, 74),
        ];
        let (y0, y1) = (rect.top() + 20.0, rect.top() + 56.0);
        for shot in &m.shots {
            let r = Rect::from_min_max(
                Pos2::new(x_of(shot.start), y0),
                Pos2::new(x_of(shot.end()), y1),
            );
            let c = palette[shot.index % palette.len()];
            p.rect_filled(r.shrink2(Vec2::new(0.5, 0.0)), 3.0, c);
            let label_x = x_of(shot.settled()) + 4.0;
            // Skip labels that wouldn't fit (long films have narrow blocks).
            if x_of(shot.end()) - label_x < 7.0 * shot.id.len() as f32 + 4.0 {
                continue;
            }
            p.text(
                Pos2::new(label_x, y0 + 4.0),
                egui::Align2::LEFT_TOP,
                &shot.id,
                egui::FontId::proportional(13.0),
                Color32::WHITE,
            );
            p.text(
                Pos2::new(label_x, y1 - 3.0),
                egui::Align2::LEFT_BOTTOM,
                format!("{:.1}s", shot.duration),
                egui::FontId::monospace(10.0),
                Color32::from_white_alpha(150),
            );
        }
        // transitions: hatched overlap
        for shot in &m.shots {
            if let Some(tr) = &shot.transition_in {
                let r = Rect::from_min_max(
                    Pos2::new(x_of(shot.start), y0 - 4.0),
                    Pos2::new(x_of(shot.settled()), y1 + 4.0),
                );
                p.rect_filled(r, 2.0, Color32::from_black_alpha(110));
                let mut x = r.left() - r.height();
                while x < r.right() {
                    let a = Pos2::new(x.max(r.left()), r.bottom() - (x.max(r.left()) - x));
                    let bx = (x + r.height()).min(r.right());
                    let b = Pos2::new(bx, r.bottom() - (bx - x));
                    p.line_segment(
                        [a, b],
                        Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 210, 140, 70)),
                    );
                    x += 6.0;
                }
                p.rect_stroke(
                    r,
                    2.0,
                    Stroke::new(1.0, Color32::from_rgb(255, 200, 120)),
                    egui::StrokeKind::Inside,
                );
                let label = if tr.freeze {
                    format!("{} (frozen)", tr.kind)
                } else {
                    tr.kind.clone()
                };
                let spacing = m
                    .shots
                    .iter()
                    .filter(|s| s.transition_in.is_some())
                    .map(|s| x_of(s.start))
                    .collect::<Vec<_>>()
                    .windows(2)
                    .map(|w| w[1] - w[0])
                    .fold(f32::MAX, f32::min);
                if spacing < 6.5 * label.len() as f32 {
                    continue;
                }
                p.text(
                    Pos2::new(r.center().x, y1 + 6.0),
                    egui::Align2::CENTER_TOP,
                    label,
                    egui::FontId::proportional(11.0),
                    Color32::from_rgb(255, 210, 150),
                );
            }
        }
        // layers (#72): one row each under the shots, bottom of the stack first; the
        // fades are the lighter ends. Hidden layers (muted, or not the soloed one) grey.
        let hidden = self.hidden_layers();
        for (i, l) in m.layers.iter().enumerate() {
            let y = rect.top() + 82.0 + 16.0 * i as f32;
            let r = Rect::from_min_max(
                Pos2::new(x_of(l.start), y + 1.0),
                Pos2::new(x_of(l.end), y + 13.0),
            );
            let on = !hidden.contains(&l.id);
            let c = if on {
                Color32::from_rgb(170, 120, 210)
            } else {
                Color32::from_gray(70)
            };
            p.rect_filled(r, 2.0, c);
            for (a, b) in [(l.start, l.start + l.fade.0), (l.end - l.fade.1, l.end)] {
                if b > a {
                    let f = Rect::from_min_max(
                        Pos2::new(x_of(a), y + 1.0),
                        Pos2::new(x_of(b), y + 13.0),
                    );
                    p.rect_filled(f, 2.0, Color32::from_white_alpha(50));
                }
            }
            if r.width() > 7.0 * l.id.len() as f32 + 6.0 {
                p.text(
                    Pos2::new(r.left() + 3.0, y + 7.0),
                    egui::Align2::LEFT_CENTER,
                    &l.id,
                    egui::FontId::proportional(9.5),
                    if on {
                        Color32::WHITE
                    } else {
                        Color32::from_gray(150)
                    },
                );
            }
        }
        // markers
        for mk in &m.markers {
            let x = x_of(mk.t);
            p.line_segment(
                [Pos2::new(x, y0), Pos2::new(x, rect.bottom() - 2.0)],
                Stroke::new(1.0, Color32::from_rgb(120, 200, 255)),
            );
            p.text(
                Pos2::new(x + 3.0, rect.bottom() - 2.0),
                egui::Align2::LEFT_BOTTOM,
                &mk.label,
                egui::FontId::proportional(10.0),
                Color32::from_rgb(140, 210, 255),
            );
        }
        // loop region
        if let Some((a, b)) = self.loop_region {
            let r = Rect::from_min_max(
                Pos2::new(x_of(a), rect.top()),
                Pos2::new(x_of(b), rect.bottom()),
            );
            p.rect_filled(r, 0.0, Color32::from_rgba_unmultiplied(120, 255, 160, 22));
            p.rect_stroke(
                r,
                0.0,
                Stroke::new(1.0, Color32::from_rgb(120, 230, 150)),
                egui::StrokeKind::Inside,
            );
        }
        // playhead
        let x = x_of(self.clock.time());
        p.line_segment(
            [Pos2::new(x, rect.top()), Pos2::new(x, rect.bottom())],
            Stroke::new(2.0, Color32::from_rgb(255, 90, 70)),
        );

        // interaction
        if let Some(pos) = resp.interact_pointer_pos() {
            if resp.drag_started() || resp.clicked() {
                if self.scrub_resume.is_none() {
                    self.scrub_resume =
                        Some(playback_state(self.clock.playing(), self.catchup_paused));
                }
                self.clock.pause();
                self.catchup_paused = false;
            }
            if resp.dragged() || resp.clicked() || resp.drag_started() {
                self.seek(t_of(pos.x));
            }
        }
        if resp.double_clicked()
            && let Some(pos) = resp.interact_pointer_pos()
        {
            let r = m.region_at(t_of(pos.x));
            self.loop_region = if self.loop_region == Some(r) {
                None
            } else {
                Some(r)
            };
        }
        if resp.drag_stopped() || (resp.clicked() && !resp.dragged()) {
            if let Some(true) = self.scrub_resume.take() {
                self.resume_playback();
            }
            self.scrub_resume = None;
        }
        if let Some(pos) = resp.hover_pos() {
            let t = t_of(pos.x);
            resp.on_hover_text(format!("{}  |  {}", clock_text(t), describe(&m, t)));
        }
        // Each layer's mute (M) and solo (S), on its row (added after the timeline, so
        // they take the clicks over it). Preview only: still and export draw every layer.
        let before = self.hidden_layers();
        let soloing =
            (self.layer_solo.as_ref()).is_some_and(|s| m.layers.iter().any(|l| &l.id == s));
        for (i, l) in m.layers.iter().enumerate() {
            let y = rect.top() + 82.0 + 16.0 * i as f32;
            let toggle = |ui: &mut egui::Ui, x: f32, on: bool, text: &str, tip: String| {
                let r = Rect::from_min_size(Pos2::new(rect.left() + x, y), Vec2::new(18.0, 14.0));
                // While a layer is soloed the mutes are kept but have no effect: dim them.
                let mut label = RichText::new(text).size(9.5);
                if text == "M" && soloing {
                    label = label.weak();
                }
                ui.put(
                    r,
                    egui::Button::new(label)
                        .selected(on && !(text == "M" && soloing))
                        .small(),
                )
                .on_hover_text(tip)
                .clicked()
            };
            let muted = self.layer_mute.contains(&l.id);
            if toggle(
                ui,
                4.0,
                muted,
                "M",
                if soloing {
                    format!(
                        "mute layer \"{}\" in the preview (no effect while a layer is soloed)",
                        l.id
                    )
                } else {
                    format!("mute layer \"{}\" in the preview", l.id)
                },
            ) {
                if muted {
                    self.layer_mute.remove(&l.id);
                } else {
                    self.layer_mute.insert(l.id.clone());
                }
            }
            let solo = self.layer_solo.as_deref() == Some(l.id.as_str());
            if toggle(
                ui,
                24.0,
                solo,
                "S",
                format!("show only layer \"{}\" in the preview", l.id),
            ) {
                self.layer_solo = if solo { None } else { Some(l.id.clone()) };
            }
        }
        let after = self.hidden_layers();
        if after != before {
            self.renderer.set_hidden_layers(after);
            // The cached frame was drawn with the old set: redraw it even when paused.
            self.rendered_key = None;
            ui.ctx().request_repaint();
        }
    }

    fn side_panel(&mut self, ui: &mut egui::Ui) {
        let t = self.clock.time();
        egui::ScrollArea::vertical().show(ui, |ui| {
            if let Some(m) = self.movie.clone() {
                ui.heading(&m.title);
                ui.label(
                    RichText::new(self.path.display().to_string())
                        .small()
                        .weak(),
                );
                ui.add_space(6.0);
                egui::CollapsingHeader::new("Now")
                    .default_open(true)
                    .show(ui, |ui| match m.at(t) {
                        At::Shot { shot, local } => {
                            let s = &m.shots[shot];
                            ui.label(format!("shot  {}", s.id));
                            ui.label(format!(
                                "local {local:.3}s  |  iTime {:.3}",
                                s.scene_time(local)
                            ));
                            ui.add(egui::ProgressBar::new(local / s.duration).desired_height(6.0));
                            uniforms(ui, s, local);
                        }
                        At::Transition {
                            from,
                            to,
                            progress,
                            to_local,
                            ..
                        } => {
                            let tr = m.shots[to].transition_in.as_ref().unwrap();
                            ui.label(format!("{} -> {}", m.shots[from].id, m.shots[to].id));
                            ui.label(format!(
                                "{}{}  |  {:.0}% (eased {:.0}%)",
                                tr.kind,
                                if tr.freeze { " (frozen)" } else { "" },
                                progress * 100.0,
                                tr.ease.apply(progress) * 100.0
                            ));
                            ui.add(egui::ProgressBar::new(progress).desired_height(6.0));
                            uniforms(ui, &m.shots[to], to_local);
                        }
                    });
            }
            egui::CollapsingHeader::new("Performance")
                .default_open(true)
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label("render scale");
                        let label = match self.scale_mode {
                            ScaleMode::Auto => {
                                format!("auto ({:.0}%)", self.effective_scale() * 100.0)
                            }
                            ScaleMode::Fixed(s) => format!("{:.0}%", s * 100.0),
                        };
                        egui::ComboBox::from_id_salt("scale")
                            .selected_text(label)
                            .show_ui(ui, |ui| {
                                ui.selectable_value(&mut self.scale_mode, ScaleMode::Auto, "auto");
                                for s in [1.0, 0.75, 0.5, 0.35] {
                                    ui.selectable_value(
                                        &mut self.scale_mode,
                                        ScaleMode::Fixed(s),
                                        format!("{:.0}%", s * 100.0),
                                    );
                                }
                            });
                    });
                    let (drawn, full) = self.renderer.last_subframes();
                    let tip = "Show motion blur and lens sub-frames while previewing (B). \
                               While playing the count adapts to the GPU budget (halved before \
                               the render scale drops); paused, the film's full count. Preview \
                               only: still, strip and export always use the film's count.";
                    ui.horizontal(|ui| {
                        if ui.checkbox(&mut self.subframe_preview, "sub-frames").on_hover_text(tip).changed() {
                            self.rendered_key = None;
                        }
                        if self.subframe_preview && full > 1 {
                            ui.label(format!("{drawn} of {full}"));
                        }
                    });
                    let avg = |q: &VecDeque<f32>| {
                        if q.is_empty() {
                            None
                        } else {
                            Some(q.iter().rev().take(30).sum::<f32>() / q.len().min(30) as f32)
                        }
                    };
                    let fms = avg(&self.perf.frame_ms);
                    let (film_ms, film_samples) = self.perf.marks.iter().rev()
                        .filter_map(|mark| mark.film_ms)
                        .take(30)
                        .fold((0.0, 0), |(sum, count), ms| (sum + ms, count + 1));
                    ui.label(format!(
                        "UI {}   |   film {:.3} fps   |   rendered {}",
                        fms.map_or("–".into(), |v| format!("{:.1} fps", 1000.0 / v)),
                        self.fps(),
                        if film_samples == 0 { "–".into() } else {
                            format!("{:.1} fps", 1000.0 * film_samples as f32 / film_ms)
                        }
                    ));
                    ui.label(format!(
                        "gpu {}   |   skipped {}",
                        avg(&self.perf.gpu_ms).map_or("n/a".into(), |v| format!("{v:.2} ms")),
                        self.perf.skipped
                    ))
                    .on_hover_text("film frames skipped between successful renders during playback");
                    let (frames, bytes) = self.renderer.footage_resident();
                    if frames > 0 || self.renderer.footage_misses > 0 {
                        ui.label(format!(
                            "footage {frames} frames ({}) on the GPU   |   waited {}",
                            crate::texture::describe_bytes(bytes),
                            self.renderer.footage_misses
                        ))
                        .on_hover_text(
                            "image-sequence frames uploaded ahead of the playhead, and how \
                             often playback waited for one (decoding can't keep up: try JPEG \
                             or smaller frames)",
                        );
                    }
                    if self.perf.stalled > 0 {
                        ui.label(format!(
                            "stalls {} (sound {}, compiling {})",
                            self.perf.stalled,
                            self.perf.stalled_sound,
                            self.perf.stalled - self.perf.stalled_sound
                        ))
                        .on_hover_text("late frames whose housekeeping took over 3 ms");
                    }
                    if let Some(w) = self.perf.worst_sound {
                        let s = w.sound;
                        let g = s.gl;
                        ui.label(format!(
                            "worst sound stall {:.1} ms: fences + reads {:.1} ({}), queueing {:.1} ({}), cpu {:.1}\n\
                             GL: poll {:.1}, read {:.1}, upload {:.1}, draw {:.1}, fence {:.1}{}",
                            w.sound_ms, s.collect_ms, s.collected, s.submit_ms, s.submitted, s.cpu_ms,
                            g.poll_ms, g.read_ms, g.upload_ms, g.draw_ms, g.fence_ms,
                            if self.renderer.persistent_buffers() { " (persistent buffers)" } else { "" }
                        ))
                        .on_hover_text(
                            "where the slowest sound stall's time went: polling fences and reading \
                             finished blocks (count), queueing blocks on the GPU (count), and CPU \
                             work (fades, sums, mix inputs)",
                        );
                    }
                    graph(
                        ui,
                        &self.perf.frame_ms,
                        &self.perf.gpu_ms,
                        &self.perf.marks,
                        self.perf.vsync_ms(),
                        1000.0 / self.fps(),
                    );
                    if ui.small_button("reset counters").clicked() {
                        self.perf.skipped = 0;
                        self.perf.reset_render_timing();
                        self.perf.stalled = 0;
                        self.perf.stalled_sound = 0;
                        self.perf.worst_sound = None;
                        self.perf.frame_ms.clear();
                        self.perf.marks.clear();
                        self.perf.gpu_ms.clear();
                    }
                });
            egui::CollapsingHeader::new("Sound")
                .default_open(false)
                .show(ui, |ui| {
                    ui.label(&self.sound_info);
                    if self.clock.playing() {
                        ui.label(if self.clock.audio_locked() {
                            "clock: locked to the sound card"
                        } else {
                            "clock: system timer"
                        });
                    }
                    if let Some(m) = &self.movie {
                        let shots = m.shots.iter().filter(|s| s.sound.is_some()).count();
                        ui.label(format!(
                            "music: {}  |  shot sounds: {shots}  |  mix: {}",
                            if m.music.is_some() { "yes" } else { "no" },
                            if m.mix.is_some() { "mix.glsl" } else { "sum" }
                        ));
                    }
                    ui.label(format!(
                        "buffered ahead {:.1} s  |  underruns {}",
                        self.buffered,
                        self.clock.underruns()
                    ));
                    if !self.last_synth.is_empty() {
                        ui.label(
                            RichText::new(format!("last synthesized: {}", self.last_synth))
                                .small()
                                .weak(),
                        );
                    }
                });
            egui::CollapsingHeader::new("System")
                .default_open(false)
                .show(ui, |ui| {
                    ui.label(RichText::new(&self.renderer.gl_info).small());
                    let (budget, from) = self.renderer.buffer_cache_budget();
                    let (n, used) = self.renderer.checkpoint_stats();
                    ui.label(
                        RichText::new(format!(
                            "buffer checkpoints: {n}, {} of {} MB ({from})",
                            used >> 20,
                            budget >> 20
                        ))
                        .small(),
                    );
                    // The budget only changes how fast a seek is (#137): this session.
                    let mut mb = self.cache_mb.unwrap_or(budget >> 20);
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("checkpoint budget").small());
                        let r = ui.add(
                            egui::DragValue::new(&mut mb)
                                .range(64..=16384)
                                .speed(16)
                                .suffix(" MB"),
                        );
                        if r.changed() {
                            self.cache_mb = Some(mb);
                            self.renderer.set_buffer_cache_budget(mb << 20);
                        }
                    });
                    ui.label(format!("reloads: {}", self.reloads.saturating_sub(1)));
                });
            egui::CollapsingHeader::new("Keys")
                .default_open(false)
                .show(ui, |ui| {
                    for (k, v) in [
                        ("Space", "play / pause"),
                        ("Left Right", "step one frame"),
                        ("Shift+Left/Right", "back / forward 1 s"),
                        ("[ ]", "previous / next shot"),
                        (", .", "previous / next transition"),
                        ("L", "loop shot or transition"),
                        ("1 2 3", "speed 0.25x 0.5x 1x"),
                        ("Q", "cycle render scale"),
                        ("M", "mute"),
                        ("R", "reload now"),
                        ("H / Tab", "hide this panel"),
                    ] {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(k).monospace().strong());
                            ui.label(v);
                        });
                    }
                });
        });
    }
}

// ------------------------------------------------------------ control channel (#146)

impl Player {
    fn note_scale(&mut self) {
        if self.control.is_some() {
            let at = self.started.elapsed().as_secs_f32();
            self.scale_history.push((at, self.auto_scale));
        }
    }

    /// Apply queued commands and advance the one in progress. Called at the top of a
    /// frame and again after its render; never waits.
    fn run_control(&mut self, ctx: &egui::Context) {
        if self.control.is_none() || self.quitting {
            return;
        }
        // An exact frame is up after a scrub's release (or after a drag in the UI).
        if let Some(at) = self.scrub_release
            && self.scrub_resume.is_none()
            && !self.renderer.buffer_approximate()
            && self.rendered_key.is_some()
        {
            self.time_to_exact_ms
                .push(at.elapsed().as_secs_f32() * 1000.0);
            self.scrub_release = None;
        }
        if self.loader.pending() && self.movie.is_none() {
            return;
        }
        loop {
            if let Some(op) = self.op.take() {
                match self.poll_op(op) {
                    Some(op) => {
                        self.op = Some(op);
                        return;
                    }
                    None => continue,
                }
            }
            let Some(c) = self.control.as_mut() else {
                return;
            };
            match c.next() {
                Some(req) => self.apply(req, ctx),
                None => {
                    if c.finished() {
                        self.quit(ctx);
                    }
                    return;
                }
            }
            if self.quitting {
                return;
            }
        }
    }

    fn respond(&mut self, req: &Request, started: Instant, result: Result<Value, String>) {
        if let Some(c) = self.control.as_mut() {
            c.reply(req, started, result);
            if c.failed() {
                self.control_failed.store(true, Ordering::Relaxed);
            }
        }
    }

    fn apply(&mut self, req: Request, ctx: &egui::Context) {
        let started = Instant::now();
        let result: Result<Value, String> = match req.command.clone() {
            Command::Play => {
                if !self.clock.playing() && !self.catchup_paused {
                    self.toggle_play();
                }
                Ok(Value::Null)
            }
            Command::Pause => {
                if playback_state(self.clock.playing(), self.catchup_paused) {
                    self.toggle_play();
                }
                Ok(Value::Null)
            }
            Command::Seek { t, frame } => match (&self.movie, frame) {
                (Some(m), Some(n)) => {
                    let n = n.min(m.frame_count().saturating_sub(1));
                    let t = m.frame_time_precise(n);
                    self.seek_precise(t);
                    Ok(json!({ "t": t, "frame": n }))
                }
                (None, Some(_)) => Err("no film loaded".into()),
                (_, None) => {
                    let t = t.unwrap_or(0.0);
                    self.seek_precise(t);
                    Ok(json!({ "t": self.clock.time_precise() }))
                }
            },
            Command::Scrub { from, to, duration } => {
                if self.scrub_resume.is_none() {
                    self.scrub_resume =
                        Some(playback_state(self.clock.playing(), self.catchup_paused));
                }
                self.clock.pause();
                self.catchup_paused = false;
                self.scrub_release = None;
                self.seek_precise(from);
                self.op = Some(Op::Scrub {
                    req,
                    started,
                    from,
                    to,
                    duration,
                });
                return;
            }
            Command::Wait {
                seconds,
                until,
                frame,
                timeout,
            } => {
                let secs = seconds.or(timeout).unwrap_or(30.0).max(0.0);
                self.op = Some(Op::Wait {
                    req,
                    started,
                    until,
                    frame,
                    deadline: started + Duration::from_secs_f64(secs),
                    reloads: self.reloads,
                    loops: self.clock.loops(),
                });
                return;
            }
            Command::HideLayer { layer: id } | Command::SoloLayer { layer: id }
                if !self
                    .movie
                    .as_ref()
                    .is_some_and(|m| m.layers.iter().any(|l| l.id == id)) =>
            {
                Err(format!("no layer \"{id}\""))
            }
            Command::HideLayer { layer: id } => {
                self.layer_mute.insert(id);
                self.apply_hidden();
                Ok(Value::Null)
            }
            Command::SoloLayer { layer: id } => {
                self.layer_solo = Some(id);
                self.apply_hidden();
                Ok(Value::Null)
            }
            Command::Subframes { on, cap } => {
                if let Some(on) = on {
                    self.subframe_preview = on;
                }
                if let Some(c) = cap {
                    self.subframe_cap = c.clamp(1, crate::movie::MAX_SUBFRAMES);
                }
                self.rendered_key = None;
                Ok(Value::Null)
            }
            Command::ShowAll => {
                self.layer_mute.clear();
                self.layer_solo = None;
                self.apply_hidden();
                Ok(Value::Null)
            }
            Command::Screenshot { path } => {
                // Draw the playhead's frame afresh (a seek may not be drawn yet).
                self.rendered_key = None;
                self.op = Some(Op::Screenshot { req, started, path });
                return;
            }
            Command::Stats { reset } => {
                let s = self.stats();
                if reset {
                    self.base = self.counters();
                    self.gpu_samples.clear();
                    self.frame_samples.clear();
                    self.time_to_exact_ms.clear();
                    self.scale_history.clear();
                }
                Ok(s)
            }
            Command::Reload => {
                self.reload(ctx);
                self.op = Some(Op::Reload { req, started });
                return;
            }
            Command::Resize { w, h } => {
                ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(Vec2::new(w, h)));
                Ok(Value::Null)
            }
            Command::Expect { stat, min, max } => {
                control::judge(&self.stats(), &stat, min, max).map(|v| json!({ "value": v }))
            }
            Command::Quit => {
                self.respond(&req, started, Ok(Value::Null));
                self.quit(ctx);
                return;
            }
        };
        self.respond(&req, started, result);
    }

    fn apply_hidden(&mut self) {
        let hidden = self.hidden_layers();
        self.renderer.set_hidden_layers(hidden);
        self.rendered_key = None;
    }

    /// Everything the frame needs is in: compiled, loaded, caught up, drawn exact.
    fn is_ready(&self) -> bool {
        let (ready, total) = self.renderer.progress();
        let (loaded, textures) = self.renderer.texture_progress();
        self.movie.is_some()
            && ready == total
            && loaded == textures
            && self.renderer.catchup_progress().is_none()
            && !self.renderer.buffer_approximate()
            && self.rendered_key.is_some()
    }

    fn current_frame(&self) -> u64 {
        self.movie.as_ref().map_or(0, |m| {
            m.frame_at_precise(self.clock.time_precise())
                .min(m.frame_count().saturating_sub(1))
        })
    }

    /// Advance a multi-frame command: Some(op) while it continues.
    fn poll_op(&mut self, op: Op) -> Option<Op> {
        match op {
            Op::Reload { req, started } => {
                if self.loader.pending() {
                    return Some(Op::Reload { req, started });
                }
                let result = if self.load_error.is_none() && self.shader_errors.is_empty() {
                    Ok(json!({ "reloads": self.reloads.saturating_sub(1) }))
                } else {
                    Err("the reload failed: showing the last working version".into())
                };
                self.respond(&req, started, result);
                None
            }
            Op::Wait {
                req,
                started,
                until,
                frame,
                deadline,
                reloads,
                loops,
            } => {
                let done = match until {
                    None => Instant::now() >= deadline,
                    Some(Until::Ready) => self.is_ready(),
                    Some(Until::Reloaded) => self.reloads > reloads,
                    Some(Until::Frame) => control::frame_reached(
                        frame.unwrap_or(0),
                        self.current_frame(),
                        loops,
                        self.clock.loops(),
                    ),
                    Some(Until::End) => {
                        !self.clock.playing()
                            && !self.catchup_paused
                            && self.clock.time() >= self.duration() - 1e-3
                    }
                };
                if done {
                    let reply =
                        json!({ "t": self.clock.time_precise(), "frame": self.current_frame() });
                    self.respond(&req, started, Ok(reply));
                    None
                } else if until.is_some() && Instant::now() >= deadline {
                    let e = format!("timed out after {:.1} s", started.elapsed().as_secs_f32());
                    self.respond(&req, started, Err(e));
                    None
                } else {
                    Some(Op::Wait {
                        req,
                        started,
                        until,
                        frame,
                        deadline,
                        reloads,
                        loops,
                    })
                }
            }
            Op::Scrub {
                req,
                started,
                from,
                to,
                duration,
            } => {
                let k = if duration <= 0.0 {
                    1.0
                } else {
                    (started.elapsed().as_secs_f64() / duration).min(1.0)
                };
                self.seek_precise(from + (to - from) * k);
                if k < 1.0 {
                    return Some(Op::Scrub {
                        req,
                        started,
                        from,
                        to,
                        duration,
                    });
                }
                // Released: the same path as letting go of the timeline.
                if let Some(true) = self.scrub_resume.take() {
                    self.resume_playback();
                }
                self.scrub_resume = None;
                self.scrub_release = Some(Instant::now());
                self.rendered_key = None;
                let reply = json!({ "t": self.clock.time_precise() });
                self.respond(&req, started, Ok(reply));
                None
            }
            Op::Screenshot { req, started, path } => {
                // The frame on screen, once one is drawn; a one-off readback.
                if self.rendered_key.is_none() || self.movie.is_none() {
                    if started.elapsed() > Duration::from_secs(30) {
                        self.respond(&req, started, Err("no frame drawn in 30 s".into()));
                        return None;
                    }
                    return Some(Op::Screenshot { req, started, path });
                }
                let result = match self.renderer.read_output() {
                    Some(frame) => crate::save_png(&path, &frame)
                        .map(|()| {
                            json!({
                                "path": path,
                                "w": frame.num_cols(),
                                "h": frame.num_rows(),
                                "t": self.clock.time_precise(),
                                "frame": self.current_frame(),
                            })
                        })
                        .map_err(|e| format!("{e:#}")),
                    None => Err("nothing rendered yet".into()),
                };
                self.respond(&req, started, result);
                None
            }
        }
    }

    fn counters(&self) -> [u64; COUNTERS.len()] {
        let r = &self.renderer;
        [
            self.frames_rendered,
            self.perf.skipped,
            u64::from(self.perf.stalled),
            u64::from(self.perf.stalled_sound),
            r.blocking_texture_loads as u64,
            r.blocking_footage_loads as u64,
            r.blocking_audio_reads as u64,
            r.blocking_catchups as u64,
            r.footage_misses as u64,
            self.clock.underruns(),
            self.scrub_preview_frames,
            self.scrub_exact_frames,
        ]
    }

    /// The `stats` reply and the report's final stats.
    fn stats(&self) -> Value {
        let mut s = serde_json::Map::new();
        for ((name, v), b) in COUNTERS.iter().zip(self.counters()).zip(self.base) {
            s.insert((*name).into(), v.saturating_sub(b).into());
        }
        let (ready, total) = self.renderer.progress();
        let (loaded, textures) = self.renderer.texture_progress();
        let extra = json!({
            "renderer": self.renderer.gl_info,
            "film": self.path,
            "t": self.clock.time_precise(),
            "frame": self.current_frame(),
            "playing": playback_state(self.clock.playing(), self.catchup_paused),
            "ready": self.is_ready(),
            "compile": { "ready": ready, "total": total },
            "textures": { "loaded": loaded, "total": textures },
            "render_scale": self.effective_scale(),
            "subframes": {
                "preview": self.subframe_preview,
                "drawn": self.renderer.last_subframes().0,
                "film": self.renderer.last_subframes().1,
                "cap": self.subframe_cap,
            },
            "scale_mode": match self.scale_mode {
                ScaleMode::Auto => "auto".to_string(),
                ScaleMode::Fixed(s) => s.to_string(),
            },
            "scale_history": self.scale_history,
            "gpu_ms": control::percentiles(self.gpu_samples.iter().copied()),
            "frame_ms": control::percentiles(self.frame_samples.iter().copied()),
            "time_to_exact_ms": control::percentiles(self.time_to_exact_ms.iter().copied()),
            "sound_buffered_s": self.buffered,
            "audio": self.clock.has_audio(),
            "reloads": self.reloads.saturating_sub(1),
            "compile_failures": self.compile_failures,
            "gpu_lost": self.gpu_lost,
        });
        if let Value::Object(e) = extra {
            s.extend(e);
        }
        Value::Object(s)
    }

    fn quit(&mut self, ctx: &egui::Context) {
        self.quitting = true;
        self.finish_control();
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }

    /// Write the report once (on quit, or when the window closes).
    fn finish_control(&mut self) {
        // A command still running gets its reply: it didn't finish.
        if let Some(op) = self.op.take() {
            let (Op::Reload { req, started }
            | Op::Wait { req, started, .. }
            | Op::Scrub { req, started, .. }
            | Op::Screenshot { req, started, .. }) = op;
            let e = format!("the player quit while `{}` was running", req.command.name());
            self.respond(&req, started, Err(e));
        }
        let stats = self.stats();
        if let Some(c) = self.control.take() {
            if c.failed() {
                self.control_failed.store(true, Ordering::Relaxed);
            }
            if let Err(e) = c.write_report(stats) {
                eprintln!("{e:#}");
                self.control_failed.store(true, Ordering::Relaxed);
            }
        }
    }
}

impl eframe::App for Player {
    fn on_exit(&mut self, _gl: Option<&glow::Context>) {
        self.finish_control();
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        // A long gap since the last frame is how a driver reset shows up (the GPU
        // hangs for seconds first): the cue to ask the driver (see `check_gpu`).
        let now = Instant::now();
        let gap = self.last_ui.map(|t| now - t);
        self.last_ui = Some(now);
        // Debounced live reload: editors often write a file in several steps.
        // A renderer writing an image sequence saves many files in a row: wait for
        // ~300 ms of quiet before reloading a film with footage.
        let quiet = if self
            .movie
            .as_ref()
            .is_some_and(|m| m.channels().any(|c| c.sequence().is_some()))
        {
            300
        } else {
            120
        };
        while self.rx.try_recv().is_ok() {
            self.reload_at = Some(Instant::now() + Duration::from_millis(quiet));
        }
        if self.reload_at.is_some_and(|t| Instant::now() >= t) {
            self.reload_at = None;
            self.reload(&ctx);
        }
        match self.loader.poll() {
            Some(LoadOutcome::Retry) => self.reload(&ctx),
            Some(LoadOutcome::Ready(loaded)) => self.apply_reload(*loaded),
            None => {}
        }
        self.run_control(&ctx);
        self.handle_keys(&ctx);
        self.advance_clock();
        self.perf_frame += 1;
        // Housekeeping (shader compiles here, sound after the render) runs on this
        // thread. Time it, so a slow frame caused by it isn't mistaken for the GPU
        // being overloaded.
        let work = Instant::now();
        if let Some(m) = &self.movie {
            // Without parallel compiling, a compile blocks: don't do background ones mid-playback.
            let background = !self.clock.playing() || self.renderer.parallel;
            self.renderer.pump(m, self.clock.time(), background);
        }
        let compile_ms = work.elapsed().as_secs_f32() * 1000.0;
        self.perf.pending.compile_ms += compile_ms;
        if self.movie.is_some() {
            self.perf.pending.texture_ms += self.renderer.texture_ms;
        }
        self.perf.stall = Stall::worse(
            self.perf.stall.take(),
            (compile_ms > 3.0).then_some(Stall {
                sound_ms: 0.0,
                compile_ms,
                sound: Default::default(),
            }),
        );

        egui::Panel::bottom("transport").show(ui, |ui| {
            ui.add_space(4.0);
            self.transport(ui);
            self.timeline(ui);
            ui.add_space(4.0);
        });
        if self.show_panel {
            egui::Panel::right("info")
                .default_size(300.0)
                .resizable(true)
                .show(ui, |ui| self.side_panel(ui));
        }
        let mut rendered = None;
        egui::CentralPanel::default().frame(egui::Frame::NONE.fill(Color32::from_gray(8))).show(ui, |ui| {
            let avail = ui.available_rect_before_wrap();
            let aspect = self.movie.as_ref().map_or(16.0 / 9.0, |m| m.aspect);
            let size = if avail.width() / avail.height() > aspect {
                Vec2::new(avail.height() * aspect, avail.height())
            } else {
                Vec2::new(avail.width(), avail.width() / aspect)
            };
            let view = Rect::from_center_size(avail.center(), size);
            let ppp = ctx.pixels_per_point();
            let (w, h) = ((view.width() * ppp).round() as i32, (view.height() * ppp).round() as i32);
            if w > 0 && h > 0 {
                rendered = self.render_view(frame, w, h);
                // Background fill (#137): paused, idle and showing an exact frame, take
                // the checkpoints ahead of the playhead, a few steps per redraw.
                let (ready, total) = self.renderer.progress();
                let (loaded, textures) = self.renderer.texture_progress();
                self.filling = rendered.is_none()
                    && !self.clock.playing()
                    && !self.catchup_paused
                    && self.scrub_resume.is_none()
                    && ready == total
                    && loaded == textures
                    && self.renderer.catchup_progress().is_none()
                    && self.rendered_key.is_some()
                    && match self.movie.as_ref() {
                        Some(m) => self.renderer.fill_checkpoints(m, w, h),
                        None => false,
                    };
                if let Some((_, id)) = self.tex {
                    ui.painter().image(id, view, Rect::from_min_max(Pos2::new(0.0, 1.0), Pos2::new(1.0, 0.0)), Color32::WHITE);
                }
            }
            if self.gpu_lost {
                ui.painter().text(
                    view.center(),
                    egui::Align2::CENTER_CENTER,
                    "The GPU driver reset — a shader probably ran for seconds.\nFix the shader, then restart shotglass.",
                    egui::FontId::proportional(16.0),
                    Color32::from_rgb(255, 160, 140),
                );
            }
            let errors: Vec<String> = self
                .load_error
                .iter()
                .cloned()
                .chain(self.shader_errors.iter().map(|e| e.to_string()))
                .chain(self.renderer.errors().iter().map(|e| e.to_string()))
                .chain(self.sound_errors.iter().map(|e| e.to_string()))
                .collect();
            if !errors.is_empty() {
                let r = Rect::from_min_max(
                    Pos2::new(avail.left() + 12.0, (avail.bottom() - 240.0).max(avail.top() + 12.0)),
                    Pos2::new(avail.right() - 12.0, avail.bottom() - 12.0),
                );
                ui.scope_builder(egui::UiBuilder::new().max_rect(r).layout(egui::Layout::top_down(egui::Align::Min)), |ui| {
                    egui::Frame::NONE
                        .fill(Color32::from_rgba_unmultiplied(40, 8, 6, 235))
                        .inner_margin(10.0)
                        .corner_radius(6.0)
                        .show(ui, |ui| {
                            ui.set_width(r.width() - 20.0);
                            ui.label(
                                RichText::new("Couldn't load the latest change. Showing the last working version; fix and save to reload.")
                                    .color(Color32::from_rgb(255, 180, 160)),
                            );
                            ui.add_space(4.0);
                            egui::ScrollArea::vertical().max_height(r.height() - 60.0).show(ui, |ui| {
                                for e in &errors {
                                    ui.label(RichText::new(e).monospace().color(Color32::from_rgb(255, 140, 120)));
                                }
                            });
                        });
                });
            }
            if let Some((s, at)) = &self.status
                && at.elapsed() < Duration::from_secs(3) {
                    ui.painter().text(
                        view.left_top() + Vec2::new(10.0, 10.0),
                        egui::Align2::LEFT_TOP,
                        s,
                        egui::FontId::proportional(13.0),
                        Color32::from_white_alpha(200),
                    );
                }
            if self.live_reload.warning.is_some() {
                ui.painter().text(
                    view.left_top() + Vec2::new(10.0, 30.0),
                    egui::Align2::LEFT_TOP,
                    "Live reload is limited. Press R to retry.",
                    egui::FontId::proportional(13.0),
                    Color32::from_rgb(255, 205, 120),
                );
            }
            if let Some(m) = &self.movie
                && m.warnings.iter().any(|w| w == crate::sound::UNREAD_FILES_WARNING)
            {
                let y = if self.live_reload.warning.is_some() { 50.0 } else { 30.0 };
                ui.painter().text(
                    view.left_top() + Vec2::new(10.0, y),
                    egui::Align2::LEFT_TOP,
                    "Placed audio is silent. Add files(samp) to the custom mix.",
                    egui::FontId::proportional(13.0),
                    Color32::from_rgb(255, 205, 120),
                );
            }
            let (ready, total) = self.renderer.progress();
            let (loaded, textures) = self.renderer.texture_progress();
            let mut busy = vec![];
            if ready < total {
                busy.push(format!("compiling shaders {ready}/{total}"));
            }
            if loaded < textures {
                busy.push(format!("loading textures {loaded}/{textures}"));
            }
            if let Some((done, total)) = self.renderer.catchup_progress() {
                busy.push(format!(
                    "catching up buffers {}%",
                    done * 100 / total.max(1)
                ));
                if let Some(hint) = self.renderer.slow_seek_hint() {
                    busy.push(hint);
                }
            }
            if self.renderer.buffer_approximate() {
                busy.push("buffer approximate".into());
            }
            if !busy.is_empty() {
                ui.painter().text(
                    view.right_top() + Vec2::new(-10.0, 10.0),
                    egui::Align2::RIGHT_TOP,
                    busy.join("  ·  "),
                    egui::FontId::proportional(12.0),
                    Color32::from_white_alpha(160),
                );
            }
            if self.movie.is_none() && self.load_error.is_none() && self.shader_errors.is_empty() {
                ui.label("loading...");
            }
        });
        self.measure(rendered);
        // Sound goes after the frame's render is queued. Polling a fence or reading a
        // block back is a driver round trip, and on threaded drivers (NVIDIA) that
        // waits for the driver thread, which may be blocked in the previous frame's
        // present until vsync: a whole refresh. Before the render, that delayed it;
        // here it overlaps the wait for the swap. A slow one still excuses the next
        // frame's lateness (as a stall), so the counters stay honest.
        let work = Instant::now();
        self.stream_sound();
        let sound_ms = work.elapsed().as_secs_f32() * 1000.0;
        self.perf.pending.sound_ms += sound_ms;
        let st = self.soundtrack.stats();
        self.perf.pending.sound.submitted += st.submitted;
        self.perf.pending.sound.collected += st.collected;
        self.perf.stall = (sound_ms > 3.0).then(|| Stall {
            sound_ms,
            compile_ms: 0.0,
            sound: self.soundtrack.stats(),
        });
        self.check_gpu(gap);
        // Commands waiting for this frame's render (a screenshot, `wait ready`).
        self.run_control(&ctx);
        let (ready, total) = self.renderer.progress();
        let (loaded, textures) = self.renderer.texture_progress();
        if self.clock.playing()
            || ready < total
            || loaded < textures
            || self.renderer.catchup_progress().is_some()
            || self.filling
            || (self.renderer.buffer_approximate() && self.scrub_resume.is_none())
            || self.op.is_some()
        {
            ctx.request_repaint();
        } else {
            ctx.request_repaint_after(Duration::from_millis(120));
        }
    }
}

/// The auto render scale's next value, given the average GPU time per frame at the
/// current scale and the per-frame budget (ms). None = keep the current scale.
/// Cost grows with pixel count (scale²), so the full-resolution cost is predicted
/// and the largest scale that fits 80% of the budget is chosen. It only lowers the
/// scale when frames are really over 90% of budget, and climbs back in big steps.
fn next_scale(scale: f32, avg_gpu_ms: f32, budget_ms: f32) -> Option<f32> {
    let full = avg_gpu_ms / (scale * scale).max(0.01);
    let target = (0.8 * budget_ms / full.max(1e-3)).sqrt().clamp(0.3, 1.0);
    if avg_gpu_ms > 0.9 * budget_ms && target < scale {
        Some(target)
    } else if target > scale * 1.03 {
        Some((scale + (target - scale) * 0.7).min(1.0))
    } else {
        None
    }
}

/// The sub-frame preview's next cap (#176), given the last frame's sub-frames (`drawn`
/// of the film's `full`), the average GPU time per frame (ms, all sub-frames) and the
/// budget. None = keep it. Cost is taken as linear in the count (invariant layers make
/// it less). Over 90% of the budget with more than one sub-frame: the largest halving
/// that fits 80%, before the render scale drops (sub-frames go first). Back up one
/// step of `full`'s halvings at a time, only at full resolution (the scale comes back first) and only
/// when the doubled count is predicted under 60%: between 60% and 90% nothing moves,
/// so the count can't flicker.
pub(crate) fn next_subframes(
    drawn: u32,
    full: u32,
    avg_gpu_ms: f32,
    budget_ms: f32,
    full_res: bool,
) -> Option<u32> {
    let drawn = drawn.max(1);
    let per = avg_gpu_ms / drawn as f32;
    if avg_gpu_ms > 0.9 * budget_ms && drawn > 1 {
        let mut c = drawn / 2;
        while c > 1 && per * c as f32 > 0.8 * budget_ms {
            c /= 2;
        }
        return Some(c.max(1));
    }
    // The next count up is the next step of frame n's own halvings (6: 1 → 3 → 6),
    // not drawn × 2: a cap of 2 would leave 6 at 1 for ever.
    let mut next = full;
    while next / 2 > drawn {
        next /= 2;
    }
    if full_res && drawn < full && per * next as f32 <= 0.6 * budget_ms {
        return Some(next);
    }
    None
}

fn uniforms(ui: &mut egui::Ui, s: &crate::movie::Shot, local: f32) {
    if s.uniforms.is_empty() {
        return;
    }
    ui.add_space(4.0);
    egui::Grid::new(("u", s.index))
        .num_columns(2)
        .spacing([10.0, 2.0])
        .show(ui, |ui| {
            for (name, a) in &s.uniforms {
                let v = a.eval(local);
                let txt = v[..a.dim()]
                    .iter()
                    .map(|x| format!("{x:.3}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                ui.label(RichText::new(name).monospace());
                ui.label(RichText::new(txt).monospace().weak());
                ui.end_row();
            }
        });
}

const MARK_RENDER: Color32 = Color32::from_rgb(110, 110, 110);
const MARK_QUEUED: Color32 = Color32::from_rgb(190, 120, 255);
const MARK_COLLECTED: Color32 = Color32::from_rgb(90, 220, 220);
const MARK_COMPILE: Color32 = Color32::from_rgb(255, 150, 60);

/// Frame times (and scene GPU times), with ticks under each frame for what it did:
/// rendered a film frame, queued sound blocks, collected sound blocks, compiled.
/// Hover a frame for its numbers.
fn graph(
    ui: &mut egui::Ui,
    frame: &VecDeque<f32>,
    gpu: &VecDeque<f32>,
    marks: &VecDeque<Marks>,
    vsync: f32,
    film_target: f32,
) {
    const N: f32 = 240.0;
    const TICKS: f32 = 4.0 * 3.0; // four rows of 3 px
    const LEGEND: f32 = 13.0;
    let (full, resp) = ui.allocate_exact_size(
        Vec2::new(ui.available_width(), 70.0 + TICKS + LEGEND),
        Sense::hover(),
    );
    let rect = Rect::from_min_max(full.min, Pos2::new(full.right(), full.bottom() - LEGEND));
    let p = ui.painter_at(full);
    p.rect_filled(rect, 3.0, Color32::from_gray(18));
    let plot = Rect::from_min_max(rect.min, Pos2::new(rect.right(), rect.bottom() - TICKS));
    let top = (vsync * 3.0).max(film_target * 2.0).max(20.0);
    let film_color = Color32::from_rgb(190, 150, 245);
    let y = |ms: f32| plot.bottom() - (ms / top).min(1.0) * plot.height();
    let x = |len: usize, i: usize| rect.right() - (len - 1 - i) as f32 * rect.width() / N;
    for (ms, c) in [
        (vsync, Color32::from_rgb(90, 160, 90)),
        (vsync * 2.0, Color32::from_rgb(160, 90, 70)),
        (film_target, film_color.gamma_multiply(0.45)),
    ] {
        p.line_segment(
            [
                Pos2::new(rect.left(), y(ms)),
                Pos2::new(rect.right(), y(ms)),
            ],
            Stroke::new(1.0, c),
        );
    }
    for (i, m) in marks.iter().enumerate() {
        let px = x(marks.len(), i);
        for (row, on, c) in [
            (0, m.rendered, MARK_RENDER),
            (1, m.sound.submitted > 0, MARK_QUEUED),
            (2, m.sound.collected > 0, MARK_COLLECTED),
            (3, m.compile_ms > 0.5, MARK_COMPILE),
        ] {
            if on {
                let y0 = plot.bottom() + row as f32 * 3.0;
                p.line_segment(
                    [Pos2::new(px, y0), Pos2::new(px, y0 + 2.5)],
                    Stroke::new(1.5, c),
                );
            }
        }
    }
    let line = |q: &VecDeque<f32>, c: Color32| {
        if q.len() < 2 {
            return;
        }
        let pts: Vec<Pos2> = q
            .iter()
            .enumerate()
            .map(|(i, v)| Pos2::new(x(q.len(), i), y(*v)))
            .collect();
        p.add(egui::Shape::line(pts, Stroke::new(1.0, c)));
    };
    line(gpu, Color32::from_rgb(120, 180, 255));
    line(frame, Color32::from_rgb(255, 220, 140));
    let mut previous = None;
    for (i, mark) in marks.iter().enumerate() {
        if let Some(ms) = mark.film_ms {
            let point = Pos2::new(x(marks.len(), i), y(ms));
            if let Some(last) = previous {
                p.line_segment([last, point], Stroke::new(1.0, film_color));
            }
            p.circle_filled(point, 2.0, film_color);
            previous = Some(point);
        } else if mark.rendered {
            previous = None;
        }
    }
    let mut lx = rect.left() + 4.0;
    for (label, c) in [
        ("UI", Color32::from_rgb(255, 220, 140)),
        ("film interval", film_color),
        ("gpu", Color32::from_rgb(120, 180, 255)),
        ("render", MARK_RENDER),
        ("sound queued", MARK_QUEUED),
        ("collected", MARK_COLLECTED),
        ("compile", MARK_COMPILE),
    ] {
        let r = p.text(
            Pos2::new(lx, rect.bottom() + 1.0),
            egui::Align2::LEFT_TOP,
            label,
            egui::FontId::proportional(10.0),
            c,
        );
        lx = r.right() + 6.0;
    }
    // Hover: the frame under the pointer.
    if let Some(pos) = resp.hover_pos()
        && !frame.is_empty()
    {
        let back = ((rect.right() - pos.x) * N / rect.width()).round() as usize;
        if back < frame.len() {
            let i = frame.len() - 1 - back;
            p.line_segment(
                [
                    Pos2::new(x(frame.len(), i), rect.top()),
                    Pos2::new(x(frame.len(), i), rect.bottom()),
                ],
                Stroke::new(1.0, Color32::from_white_alpha(60)),
            );
            let mut text = format!("UI {:.1} ms", frame[i]);
            if let Some(m) = marks.get(i) {
                if let Some(ms) = m.film_ms {
                    text += &format!(", film interval {ms:.1} ms (target {film_target:.1} ms)");
                }
                if let Some(g) = m.gpu_ms {
                    text += &format!(", scene gpu {g:.1} ms");
                }
                text += &format!(
                    "\n{}sound {:.1} ms (queued {}, collected {}), compile {:.1} ms (textures {:.1} ms)",
                    if m.rendered {
                        "rendered a film frame\n"
                    } else {
                        ""
                    },
                    m.sound_ms,
                    m.sound.submitted,
                    m.sound.collected,
                    m.compile_ms,
                    m.texture_ms
                );
            }
            resp.on_hover_text(text);
        }
    }
}

fn describe(m: &Movie, t: f32) -> String {
    match m.at(t) {
        At::Shot { shot, local } => format!("{} +{local:.2}s", m.shots[shot].id),
        At::Transition {
            from, to, progress, ..
        } => {
            format!(
                "{} -> {} {:.0}%",
                m.shots[from].id,
                m.shots[to].id,
                progress * 100.0
            )
        }
    }
}

fn clock_text(t: f32) -> String {
    let t = t.max(0.0);
    format!("{:02}:{:05.2}", (t / 60.0) as u32, t % 60.0)
}

/// Is the player playing? The clock runs, or it's held while buffers catch up after a
/// seek during playback (#134): renders stay non-blocking and pause still pauses.
fn playback_state(clock_playing: bool, catchup_paused: bool) -> bool {
    clock_playing || catchup_paused
}

/// Is the frame with this key already on screen? `rendered` is the key of the last
/// frame `render` returned (None after a render that drew nothing). A scrub keeps an
/// approximate frame up; once the drag stops it is drawn again, exact.
fn skip_render<K: PartialEq>(
    rendered: Option<K>,
    key: K,
    scrubbing: bool,
    approximate: bool,
) -> bool {
    rendered == Some(key) && (scrubbing || !approximate)
}

#[cfg(test)]
mod tests {
    use super::{LiveReload, RecursiveMode, channel, egui, next_scale};
    use std::{fs, time::Duration};

    #[test]
    fn catchup_after_a_scrub_keeps_rendering() {
        // #159: the drag draws frame k approximate and records its key.
        let mut rendered = None;
        assert!(!super::skip_render(rendered, 7, true, false));
        rendered = Some(7);
        assert!(super::skip_render(rendered, 7, true, true));
        // Released: the approximate frame is drawn again.
        assert!(!super::skip_render(rendered, 7, false, true));
        // That render cleared the flag, ran one slice and drew nothing, so the key goes.
        rendered = None;
        assert!(!super::skip_render(rendered, 7, false, false));
        // The exact frame drawn: later repaints skip it.
        rendered = Some(7);
        assert!(super::skip_render(rendered, 7, false, false));
    }

    #[test]
    fn subframes_go_first_and_come_back_last() {
        use super::next_subframes as next;
        // 8 of 8 at 40 ms for a 33 ms budget: down to the largest halving under 80%.
        assert_eq!(next(8, 8, 40.0, 33.3, true), Some(4));
        // 64 sub-frames at 10x the budget: straight down past several halvings.
        assert_eq!(next(64, 64, 333.0, 33.3, true), Some(4));
        // Already one: the render scale takes over.
        assert_eq!(next(1, 8, 60.0, 33.3, false), None);
        // Room: one doubling at a time, only at full resolution.
        assert_eq!(next(2, 8, 8.0, 33.3, true), Some(4));
        assert_eq!(next(2, 8, 8.0, 33.3, false), None);
        assert_eq!(next(8, 8, 8.0, 33.3, true), None);
        // A count that isn't a power of two climbs through its own halvings: 1 → 3 → 6.
        assert_eq!(next(1, 6, 2.0, 33.3, true), Some(3));
        assert_eq!(crate::movie::capped_count(6, 3), 3);
        assert_eq!(next(3, 6, 6.0, 33.3, true), Some(6));
        assert_eq!(next(6, 6, 40.0, 33.3, true), Some(3));
        // Hysteresis: between 60% and 90% nothing moves (doubling 4 at 14 ms predicts 28).
        assert_eq!(next(4, 8, 14.0, 33.3, true), None);
        assert_eq!(next(4, 8, 29.0, 33.3, true), None);
    }

    #[test]
    fn buffer_catchup_hold_counts_as_playing() {
        // Held for a catch-up: renders don't block, and toggling pauses.
        assert!(super::playback_state(false, true));
        assert!(super::playback_state(true, false));
        assert!(!super::playback_state(false, false));
    }

    #[test]
    fn live_reload_retries_a_failed_library_watch() {
        let temp = tempfile::tempdir().unwrap();
        let film = temp.path().join("film");
        let library = temp.path().join("library");
        fs::create_dir(&film).unwrap();
        let (tx, rx) = channel();
        let mut reload = LiveReload::new(&film, tx, egui::Context::default());
        let library = LiveReload::absolute(&library);
        reload
            .desired
            .insert(library.clone(), RecursiveMode::Recursive);

        reload.sync();
        let warning = reload.warning.as_ref().expect("missing library warning");
        assert!(
            warning.contains(&library.display().to_string()),
            "{warning}"
        );
        assert!(!reload.active.contains_key(&library));
        assert!(reload.active.contains_key(&LiveReload::absolute(&film)));

        let nested = library.join("shaders");
        fs::create_dir_all(&nested).unwrap();
        let shader = nested.join("include.glsl");
        fs::write(&shader, "// original").unwrap();
        reload.sync();
        assert!(reload.warning.is_none(), "{:?}", reload.warning);
        assert_eq!(reload.active.get(&library), Some(&RecursiveMode::Recursive));

        fs::write(shader, "// edited").unwrap();
        rx.recv_timeout(Duration::from_secs(10))
            .expect("edit should trigger a reload after recovery");
    }

    #[test]
    fn stays_at_full_resolution_when_it_fits() {
        // 30 fps film: 33 ms budget. A 20 ms close-up at 100% is fine.
        assert_eq!(next_scale(1.0, 20.0, 33.3), None);
        // Even 29 ms (87% of budget) doesn't trigger a drop.
        assert_eq!(next_scale(1.0, 29.0, 33.3), None);
    }

    #[test]
    fn drops_when_over_budget_and_recovers_fast() {
        let s = next_scale(1.0, 50.0, 33.3).unwrap();
        assert!((0.7..0.75).contains(&s), "{s}");
        // At the lower scale the shot now costs 50·s² ms; a cheap shot follows (2 ms)
        let up = next_scale(s, 2.0, 33.3).unwrap();
        assert!(up > 0.9, "{up}");
        assert_eq!(next_scale(1.0, 2.0, 33.3), None);
    }
}

#[cfg(test)]
#[test]
fn movie_loader_coalesces_edits_without_waiting_for_decode() {
    let mut loader = MovieLoader::default();
    let mut first = None;
    loader.request(|tx| first = Some(tx));
    assert!(loader.pending());
    assert!(loader.poll().is_none());
    loader.request(|_| panic!("a second decode started before the first completed"));
    loader.request(|_| panic!("a third decode started before the first completed"));
    first
        .unwrap()
        .send(Err(anyhow::anyhow!("superseded")))
        .unwrap();
    assert!(matches!(loader.poll(), Some(LoadOutcome::Retry)));
    assert!(!loader.pending());

    loader.request(|tx| tx.send(Err(anyhow::anyhow!("latest"))).unwrap());
    let Some(LoadOutcome::Ready(result)) = loader.poll() else {
        panic!("expected the latest result");
    };
    assert_eq!(result.unwrap_err().to_string(), "latest");
    assert!(!loader.pending());
}

#[cfg(test)]
#[test]
fn movie_loader_reuses_placed_snapshots_across_superseded_loads() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path();
    std::fs::write(
        path.join("clip.wav"),
        crate::audiofile::wav_bytes(8000, 1, &[0.25; 8]),
    )?;
    std::fs::write(path.join("scene.glsl"), "")?;
    std::fs::write(
        path.join("movie.toml"),
        r#"[audio]
clip = { file = "clip.wav", at = 0 }
[[shot]]
id = "a"
scene = "scene.glsl"
duration = 1
"#,
    )?;
    let identity = |m: &Movie| m.audio[0].stream.as_ref().unwrap().identity();
    let movie = Movie::load(path)?;
    let original = identity(&movie);
    let mut loader = MovieLoader::default();
    loader.request(|tx| tx.send(Ok(movie)).unwrap());
    for _ in 0..2 {
        loader.request(|_| panic!("a replacement load started early"));
        assert!(matches!(loader.poll(), Some(LoadOutcome::Retry)));
        assert_eq!(identity(loader.retained.as_ref().unwrap()), original);
        loader.request(|tx| {
            let replacement = Movie::load(path).unwrap();
            assert_eq!(identity(&replacement), original);
            tx.send(Ok(replacement)).unwrap();
        });
    }
    let Some(LoadOutcome::Ready(result)) = loader.poll() else {
        panic!("expected the replacement movie");
    };
    assert_eq!(identity(&(*result)?), original);
    assert!(loader.retained.is_none());
    Ok(())
}
