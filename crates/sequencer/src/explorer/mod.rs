//! Synth Explorer compute primitives (`crates/sequencer/src/explorer`).
//!
//! Pure, fast Rust building blocks exposed to Lisp so all exploration rules,
//! multi-target hybridization, sprout strategies, scoring weights, and garden
//! layouts can be authored and hot-reloaded in Lisp (`content/packages/alez.explorer`)
//! while the heavy DSP rendering, modal analysis, perceptual scoring, and
//! CMA-ES covariance math run natively across all CPU cores.

pub mod analysis;
pub mod cmaes;
pub mod dylib_pool;
pub mod loss;

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

pub use analysis::{load_and_analyze_target, TargetAnalysis};
pub use cmaes::{CmaEs, ParamTransform};
pub use dylib_pool::{load_synth_presets, ExplorerDylibPool, ProbedParamRoles};
pub use loss::{analyze_audio_features, AudioFeatures, PerceptualScore, PerceptualTarget};

/// Maximum number of buds rendered simultaneously in the 2D SDF garden.
pub const MAX_GARDEN_NODES: usize = 64;

/// A prepared target sample + its precomputed perceptual STFT/band plans.
pub struct ExplorerTarget {
    pub analysis: TargetAnalysis,
    pub scorer: PerceptualTarget,
}

impl ExplorerTarget {
    pub fn prepare(path: &Path, sample_rate: f32, dgen_tool: Option<&Path>) -> Result<Self, String> {
        let analysis = load_and_analyze_target(path, sample_rate, dgen_tool)?;
        let scorer = PerceptualTarget::new(&analysis.mono_samples, analysis.sample_rate);
        Ok(Self { analysis, scorer })
    }
}

/// Score of one rendered candidate against a single [`ExplorerTarget`].
#[derive(Clone, Debug)]
pub struct BatchTargetScore {
    pub band_db: f32,
    pub mr_stft: f32,
    pub total: f32,
}

/// Combined result for one candidate rendered in [`eval_batch_against_targets`].
#[derive(Clone, Debug)]
pub struct BatchEvalResult {
    pub band_db: f32,
    pub mr_stft: f32,
    pub total: f32,
    pub brightness: f32,
    pub decay_ms: f32,
    pub peak: f32,
    pub rms: f32,
    pub targets: Vec<BatchTargetScore>,
}

/// Render a batch of candidate parameter maps across `pool`'s worker threads
/// and score every rendered clip against zero, one, or multiple targets in one pass.
///
/// With 0 targets, returns target-independent perceptual features (`brightness`,
/// `decay_ms`, `peak`, `rms`) with `total = 0.0` so Lisp can drive targetless
/// free/novelty exploration. With 1+ targets, `targets[k]` holds the exact
/// score against `targets[k]` and top-level `band_db`/`mr_stft`/`total` hold
/// the primary target (`targets[0]`) for convenience.
pub fn eval_batch_against_targets(
    pool: &ExplorerDylibPool,
    targets: &[Arc<ExplorerTarget>],
    candidates: &[BTreeMap<String, f32>],
    pitch_hz: f32,
    gate_frames: usize,
    total_frames: usize,
) -> Vec<BatchEvalResult> {
    if candidates.is_empty() {
        return Vec::new();
    }
    let clamped_frames = total_frames.clamp(1024, analysis::MAX_EXPLORER_FRAMES);
    let clamped_gate = gate_frames.clamp(64, clamped_frames);
    let renders = pool.render_batch(candidates, pitch_hz, clamped_gate, clamped_frames);

    // Score each rendered waveform in parallel across threads when large enough.
    renders
        .into_iter()
        .map(|wav| {
            if targets.is_empty() {
                let feat = analyze_audio_features(&wav, pool.sample_rate);
                return BatchEvalResult {
                    band_db: 0.0,
                    mr_stft: 0.0,
                    total: 0.0,
                    brightness: feat.brightness,
                    decay_ms: feat.decay_ms,
                    peak: feat.peak,
                    rms: feat.rms,
                    targets: Vec::new(),
                };
            }
            let primary = targets[0].scorer.score(&wav);
            let mut per_target = Vec::with_capacity(targets.len());
            per_target.push(BatchTargetScore {
                band_db: primary.band_db,
                mr_stft: primary.mr_stft,
                total: primary.total,
            });
            for extra in &targets[1..] {
                let sc = extra.scorer.score(&wav);
                per_target.push(BatchTargetScore {
                    band_db: sc.band_db,
                    mr_stft: sc.mr_stft,
                    total: sc.total,
                });
            }
            BatchEvalResult {
                band_db: primary.band_db,
                mr_stft: primary.mr_stft,
                total: primary.total,
                brightness: primary.brightness,
                decay_ms: primary.decay_ms,
                peak: primary.peak,
                rms: primary.rms,
                targets: per_target,
            }
        })
        .collect()
}

/// Interpolate two parameter maps for live morphing between buds.
/// Discrete params snap at `t >= 0.5`; continuous params blend linearly.
pub fn morph_params(
    a: &BTreeMap<String, f32>,
    b: &BTreeMap<String, f32>,
    t: f32,
    discrete: &BTreeSet<String>,
) -> BTreeMap<String, f32> {
    let t = t.clamp(0.0, 1.0);
    let mut out = BTreeMap::new();
    let mut keys: BTreeSet<&String> = a.keys().collect();
    keys.extend(b.keys());
    for key in keys {
        let va = a.get(key).copied();
        let vb = b.get(key).copied();
        let val = match (va, vb) {
            (Some(x), Some(y)) => {
                if discrete.contains(key) {
                    if t < 0.5 { x } else { y }
                } else {
                    x + (y - x) * t
                }
            }
            (Some(x), None) => x,
            (None, Some(y)) => y,
            (None, None) => continue,
        };
        out.insert(key.clone(), val);
    }
    out
}

/// User-authored parameter role overrides (applied via the macro-map-style
/// role brush in the UI and read by Lisp orchestration rules).
#[derive(Clone, Debug, Default)]
pub struct ParamRoleOverrides {
    pub locked: BTreeSet<String>,
    pub focus: BTreeSet<String>,
    pub pitch: BTreeSet<String>,
    pub decay: BTreeSet<String>,
}
