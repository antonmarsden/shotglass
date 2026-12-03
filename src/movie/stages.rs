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
    /// Where it runs: "master" (after the mix). Buses and shots come later.
    on: String,
    /// Constants or keyframes, by the module's parameter names.
    #[serde(default)]
    params: BTreeMap<String, toml::Value>,
    /// Extra reset points: seconds or cue names (`CUE_<ID>_START`, …).
    #[serde(default)]
    reset: Vec<toml::Value>,
}

/// A stage as the film describes it, its module loaded by `Movie::load`.
#[derive(Clone, Debug)]
pub struct SoundStage {
    pub id: String,
    pub module: FileRef,
    pub meta: FileRef,
    /// By the module's parameter names (checked at load), in name order.
    pub params: Vec<(String, Anim)>,
    /// Reset points in film seconds, sorted, besides the start (0 is dropped).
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

/// Stage places that will come with later phases of #200.
const LATER_PLACES: &str = "\"master\" (stages on the music, sfx and files buses and on \
                            shots arrive in a later version)";

pub(super) fn parse_stages(
    files: &[StageFile],
    specs: &[LibrarySpec],
    root: &Path,
    shots: &[Shot],
    layers: &[Layer],
    duration: f32,
) -> Result<Vec<SoundStage>> {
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
        if f.on != "master" {
            bail!(
                "{what}: on = \"{}\": the place must be {LATER_PLACES}",
                f.on
            );
        }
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
        let mut resets = vec![];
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
            if !t.is_finite() || t < 0.0 || t >= f64::from(duration) {
                bail!("{what}: reset at {t} s is outside the film (0..{duration} s)");
            }
            if t > 0.0 {
                resets.push(t);
            }
        }
        resets.sort_by(f64::total_cmp);
        resets.dedup();
        out.push(SoundStage {
            id: f.id.clone(),
            module,
            meta,
            params,
            resets,
            loaded: None,
        });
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
        for s in &mut self.stages {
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
            s.loaded = Some(Arc::new(LoadedStage { module, hash }));
        }
        Ok(())
    }
}
