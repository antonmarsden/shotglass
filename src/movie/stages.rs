//! `[[sound.stage]]` (#200): WebAssembly effects with memory on the soundtrack. Parsed
//! here (`parse_stages`), modules read and checked at load (`Movie::load_stages`); the
//! fold runs in `sound.rs`, the ABI is in `stage.rs`.

use super::*;
use std::sync::Arc;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct StageFile {
    id: String,
    /// The WebAssembly module: a film path or `<lib/path>`.
    module: String,
    /// Its parameters' JSON (FAUST's `dsp-meta.json`); default: the module with `.json`.
    meta: Option<String>,
    /// Where it runs: "music", "sfx" or "files" (a bus, before the mix), "master"
    /// (after it), or a shot id or a list of them (each shot's own sound, a copy each).
    on: OnSpec,
    /// A second input: a bus as it is before its own stages (ducking, gating).
    sidechain: Option<String>,
    /// Constants or keyframes, by the module's parameter names.
    #[serde(default)]
    params: BTreeMap<String, toml::Value>,
    /// Extra reset points: seconds or cue names (`CUE_<ID>_START`, …).
    #[serde(default)]
    reset: Vec<toml::Value>,
}

#[derive(Deserialize)]
#[serde(untagged)]
pub(super) enum OnSpec {
    One(String),
    Many(Vec<String>),
}

/// A stage as the film describes it, its module loaded by `Movie::load`. A stage on a
/// list of shots is one `SoundStage` per shot (same id), each with its own state.
#[derive(Clone, Debug)]
pub struct SoundStage {
    pub id: String,
    pub on: StageOn,
    /// A bus read as a second stereo input (the module then has 4 inputs).
    pub sidechain: Option<StageOn>,
    pub module: FileRef,
    pub meta: FileRef,
    /// By the module's parameter names (checked at load), in name order.
    pub params: Vec<(String, Anim)>,
    /// Reset points, sorted, besides the start (dropped): in film seconds, or for a
    /// shot stage in the shot's seconds (its sound's `time`; its start is −lead).
    pub resets: Vec<f64>,
    /// Filled by `load_stages`.
    pub loaded: Option<Arc<LoadedStage>>,
}

/// A stage's module, compiled, and what identifies it.
#[derive(Debug)]
pub struct LoadedStage {
    pub module: crate::stage::Module,
    /// sha256 of the module and its metadata (prefix): the soundtrack's cache key.
    pub hash: String,
}

/// Where a stage runs (#200): on a bus before the mix, on the master after it, or on
/// one shot's own sound (by shot index), before its gain and fades.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum StageOn {
    Music,
    Sfx,
    Files,
    Master,
    Shot(usize),
}

impl StageOn {
    pub const ALL: [StageOn; 4] = [
        StageOn::Music,
        StageOn::Sfx,
        StageOn::Files,
        StageOn::Master,
    ];

    pub fn name(self) -> &'static str {
        match self {
            StageOn::Music => "music",
            StageOn::Sfx => "sfx",
            StageOn::Files => "files",
            StageOn::Master => "master",
            StageOn::Shot(_) => "shot",
        }
    }

    fn bus(name: &str) -> Option<StageOn> {
        StageOn::ALL[..3].iter().copied().find(|b| b.name() == name)
    }
}

/// Where stages may run.
const PLACES: &str = "\"music\", \"sfx\", \"files\", \"master\", or a shot id (or a list of \
                      shot ids)";

