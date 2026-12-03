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
pub mod gpu_worker;
pub mod loss;
pub mod sobol;

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

pub use analysis::{load_and_analyze_target, TargetAnalysis};
pub use cmaes::{CmaEs, ParamTransform};
pub use dylib_pool::{load_synth_presets, ExplorerDylibPool, ProbedParamRoles};
pub use gpu_worker::{
    hash_source_str, run_gpu_autograd_refine, ExplorerGpuRenderSession, GpuRefineOutcome,
    GpuRenderKey,
};
pub use loss::{
    analyze_audio_features, AudioFeatures, PerceptualScore, PerceptualTarget, ScoreMode,
    ScoreScratch,
};
pub use sobol::{select_diverse_indices, sobol_samples};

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

fn score_one_waveform(
    wav: &[f32],
    sample_rate: f32,
    targets: &[Arc<ExplorerTarget>],
    mode: ScoreMode,
    scratch: &mut ScoreScratch,
) -> BatchEvalResult {
    if targets.is_empty() {
        let feat = analyze_audio_features(wav, sample_rate);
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
    let primary = targets[0].scorer.score_with_mode(wav, mode, scratch);
    let mut per_target = Vec::with_capacity(targets.len());
    per_target.push(BatchTargetScore {
        band_db: primary.band_db,
        mr_stft: primary.mr_stft,
        total: primary.total,
    });
    for extra in &targets[1..] {
        let sc = extra.scorer.score_with_mode(wav, mode, scratch);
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
}

/// Score a contiguous row-major `[count × frames]` audio buffer in parallel
/// across `n_workers` threads (used by GPU batch renderers).
pub fn score_batch_parallel(
    waveforms_flat: &[f32],
    count: usize,
    frames: usize,
    sample_rate: f32,
    targets: &[Arc<ExplorerTarget>],
    mode: ScoreMode,
    n_workers: usize,
) -> Vec<BatchEvalResult> {
    if count == 0 || frames == 0 {
        return Vec::new();
    }
    let workers = n_workers.clamp(1, 16).min(count);
    let chunk_size = (count + workers - 1) / workers;
    let mut slots: Vec<Option<BatchEvalResult>> = (0..count).map(|_| None).collect();

    std::thread::scope(|scope| {
        let mut slice_rest = slots.as_mut_slice();
        for w in 0..workers {
            let start = w * chunk_size;
            if start >= count {
                break;
            }
            let end = (start + chunk_size).min(count);
            let len = end - start;
            let (out_chunk, tail) = slice_rest.split_at_mut(len);
            slice_rest = tail;
            scope.spawn(move || {
                let mut scratch = ScoreScratch::default();
                for (i, dst) in out_chunk.iter_mut().enumerate() {
                    let row = (start + i) * frames;
                    let end_row = (row + frames).min(waveforms_flat.len());
                    let wav = if row < end_row {
                        &waveforms_flat[row..end_row]
                    } else {
                        &[]
                    };
                    *dst = Some(score_one_waveform(wav, sample_rate, targets, mode, &mut scratch));
                }
            });
        }
    });

    slots
        .into_iter()
        .map(|o| o.expect("every scored slot filled"))
        .collect()
}

/// Render a batch of candidate parameter maps across `pool`'s worker threads
/// and score every rendered clip against zero, one, or multiple targets in one
/// fused parallel pass (zero intermediate waveform allocations).
pub fn eval_batch_with_mode(
    pool: &ExplorerDylibPool,
    targets: &[Arc<ExplorerTarget>],
    candidates: &[BTreeMap<String, f32>],
    pitch_hz: f32,
    gate_frames: usize,
    total_frames: usize,
    mode: ScoreMode,
) -> Vec<BatchEvalResult> {
    if candidates.is_empty() {
        return Vec::new();
    }
    let clamped_frames = total_frames.clamp(1024, analysis::MAX_EXPLORER_FRAMES);
    let clamped_gate = gate_frames.clamp(64, clamped_frames);
    let sample_rate = pool.sample_rate;
    pool.render_and_map_batch(
        candidates,
        pitch_hz,
        clamped_gate,
        clamped_frames,
        ScoreScratch::default,
        |wav, scratch| score_one_waveform(wav, sample_rate, targets, mode, scratch),
    )
}

pub fn eval_batch_against_targets(
    pool: &ExplorerDylibPool,
    targets: &[Arc<ExplorerTarget>],
    candidates: &[BTreeMap<String, f32>],
    pitch_hz: f32,
    gate_frames: usize,
    total_frames: usize,
) -> Vec<BatchEvalResult> {
    eval_batch_with_mode(
        pool,
        targets,
        candidates,
        pitch_hz,
        gate_frames,
        total_frames,
        ScoreMode::Full,
    )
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

#[cfg(test)]
mod bench_tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::AtomicBool;
    use std::time::Instant;

    fn benchmark_one_synth(rel_dsp: &str, rel_wav: &str) {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf();
        let dsp_path = root.join(rel_dsp);
        let raw_src = std::fs::read_to_string(&dsp_path).expect("read synth dsp.lisp");
        let cache_dir = std::env::temp_dir().join("eseq_explorer_bench_cache");
        let pool = ExplorerDylibPool::compile_or_load(
            &raw_src,
            dsp_path.parent(),
            44_100,
            &cache_dir,
            10,
        )
        .expect("compile synth pool");

        let wav_path = root.join(rel_wav);
        let dgen_tool = std::env::var("ESEQ_DGENLISP_TOOL")
            .map(PathBuf::from)
            .unwrap_or_else(|_| crate::app_paths::app_paths().dgenlisp_tool());
        let target = Arc::new(
            ExplorerTarget::prepare(&wav_path, 44_100.0, Some(&dgen_tool)).expect("prepare target"),
        );

        let user_params = pool.user_params();
        let pts = sobol_samples(user_params.len(), 256, 42);
        let cands: Vec<BTreeMap<String, f32>> = pts
            .iter()
            .map(|z| {
                let mut m = BTreeMap::new();
                for (p, &u) in user_params.iter().zip(z.iter()) {
                    let tr = ParamTransform::new(p.name.clone(), p.min, p.max, p.unit.as_deref());
                    let val = tr.from_z(u as f64);
                    m.insert(p.name.clone(), val);
                }
                m
            })
            .collect();

        let frames = 16_384;
        let gate = 4_096;
        let pitch_hz = target.analysis.fundamental_hz.max(55.0);

        let t_cpu_band = Instant::now();
        let cpu_band = eval_batch_with_mode(
            &pool,
            &[Arc::clone(&target)],
            &cands,
            pitch_hz,
            gate,
            frames,
            ScoreMode::BandOnly,
        );
        let dt_cpu_band = t_cpu_band.elapsed().as_secs_f64();

        let t_cpu_full = Instant::now();
        let cpu_full = eval_batch_with_mode(
            &pool,
            &[Arc::clone(&target)],
            &cands,
            pitch_hz,
            gate,
            frames,
            ScoreMode::Full,
        );
        let dt_cpu_full = t_cpu_full.elapsed().as_secs_f64();

        println!(
            "\n=== {rel_dsp} ({} params) ===",
            user_params.len()
        );
        println!(
            "  CPU 10-core (256 x {frames}): BandOnly={:.2}s ({:.0} hits/s) | Full={:.2}s ({:.0} hits/s)",
            dt_cpu_band,
            256.0 / dt_cpu_band,
            dt_cpu_full,
            256.0 / dt_cpu_full,
        );

        let key = GpuRenderKey {
            patch_hash: hash_source_str(&pool.effective_source),
            lanes: 256,
            frames,
            gate_frames: gate,
            pitch_centi_hz: (pitch_hz * 100.0).round() as i64,
            sample_rate: 44_100,
        };
        match ExplorerGpuRenderSession::spawn(
            &dgen_tool,
            &pool.effective_source,
            pool.asset_base.as_deref(),
            44_100,
            256,
            frames,
            gate,
            pitch_hz,
            key,
        ) {
            Ok(mut gpu) => {
                println!("  Metal GPU compiled in {:.0}ms", gpu.compile_ms);
                let _ = gpu.render_batch(&cands); // warmup
                let t_gpu = Instant::now();
                let (flat, gpu_ms) = gpu.render_batch(&cands).expect("gpu render");
                let scored = score_batch_parallel(
                    &flat,
                    cands.len(),
                    frames,
                    44_100.0,
                    &[Arc::clone(&target)],
                    ScoreMode::BandOnly,
                    10,
                );
                let dt_gpu = t_gpu.elapsed().as_secs_f64();
                println!(
                    "  Metal GPU (256 x {frames}): gpu_ms={:.1}ms total_with_score={:.2}s ({:.0} hits/s)",
                    gpu_ms,
                    dt_gpu,
                    256.0 / dt_gpu,
                );
                let max_band_diff = cpu_band
                    .iter()
                    .zip(scored.iter())
                    .map(|(a, b)| (a.band_db - b.band_db).abs())
                    .fold(0.0f32, f32::max);
                println!("  CPU vs GPU band_db max_diff={max_band_diff:.3} dB");
            }
            Err(err) => println!("  Metal GPU forward not supported: {err}"),
        }

        // Test batched Metal GPU autograd on the top-4 Sobol candidates!
        let mut order: Vec<usize> = (0..cpu_full.len()).collect();
        order.sort_by(|&a, &b| cpu_full[a].total.total_cmp(&cpu_full[b].total));
        let top4: Vec<BTreeMap<String, f32>> = order[..4].iter().map(|&i| cands[i].clone()).collect();
        let before_best = cpu_full[order[0]].total;
        let before_band = cpu_full[order[0]].band_db;
        let cancel = Arc::new(AtomicBool::new(false));
        match run_gpu_autograd_refine(
            &dgen_tool,
            &pool.effective_source,
            pool.asset_base.as_deref(),
            &wav_path,
            &top4,
            None,
            44_100,
            frames,
            gate,
            pitch_hz,
            30,
            0.008,
            &cancel,
        ) {
            Ok(out) => {
                let verified = eval_batch_with_mode(
                    &pool,
                    &[Arc::clone(&target)],
                    &out.candidates,
                    pitch_hz,
                    gate,
                    frames,
                    ScoreMode::Full,
                );
                let after_best = verified
                    .iter()
                    .map(|s| s.total)
                    .fold(f32::INFINITY, f32::min);
                let after_band = verified
                    .iter()
                    .map(|s| s.band_db)
                    .fold(f32::INFINITY, f32::min);
                println!(
                    "  Metal GPU Autograd ({} learnable, {} steps, {:.1}s): .dylib total {:.3} -> {:.3} (band {:.2} -> {:.2} dB)",
                    out.learnable_count,
                    out.steps,
                    out.gpu_ms / 1000.0,
                    before_best,
                    after_best,
                    before_band,
                    after_band,
                );
            }
            Err(err) => println!("  Metal GPU autograd not supported: {err}"),
        }
    }

    #[test]
    #[ignore]
    fn benchmark_digi_syn_cpu_vs_metal_gpu_and_autograd() {
        benchmark_one_synth(
            "content/instruments/Drums/808 Kick/dsp.lisp",
            "content/packages/universalsequences.factory-samples/samples/vcsl/BDrumNew_hit_v3_rr1_Sum.wav",
        );
        benchmark_one_synth(
            "content/instruments/Drums/Modal Kick/dsp.lisp",
            "content/packages/universalsequences.factory-samples/samples/vcsl/BDrumNew_hit_v3_rr1_Sum.wav",
        );
        benchmark_one_synth(
            "content/instruments/Synths/Rebirth 303/dsp.lisp",
            "content/packages/universalsequences.factory-samples/samples/vcsl/BDrumNew_hit_v3_rr1_Sum.wav",
        );
        benchmark_one_synth(
            "content/instruments/Drums/Membrane Snare/dsp.lisp",
            "content/packages/universalsequences.factory-samples/samples/vcsl/Snare2_HitSN_v3_rr1_Mid.wav",
        );
    }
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
