//! UI-thread Lisp builtins, async compute bridge, and live synth preview
//! primitives for the Synth Explorer (`content/packages/alez.explorer`).
//!
//! All creative exploration rules (preset screening, modal seeding, 4-branch
//! sprout, multi-sample blending, novelty/diversity selection, and garden
//! layout) live in hot-reloadable Lisp. This module supplies only the fast
//! native compute primitives and real-time audio/snapshot plumbing:
//!   - Sync natives: CMA-ES (`explorer-cma-*`), log/linear param transforms,
//!     instrument display name formatting, sample resolution.
//!   - Async workers: `.dylib` pool compilation + role probing, target WAV
//!     modal/perceptual analysis, parallel 10-thread multi-target batch eval.
//!   - Live preview & commit: `slot.defaults` + `send_instrument_param` +
//!     `publish_scheduler_snapshot()`, auto-releasing preview notes, undoable
//!     Apply/Revert, and role-brush state sync for `eseq.kinds:explorer`.

use crate::presented::present_explorer;
use crate::*;
use sequencer::explorer::{
    eval_batch_with_mode, hash_source_str, load_synth_presets, run_gpu_autograd_refine,
    score_batch_parallel, select_diverse_indices, sobol_samples, BatchEvalResult, CmaEs,
    ExplorerDylibPool, ExplorerGpuRenderSession, ExplorerTarget, GpuRenderKey, ParamRoleOverrides,
    ParamTransform, ProbedParamRoles, ScoreMode,
};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};

// ── Thread-local CMA-ES handle table (UI thread only) ──────────────────────

struct CmaRegistry {
    next_id: u64,
    instances: HashMap<u64, CmaEs>,
}

impl Default for CmaRegistry {
    fn default() -> Self {
        Self {
            next_id: 1,
            instances: HashMap::new(),
        }
    }
}

thread_local! {
    static CMA_REGISTRY: RefCell<CmaRegistry> = RefCell::new(CmaRegistry::default());
}

fn value_to_f64_vec(val: &Value) -> Result<Vec<f64>, String> {
    let Value::List(items) = val else {
        return Err("expected a list of numbers".to_string());
    };
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        match &*item.borrow() {
            Value::Number(n) if n.is_finite() => out.push(*n),
            _ => return Err("list must contain finite numbers".to_string()),
        }
    }
    Ok(out)
}

fn f64_vec_to_value(xs: &[f64]) -> Value {
    Value::List(
        xs.iter()
            .map(|&v| Rc::new(RefCell::new(Value::Number(v))))
            .collect(),
    )
}

fn str_list_value(items: &[String]) -> Value {
    Value::List(
        items
            .iter()
            .map(|s| Rc::new(RefCell::new(Value::String(s.clone()))))
            .collect(),
    )
}

fn map_val<I, K>(entries: I) -> Value
where
    I: IntoIterator<Item = (K, Value)>,
    K: Into<String>,
{
    Value::Map(
        entries
            .into_iter()
            .map(|(k, v)| (k.into(), Rc::new(RefCell::new(v))))
            .collect(),
    )
}

