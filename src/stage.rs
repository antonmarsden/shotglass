//! Sound stages (#200): effects with memory (filters, reverb, dynamics) as WebAssembly
//! modules run on the CPU, after the GLSL soundtrack. Design: `docs/design/sound-state.md`.
//!
//! The ABI is FAUST's own generated interface (`faust -lang wasm`, faustwasm), so FAUST
//! modules load with no wrapper; Rust or C modules export the same functions:
//!
//! ```text
//! memory                                        exported linear memory (≤ MAX_MEMORY)
//! init(dsp: i32, sample_rate: i32)              state to its start value
//! setParamValue(dsp: i32, index: i32, v: f32)   a parameter (index from the metadata)
//! compute(dsp: i32, frames: i32, ins: i32, outs: i32)   planar f32, pointer arrays
//! getNumInputs(dsp: i32) -> i32                 2, or 4 with a side-chain (its input, then
//!                                               the side-chain bus, each left, right)
//! getNumOutputs(dsp: i32) -> i32                2
//! sg_latency_frames(dsp: i32) -> i32            optional: frames its output lags its
//!                                               input (look-ahead), read after `init`;
//!                                               0 to the sample rate (one second)
//! sg_tail_seconds(dsp: i32) -> f32              optional: a promise that its output, T
//!                                               seconds after starting from `init` at any
//!                                               block, is exactly what any earlier state
//!                                               gives (an FIR, a delay): far seeks may
//!                                               then start T back; 0 to MAX_TAIL_SECONDS
//! ```
//!
//! plus a JSON sidecar (FAUST's `dsp-meta.json`): `size` (bytes of DSP state at 0),
//! `inputs`, `outputs` and `ui` (the parameters: `shortname` or `label`, `index`, `init`,
//! `min`, `max`). The engine calls `init(0, rate)` once, keeps that state as the reset
//! value, then calls `compute` on blocks of at most `BLOCK` frames with buffers it places
//! after `size`. Imports: only the maths functions in `MATHS` (module `env`, with or
//! without a leading `_`), supplied from `libm`, so the output doesn't depend on the
//! platform's maths library. A module's state is its linear memory and its exported
//! mutable globals: that's what checkpoints copy.

use anyhow::{Context, Result, anyhow, bail};

/// Frames per `compute` call. Block boundaries are fixed (aligned to the start, resets
/// and a loop film's seam), so chunk size, streaming and seeks never move them.
pub const BLOCK: usize = 128;

/// The most latency (`sg_latency_frames`) a module may declare: one second.
#[cfg_attr(not(feature = "sound-stages"), allow(dead_code))]
pub fn max_latency(rate: u32) -> u32 {
    rate
}

/// The longest tail (`sg_tail_seconds`) a module may declare.
#[cfg_attr(not(feature = "sound-stages"), allow(dead_code))]
pub const MAX_TAIL_SECONDS: f32 = 60.0;

/// The most linear memory a module may have.
#[cfg_attr(not(feature = "sound-stages"), allow(dead_code))]
pub const MAX_MEMORY: usize = 16 << 20;

/// Fuel (roughly, wasm instructions) one `compute` call may burn: a runaway module fails
/// with an error instead of hanging the player. A FAUST reverb + compressor block needs
/// well under 1% of this.
#[cfg_attr(not(feature = "sound-stages"), allow(dead_code))]
pub const FUEL_PER_BLOCK: u64 = 50_000_000;

/// The maths a module may import: (name without the leading `_`, arity, f64?).
#[cfg_attr(not(feature = "sound-stages"), allow(dead_code))]
pub const MATHS: &[(&str, usize, bool)] = &[
    ("acosf", 1, false),
    ("asinf", 1, false),
    ("atanf", 1, false),
    ("acoshf", 1, false),
    ("asinhf", 1, false),
    ("atanhf", 1, false),
    ("ceilf", 1, false),
    ("cosf", 1, false),
    ("coshf", 1, false),
    ("expf", 1, false),
    ("exp2f", 1, false),
    ("exp10f", 1, false),
    ("fabsf", 1, false),
    ("floorf", 1, false),
    ("logf", 1, false),
    ("log2f", 1, false),
    ("log10f", 1, false),
    ("rintf", 1, false),
    ("roundf", 1, false),
    ("sinf", 1, false),
    ("sinhf", 1, false),
    ("sqrtf", 1, false),
    ("tanf", 1, false),
    ("tanhf", 1, false),
    ("truncf", 1, false),
    ("atan2f", 2, false),
    ("copysignf", 2, false),
    ("fmaxf", 2, false),
    ("fminf", 2, false),
    ("fmodf", 2, false),
    ("hypotf", 2, false),
    ("powf", 2, false),
    ("remainderf", 2, false),
    ("acos", 1, true),
    ("asin", 1, true),
    ("atan", 1, true),
    ("acosh", 1, true),
    ("asinh", 1, true),
    ("atanh", 1, true),
    ("ceil", 1, true),
    ("cos", 1, true),
    ("cosh", 1, true),
    ("exp", 1, true),
    ("exp2", 1, true),
    ("exp10", 1, true),
    ("fabs", 1, true),
    ("floor", 1, true),
    ("log", 1, true),
    ("log2", 1, true),
    ("log10", 1, true),
    ("rint", 1, true),
    ("round", 1, true),
    ("sin", 1, true),
    ("sinh", 1, true),
    ("sqrt", 1, true),
    ("tan", 1, true),
    ("tanh", 1, true),
    ("trunc", 1, true),
    ("atan2", 2, true),
    ("copysign", 2, true),
    ("fmax", 2, true),
    ("fmin", 2, true),
    ("fmod", 2, true),
    ("hypot", 2, true),
    ("pow", 2, true),
    ("remainder", 2, true),
];

/// A parameter a module declares.
#[derive(Clone, Debug, PartialEq)]
pub struct Param {
    pub name: String,
    /// What `setParamValue` takes (FAUST: the field's byte offset).
    pub index: i32,
    pub init: f32,
    pub min: f32,
    pub max: f32,
}

/// A module's JSON sidecar, as far as the engine reads it.
#[derive(Clone, Debug, PartialEq)]
pub struct Meta {
    /// Bytes of DSP state at address 0; the engine's buffers go after it.
    pub size: u32,
    pub inputs: u32,
    pub outputs: u32,
    pub params: Vec<Param>,
}