pub(super) fn parse_stages(
    files: &[StageFile],
    specs: &[LibrarySpec],
    root: &Path,
    shots: &[Shot],
    layers: &[Layer],
    duration: f32,
    buses: &[StageOn],
) -> Result<Vec<SoundStage>> {
    let missing = |b: StageOn| match b {
        _ if buses.contains(&b) => None,
        StageOn::Music => Some("the film has no music track ([sound] music)"),
        StageOn::Files => {
            Some("the film places no audio files on its timeline ([audio] with `at`)")
        }
        _ => None,
    };
    let mut out: Vec<SoundStage> = vec![];
    for f in files {
        let what = format!("[[sound.stage]] {}", f.id);
        if !is_ident(&f.id) {
            bail!(
                "[[sound.stage]] \"{}\": an id may only use letters, digits and _ (and not \
                 start with a digit)",
                f.id
            );
        }
        if out.iter().any(|s| s.id == f.id) {
            bail!("{what}: two stages have this id");
        }
        let shot = |o: &str| -> Result<StageOn> {
            let i = shots.iter().position(|s| s.id == o).ok_or_else(|| {
                anyhow!("{what}: on = \"{o}\": the place must be {PLACES}; no shot has that id")
            })?;
            if shots[i].sound.is_none() {
                bail!("{what}: on = \"{o}\": that shot has no sound (sound = \"…\")");
            }
            Ok(StageOn::Shot(i))
        };
        let targets: Vec<StageOn> = match &f.on {
            OnSpec::One(o) => vec![match o.as_str() {
                "master" => StageOn::Master,
                o => match StageOn::bus(o) {
                    Some(b) => b,
                    None => shot(o)?,
                },
            }],
            OnSpec::Many(list) => {
                if list.is_empty() {
                    bail!("{what}: on = []: name at least one shot");
                }
                let mut v = vec![];
                for o in list {
                    let t = shot(o)?;
                    if v.contains(&t) {
                        bail!("{what}: on lists shot \"{o}\" twice");
                    }
                    v.push(t);
                }
                v
            }
        };
        for &on in &targets {
            if let Some(why) = missing(on) {
                bail!("{what}: on = \"{}\", but {why}", on.name());
            }
        }
        let on_shot = matches!(targets[0], StageOn::Shot(_));
        let sidechain = match &f.sidechain {
            None => None,
            Some(b) => {
                let side = StageOn::bus(b).ok_or_else(|| {
                    anyhow!(
                        "{what}: sidechain = \"{b}\": it must be a bus: \"music\", \"sfx\" or \
                         \"files\""
                    )
                })?;
                if on_shot && side == StageOn::Sfx {
                    bail!(
                        "{what}: sidechain = \"sfx\": the sfx bus includes this shot's own \
                         sound; a shot stage's side-chain is \"music\" or \"files\""
                    );
                }
                if targets[0] == side {
                    bail!(
                        "{what}: sidechain = \"{b}\" is the bus the stage is on; a side-chain \
                         is another bus"
                    );
                }
                if let Some(why) = missing(side) {
                    bail!("{what}: sidechain = \"{b}\", but {why}");
                }
                Some(side)
            }
        };
        let module = file_ref(&format!("{what} module"), &f.module, specs, root)?;
        let meta_text = match &f.meta {
            Some(m) => m.clone(),
            None => {
                let (open, inner, close) = match f.module.strip_prefix('<') {
                    Some(i) => ("<", i.strip_suffix('>').unwrap_or(i), ">"),
                    None => ("", f.module.as_str(), ""),
                };
                let stem = match inner.rsplit_once('.') {
                    Some((stem, ext)) if !ext.contains('/') => stem,
                    _ => inner,
                };
                format!("{open}{stem}.json{close}")
            }
        };
        let meta = file_ref(&format!("{what} meta"), &meta_text, specs, root)?;
        let mut params = vec![];
        for (name, v) in &f.params {
            let a = Anim::from_toml(v).with_context(|| format!("{what}: params.{name}"))?;
            if a.dim() != 1 {
                bail!("{what}: params.{name} must be a number (or keyframes of numbers)");
            }
            params.push((name.clone(), a));
        }
        // Reset times as given: film seconds for a place; for a shot, numbers are the
        // shot's seconds and cues are converted below.
        let mut given = vec![];
        for r in &f.reset {
            let t = match r {
                toml::Value::Float(x) => *x,
                toml::Value::Integer(i) => *i as f64,
                toml::Value::String(s) => {
                    f64::from(cue_time(s, shots, layers).ok_or_else(|| {
                        anyhow!(
                            "{what}: reset \"{s}\" isn't a cue (CUE_<SHOT>_START, \
                         CUE_<SHOT>_SETTLED, CUE_<SHOT>_END, CUE_<LAYER>_START or \
                         CUE_<LAYER>_END)"
                        )
                    })?)
                }
                other => bail!("{what}: reset takes seconds or cue names, not {other}"),
            };
            given.push((t, matches!(r, toml::Value::String(_))));
        }
        for &on in &targets {
            let mut resets = vec![];
            for &(t, cue) in &given {
                match on {
                    StageOn::Shot(i) => {
                        let s = &shots[i];
                        let snd = s.sound.as_ref().unwrap();
                        let t = if cue { t - f64::from(s.start) } else { t };
                        // The window `Movie::sound_window` renders: lead and tail clipped
                        // to the film. Bounds are the authored shot-relative values where
                        // they don't clip, compared in f32 (the fields' type), so
                        // `reset = [-0.2]` with `sound_lead = 0.2` is the sound's start.
                        let lo = if s.start - snd.lead < 0.0 {
                            0.0 - s.start
                        } else {
                            -snd.lead
                        };
                        let hi = if s.end() + snd.tail > duration {
                            duration - s.start
                        } else {
                            s.duration + snd.tail
                        };
                        let t32 = t as f32;
                        if !t.is_finite() || t32 < lo || t32 >= hi {
                            bail!(
                                "{what}: reset at {t} s (shot \"{}\" time) is outside its sound \
                                 ({lo}..{hi} s)",
                                s.id
                            );
                        }
                        if t32 > lo {
                            resets.push(t);
                        }
                    }
                    _ => {
                        if !t.is_finite() || t < 0.0 || t >= f64::from(duration) {
                            bail!("{what}: reset at {t} s is outside the film (0..{duration} s)");
                        }
                        if t > 0.0 {
                            resets.push(t);
                        }
                    }
                }
            }
            resets.sort_by(f64::total_cmp);
            resets.dedup();
            out.push(SoundStage {
                id: f.id.clone(),
                on,
                sidechain,
                module: module.clone(),
                meta: meta.clone(),
                params: params.clone(),
                resets,
                loaded: None,
            });
        }
    }
    Ok(out)
}