/// Register pure synchronous Synth Explorer math/CMA-ES/helper natives.
pub(crate) fn register_natives(runtime: &mut Runtime) {
    runtime.register_native_with_docs(
        "explorer-cma-new",
        "(explorer-cma-new x0 sigma pop-size seed)",
        "Create a Hansen CMA-ES optimizer handle over normalized [0,1]^D space.",
        |args, _ctx| {
            if args.len() < 4 {
                return Err("explorer-cma-new expects (x0 sigma pop-size seed)".to_string());
            }
            let x0 = value_to_f64_vec(&args[0])?;
            if x0.is_empty() {
                return Err("explorer-cma-new: x0 must be non-empty".to_string());
            }
            let Value::Number(sigma) = args[1] else {
                return Err("explorer-cma-new: sigma must be a number".to_string());
            };
            let Value::Number(pop) = args[2] else {
                return Err("explorer-cma-new: pop-size must be a number".to_string());
            };
            let Value::Number(seed) = args[3] else {
                return Err("explorer-cma-new: seed must be a number".to_string());
            };
            let opt = CmaEs::new(x0, sigma.clamp(0.005, 0.8), (pop as usize).clamp(4, 64), seed as u64);
            let id = CMA_REGISTRY.with(|reg| {
                let mut reg = reg.borrow_mut();
                // Keep registry bounded if a hot-reloaded script forgets to free.
                if reg.instances.len() > 256 {
                    let oldest = reg.instances.keys().copied().min();
                    if let Some(k) = oldest {
                        reg.instances.remove(&k);
                    }
                }
                let id = reg.next_id;
                reg.next_id += 1;
                reg.instances.insert(id, opt);
                id
            });
            Ok(Value::Number(id as f64))
        },
    );

    runtime.register_native_with_docs(
        "explorer-cma-ask",
        "(explorer-cma-ask cma-id)",
        "Sample the next generation of normalized [0,1]^D candidate vectors from a CMA-ES handle.",
        |args, _ctx| {
            let Some(Value::Number(id)) = args.first() else {
                return Err("explorer-cma-ask expects a cma-id".to_string());
            };
            let cands = CMA_REGISTRY.with(|reg| {
                let mut reg = reg.borrow_mut();
                reg.instances
                    .get_mut(&(*id as u64))
                    .map(|opt| opt.ask())
                    .ok_or_else(|| format!("unknown cma-id {}", *id as u64))
            })?;
            Ok(Value::List(
                cands
                    .iter()
                    .map(|z| Rc::new(RefCell::new(f64_vec_to_value(z))))
                    .collect(),
            ))
        },
    );

    runtime.register_native_with_docs(
        "explorer-cma-tell",
        "(explorer-cma-tell cma-id xs losses)",
        "Update a CMA-ES handle with evaluated candidate vectors and scalar losses.",
        |args, _ctx| {
            if args.len() < 3 {
                return Err("explorer-cma-tell expects (cma-id xs losses)".to_string());
            }
            let Value::Number(id) = args[0] else {
                return Err("explorer-cma-tell: cma-id must be a number".to_string());
            };
            let Value::List(x_items) = &args[1] else {
                return Err("explorer-cma-tell: xs must be a list of vectors".to_string());
            };
            let mut xs = Vec::with_capacity(x_items.len());
            for item in x_items {
                xs.push(value_to_f64_vec(&item.borrow())?);
            }
            let losses_f64 = value_to_f64_vec(&args[2])?;
            let losses: Vec<f32> = losses_f64.into_iter().map(|v| v as f32).collect();
            CMA_REGISTRY.with(|reg| {
                let mut reg = reg.borrow_mut();
                let opt = reg
                    .instances
                    .get_mut(&(id as u64))
                    .ok_or_else(|| format!("unknown cma-id {}", id as u64))?;
                opt.tell(&xs, &losses);
                Ok::<(), String>(())
            })?;
            Ok(Value::Nil)
        },
    );

    runtime.register_native_with_docs(
        "explorer-cma-free",
        "(explorer-cma-free cma-id)",
        "Release a CMA-ES optimizer handle.",
        |args, _ctx| {
            if let Some(Value::Number(id)) = args.first() {
                CMA_REGISTRY.with(|reg| {
                    reg.borrow_mut().instances.remove(&(*id as u64));
                });
            }
            Ok(Value::Nil)
        },
    );

    runtime.register_native_with_docs(
        "explorer-param-to-z",
        "(explorer-param-to-z val min max [unit])",
        "Map a stored synth parameter value into normalized [0,1] search space (log-scaled for Hz/ms).",
        |args, _ctx| {
            if args.len() < 3 {
                return Err("explorer-param-to-z expects (val min max [unit])".to_string());
            }
            let (Value::Number(val), Value::Number(min), Value::Number(max)) =
                (&args[0], &args[1], &args[2])
            else {
                return Err("explorer-param-to-z expects numeric val, min, max".to_string());
            };
            let unit = match args.get(3) {
                Some(Value::String(s)) if !s.is_empty() => Some(s.as_str()),
                _ => None,
            };
            let t = ParamTransform::new(String::new(), *min as f32, *max as f32, unit);
            Ok(Value::Number(t.to_z(*val as f32)))
        },
    );

    runtime.register_native_with_docs(
        "explorer-param-from-z",
        "(explorer-param-from-z z min max [unit])",
        "Map a normalized [0,1] search coordinate back into a stored synth parameter value.",
        |args, _ctx| {
            if args.len() < 3 {
                return Err("explorer-param-from-z expects (z min max [unit])".to_string());
            }
            let (Value::Number(z), Value::Number(min), Value::Number(max)) =
                (&args[0], &args[1], &args[2])
            else {
                return Err("explorer-param-from-z expects numeric z, min, max".to_string());
            };
            let unit = match args.get(3) {
                Some(Value::String(s)) if !s.is_empty() => Some(s.as_str()),
                _ => None,
            };
            let t = ParamTransform::new(String::new(), *min as f32, *max as f32, unit);
            Ok(Value::Number(t.from_z(*z) as f64))
        },
    );

    runtime.register_native_with_docs(
        "explorer-display-instrument-name",
        "(explorer-display-instrument-name raw)",
        "Strip factory:/folder/@version qualifiers from a persisted instrument name.",
        |args, _ctx| {
            let Some(Value::String(raw)) = args.first() else {
                return Ok(Value::String(String::new()));
            };
            Ok(Value::String(display_instrument_name(raw)))
        },
    );

    runtime.register_native_with_docs(
        "explorer-resolve-sample",
        "(explorer-resolve-sample path)",
        "Resolve a sample reference to its absolute path and human display title.",
        |args, _ctx| {
            let Some(Value::String(path_str)) = args.first() else {
                return Ok(Value::Nil);
            };
            let resolved = sequencer::app_paths::resolve_sample_ref(Path::new(path_str));
            if !resolved.is_file() {
                return Ok(Value::Nil);
            }
            let title = sequencer::sample_db::display_title_for_sample_path(&resolved)
                .or_else(|| {
                    resolved
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .map(str::to_string)
                })
                .unwrap_or_else(|| "Sample".to_string());
            Ok(map_val([
                ("path", Value::String(resolved.to_string_lossy().into_owned())),
                ("title", Value::String(title)),
            ]))
        },
    );

    runtime.register_native_with_docs(
        "explorer-params-get",
        "(explorer-params-get params name default)",
        "Read a numeric parameter value by string key from a param dict.",
        |args, _ctx| {
            if args.len() < 2 {
                return Err("explorer-params-get expects (params name [default])".to_string());
            }
            let default = args.get(2).cloned().unwrap_or(Value::Nil);
            let Value::Map(map) = &args[0] else {
                return Ok(default);
            };
            let key = match &args[1] {
                Value::String(s) | Value::Keyword(s) => s.as_str(),
                _ => return Ok(default),
            };
            Ok(map
                .get(key)
                .map(|cell| cell.borrow().clone())
                .unwrap_or(default))
        },
    );

    runtime.register_native_with_docs(
        "explorer-params-merge",
        "(explorer-params-merge base pairs-or-dict)",
        "Return a copy of param dict `base` with overrides from a dict or list of (name value) pairs.",
        |args, _ctx| {
            if args.len() < 2 {
                return Err("explorer-params-merge expects (base overrides)".to_string());
            }
            let mut out: HashMap<String, Rc<RefCell<Value>>> = match &args[0] {
                Value::Map(m) => m
                    .iter()
                    .map(|(k, v)| (k.clone(), Rc::new(RefCell::new(v.borrow().clone()))))
                    .collect(),
                _ => HashMap::new(),
            };
            match &args[1] {
                Value::Map(other) => {
                    for (k, v) in other {
                        out.insert(k.clone(), Rc::new(RefCell::new(v.borrow().clone())));
                    }
                }
                Value::List(pairs) => {
                    for pair in pairs {
                        if let Value::List(items) = &*pair.borrow() {
                            if items.len() >= 2 {
                                let key = match &*items[0].borrow() {
                                    Value::String(s) | Value::Keyword(s) => Some(s.clone()),
                                    _ => None,
                                };
                                if let Some(k) = key {
                                    out.insert(k, Rc::new(RefCell::new(items[1].borrow().clone())));
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
            Ok(Value::Map(out))
        },
    );

    runtime.register_native_with_docs(
        "explorer-morph-params",
        "(explorer-morph-params a b t discrete-names)",
        "Interpolate two synth param dicts (snapping discrete params at t >= 0.5).",
        |args, _ctx| {
            if args.len() < 3 {
                return Err("explorer-morph-params expects (a b t [discrete-names])".to_string());
            }
            let to_map = |val: &Value| -> BTreeMap<String, f32> {
                let mut m = BTreeMap::new();
                if let Value::Map(map) = val {
                    for (k, cell) in map {
                        if let Value::Number(n) = &*cell.borrow() {
                            if n.is_finite() {
                                m.insert(k.clone(), *n as f32);
                            }
                        }
                    }
                }
                m
            };
            let a = to_map(&args[0]);
            let b = to_map(&args[1]);
            let t = match args[2] {
                Value::Number(n) if n.is_finite() => n as f32,
                _ => 0.5,
            };
            let mut discrete = BTreeSet::new();
            if let Some(Value::List(items)) = args.get(3) {
                for item in items {
                    if let Value::String(s) | Value::Keyword(s) = &*item.borrow() {
                        discrete.insert(s.clone());
                    }
                }
            }
            let blended = sequencer::explorer::morph_params(&a, &b, t, &discrete);
            Ok(map_val(
                blended
                    .into_iter()
                    .map(|(k, v)| (k, Value::Number(v as f64))),
            ))
        },
    );

    runtime.register_native_with_docs(
        "explorer-now-ms",
        "(explorer-now-ms)",
        "Current wall-clock time in milliseconds (useful for fresh RNG seeds).",
        |_args, _ctx| {
            let ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as f64)
                .unwrap_or(0.0);
            Ok(Value::Number(ms))
        },
    );

    runtime.register_native_with_docs(
        "explorer-sobol-samples",
        "(explorer-sobol-samples dim count [seed])",
        "Generate `count` scrambled Joe-Kuo Sobol points in (0, 1)^dim for global prior screening.",
        |args, _ctx| {
            if args.len() < 2 {
                return Err("explorer-sobol-samples expects (dim count [seed])".to_string());
            }
            let dim = match args[0] {
                Value::Number(n) if n.is_finite() && n >= 1.0 => (n as usize).clamp(1, 128),
                _ => return Err("explorer-sobol-samples dim must be >= 1".to_string()),
            };
            let count = match args[1] {
                Value::Number(n) if n.is_finite() && n >= 1.0 => (n as usize).clamp(1, 16_384),
                _ => return Err("explorer-sobol-samples count must be >= 1".to_string()),
            };
            let seed = args
                .get(2)
                .and_then(|v| match v {
                    Value::Number(n) if n.is_finite() => Some(*n as u64),
                    _ => None,
                })
                .unwrap_or(42);
            let pts = sobol_samples(dim, count, seed);
            Ok(Value::List(
                pts.into_iter()
                    .map(|p| {
                        Rc::new(RefCell::new(Value::List(
                            p.into_iter()
                                .map(|x| Rc::new(RefCell::new(Value::Number(x as f64))))
                                .collect(),
                        )))
                    })
                    .collect(),
            ))
        },
    );

    runtime.register_native_with_docs(
        "explorer-pick-diverse",
        "(explorer-pick-diverse points scores k [min-rms-dist])",
        "Select up to `k` indices with lowest scores separated by at least `min-rms-dist` in [0, 1]^D.",
        |args, _ctx| {
            if args.len() < 3 {
                return Err(
                    "explorer-pick-diverse expects (points scores k [min-rms-dist])".to_string(),
                );
            }
            let points = match &args[0] {
                Value::List(rows) => rows
                    .iter()
                    .map(|r| match &*r.borrow() {
                        Value::List(cols) => cols
                            .iter()
                            .map(|c| match &*c.borrow() {
                                Value::Number(n) if n.is_finite() => *n as f32,
                                _ => 0.5,
                            })
                            .collect::<Vec<f32>>(),
                        _ => Vec::new(),
                    })
                    .collect::<Vec<Vec<f32>>>(),
                _ => return Err("explorer-pick-diverse points must be a list".to_string()),
            };
            let scores = match &args[1] {
                Value::List(items) => items
                    .iter()
                    .map(|c| match &*c.borrow() {
                        Value::Number(n) if n.is_finite() => *n as f32,
                        _ => f32::INFINITY,
                    })
                    .collect::<Vec<f32>>(),
                _ => return Err("explorer-pick-diverse scores must be a list".to_string()),
            };
            let k = match args[2] {
                Value::Number(n) if n.is_finite() && n >= 1.0 => (n as usize).clamp(1, 64),
                _ => 4,
            };
            let min_dist = args
                .get(3)
                .and_then(|v| match v {
                    Value::Number(n) if n.is_finite() => Some(*n as f32),
                    _ => None,
                })
                .unwrap_or(0.18);
            let chosen = select_diverse_indices(&points, &scores, k, min_dist);
            Ok(Value::List(
                chosen
                    .into_iter()
                    .map(|idx| Rc::new(RefCell::new(Value::Number(idx as f64))))
                    .collect(),
            ))
        },
    );
}

// ── Async Worker Bridge & Session State ────────────────────────────────────

pub(crate) struct ParamMeta {
    pub name: String,
    pub min: f32,
    pub max: f32,
    pub default: f32,
    pub unit: String,
    pub discrete: bool,
    pub value: f32,
    pub is_gain: bool,
    pub is_expressive: bool,
}

enum ExplorerWorkerOutcome {
    PoolReady {
        cache_key: String,
        track: usize,
        instrument_name: String,
        display_name: String,
        pool: Arc<ExplorerDylibPool>,
        params: Vec<ParamMeta>,
        presets: Vec<(String, BTreeMap<String, f32>)>,
        probed: ProbedParamRoles,
    },
    TargetReady {
        path: PathBuf,
        title: String,
        target: Arc<ExplorerTarget>,
    },
    BatchEvaluated {
        results: Vec<BatchEvalResult>,
        backend: String,
        eval_ms: f64,
    },
    GpuRefineReady {
        candidates: Vec<BTreeMap<String, f32>>,
        results: Vec<BatchEvalResult>,
        steps: usize,
        learnable_count: usize,
        init_loss: f32,
        final_loss: f32,
        gpu_ms: f64,
    },
    Error(String),
}

struct PendingExplorerTask {
    generation: u64,
    cancel: Arc<AtomicBool>,
    receiver: mpsc::Receiver<ExplorerWorkerOutcome>,
    callback: Value,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AutoBackendChoice {
    Metal,
    CpuFaster,
    GpuUnsupported,
}

pub(crate) struct ExplorerSessionState {
    next_handle_id: u64,
    pub(crate) generation: u64,
    pub(crate) pools: HashMap<u64, Arc<ExplorerDylibPool>>,
    pool_by_key: HashMap<String, u64>,
    pub(crate) targets: HashMap<u64, Arc<ExplorerTarget>>,
    target_by_path: HashMap<PathBuf, u64>,
    pub(crate) target_paths: HashMap<u64, PathBuf>,
    gpu_renderer: Arc<Mutex<Option<ExplorerGpuRenderSession>>>,
    backend_choice: Arc<Mutex<HashMap<u64, AutoBackendChoice>>>,
    pending_tasks: Vec<PendingExplorerTask>,
    pub(crate) detected_pitch_params: Vec<String>,
    pub(crate) detected_decay_params: Vec<String>,
    pub(crate) roles: ParamRoleOverrides,
    pub(crate) map_mode: String,
    pub(crate) last_preview_transpose: Option<(usize, f32)>,
    pub(crate) pending_note_off: Option<(Instant, usize, f32)>,
    pub(crate) last_snapshot_publish: Option<Instant>,
    pub(crate) saved_original_defaults: Option<(usize, Vec<f32>)>,
}

impl Default for ExplorerSessionState {
    fn default() -> Self {
        Self {
            next_handle_id: 1,
            generation: 1,
            pools: HashMap::new(),
            pool_by_key: HashMap::new(),
            targets: HashMap::new(),
            target_by_path: HashMap::new(),
            target_paths: HashMap::new(),
            gpu_renderer: Arc::new(Mutex::new(None)),
            backend_choice: Arc::new(Mutex::new(HashMap::new())),
            pending_tasks: Vec::new(),
            detected_pitch_params: Vec::new(),
            detected_decay_params: Vec::new(),
            roles: ParamRoleOverrides::default(),
            map_mode: String::new(),
            last_preview_transpose: None,
            pending_note_off: None,
            last_snapshot_publish: None,
            saved_original_defaults: None,
        }
    }
}

impl ExplorerSessionState {
    pub(crate) fn is_active(&self) -> bool {
        !self.pending_tasks.is_empty() || self.pending_note_off.is_some()
    }

    pub(crate) fn cancel_all_tasks(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        for task in self.pending_tasks.drain(..) {
            task.cancel.store(true, Ordering::Relaxed);
        }
    }

    fn alloc_id(&mut self) -> u64 {
        let id = self.next_handle_id;
        self.next_handle_id += 1;
        id
    }
}

pub(crate) fn display_instrument_name(raw: &str) -> String {
    let without_origin = raw.split_once(':').map(|(_, rest)| rest).unwrap_or(raw);
    let without_ver = without_origin
        .rsplit_once('@')
        .filter(|(_, ver)| !ver.is_empty() && ver.chars().all(|c| c.is_ascii_digit()))
        .map(|(head, _)| head)
        .unwrap_or(without_origin);
    without_ver
        .rsplit('/')
        .next()
        .unwrap_or(without_ver)
        .trim()
        .to_string()
}

fn is_output_gain_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "master_vol" | "master_volume" | "volume" | "gain" | "output_gain" | "amp_gain" | "level"
    ) || lower.ends_with("_master_vol")
        || lower.ends_with("master_gain")
}

fn is_expressive_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.contains("vel_")
        || lower.contains("velocity")
        || lower.contains("aftertouch")
        || lower.contains("modwheel")
        || lower.contains("pitch_bend")
        || lower.contains("pan")
        || lower.contains("drift")
}

/// Start async `.dylib` pool preparation + audio perturbation role probing for `track`.
pub(crate) fn start_prepare_pool(
    app: &app::App,
    sessions: &mut EditSessionState,
    track: usize,
    callback: Value,
) -> Result<(), String> {
    if app.graph.track_instrument_types.get(track)
        != Some(&sequencer::sequencer::InstrumentType::Custom)
    {
        return Err("Select a synth / custom instrument track to explore".to_string());
    }
    let instrument_name = current_custom_instrument_name(app, track)
        .ok_or_else(|| "Selected track has no custom instrument loaded".to_string())?;
    let dsp_source = sequencer::lisp_host::load_instrument_source(&instrument_name)
        .map_err(|e| format!("Could not load DSP source for '{instrument_name}': {e}"))?;
    let dsp_path = sequencer::lisp_host::instrument_source_path(&instrument_name)
        .map_err(|e| format!("Could not locate DSP path for '{instrument_name}': {e}"))?;
    let asset_base = dsp_path.parent().map(|p| p.to_path_buf());

    let descriptor = app
        .graph
        .instrument_descriptors
        .get(track)
        .ok_or_else(|| "Track has no instrument descriptor".to_string())?;
    let slot = app
        .state
        .pattern
        .instrument_slots
        .get(track)
        .ok_or_else(|| "Track has no instrument parameter slot".to_string())?;
    let count = (slot.num_params.load(Ordering::Relaxed) as usize).min(descriptor.params.len());

    let mut current_params = BTreeMap::new();
    let mut param_metas = Vec::new();
    for (idx, param) in descriptor.params.iter().take(count).enumerate() {
        if param.name.starts_with("__host_")
            || param.name.starts_with("__dgen_")
            || param.name.starts_with("mod ")
        {
            continue;
        }
        let value = slot.defaults.get(idx);
        let discrete = matches!(
            param.kind,
            sequencer::effects::ParamKind::Boolean | sequencer::effects::ParamKind::Enum { .. }
        );
        let unit = match &param.kind {
            sequencer::effects::ParamKind::Continuous { unit } => {
                unit.clone().unwrap_or_default()
            }
            _ => String::new(),
        };
        current_params.insert(param.name.clone(), value);
        param_metas.push(ParamMeta {
            is_gain: is_output_gain_name(&param.name),
            is_expressive: is_expressive_name(&param.name),
            name: param.name.clone(),
            min: param.min,
            max: param.max,
            default: param.default,
            unit,
            discrete,
            value,
        });
    }

    let mut presets: Vec<(String, BTreeMap<String, f32>)> = Vec::new();
    if let Ok(loaded) = sequencer::lisp_host::load_instrument_presets(&instrument_name) {
        for p in loaded {
            presets.push((p.name, p.params));
        }
    }
    if presets.is_empty() {
        presets = load_synth_presets(&dsp_path);
    }

    let display_name = display_instrument_name(&instrument_name);
    let sample_rate = app.graph.sample_rate;
    let cache_key = format!("{instrument_name}@{sample_rate}:{}", dsp_source.len());
    let existing_pool = sessions
        .explorer
        .pool_by_key
        .get(&cache_key)
        .and_then(|id| sessions.explorer.pools.get(id).cloned());

    let cache_dir = sequencer::app_paths::app_paths()
        .user_data_root()
        .join("explorer-cache");
    let n_workers = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(8)
        .clamp(2, 10);

    let (tx, rx) = mpsc::channel();
    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_worker = Arc::clone(&cancel);
    let gen = sessions.explorer.generation;

    std::thread::Builder::new()
        .name("explorer-pool".to_string())
        .spawn(move || {
            let pool = match existing_pool {
                Some(p) => p,
                None => match ExplorerDylibPool::compile_or_load(
                    &dsp_source,
                    asset_base.as_deref(),
                    sample_rate,
                    &cache_dir,
                    n_workers,
                ) {
                    Ok(p) => Arc::new(p),
                    Err(err) => {
                        let _ = tx.send(ExplorerWorkerOutcome::Error(err));
                        return;
                    }
                },
            };
            if cancel_worker.load(Ordering::Relaxed) {
                return;
            }
            let probed = pool.probe_param_roles(&current_params, 110.0);
            if cancel_worker.load(Ordering::Relaxed) {
                return;
            }
            let _ = tx.send(ExplorerWorkerOutcome::PoolReady {
                cache_key,
                track,
                instrument_name,
                display_name,
                pool,
                params: param_metas,
                presets,
                probed,
            });
        })
        .map_err(|e| format!("failed to spawn explorer-pool thread: {e}"))?;

    sessions.explorer.pending_tasks.push(PendingExplorerTask {
        generation: gen,
        cancel,
        receiver: rx,
        callback,
    });
    Ok(())
}

/// Start async WAV loading, `DGenAnalysis` modal sweep, and perceptual target prep.
pub(crate) fn start_prepare_target(
    app: &app::App,
    sessions: &mut EditSessionState,
    path: PathBuf,
    title: String,
    callback: Value,
) -> Result<(), String> {
    let existing = sessions
        .explorer
        .target_by_path
        .get(&path)
        .and_then(|id| sessions.explorer.targets.get(id).cloned());

    let sample_rate = app.graph.sample_rate as f32;
    let dgen_tool = sequencer::app_paths::app_paths().dgenlisp_tool();
    let dgen_tool = if dgen_tool.exists() {
        Some(dgen_tool)
    } else {
        None
    };

    let (tx, rx) = mpsc::channel();
    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_worker = Arc::clone(&cancel);
    let gen = sessions.explorer.generation;

    std::thread::Builder::new()
        .name("explorer-target".to_string())
        .spawn(move || {
            let target = match existing {
                Some(t) => t,
                None => match ExplorerTarget::prepare(&path, sample_rate, dgen_tool.as_deref()) {
                    Ok(t) => Arc::new(t),
                    Err(err) => {
                        let _ = tx.send(ExplorerWorkerOutcome::Error(err));
                        return;
                    }
                },
            };
            if cancel_worker.load(Ordering::Relaxed) {
                return;
            }
            let _ = tx.send(ExplorerWorkerOutcome::TargetReady {
                path,
                title,
                target,
            });
        })
        .map_err(|e| format!("failed to spawn explorer-target thread: {e}"))?;

    sessions.explorer.pending_tasks.push(PendingExplorerTask {
        generation: gen,
        cancel,
        receiver: rx,
        callback,
    });
    Ok(())
}

/// Start async parallel render + multi-target perceptual evaluation.
/// Uses the compile-once Metal GPU batch worker when `backend` allows GPU and
/// the batch is large enough (`>= 64` in `"auto"`, or any size in `"gpu"`),
/// transparently falling back to the 10-core parallel `.dylib` pool if the
/// synth cannot lower to Metal lane-batching.
pub(crate) fn start_eval_batch(
    sessions: &mut EditSessionState,
    pool_id: u64,
    target_ids: &[u64],
    candidates: Vec<BTreeMap<String, f32>>,
    pitch_hz: f32,
    gate_frames: usize,
    total_frames: usize,
    mode: ScoreMode,
    backend: String,
    callback: Value,
) -> Result<(), String> {
    let pool = sessions
        .explorer
        .pools
        .get(&pool_id)
        .cloned()
        .ok_or_else(|| format!("Unknown explorer pool-id {pool_id}"))?;
    let mut targets = Vec::with_capacity(target_ids.len());
    for &tid in target_ids {
        let t = sessions
            .explorer
            .targets
            .get(&tid)
            .cloned()
            .ok_or_else(|| format!("Unknown explorer target-id {tid}"))?;
        targets.push(t);
    }

    let dgen_tool = sequencer::app_paths::app_paths().dgenlisp_tool();
    let dgen_tool = if dgen_tool.exists() {
        Some(dgen_tool)
    } else {
        None
    };
    let gpu_renderer = Arc::clone(&sessions.explorer.gpu_renderer);
    let backend_choice = Arc::clone(&sessions.explorer.backend_choice);

    let (tx, rx) = mpsc::channel();
    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_worker = Arc::clone(&cancel);
    let gen = sessions.explorer.generation;

    std::thread::Builder::new()
        .name("explorer-batch".to_string())
        .spawn(move || {
            if cancel_worker.load(Ordering::Relaxed) {
                return;
            }
            let t0 = Instant::now();
            let clamped_frames = total_frames.clamp(1024, sequencer::explorer::analysis::MAX_EXPLORER_FRAMES);
            let clamped_gate = gate_frames.clamp(64, clamped_frames);
            let explicit_gpu = backend == "gpu";
            let try_gpu = match backend.as_str() {
                "cpu" => false,
                "gpu" => !candidates.is_empty(),
                _ => candidates.len() >= 64,
            };

            let mut used_backend = "cpu";
            let mut results_opt: Option<Vec<BatchEvalResult>> = None;

            if try_gpu {
                if let Some(tool) = dgen_tool.as_deref() {
                    let cached_choice = backend_choice
                        .lock()
                        .ok()
                        .and_then(|m| m.get(&pool_id).copied());
                    let allow_gpu = match cached_choice {
                        Some(AutoBackendChoice::GpuUnsupported) => false,
                        Some(AutoBackendChoice::CpuFaster) => explicit_gpu,
                        Some(AutoBackendChoice::Metal) | None => true,
                    };
                    if allow_gpu {
                        // On the first auto batch for a synth, time one 10-core CPU wave
                        // (~15–25ms) so we compare empirical Metal GPU vs CPU throughput
                        // rather than blindly running heavy recursive synths on GPU.
                        let cpu_hits_per_sec = if !explicit_gpu && cached_choice.is_none() {
                            let probe_n = candidates.len().min(pool.voice_count.max(1));
                            let t_cpu = Instant::now();
                            let _ = eval_batch_with_mode(
                                &pool,
                                &targets,
                                &candidates[..probe_n],
                                pitch_hz,
                                clamped_gate,
                                clamped_frames,
                                mode,
                            );
                            let dt = t_cpu.elapsed().as_secs_f64().max(1e-4);
                            Some(probe_n as f64 / dt)
                        } else {
                            None
                        };

                        // Use a consistent lane width (256) so Metal compiles ONCE per
                        // synth+target session and serves Prior, Stage 1, and Stage 2
                        // without recompiling mid-run.
                        let lanes = 256usize;
                        let key = GpuRenderKey {
                            patch_hash: hash_source_str(&pool.effective_source),
                            lanes,
                            frames: clamped_frames,
                            gate_frames: clamped_gate,
                            pitch_centi_hz: (pitch_hz * 100.0).round() as i64,
                            sample_rate: pool.sample_rate.round() as u32,
                        };
                        if let Ok(mut guard) = gpu_renderer.lock() {
                            let need_spawn = match guard.as_ref() {
                                Some(sess) => sess.key != key,
                                None => true,
                            };
                            if need_spawn {
                                *guard = None;
                                match ExplorerGpuRenderSession::spawn(
                                    tool,
                                    &pool.effective_source,
                                    pool.asset_base.as_deref(),
                                    pool.sample_rate.round() as u32,
                                    lanes,
                                    clamped_frames,
                                    clamped_gate,
                                    pitch_hz,
                                    key,
                                ) {
                                    Ok(sess) => {
                                        // Heavy multi-voice recursive synths (e.g. Digi Syn)
                                        // take >4s to compile for Metal and spill GPU registers,
                                        // while 10-core CPU `.dylib` already exceeds 250 hits/s.
                                        if !explicit_gpu
                                            && sess.compile_ms > 3500.0
                                            && cpu_hits_per_sec.unwrap_or(0.0) >= 250.0
                                        {
                                            eprintln!(
                                                "explorer-auto: keeping 10-core CPU ({:.0} hits/s) over heavy Metal compile ({:.0}ms)",
                                                cpu_hits_per_sec.unwrap_or(0.0),
                                                sess.compile_ms
                                            );
                                            if let Ok(mut m) = backend_choice.lock() {
                                                m.insert(pool_id, AutoBackendChoice::CpuFaster);
                                            }
                                        } else {
                                            *guard = Some(sess);
                                        }
                                    }
                                    Err(err) => {
                                        eprintln!("explorer-gpu fallback to CPU: {err}");
                                        if let Ok(mut m) = backend_choice.lock() {
                                            m.insert(pool_id, AutoBackendChoice::GpuUnsupported);
                                        }
                                    }
                                }
                            }
                            if let Some(sess) = guard.as_mut() {
                                match sess.render_batch(&candidates) {
                                    Ok((flat_wavs, gpu_ms)) => {
                                        let scored = score_batch_parallel(
                                            &flat_wavs,
                                            candidates.len(),
                                            clamped_frames,
                                            pool.sample_rate,
                                            &targets,
                                            mode,
                                            pool.voice_count,
                                        );
                                        used_backend = "metal";
                                        results_opt = Some(scored);
                                        if let Some(cpu_hps) = cpu_hits_per_sec {
                                            let gpu_hps = candidates.len() as f64
                                                / (gpu_ms / 1000.0).max(1e-4);
                                            let choice = if gpu_hps >= cpu_hps * 1.15 {
                                                AutoBackendChoice::Metal
                                            } else {
                                                AutoBackendChoice::CpuFaster
                                            };
                                            if choice == AutoBackendChoice::CpuFaster {
                                                *guard = None;
                                            }
                                            if let Ok(mut m) = backend_choice.lock() {
                                                m.insert(pool_id, choice);
                                            }
                                        }
                                    }
                                    Err(err) => {
                                        eprintln!("explorer-gpu batch error, falling back to CPU: {err}");
                                        *guard = None;
                                    }
                                }
                            }
                        }
                    }
                }
            }

            let results = results_opt.unwrap_or_else(|| {
                eval_batch_with_mode(
                    &pool,
                    &targets,
                    &candidates,
                    pitch_hz,
                    clamped_gate,
                    clamped_frames,
                    mode,
                )
            });

            if cancel_worker.load(Ordering::Relaxed) {
                return;
            }
            let eval_ms = t0.elapsed().as_secs_f64() * 1000.0;
            let _ = tx.send(ExplorerWorkerOutcome::BatchEvaluated {
                results,
                backend: used_backend.to_string(),
                eval_ms,
            });
        })
        .map_err(|e| format!("failed to spawn explorer-batch thread: {e}"))?;

    sessions.explorer.pending_tasks.push(PendingExplorerTask {
        generation: gen,
        cancel,
        receiver: rx,
        callback,
    });
    Ok(())
}

/// Start async batched Metal GPU autograd refinement (`explorer-gpu-refine`) on
/// the top-K diverse avenues, followed by exact `.dylib` verification so Lisp
/// only accepts refinements that genuinely improve the real audio score.
pub(crate) fn start_gpu_refine(
    sessions: &mut EditSessionState,
    pool_id: u64,
    target_ids: &[u64],
    candidates: Vec<BTreeMap<String, f32>>,
    learnable: Option<Vec<String>>,
    pitch_hz: f32,
    gate_frames: usize,
    total_frames: usize,
    steps: usize,
    lr: f32,
    callback: Value,
) -> Result<(), String> {
    let pool = sessions
        .explorer
        .pools
        .get(&pool_id)
        .cloned()
        .ok_or_else(|| format!("Unknown explorer pool-id {pool_id}"))?;
    let mut targets = Vec::with_capacity(target_ids.len());
    for &tid in target_ids {
        let t = sessions
            .explorer
            .targets
            .get(&tid)
            .cloned()
            .ok_or_else(|| format!("Unknown explorer target-id {tid}"))?;
        targets.push(t);
    }
    let Some(&primary_tid) = target_ids.first() else {
        return Err("explorer-gpu-refine requires at least one target-id".to_string());
    };
    let target_wav = sessions
        .explorer
        .target_paths
        .get(&primary_tid)
        .cloned()
        .ok_or_else(|| format!("Unknown target WAV path for target-id {primary_tid}"))?;

    let dgen_tool = sequencer::app_paths::app_paths().dgenlisp_tool();
    if !dgen_tool.exists() {
        return Err("DGenLisp binary not found for GPU autograd refine".to_string());
    }
    if sessions
        .explorer
        .backend_choice
        .lock()
        .ok()
        .and_then(|m| m.get(&pool_id).copied())
        == Some(AutoBackendChoice::GpuUnsupported)
    {
        return Err("Metal GPU autograd not supported for this synth".to_string());
    }

    let (tx, rx) = mpsc::channel();
    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_worker = Arc::clone(&cancel);
    let gen = sessions.explorer.generation;

    std::thread::Builder::new()
        .name("explorer-gpu-refine".to_string())
        .spawn(move || {
            if cancel_worker.load(Ordering::Relaxed) {
                return;
            }
            let clamped_frames = total_frames.clamp(2048, 32_768);
            let clamped_gate = gate_frames.clamp(64, clamped_frames);
            match run_gpu_autograd_refine(
                &dgen_tool,
                &pool.effective_source,
                pool.asset_base.as_deref(),
                &target_wav,
                &candidates,
                learnable.as_deref(),
                pool.sample_rate.round() as u32,
                clamped_frames,
                clamped_gate,
                pitch_hz,
                steps,
                lr,
                &cancel_worker,
            ) {
                Ok(outcome) => {
                    if cancel_worker.load(Ordering::Relaxed) {
                        return;
                    }
                    // Verify every refined avenue through the exact `.dylib` pool!
                    let verified = eval_batch_with_mode(
                        &pool,
                        &targets,
                        &outcome.candidates,
                        pitch_hz,
                        clamped_gate,
                        total_frames.clamp(1024, sequencer::explorer::analysis::MAX_EXPLORER_FRAMES),
                        ScoreMode::Full,
                    );
                    if cancel_worker.load(Ordering::Relaxed) {
                        return;
                    }
                    let _ = tx.send(ExplorerWorkerOutcome::GpuRefineReady {
                        candidates: outcome.candidates,
                        results: verified,
                        steps: outcome.steps,
                        learnable_count: outcome.learnable_count,
                        init_loss: outcome.init_loss,
                        final_loss: outcome.final_loss,
                        gpu_ms: outcome.gpu_ms,
                    });
                }
                Err(err) => {
                    if !cancel_worker.load(Ordering::Relaxed) {
                        let _ = tx.send(ExplorerWorkerOutcome::Error(err));
                    }
                }
            }
        })
        .map_err(|e| format!("failed to spawn explorer-gpu-refine thread: {e}"))?;

    sessions.explorer.pending_tasks.push(PendingExplorerTask {
        generation: gen,
        cancel,
        receiver: rx,
        callback,
    });
    Ok(())
}

fn outcome_to_value(
    state: &mut ExplorerSessionState,
    outcome: ExplorerWorkerOutcome,
) -> Value {
    match outcome {
        ExplorerWorkerOutcome::PoolReady {
            cache_key,
            track,
            instrument_name,
            display_name,
            pool,
            params,
            presets,
            probed,
        } => {
            let pool_id = if let Some(&existing) = state.pool_by_key.get(&cache_key) {
                state.pools.insert(existing, pool);
                existing
            } else {
                let id = state.alloc_id();
                state.pools.insert(id, pool);
                state.pool_by_key.insert(cache_key, id);
                id
            };

            state.detected_pitch_params = probed.pitch_params.iter().cloned().collect();
            state.detected_decay_params = probed.decay_params.iter().cloned().collect();

            let param_vals: Vec<Rc<RefCell<Value>>> = params
                .into_iter()
                .map(|p| {
                    Rc::new(RefCell::new(map_val([
                        ("name", Value::String(p.name)),
                        ("min", Value::Number(p.min as f64)),
                        ("max", Value::Number(p.max as f64)),
                        ("default", Value::Number(p.default as f64)),
                        ("unit", Value::String(p.unit)),
                        ("discrete", Value::Bool(p.discrete)),
                        ("value", Value::Number(p.value as f64)),
                        ("gain", Value::Bool(p.is_gain)),
                        ("expressive", Value::Bool(p.is_expressive)),
                    ])))
                })
                .collect();

            let preset_vals: Vec<Rc<RefCell<Value>>> = presets
                .into_iter()
                .map(|(name, pmap)| {
                    let pdict = map_val(
                        pmap.into_iter()
                            .map(|(k, v)| (k, Value::Number(v as f64))),
                    );
                    Rc::new(RefCell::new(map_val([
                        ("name", Value::String(name)),
                        ("params", pdict),
                    ])))
                })
                .collect();

            let pitch_vec: Vec<String> = probed.pitch_params.into_iter().collect();
            let decay_vec: Vec<String> = probed.decay_params.into_iter().collect();
            let timbre_vec: Vec<String> = probed.timbre_params.into_iter().collect();

            map_val([
                ("ok", Value::Bool(true)),
                ("pool-id", Value::Number(pool_id as f64)),
                ("track", Value::Number(track as f64)),
                ("instrument-name", Value::String(instrument_name)),
                ("display-name", Value::String(display_name)),
                ("params", Value::List(param_vals)),
                ("presets", Value::List(preset_vals)),
                (
                    "probed-roles",
                    map_val([
                        ("pitch", str_list_value(&pitch_vec)),
                        ("decay", str_list_value(&decay_vec)),
                        ("timbre", str_list_value(&timbre_vec)),
                    ]),
                ),
            ])
        }
        ExplorerWorkerOutcome::TargetReady {
            path,
            title,
            target,
        } => {
            let target_id = if let Some(&existing) = state.target_by_path.get(&path) {
                state.targets.insert(existing, Arc::clone(&target));
                state.target_paths.insert(existing, path.clone());
                existing
            } else {
                let id = state.alloc_id();
                state.targets.insert(id, Arc::clone(&target));
                state.target_by_path.insert(path.clone(), id);
                state.target_paths.insert(id, path.clone());
                id
            };
            let a = &target.analysis;
            map_val([
                ("ok", Value::Bool(true)),
                ("target-id", Value::Number(target_id as f64)),
                ("path", Value::String(path.to_string_lossy().into_owned())),
                ("title", Value::String(title)),
                ("pitch-hz", Value::Number(a.fundamental_hz as f64)),
                ("start-hz", Value::Number(a.start_hz as f64)),
                ("decay-ms", Value::Number((a.decay_s * 1000.0) as f64)),
                ("drop-fast-s", Value::Number(a.pitch_drop_fast_s as f64)),
                ("drop-slow-s", Value::Number(a.pitch_drop_slow_s as f64)),
                ("mode-count", Value::Number(a.mode_count as f64)),
                ("noise-share", Value::Number(a.noise_share as f64)),
                ("used-dgen", Value::Bool(a.used_dgen_analysis)),
                ("brightness", Value::Number(target.scorer.target_brightness as f64)),
                ("gate-frames", Value::Number(a.gate_frames as f64)),
                ("total-frames", Value::Number(a.mono_samples.len() as f64)),
            ])
        }
        ExplorerWorkerOutcome::BatchEvaluated {
            results,
            backend,
            eval_ms,
        } => map_val([
            ("ok", Value::Bool(true)),
            ("backend", Value::String(backend)),
            ("eval-ms", Value::Number(eval_ms)),
            ("results", batch_results_to_value(results)),
        ]),
        ExplorerWorkerOutcome::GpuRefineReady {
            candidates,
            results,
            steps,
            learnable_count,
            init_loss,
            final_loss,
            gpu_ms,
        } => {
            let cand_vals: Vec<Rc<RefCell<Value>>> = candidates
                .into_iter()
                .map(|m| {
                    Rc::new(RefCell::new(map_val(
                        m.into_iter().map(|(k, v)| (k, Value::Number(v as f64))),
                    )))
                })
                .collect();
            map_val([
                ("ok", Value::Bool(true)),
                ("candidates", Value::List(cand_vals)),
                ("results", batch_results_to_value(results)),
                ("steps", Value::Number(steps as f64)),
                ("learnable-count", Value::Number(learnable_count as f64)),
                ("init-loss", Value::Number(init_loss as f64)),
                ("final-loss", Value::Number(final_loss as f64)),
                ("gpu-ms", Value::Number(gpu_ms)),
            ])
        }
        ExplorerWorkerOutcome::Error(err) => {
            map_val([("ok", Value::Bool(false)), ("error", Value::String(err))])
        }
    }
}

fn batch_results_to_value(results: Vec<BatchEvalResult>) -> Value {
    let list: Vec<Rc<RefCell<Value>>> = results
        .into_iter()
        .map(|r| {
            let per_target: Vec<Rc<RefCell<Value>>> = r
                .targets
                .into_iter()
                .map(|ts| {
                    Rc::new(RefCell::new(map_val([
                        ("band-db", Value::Number(ts.band_db as f64)),
                        ("mr-stft", Value::Number(ts.mr_stft as f64)),
                        ("total", Value::Number(ts.total as f64)),
                    ])))
                })
                .collect();
            Rc::new(RefCell::new(map_val([
                ("band-db", Value::Number(r.band_db as f64)),
                ("mr-stft", Value::Number(r.mr_stft as f64)),
                ("total", Value::Number(r.total as f64)),
                ("brightness", Value::Number(r.brightness as f64)),
                ("decay-ms", Value::Number(r.decay_ms as f64)),
                ("peak", Value::Number(r.peak as f64)),
                ("rms", Value::Number(r.rms as f64)),
                ("targets", Value::List(per_target)),
            ])))
        })
        .collect();
    Value::List(list)
}

/// Called every UI tick in `event_loop.rs` to auto-release due preview notes
/// and deliver finished async compute batches to their Lisp callbacks.
pub(crate) fn poll_explorer_job(
    _app: &app::App,
    sessions: &mut EditSessionState,
    shared: &SharedHandles,
    editor: &mut Editor,
) {
    if let Some((deadline, _, _)) = sessions.explorer.pending_note_off {
        if Instant::now() >= deadline {
            release_explorer_preview_note(sessions, shared);
        }
    }

    if sessions.explorer.pending_tasks.is_empty() {
        return;
    }

    let current_gen = sessions.explorer.generation;
    let mut ready: Vec<(Value, ExplorerWorkerOutcome, bool)> = Vec::new();
    let mut keep = Vec::with_capacity(sessions.explorer.pending_tasks.len());

    for task in sessions.explorer.pending_tasks.drain(..) {
        match task.receiver.try_recv() {
            Ok(outcome) => {
                if task.generation == current_gen && !task.cancel.load(Ordering::Relaxed) {
                    let sync_roles = matches!(outcome, ExplorerWorkerOutcome::PoolReady { .. });
                    ready.push((task.callback, outcome, sync_roles));
                }
            }
            Err(mpsc::TryRecvError::Empty) => {
                if task.generation == current_gen && !task.cancel.load(Ordering::Relaxed) {
                    keep.push(task);
                }
            }
            Err(mpsc::TryRecvError::Disconnected) => {}
        }
    }
    sessions.explorer.pending_tasks = keep;

    if ready.is_empty() {
        return;
    }

    for (callback, outcome, should_sync_roles) in ready {
        let arg = outcome_to_value(&mut sessions.explorer, outcome);
        if should_sync_roles {
            sync_roles_to_view(editor, &sessions.explorer);
        }
        if !matches!(callback, Value::Nil) {
            if let Err(err) = editor.runtime_mut().invoke(callback, vec![arg]) {
                let msg = format!("Explorer Lisp callback error: {err:?}");
                eprintln!("{msg}");
                editor.handle_host_event(HostEvent::Status(msg));
            }
        }
    }
    editor.mark_needs_redraw();
}

// ── Live Synth Preview, Audition & Undoable Commit ─────────────────────────

fn resolve_descriptor_param_index(
    descriptor: &sequencer::effects::EffectDescriptor,
    name: &str,
) -> Option<usize> {
    match descriptor.resolve_persisted_param_name(name) {
        sequencer::effects::PersistedParamNameResolution::Unique(idx) => Some(idx),
        sequencer::effects::PersistedParamNameResolution::Ambiguous(candidates) => candidates
            .first()
            .and_then(|first| descriptor.params.iter().position(|p| p.name == *first)),
        sequencer::effects::PersistedParamNameResolution::Missing => descriptor
            .params
            .iter()
            .position(|p| p.name.eq_ignore_ascii_case(name)),
    }
}

pub(crate) fn preview_explorer_params_on_track(
    app: &app::App,
    sessions: &mut EditSessionState,
    shared: &SharedHandles,
    track: usize,
    params: &BTreeMap<String, f32>,
    force_snapshot_publish: bool,
) -> Result<usize, String> {
    let descriptor = app
        .graph
        .instrument_descriptors
        .get(track)
        .ok_or_else(|| "Track has no instrument descriptor".to_string())?;
    let slot = app
        .state
        .pattern
        .instrument_slots
        .get(track)
        .ok_or_else(|| "Track has no instrument parameter slot".to_string())?;
    let num_params = (slot.num_params.load(Ordering::Relaxed) as usize).min(descriptor.params.len());

    if let Some((prev_track, _)) = sessions.explorer.saved_original_defaults {
        if prev_track != track {
            restore_explorer_original_defaults(app, sessions, shared);
        }
    }
    if sessions.explorer.saved_original_defaults.is_none() {
        let mut orig = Vec::with_capacity(num_params);
        for idx in 0..num_params {
            orig.push(slot.defaults.get(idx));
        }
        sessions.explorer.saved_original_defaults = Some((track, orig));
    }

    let mut applied = 0usize;
    for (name, &stored_val) in params {
        if !stored_val.is_finite() {
            continue;
        }
        let Some(param_idx) = resolve_descriptor_param_index(descriptor, name) else {
            continue;
        };
        if param_idx >= num_params {
            continue;
        }
        let param = &descriptor.params[param_idx];
        let stored = param.clamp(stored_val);
        slot.defaults.set(param_idx, stored);
        app.send_instrument_param(track, param_idx, stored);
        applied += 1;
    }

    if applied > 0 {
        let now = Instant::now();
        let should_publish = force_snapshot_publish
            || sessions
                .explorer
                .last_snapshot_publish
                .map_or(true, |last| now.duration_since(last) >= Duration::from_millis(50));
        if should_publish {
            app.state.publish_scheduler_snapshot();
            sessions.explorer.last_snapshot_publish = Some(now);
        }
        shared.ui_epoch.fetch_add(1, Ordering::Relaxed);
        shared.fx_epoch.fetch_add(1, Ordering::Relaxed);
    }
    Ok(applied)
}

pub(crate) fn restore_explorer_original_defaults(
    app: &app::App,
    sessions: &mut EditSessionState,
    shared: &SharedHandles,
) {
    let Some((track, orig)) = sessions.explorer.saved_original_defaults.take() else {
        return;
    };
    if let Some(slot) = app.state.pattern.instrument_slots.get(track) {
        let num_params = slot.num_params.load(Ordering::Relaxed) as usize;
        for (idx, val) in orig.into_iter().enumerate().take(num_params) {
            slot.defaults.set(idx, val);
            app.send_instrument_param(track, idx, val);
        }
        app.state.publish_scheduler_snapshot();
        shared.ui_epoch.fetch_add(1, Ordering::Relaxed);
        shared.fx_epoch.fetch_add(1, Ordering::Relaxed);
    }
}

pub(crate) fn apply_explorer_patch_to_track(
    app: &mut app::App,
    sessions: &mut EditSessionState,
    shared: &SharedHandles,
    track: usize,
    params: &BTreeMap<String, f32>,
) -> Result<(), String> {
    let descriptor = app
        .graph
        .instrument_descriptors
        .get(track)
        .ok_or_else(|| "Track has no instrument descriptor".to_string())?;

    let mut stored_values: Vec<(usize, f32)> = Vec::new();
    for (name, &stored_val) in params {
        if !stored_val.is_finite() {
            continue;
        }
        if let Some(param_idx) = resolve_descriptor_param_index(descriptor, name) {
            let param = &descriptor.params[param_idx];
            stored_values.push((param_idx, param.clamp(stored_val)));
        }
    }
    if stored_values.is_empty() {
        return Err("No matching instrument parameters to apply".to_string());
    }

    // Restore pre-exploration baseline before recording the undoable edit so
    // Undo cleanly returns the track to its original pre-exploration patch.
    restore_explorer_original_defaults(app, sessions, shared);

    sequencer::app::edit::apply_recorded_instrument_values_mutation(
        app,
        track,
        "Apply Synth Explorer patch",
        move |app| {
            let slot = app
                .state
                .pattern
                .instrument_slots
                .get(track)
                .ok_or_else(|| "Track instrument slot no longer exists".to_string())?;
            for &(param_idx, stored) in &stored_values {
                slot.defaults.set(param_idx, stored);
                app.send_instrument_param(track, param_idx, stored);
            }
            if let Some(meta) = app
                .state
                .pattern
                .track_sound_state
                .lock()
                .unwrap()
                .get_mut(track)
            {
                meta.dirty = true;
            }
            Ok(())
        },
    )
    .map_err(|e| format!("Could not apply Synth Explorer patch: {e:?}"))?;

    shared.ui_epoch.fetch_add(1, Ordering::Relaxed);
    shared.fx_epoch.fetch_add(1, Ordering::Relaxed);
    Ok(())
}

pub(crate) fn release_explorer_preview_note(
    sessions: &mut EditSessionState,
    shared: &SharedHandles,
) {
    let pending = sessions.explorer.pending_note_off.take();
    let prev = sessions.explorer.last_preview_transpose.take();
    let target = pending.map(|(_, t, tr)| (t, tr)).or(prev);
    if let Some((prev_track, prev_tr)) = target {
        let _ = shared
            .keyboard_tx
            .send(sequencer::sequencer::LiveInputEvent::Note(
                sequencer::sequencer::KeyboardTrigger {
                    generation: 0,
                    source: None,
                    track: prev_track,
                    transpose: prev_tr,
                    velocity: 0.0,
                    note_off: true,
                    variant: 0,
                },
            ));
    }
}

pub(crate) fn trigger_explorer_preview_note(
    sessions: &mut EditSessionState,
    shared: &SharedHandles,
    track: usize,
    pitch_hz: f32,
    decay_ms: f32,
) {
    release_explorer_preview_note(sessions, shared);

    let hz = if pitch_hz > 20.0 { pitch_hz } else { 110.0 };
    let transpose = (12.0 * (hz / 261.625565).log2()).clamp(-48.0, 48.0);
    let _ = shared
        .keyboard_tx
        .send(sequencer::sequencer::LiveInputEvent::Note(
            sequencer::sequencer::KeyboardTrigger {
                generation: 0,
                source: None,
                track,
                transpose,
                velocity: 1.0,
                note_off: false,
                variant: 0,
            },
        ));
    let gate_ms = if decay_ms > 20.0 {
        (decay_ms * 0.85).clamp(160.0, 750.0)
    } else {
        320.0
    };
    let release_at = Instant::now() + Duration::from_millis(gate_ms as u64);
    sessions.explorer.last_preview_transpose = Some((track, transpose));
    sessions.explorer.pending_note_off = Some((release_at, track, transpose));
}

pub(crate) fn audition_explorer_sample_path(path: &Path) -> Result<(), String> {
    let decoded = eseqlisp::audio::sample::load_wav_file(path)
        .map_err(|e| format!("Could not decode target sample: {e}"))?;
    let channels = decoded.channels.max(1) as usize;
    let mut stereo = Vec::with_capacity(decoded.frames * 2);
    for frame in 0..decoded.frames {
        let base = frame * channels;
        let l = decoded.samples.get(base).copied().unwrap_or(0.0);
        let r = if channels > 1 {
            decoded.samples.get(base + 1).copied().unwrap_or(l)
        } else {
            l
        };
        stereo.push(l);
        stereo.push(r);
    }
    sequencer::audio::preview::play(Arc::new(stereo), decoded.sample_rate);
    Ok(())
}

pub(crate) fn sync_roles_to_view(editor: &mut Editor, state: &ExplorerSessionState) {
    let mut pitch: BTreeSet<String> = state.detected_pitch_params.iter().cloned().collect();
    pitch.extend(state.roles.pitch.iter().cloned());
    let mut decay: BTreeSet<String> = state.detected_decay_params.iter().cloned().collect();
    decay.extend(state.roles.decay.iter().cloned());
    let locked: Vec<String> = state.roles.locked.iter().cloned().collect();
    let focus: Vec<String> = state.roles.focus.iter().cloned().collect();
    let map_mode = state.map_mode.clone();

    present_explorer(editor.runtime_mut(), |v| {
        v.map_mode = map_mode;
        v.pitch_params = pitch.into_iter().collect();
        v.decay_params = decay.into_iter().collect();
        v.locked_params = locked;
        v.focus_params = focus;
    });
    editor.mark_needs_redraw();
}