/// A number, or a string holding one (FAUST writes some fields as strings).
fn number(v: &serde_json::Value) -> Option<f64> {
    match v {
        serde_json::Value::Number(n) => n.as_f64(),
        serde_json::Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

impl Meta {
    pub fn parse(text: &str) -> Result<Meta> {
        let v: serde_json::Value = serde_json::from_str(text).context("not valid JSON")?;
        let field = |k: &str| -> Result<u32> {
            let n = v
                .get(k)
                .and_then(number)
                .ok_or_else(|| anyhow!("needs \"{k}\" (a whole number)"))?;
            if n < 0.0 || n.fract() != 0.0 || n > u32::MAX as f64 {
                bail!("\"{k}\" must be a whole number, got {n}");
            }
            Ok(n as u32)
        };
        let mut params = vec![];
        fn walk(items: &[serde_json::Value], out: &mut Vec<Param>) -> Result<()> {
            for it in items {
                if let Some(sub) = it.get("items").and_then(|i| i.as_array()) {
                    walk(sub, out)?;
                    continue;
                }
                let kind = it.get("type").and_then(|t| t.as_str()).unwrap_or("");
                if !matches!(
                    kind,
                    "hslider" | "vslider" | "nentry" | "button" | "checkbox"
                ) {
                    // Bar graphs and other outputs aren't parameters.
                    continue;
                }
                let name = it
                    .get("shortname")
                    .or_else(|| it.get("label"))
                    .and_then(|n| n.as_str())
                    .ok_or_else(|| anyhow!("a {kind} without a shortname or label"))?
                    .to_string();
                let get = |k: &str, d: f64| it.get(k).and_then(number).unwrap_or(d);
                let index = it
                    .get("index")
                    .and_then(number)
                    .ok_or_else(|| anyhow!("parameter \"{name}\" has no index"))?;
                let (lo, hi) = if matches!(kind, "button" | "checkbox") {
                    (0.0, 1.0)
                } else {
                    (get("min", f64::MIN), get("max", f64::MAX))
                };
                out.push(Param {
                    index: index as i32,
                    init: get("init", 0.0) as f32,
                    min: lo as f32,
                    max: hi as f32,
                    name,
                });
            }
            Ok(())
        }
        if let Some(ui) = v.get("ui").and_then(|u| u.as_array()) {
            walk(ui, &mut params)?;
        }
        let mut seen = std::collections::HashSet::new();
        for p in &params {
            if !seen.insert(&p.name) {
                bail!("two parameters are called \"{}\"", p.name);
            }
        }
        Ok(Meta {
            size: field("size")?,
            inputs: field("inputs")?,
            outputs: field("outputs")?,
            params,
        })
    }

    pub fn param(&self, name: &str) -> Option<&Param> {
        self.params.iter().find(|p| p.name == name)
    }
}

/// A module's state at a block boundary: its linear memory and exported mutable globals.
pub struct Snapshot {
    mem: Vec<u8>,
    #[cfg(feature = "sound-stages")]
    globals: Vec<wasmtime::Val>,
}

impl Snapshot {
    /// What it holds: memory, plus its exported globals' values.
    pub fn bytes(&self) -> usize {
        #[cfg(feature = "sound-stages")]
        let globals = self.globals.len() * std::mem::size_of::<wasmtime::Val>();
        #[cfg(not(feature = "sound-stages"))]
        let globals = 0;
        self.mem.len() + globals
    }
}

#[cfg(feature = "sound-stages")]
pub use imp::{Instance, Module};

#[cfg(not(feature = "sound-stages"))]
pub use stub::{Instance, Module};

#[cfg(not(feature = "sound-stages"))]
mod stub {
    use super::*;

    /// What a film with stages gets from a build without them.
    pub const NOT_BUILT: &str = "this shotglass was built without the `sound-stages` feature \
         (WebAssembly sound effects); rebuild with it (it's on by default)";

    #[derive(Debug)]
    pub struct Module {
        pub meta: Meta,
    }

    impl Module {
        pub fn load(_wasm: &[u8], _meta: Meta) -> Result<Module> {
            bail!("{NOT_BUILT}")
        }
        pub fn latency(&self, _rate: u32) -> Result<u32> {
            bail!("{NOT_BUILT}")
        }
        pub fn tail(&self, _rate: u32) -> Result<Option<u64>> {
            bail!("{NOT_BUILT}")
        }
    }

    pub enum Instance {}

    impl Instance {
        pub fn new(_m: &Module, _rate: u32) -> Result<Instance> {
            bail!("{NOT_BUILT}")
        }
        pub fn set_param(&mut self, _index: i32, _v: f32) -> Result<()> {
            match *self {}
        }
        pub fn process_side(
            &mut self,
            _input: &[f32],
            _side: Option<&[f32]>,
            _out: &mut [f32],
        ) -> Result<()> {
            match *self {}
        }
        pub fn reset(&mut self) {
            match *self {}
        }
        pub fn state_bytes(&self) -> usize {
            match *self {}
        }
        pub fn snapshot(&mut self) -> Snapshot {
            match *self {}
        }
        pub fn restore(&mut self, _s: &Snapshot) -> Result<()> {
            match *self {}
        }
    }
}

#[cfg(feature = "sound-stages")]
mod imp {
    use super::*;
    use std::sync::OnceLock;
    use wasmtime::{
        Config, Engine, ExternType, Global, Linker, Memory, Mutability, Store, TypedFunc, ValType,
    };

    fn engine() -> &'static Engine {
        static E: OnceLock<Engine> = OnceLock::new();
        E.get_or_init(|| {
            let mut c = Config::new();
            c.consume_fuel(true);
            // Checkpoints copy one memory: a second one would be hidden state.
            c.wasm_multi_memory(false);
            // NaN bit patterns are the one thing that may differ between CPUs.
            c.cranelift_nan_canonicalization(true);
            Engine::new(&c).expect("a Cranelift engine for this CPU")
        })
    }

    /// A compiled module and its metadata.
    pub struct Module {
        pub meta: Meta,
        module: wasmtime::Module,
        /// (rate, `sg_latency_frames`, `sg_tail_seconds` in frames) once asked.
        declared: std::sync::Mutex<Vec<(u32, u32, Option<u64>)>>,
    }

    impl std::fmt::Debug for Module {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("Module").field("meta", &self.meta).finish()
        }
    }

    fn func_ty(params: &[ValType], results: &[ValType]) -> String {
        let n = |v: &[ValType]| {
            v.iter()
                .map(|t| t.to_string())
                .collect::<Vec<_>>()
                .join(", ")
        };
        format!("({}) -> ({})", n(params), n(results))
    }

    /// Refuse state a checkpoint can't hold. Checkpoints copy linear memory and
    /// exported mutable globals; so a module may not keep a mutable global private, or
    /// change tables or drop segments at run time (both are hidden state).
    fn check_restorable(wasm: &[u8]) -> Result<()> {
        use wasmparser::{Operator, Parser, Payload};
        let mut mutable = vec![];
        let mut exported = std::collections::HashSet::new();
        let mut imported_globals = 0u32;
        let mut memories = 0u32;
        for payload in Parser::new(0).parse_all(wasm) {
            match payload? {
                Payload::ImportSection(r) => {
                    for imp in r.into_imports() {
                        match imp?.ty {
                            wasmparser::TypeRef::Global(_) => imported_globals += 1,
                            wasmparser::TypeRef::Memory(_) => memories += 1,
                            _ => {}
                        }
                    }
                }
                Payload::MemorySection(r) => memories += r.count(),
                Payload::GlobalSection(r) => {
                    for (i, g) in r.into_iter().enumerate() {
                        if g?.ty.mutable {
                            mutable.push(imported_globals + i as u32);
                        }
                    }
                }
                Payload::ExportSection(r) => {
                    for e in r {
                        let e = e?;
                        if e.kind == wasmparser::ExternalKind::Global {
                            exported.insert(e.index);
                        }
                    }
                }
                Payload::CodeSectionEntry(body) => {
                    let mut ops = body.get_operators_reader()?;
                    while !ops.eof() {
                        let what = match ops.read()? {
                            Operator::TableSet { .. } => "table.set",
                            Operator::TableGrow { .. } => "table.grow",
                            Operator::TableFill { .. } => "table.fill",
                            Operator::TableCopy { .. } => "table.copy",
                            Operator::TableInit { .. } => "table.init",
                            Operator::ElemDrop { .. } => "elem.drop",
                            Operator::DataDrop { .. } => "data.drop",
                            _ => continue,
                        };
                        bail!(
                            "uses {what}: a stage's state must live in its memory and \
                             exported globals (what checkpoints copy), not in tables or \
                             segments"
                        );
                    }
                }
                _ => {}
            }
        }
        if memories > 1 {
            bail!(
                "has {memories} memories; a stage has one (exported as \"memory\"), the \
                 one checkpoints copy"
            );
        }
        if let Some(g) = mutable.iter().find(|g| !exported.contains(g)) {
            bail!(
                "has a private mutable global (global {g}): checkpoints can't copy it, so \
                 a seek could sound different; export it (Rust: \
                 -C link-arg=--export=__stack_pointer) or keep the state in memory"
            );
        }
        Ok(())
    }

    impl Module {
        /// Compile and check the module against the ABI (exports, imports, stereo).
        pub fn load(wasm: &[u8], meta: Meta) -> Result<Module> {
            check_restorable(wasm)?;
            let module = wasmtime::Module::new(engine(), wasm)
                .map_err(|e| anyhow!("not a WebAssembly module the engine can compile: {e:#}"))?;
            if !matches!((meta.inputs, meta.outputs), (2, 2) | (4, 2)) {
                bail!(
                    "has {} inputs and {} outputs; a stage is stereo in, stereo out (2 and 2), \
                     or 4 inputs and 2 outputs with a side-chain",
                    meta.inputs,
                    meta.outputs
                );
            }
            for imp in module.imports() {
                let name = imp.name();
                let bare = name.strip_prefix('_').unwrap_or(name);
                let ok = imp.module() == "env"
                    && match imp.ty() {
                        ExternType::Func(f) => MATHS.iter().any(|&(m, arity, wide)| {
                            let t = if wide { ValType::F64 } else { ValType::F32 };
                            m == bare
                                && f.params().len() == arity
                                && f.params().all(|p| p.matches(&t))
                                && f.results().len() == 1
                                && f.results().all(|r| r.matches(&t))
                        }),
                        _ => false,
                    };
                if !ok {
                    bail!(
                        "imports {}.{name}, which the engine doesn't supply: a stage module \
                         may import only maths functions from \"env\" (sinf, expf, powf, … \
                         with or without a leading _), and must export its own memory",
                        imp.module()
                    );
                }
            }
            let want: &[(&str, &[ValType], &[ValType])] = &[
                ("init", &[ValType::I32, ValType::I32], &[]),
                (
                    "setParamValue",
                    &[ValType::I32, ValType::I32, ValType::F32],
                    &[],
                ),
                (
                    "compute",
                    &[ValType::I32, ValType::I32, ValType::I32, ValType::I32],
                    &[],
                ),
                ("getNumInputs", &[ValType::I32], &[ValType::I32]),
                ("getNumOutputs", &[ValType::I32], &[ValType::I32]),
            ];
            for (name, params, results) in want {
                let found = module.get_export(name);
                let ok = match &found {
                    Some(ExternType::Func(f)) => {
                        f.params().len() == params.len()
                            && f.params().zip(params.iter()).all(|(a, b)| a.matches(b))
                            && f.results().len() == results.len()
                            && f.results().zip(results.iter()).all(|(a, b)| a.matches(b))
                    }
                    _ => false,
                };
                if !ok {
                    bail!(
                        "must export a function {name}{} (FAUST's interface)",
                        func_ty(params, results)
                    );
                }
            }
            if !matches!(module.get_export("memory"), Some(ExternType::Memory(_))) {
                bail!("must export its linear memory as \"memory\"");
            }
            if let Some(found) = module.get_export("sg_latency_frames") {
                let ok = match &found {
                    ExternType::Func(f) => {
                        f.params().len() == 1
                            && f.params().all(|p| p.matches(&ValType::I32))
                            && f.results().len() == 1
                            && f.results().all(|r| r.matches(&ValType::I32))
                    }
                    _ => false,
                };
                if !ok {
                    bail!("exports sg_latency_frames, but not as a function (i32) -> (i32)");
                }
            }
            if let Some(found) = module.get_export("sg_tail_seconds") {
                let ok = match &found {
                    ExternType::Func(f) => {
                        f.params().len() == 1
                            && f.params().all(|p| p.matches(&ValType::I32))
                            && f.results().len() == 1
                            && f.results().all(|r| r.matches(&ValType::F32))
                    }
                    _ => false,
                };
                if !ok {
                    bail!("exports sg_tail_seconds, but not as a function (i32) -> (f32)");
                }
            }
            Ok(Module {
                meta,
                module,
                declared: Default::default(),
            })
        }

        /// What it declares at `rate`, started once per rate.
        fn declared(&self, rate: u32) -> Result<(u32, Option<u64>)> {
            let mut l = self.declared.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(&(_, x, t)) = l.iter().find(|d| d.0 == rate) {
                return Ok((x, t));
            }
            let i = Instance::new(self, rate)?;
            l.push((rate, i.latency, i.tail));
            Ok((i.latency, i.tail))
        }

        /// The frames its output lags its input at `rate` (`sg_latency_frames` after
        /// `init`; 0 without it).
        pub fn latency(&self, rate: u32) -> Result<u32> {
            Ok(self.declared(rate)?.0)
        }

        /// Its tail promise at `rate` in frames (`sg_tail_seconds`, rounded up), None
        /// without one.
        pub fn tail(&self, rate: u32) -> Result<Option<u64>> {
            Ok(self.declared(rate)?.1)
        }
    }

    /// Memory up to `MAX_MEMORY` while starting; after `init` nothing grows (memory.grow
    /// and table.grow return -1), so every state has the size a checkpoint copies.
    struct Host {
        frozen: bool,
    }

    impl wasmtime::ResourceLimiter for Host {
        fn memory_growing(
            &mut self,
            _current: usize,
            desired: usize,
            _maximum: Option<usize>,
        ) -> wasmtime::Result<bool> {
            Ok(!self.frozen && desired <= MAX_MEMORY)
        }

        fn table_growing(
            &mut self,
            _current: usize,
            _desired: usize,
            _maximum: Option<usize>,
        ) -> wasmtime::Result<bool> {
            Ok(!self.frozen)
        }

        fn instances(&self) -> usize {
            1
        }
    }

    /// A running module: one per stage in a soundtrack.
    pub struct Instance {
        store: Store<Host>,
        memory: Memory,
        compute: TypedFunc<(i32, i32, i32, i32), ()>,
        set_param: TypedFunc<(i32, i32, f32), ()>,
        globals: Vec<Global>,
        /// Pointer arrays, then planar buffers: in L, in R, out L, out R.
        ins: i32,
        outs: i32,
        /// Planar buffers: the inputs (2 or 4), then the 2 outputs.
        bufs: Vec<usize>,
        n_in: usize,
        start: Snapshot,
        /// `sg_latency_frames` after `init` (0 without it).
        latency: u32,
        /// `sg_tail_seconds` after `init`, in frames rounded up (None without it).
        tail: Option<u64>,
    }

    fn link(linker: &mut Linker<Host>, name: &str) -> Result<()> {
        let bare = name.strip_prefix('_').unwrap_or(name);
        macro_rules! f1 {
            ($($n:literal => $f:path),* $(,)?) => {
                match bare {
                    $($n => { linker.func_wrap("env", name, |x| $f(x))?; return Ok(()); })*
                    _ => {}
                }
            };
        }
        macro_rules! f2 {
            ($($n:literal => $f:path),* $(,)?) => {
                match bare {
                    $($n => { linker.func_wrap("env", name, |x, y| $f(x, y))?; return Ok(()); })*
                    _ => {}
                }
            };
        }
        f1! {
            "acosf" => libm::acosf, "asinf" => libm::asinf, "atanf" => libm::atanf,
            "acoshf" => libm::acoshf, "asinhf" => libm::asinhf, "atanhf" => libm::atanhf,
            "ceilf" => libm::ceilf, "cosf" => libm::cosf, "coshf" => libm::coshf,
            "expf" => libm::expf, "exp2f" => libm::exp2f, "exp10f" => libm::exp10f,
            "fabsf" => libm::fabsf, "floorf" => libm::floorf, "logf" => libm::logf,
            "log2f" => libm::log2f, "log10f" => libm::log10f, "rintf" => libm::rintf,
            "roundf" => libm::roundf, "sinf" => libm::sinf, "sinhf" => libm::sinhf,
            "sqrtf" => libm::sqrtf, "tanf" => libm::tanf, "tanhf" => libm::tanhf,
            "truncf" => libm::truncf,
            "acos" => libm::acos, "asin" => libm::asin, "atan" => libm::atan,
            "acosh" => libm::acosh, "asinh" => libm::asinh, "atanh" => libm::atanh,
            "ceil" => libm::ceil, "cos" => libm::cos, "cosh" => libm::cosh,
            "exp" => libm::exp, "exp2" => libm::exp2, "exp10" => libm::exp10,
            "fabs" => libm::fabs, "floor" => libm::floor, "log" => libm::log,
            "log2" => libm::log2, "log10" => libm::log10, "rint" => libm::rint,
            "round" => libm::round, "sin" => libm::sin, "sinh" => libm::sinh,
            "sqrt" => libm::sqrt, "tan" => libm::tan, "tanh" => libm::tanh,
            "trunc" => libm::trunc,
        }
        f2! {
            "atan2f" => libm::atan2f, "copysignf" => libm::copysignf, "fmaxf" => libm::fmaxf,
            "fminf" => libm::fminf, "fmodf" => libm::fmodf, "hypotf" => libm::hypotf,
            "powf" => libm::powf, "remainderf" => libm::remainderf,
            "atan2" => libm::atan2, "copysign" => libm::copysign, "fmax" => libm::fmax,
            "fmin" => libm::fmin, "fmod" => libm::fmod, "hypot" => libm::hypot,
            "pow" => libm::pow, "remainder" => libm::remainder,
        }
        bail!("no maths function {name}")
    }

    const PAGE: usize = 65536;

    impl Instance {
        /// Instantiate, place the buffers, `init(0, rate)`: that state is the reset value.
        pub fn new(m: &Module, rate: u32) -> Result<Instance> {
            let mut store = Store::new(engine(), Host { frozen: false });
            store.limiter(|h| h);
            store.set_fuel(FUEL_PER_BLOCK)?;
            let mut linker = Linker::new(engine());
            for imp in m.module.imports() {
                link(&mut linker, imp.name())?;
            }
            let inst = linker.instantiate(&mut store, &m.module).map_err(|e| {
                anyhow!(
                    "couldn't start it (more than {} MiB of memory?): {e:#}",
                    MAX_MEMORY >> 20
                )
            })?;
            let memory = inst
                .get_memory(&mut store, "memory")
                .ok_or_else(|| anyhow!("no exported memory"))?;
            let ins = (m.meta.size as usize).next_multiple_of(16);
            let outs = ins + 16;
            let b0 = outs + 16;
            let n_in = m.meta.inputs as usize;
            let bufs: Vec<usize> = (0..n_in + 2).map(|i| b0 + i * BLOCK * 4).collect();
            let end = bufs[n_in + 1] + BLOCK * 4;
            if end > memory.data_size(&store) {
                let pages = (end - memory.data_size(&store)).div_ceil(PAGE);
                memory.grow(&mut store, pages as u64).map_err(|_| {
                    anyhow!(
                        "its state ({} bytes) and the engine's buffers don't fit in {} MiB",
                        m.meta.size,
                        MAX_MEMORY >> 20
                    )
                })?;
            }
            {
                let d = memory.data_mut(&mut store);
                for (at, ptrs) in [(ins, &bufs[..n_in]), (outs, &bufs[n_in..])] {
                    for (k, p) in ptrs.iter().enumerate() {
                        d[at + 4 * k..at + 4 * k + 4].copy_from_slice(&(*p as u32).to_le_bytes());
                    }
                }
            }
            let call_err = |what: &str, e: wasmtime::Error| anyhow!("{what} failed: {e:#}");
            let init: TypedFunc<(i32, i32), ()> = inst.get_typed_func(&mut store, "init")?;
            let num_in: TypedFunc<i32, i32> = inst.get_typed_func(&mut store, "getNumInputs")?;
            let n_out: TypedFunc<i32, i32> = inst.get_typed_func(&mut store, "getNumOutputs")?;
            init.call(&mut store, (0, rate as i32))
                .map_err(|e| call_err("init", e))?;
            let latency = match inst.get_typed_func::<i32, i32>(&mut store, "sg_latency_frames") {
                Ok(f) => {
                    let x = f
                        .call(&mut store, 0)
                        .map_err(|e| call_err("sg_latency_frames", e))?;
                    if x < 0 || x as u32 > max_latency(rate) {
                        bail!(
                            "sg_latency_frames says {x} at {rate} Hz; a stage's latency is 0 to \
                             {} frames (one second)",
                            max_latency(rate)
                        );
                    }
                    x as u32
                }
                Err(_) => 0,
            };
            let tail = match inst.get_typed_func::<i32, f32>(&mut store, "sg_tail_seconds") {
                Ok(f) => {
                    let x = f
                        .call(&mut store, 0)
                        .map_err(|e| call_err("sg_tail_seconds", e))?;
                    if !(0.0..=MAX_TAIL_SECONDS).contains(&x) {
                        bail!(
                            "sg_tail_seconds says {x}; a stage's tail is 0 to \
                             {MAX_TAIL_SECONDS} seconds"
                        );
                    }
                    Some((f64::from(x) * f64::from(rate)).ceil() as u64)
                }
                Err(_) => None,
            };
            let io = (
                num_in
                    .call(&mut store, 0)
                    .map_err(|e| call_err("getNumInputs", e))?,
                n_out
                    .call(&mut store, 0)
                    .map_err(|e| call_err("getNumOutputs", e))?,
            );
            if io != (n_in as i32, 2) {
                bail!(
                    "says it has {} inputs and {} outputs; its metadata says {n_in} and 2",
                    io.0,
                    io.1
                );
            }
            let globals: Vec<Global> = inst
                .exports(&mut store)
                .filter_map(|e| e.into_extern().into_global())
                .collect();
            let globals = globals
                .into_iter()
                .filter(|g| g.ty(&store).mutability() == Mutability::Var)
                .collect();
            let compute = inst.get_typed_func(&mut store, "compute")?;
            let set_param = inst.get_typed_func(&mut store, "setParamValue")?;
            let mut me = Instance {
                store,
                memory,
                compute,
                set_param,
                globals,
                ins: ins as i32,
                outs: outs as i32,
                bufs,
                n_in,
                start: Snapshot {
                    mem: vec![],
                    globals: vec![],
                },
                latency,
                tail,
            };
            me.store.data_mut().frozen = true;
            me.start = me.snapshot();
            // A trial block of silence, so a module that runs away or grows its memory
            // refuses the edit at load instead of failing during playback.
            let zeros = [0.0; BLOCK * 2];
            let mut out = [0.0; BLOCK * 2];
            me.process(&zeros, &mut out)
                .context("a trial block of silence")?;
            me.reset();
            Ok(me)
        }

        pub fn set_param(&mut self, index: i32, v: f32) -> Result<()> {
            self.store.set_fuel(FUEL_PER_BLOCK)?;
            self.set_param
                .call(&mut self.store, (0, index, v))
                .map_err(|e| anyhow!("setParamValue failed: {e:#}"))?;
            self.check_size()
        }

        /// Memory may only grow in `init`: a checkpoint can't shrink it back, so a seek
        /// wouldn't see the same `memory.size` as a straight run.
        fn check_size(&self) -> Result<()> {
            let now = self.memory.data_size(&self.store);
            if now != self.start.mem.len() {
                bail!(
                    "grew its memory while running ({} to {now} bytes); a stage may only                      grow it in init",
                    self.start.mem.len()
                );
            }
            Ok(())
        }

        /// Run one block: `input` interleaved stereo, `out` the same length (≤ BLOCK
        /// frames). NaNs come out as 0. A side-chain module reads silence as its side-chain.
        pub fn process(&mut self, input: &[f32], out: &mut [f32]) -> Result<()> {
            self.process_side(input, None, out)
        }

        /// `process` with a side-chain: `side` interleaved stereo, as long as `input`
        /// (ignored by a module without one; None is silence).
        pub fn process_side(
            &mut self,
            input: &[f32],
            side: Option<&[f32]>,
            out: &mut [f32],
        ) -> Result<()> {
            let n = input.len() / 2;
            debug_assert!(n <= BLOCK && out.len() == input.len());
            debug_assert!(side.is_none_or(|s| s.len() == input.len()));
            {
                let d = self.memory.data_mut(&mut self.store);
                let mut put = |first: usize, x: &[f32]| {
                    for (i, x) in x.as_chunks::<2>().0.iter().enumerate() {
                        for (ch, v) in x.iter().enumerate() {
                            let at = self.bufs[first + ch] + 4 * i;
                            d[at..at + 4].copy_from_slice(&v.to_le_bytes());
                        }
                    }
                };
                put(0, input);
                if self.n_in == 4 {
                    match side {
                        Some(side) => put(2, side),
                        None => {
                            for &b in &self.bufs[2..4] {
                                d[b..b + n * 4].fill(0);
                            }
                        }
                    }
                }
            }
            self.store.set_fuel(FUEL_PER_BLOCK)?;
            self.compute
                .call(&mut self.store, (0, n as i32, self.ins, self.outs))
                .map_err(|e| {
                    if self.store.get_fuel().is_ok_and(|f| f == 0) {
                        anyhow!(
                            "compute ran out of fuel ({FUEL_PER_BLOCK} for {BLOCK} frames): \
                             an endless loop?"
                        )
                    } else {
                        anyhow!("compute failed: {e:#}")
                    }
                })?;
            self.check_size()?;
            let d = self.memory.data(&self.store);
            for (i, o) in out.as_chunks_mut::<2>().0.iter_mut().enumerate() {
                for (ch, v) in o.iter_mut().enumerate() {
                    let at = self.bufs[self.n_in + ch] + 4 * i;
                    let x = f32::from_le_bytes(d[at..at + 4].try_into().unwrap());
                    *v = if x.is_nan() { 0.0 } else { x };
                }
            }
            Ok(())
        }

        /// Back to the state right after `init`.
        pub fn reset(&mut self) {
            let s = std::mem::replace(
                &mut self.start,
                Snapshot {
                    mem: vec![],
                    globals: vec![],
                },
            );
            // Memory never grows after `new` (`check_size`), so this can't fail.
            let _ = self.restore(&s);
            self.start = s;
        }

        /// What a snapshot of this instance takes, without making one.
        pub fn state_bytes(&self) -> usize {
            self.memory.data_size(&self.store)
                + self.globals.len() * std::mem::size_of::<wasmtime::Val>()
        }

        pub fn snapshot(&mut self) -> Snapshot {
            Snapshot {
                mem: self.memory.data(&self.store).to_vec(),
                globals: self
                    .globals
                    .iter()
                    .map(|g| g.get(&mut self.store))
                    .collect(),
            }
        }

        pub fn restore(&mut self, s: &Snapshot) -> Result<()> {
            let d = self.memory.data_mut(&mut self.store);
            if d.len() != s.mem.len() {
                bail!("restoring a checkpoint of another memory size");
            }
            d.copy_from_slice(&s.mem);
            for (g, v) in self.globals.iter().zip(&s.globals) {
                g.set(&mut self.store, *v)?;
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn faust_meta_is_read() {
        let m = Meta::parse(
            r#"{"name":"chain","size":"96","inputs":2,"outputs":2,"ui":[{"type":"vgroup",
            "label":"chain","items":[{"type":"hslider","label":"Cutoff","shortname":"cutoff",
            "address":"/chain/Cutoff","index":"16","init":"1000","min":"20","max":"20000",
            "step":"1"},{"type":"checkbox","label":"bypass","index":20},
            {"type":"hbargraph","label":"level","index":24,"min":0,"max":1}]}]}"#,
        )
        .unwrap();
        assert_eq!((m.size, m.inputs, m.outputs), (96, 2, 2));
        assert_eq!(
            m.params,
            vec![
                Param {
                    name: "cutoff".into(),
                    index: 16,
                    init: 1000.0,
                    min: 20.0,
                    max: 20000.0
                },
                Param {
                    name: "bypass".into(),
                    index: 20,
                    init: 0.0,
                    min: 0.0,
                    max: 1.0
                }
            ]
        );
    }

    #[test]
    fn meta_errors_name_the_field() {
        let e = Meta::parse(r#"{"inputs":2,"outputs":2}"#).unwrap_err();
        assert!(e.to_string().contains("\"size\""), "{e}");
        let e = Meta::parse(
            r#"{"size":0,"inputs":2,"outputs":2,"ui":[{"type":"hslider","label":"a","index":0},
            {"type":"nentry","label":"a","index":4}]}"#,
        )
        .unwrap_err();
        assert!(e.to_string().contains("two parameters"), "{e}");
    }

    #[cfg(feature = "sound-stages")]
    mod wasm {
        use super::*;

        pub(crate) const ECHO_WAT: &str = include_str!("../tests/films/stages/fx/echo.wat");
        const ECHO_META: &str = include_str!("../tests/films/stages/fx/echo.json");

        fn echo() -> Module {
            Module::load(
                &wat::parse_str(ECHO_WAT).unwrap(),
                Meta::parse(ECHO_META).unwrap(),
            )
            .unwrap()
        }

        /// The checked-in test modules are their WAT (`SHOTGLASS_BLESS=1` rebuilds them).
        #[test]
        fn the_checked_in_modules_are_their_wat() {
            let dir =
                std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/films/stages/fx");
            for name in ["echo", "counter", "trap", "duck", "picky", "lag", "longlag"] {
                let wat = std::fs::read_to_string(dir.join(format!("{name}.wat"))).unwrap();
                let built = wat::parse_str(&wat).unwrap();
                let path = dir.join(format!("{name}.wasm"));
                if std::env::var_os("SHOTGLASS_BLESS").is_some() {
                    std::fs::write(&path, &built).unwrap();
                }
                let file = std::fs::read(&path).unwrap_or_default();
                assert!(
                    built == file,
                    "tests/films/stages/fx/{name}.wasm is stale: rebuild it from {name}.wat \n                     (SHOTGLASS_BLESS=1 cargo test the_checked_in_modules) and re-bless \n                     the stages golden if it's the echo or the duck"
                );
                let meta = std::fs::read_to_string(dir.join(format!("{name}.json"))).unwrap();
                Instance::new(
                    &Module::load(&built, Meta::parse(&meta).unwrap()).unwrap(),
                    48000,
                )
                .unwrap();
            }
        }

        fn run(inst: &mut Instance, input: &[f32]) -> Vec<f32> {
            let mut out = vec![0.0; input.len()];
            for (i, o) in input.chunks(BLOCK * 2).zip(out.chunks_mut(BLOCK * 2)) {
                inst.process(i, o).unwrap();
            }
            out
        }

        fn signal(n: usize) -> Vec<f32> {
            (0..n * 2)
                .map(|i| if i % 997 < 3 { 0.8 } else { 0.0 })
                .collect()
        }

        /// `sg_latency_frames`: read after init (per rate), the lag module delays by
        /// what it says, a wrong signature or a latency past one second is refused.
        #[test]
        fn latency_is_read_and_checked() {
            let dir =
                std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/films/stages/fx");
            let wat = std::fs::read_to_string(dir.join("lag.wat")).unwrap();
            let meta =
                Meta::parse(&std::fs::read_to_string(dir.join("lag.json")).unwrap()).unwrap();
            let m = Module::load(&wat::parse_str(&wat).unwrap(), meta.clone()).unwrap();
            assert_eq!(m.latency(48000).unwrap(), 100);
            assert_eq!(m.latency(44100).unwrap(), 100);
            let mut inst = Instance::new(&m, 48000).unwrap();
            let x = signal(BLOCK * 10);
            let y = run(&mut inst, &x);
            assert_eq!(&y[..200], &[0.0; 200][..]);
            assert_eq!(&y[200..], &x[..x.len() - 200]);
            assert_eq!(echo().latency(48000).unwrap(), 0, "no export: no latency");
            // The tail: 100 / rate seconds, rounded up to frames (never short).
            for rate in [48000, 44100] {
                let t = m.tail(rate).unwrap().unwrap();
                assert!((100..=101).contains(&t), "{rate}: {t}");
            }
            assert_eq!(echo().tail(48000).unwrap(), None, "no export: no promise");
            let tail_wat = |f: &str| {
                let start = wat.find("  (func (export \"sg_tail_seconds\")").unwrap();
                let end = start + wat[start..].find("))))\n").unwrap() + 5;
                format!("{}{f}\n{}", &wat[..start], &wat[end..])
            };
            let e = Module::load(
                &wat::parse_str(tail_wat(
                    "(func (export \"sg_tail_seconds\") (param i32) (result i32) i32.const 1)",
                ))
                .unwrap(),
                meta.clone(),
            )
            .unwrap_err();
            assert!(format!("{e:#}").contains("(i32) -> (f32)"), "{e:#}");
            for bad in ["-1", "nan", "61"] {
                let m = Module::load(
                    &wat::parse_str(tail_wat(&format!(
                        "(func (export \"sg_tail_seconds\") (param i32) (result f32) f32.const {bad})"
                    )))
                    .unwrap(),
                    meta.clone(),
                )
                .unwrap();
                let e = m.tail(48000).unwrap_err();
                assert!(format!("{e:#}").contains("0 to 60 seconds"), "{bad}: {e:#}");
            }
            let with = |f: &str| {
                wat.replace(
                    "(func (export \"sg_latency_frames\") (param i32) (result i32) i32.const 100)",
                    f,
                )
            };
            let e = Module::load(
                &wat::parse_str(with(
                    "(func (export \"sg_latency_frames\") (result i32) i32.const 1)",
                ))
                .unwrap(),
                meta.clone(),
            )
            .unwrap_err();
            assert!(format!("{e:#}").contains("(i32) -> (i32)"), "{e:#}");
            let big = Module::load(
                &wat::parse_str(with(
                    "(func (export \"sg_latency_frames\") (param i32) (result i32) i32.const 48001)",
                ))
                .unwrap(),
                meta.clone(),
            )
            .unwrap();
            let e = big.latency(48000).unwrap_err();
            assert!(format!("{e:#}").contains("0 to 48000 frames"), "{e:#}");
            let neg = Module::load(
                &wat::parse_str(with(
                    "(func (export \"sg_latency_frames\") (param i32) (result i32) i32.const -1)",
                ))
                .unwrap(),
                meta,
            )
            .unwrap();
            assert!(neg.latency(48000).is_err());
        }

        #[test]
        fn snapshot_restore_and_reset_are_exact() {
            let m = echo();
            let mut a = Instance::new(&m, 48000).unwrap();
            let x = signal(BLOCK * 400);
            let whole = run(&mut a, &x);
            assert!(whole.iter().any(|v| *v != 0.0));
            a.reset();
            let half = BLOCK * 2 * 200;
            let first = run(&mut a, &x[..half]);
            let snap = a.snapshot();
            let rest = run(&mut a, &x[half..]);
            assert_eq!([first.clone(), rest.clone()].concat(), whole);
            // Somewhere else, then back to the checkpoint.
            run(&mut a, &x[..half]);
            a.restore(&snap).unwrap();
            assert_eq!(run(&mut a, &x[half..]), rest);
            a.reset();
            assert_eq!(run(&mut a, &x[..half]), first);
        }

        #[test]
        fn params_by_index() {
            let m = echo();
            let x = signal(BLOCK * 50);
            let mut a = Instance::new(&m, 48000).unwrap();
            let dry = run(&mut a, &x);
            let mut b = Instance::new(&m, 48000).unwrap();
            b.set_param(m.meta.param("mix").unwrap().index, 0.0)
                .unwrap();
            let wet = run(&mut b, &x);
            assert_ne!(dry, wet);
        }

        #[test]
        fn modules_that_break_the_abi_are_refused() {
            let meta = Meta::parse(r#"{"size":0,"inputs":2,"outputs":2}"#).unwrap();
            let load = |wat: &str| {
                Module::load(&wat::parse_str(wat).unwrap(), meta.clone())
                    .map(|_| ())
                    .unwrap_err()
                    .to_string()
            };
            let abi = r#"
                (memory (export "memory") 1)
                (func (export "init") (param i32 i32))
                (func (export "setParamValue") (param i32 i32 f32))
                (func (export "getNumInputs") (param i32) (result i32) i32.const 2)
                (func (export "getNumOutputs") (param i32) (result i32) i32.const 2)"#;
            let e = load(&format!("(module {abi})"));
            assert!(e.contains("compute"), "{e}");
            let e = load(&format!(
                r#"(module (import "env" "clock" (func (result f64))) {abi}
                   (func (export "compute") (param i32 i32 i32 i32)))"#
            ));
            assert!(e.contains("env.clock"), "{e}");
            let e = load(&format!(
                r#"(module (import "env" "_sinf" (func (param f64) (result f64))) {abi}
                   (func (export "compute") (param i32 i32 i32 i32)))"#
            ));
            assert!(e.contains("env._sinf"), "a wrongly typed maths import: {e}");
            // Mono is refused by the metadata too.
            let mono = Meta::parse(r#"{"size":0,"inputs":1,"outputs":1}"#).unwrap();
            let e = Module::load(&wat::parse_str(ECHO_WAT).unwrap(), mono)
                .unwrap_err()
                .to_string();
            assert!(e.contains("stereo"), "{e}");
        }

        #[test]
        fn a_runaway_module_runs_out_of_fuel() {
            let meta = Meta::parse(r#"{"size":0,"inputs":2,"outputs":2}"#).unwrap();
            let m = Module::load(
                &wat::parse_str(
                    r#"(module
                (memory (export "memory") 1)
                (func (export "init") (param i32 i32))
                (func (export "setParamValue") (param i32 i32 f32))
                (func (export "getNumInputs") (param i32) (result i32) i32.const 2)
                (func (export "getNumOutputs") (param i32) (result i32) i32.const 2)
                (func (export "compute") (param i32 i32 i32 i32) (loop br 0)))"#,
                )
                .unwrap(),
                meta,
            )
            .unwrap();
            let e = format!("{:#}", Instance::new(&m, 48000).err().unwrap());
            assert!(e.contains("trial block") && e.contains("fuel"), "{e}");
        }

        /// State checkpoints can't restore is refused at load (and `restore` covers
        /// what is allowed: exported mutable globals).
        #[test]
        fn hidden_state_is_refused_and_exported_globals_are_restored() {
            let meta = Meta::parse(r#"{"size":0,"inputs":2,"outputs":2}"#).unwrap();
            let abi = r#"
                (memory (export "memory") 1)
                (func (export "init") (param i32 i32))
                (func (export "setParamValue") (param i32 i32 f32))
                (func (export "getNumInputs") (param i32) (result i32) i32.const 2)
                (func (export "getNumOutputs") (param i32) (result i32) i32.const 2)"#;
            // A counter in a global, written to both outputs: state that a checkpoint
            // must cover.
            let counter = |export: &str| {
                format!(
                    r#"(module {abi}
                    (global $n {export} (mut f32) (f32.const 0))
                    (func (export "compute") (param i32 i32 i32 i32)
                      (global.set $n (f32.add (global.get $n) (f32.const 1)))
                      (f32.store (i32.load (local.get 3)) (global.get $n))
                      (f32.store (i32.load offset=4 (local.get 3)) (global.get $n))))"#
                )
            };
            let load = |w: &str| Module::load(&wat::parse_str(w).unwrap(), meta.clone());
            let e = load(&counter("")).unwrap_err().to_string();
            assert!(e.contains("private mutable global"), "{e}");
            let m = load(&counter(r#"(export "n")"#)).unwrap();
            let mut i = Instance::new(&m, 48000).unwrap();
            let x = [0.0; 2];
            let mut o = [0.0; 2];
            i.process(&x, &mut o).unwrap();
            let snap = i.snapshot();
            assert!(
                snap.bytes() > 65536 && snap.bytes() == i.state_bytes(),
                "the budget counts the global's value too"
            );
            i.process(&x, &mut o).unwrap();
            assert_eq!(o[0], 2.0, "the trial block didn't leave state behind");
            i.restore(&snap).unwrap();
            i.process(&x, &mut o).unwrap();
            assert_eq!(o[0], 2.0, "a restore brings the global back");
            i.reset();
            i.process(&x, &mut o).unwrap();
            assert_eq!(o[0], 1.0, "a reset too");
            for op in [
                "(table.set $t (i32.const 0) (ref.null func))",
                "(drop (table.grow $t (ref.null func) (i32.const 1)))",
                "(data.drop $d)",
            ] {
                let w = format!(
                    r#"(module {abi} (table $t 1 funcref) (data $d "x")
                    (func (export "compute") (param i32 i32 i32 i32) {op}))"#
                );
                let e = load(&w).unwrap_err().to_string();
                assert!(e.contains("tables or segments"), "{op}: {e}");
            }
        }

        /// Memory may grow in `init`; afterwards `memory.grow` fails (-1) for good, so a
        /// module that tries later (here: only on loud input, after the trial block)
        /// keeps one size, and restores and resets still work.
        #[test]
        fn memory_grows_only_in_init() {
            let meta = Meta::parse(r#"{"size":0,"inputs":2,"outputs":2}"#).unwrap();
            let m = Module::load(
                &wat::parse_str(
                    r#"(module
                (memory (export "memory") 1)
                (func (export "init") (param i32 i32) (drop (memory.grow (i32.const 1))))
                (func (export "setParamValue") (param i32 i32 f32))
                (func (export "getNumInputs") (param i32) (result i32) i32.const 2)
                (func (export "getNumOutputs") (param i32) (result i32) i32.const 2)
                (func (export "compute") (param i32 i32 i32 i32)
                  (local $g f32)
                  (local.set $g (f32.const 0))
                  (if (f32.gt (f32.load (i32.load (local.get 2))) (f32.const 0.5))
                    (then (local.set $g (f32.convert_i32_s (memory.grow (i32.const 1))))))
                  (f32.store (i32.load (local.get 3)) (local.get $g))
                  (f32.store (i32.load offset=4 (local.get 3)) (f32.convert_i32_s (memory.size)))))"#,
                )
                .unwrap(),
                meta,
            )
            .unwrap();
            let mut i = Instance::new(&m, 48000).unwrap();
            let size = i.state_bytes();
            let snap = i.snapshot();
            assert_eq!(snap.bytes(), size);
            let mut o = [0.0; 2];
            i.process(&[0.9, 0.9], &mut o).unwrap();
            assert_eq!(o, [-1.0, 2.0], "the grow fails; still 2 pages (1 + init's)");
            assert_eq!(i.state_bytes(), size);
            i.restore(&snap).unwrap();
            i.reset();
            i.process(&[0.9, 0.9], &mut o).unwrap();
            assert_eq!(o, [-1.0, 2.0]);
        }

        #[test]
        fn a_second_memory_is_refused() {
            let meta = Meta::parse(r#"{"size":0,"inputs":2,"outputs":2}"#).unwrap();
            let w = r#"(module
                (memory (export "memory") 1)
                (memory $hidden 1)
                (func (export "init") (param i32 i32))
                (func (export "setParamValue") (param i32 i32 f32))
                (func (export "getNumInputs") (param i32) (result i32) i32.const 2)
                (func (export "getNumOutputs") (param i32) (result i32) i32.const 2)
                (func (export "compute") (param i32 i32 i32 i32)
                  (i32.store $hidden (i32.const 0)
                    (i32.add (i32.load $hidden (i32.const 0)) (i32.const 1)))))"#;
            let e = Module::load(&wat::parse_str(w).unwrap(), meta)
                .unwrap_err()
                .to_string();
            assert!(e.contains("2 memories"), "{e}");
        }

        #[test]
        fn too_much_memory_is_refused() {
            let meta = Meta::parse(r#"{"size":0,"inputs":2,"outputs":2}"#).unwrap();
            let m = Module::load(
                &wat::parse_str(
                    r#"(module
                (memory (export "memory") 300)
                (func (export "init") (param i32 i32))
                (func (export "setParamValue") (param i32 i32 f32))
                (func (export "getNumInputs") (param i32) (result i32) i32.const 2)
                (func (export "getNumOutputs") (param i32) (result i32) i32.const 2)
                (func (export "compute") (param i32 i32 i32 i32)))"#,
                )
                .unwrap(),
                meta,
            )
            .unwrap();
            let e = Instance::new(&m, 48000).err().unwrap().to_string();
            assert!(e.contains("MiB"), "{e}");
        }
    }
}