/// The time of a cue `#define` by name.
fn cue_time(name: &str, shots: &[Shot], layers: &[Layer]) -> Option<f32> {
    let key = |id: &str| id.to_ascii_uppercase().replace('-', "_");
    let rest = name.strip_prefix("CUE_")?;
    for s in shots {
        let id = key(&s.id);
        if let Some(which) = rest.strip_prefix(&id).and_then(|r| r.strip_prefix('_')) {
            match which {
                "START" => return Some(s.start),
                "SETTLED" => return Some(s.settled()),
                "END" => return Some(s.end()),
                _ => {}
            }
        }
    }
    for l in layers {
        let id = key(&l.id);
        if let Some(which) = rest.strip_prefix(&id).and_then(|r| r.strip_prefix('_')) {
            match which {
                "START" => return Some(l.start),
                "END" => return Some(l.end),
                _ => {}
            }
        }
    }
    None
}

impl Movie {
    /// Read, compile and check every stage's module (#200): the ABI, and `params`
    /// against the parameters the module declares. A missing or broken module refuses
    /// the version, like a missing sound shader.
    pub(super) fn load_stages(&mut self) -> Result<()> {
        use sha2::Digest;
        // Copies of one declaration (a list of shots) share one compiled module.
        let mut done: Vec<(String, PathBuf, PathBuf, Arc<LoadedStage>)> = vec![];
        for s in &mut self.stages {
            if let Some((.., l)) = done
                .iter()
                .find(|(id, m, j, _)| *id == s.id && *m == s.module.file && *j == s.meta.file)
            {
                s.loaded = Some(l.clone());
                continue;
            }
            let what = format!("[[sound.stage]] {}", s.id);
            let wasm = std::fs::read(&s.module.file)
                .with_context(|| format!("{what}: reading module \"{}\"", s.module.label))?;
            let json = std::fs::read_to_string(&s.meta.file).with_context(|| {
                format!(
                    "{what}: reading \"{}\", the module's parameters (FAUST's dsp-meta.json; \
                     name it with meta = \"…\" if it's elsewhere)",
                    s.meta.label
                )
            })?;
            let meta = crate::stage::Meta::parse(&json)
                .with_context(|| format!("{what}: \"{}\"", s.meta.label))?;
            for (name, a) in &s.params {
                let Some(p) = meta.param(name) else {
                    bail!(
                        "{what}: params.{name}: the module has no such parameter (it has {})",
                        if meta.params.is_empty() {
                            "none".to_string()
                        } else {
                            meta.params
                                .iter()
                                .map(|p| p.name.as_str())
                                .collect::<Vec<_>>()
                                .join(", ")
                        }
                    );
                };
                let values: Vec<f32> = match a {
                    Anim::Const(v) => v.clone(),
                    Anim::Keys(k) => k.iter().map(|k| k.v[0]).collect(),
                };
                if let Some(v) = values.iter().find(|v| !(p.min..=p.max).contains(*v)) {
                    bail!(
                        "{what}: params.{name} = {v} is outside the module's range {}..{}",
                        p.min,
                        p.max
                    );
                }
            }
            let want = if s.sidechain.is_some() { 4 } else { 2 };
            if meta.inputs != want {
                bail!(
                    "{what}: the module has {} inputs; {}",
                    meta.inputs,
                    if want == 4 {
                        "with a sidechain it needs 4 (the stage's input, then the side-chain)"
                    } else {
                        "without a sidechain it needs 2 (4 are for a side-chain: set \
                         sidechain = \"<bus>\")"
                    }
                );
            }
            let module = crate::stage::Module::load(&wasm, meta)
                .with_context(|| format!("{what}: module \"{}\"", s.module.label))?;
            // Start it once (with a trial block), so `check` and live reload refuse a
            // module that can't run, not the player mid-film.
            crate::stage::Instance::new(&module, 48000)
                .with_context(|| format!("{what}: module \"{}\"", s.module.label))?;
            let mut h = sha2::Sha256::new();
            h.update((wasm.len() as u64).to_le_bytes());
            h.update(&wasm);
            h.update(json.as_bytes());
            let hash = h
                .finalize()
                .iter()
                .take(12)
                .map(|b| format!("{b:02x}"))
                .collect();
            let l = Arc::new(LoadedStage { module, hash });
            done.push((
                s.id.clone(),
                s.module.file.clone(),
                s.meta.file.clone(),
                l.clone(),
            ));
            s.loaded = Some(l);
        }
        Ok(())
    }
}
