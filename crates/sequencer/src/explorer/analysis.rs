//! Target sample loading and modal/pitch-drop analysis for the Synth Explorer.
//!
//! Uses `DGenLisp analyze --target <wav>` when available to extract the
//! phase-locked instantaneous-frequency pitch drop `(F, fStartHz, G, T, G2, T2)`,
//! fundamental decay `D`, modal count, and noise share. Falls back cleanly to a
//! fast pure-Rust autocorrelation + envelope estimate when the external tool
//! does not yet support single-sample `analyze`.

use std::path::Path;
use std::process::Command;

pub const MAX_EXPLORER_FRAMES: usize = 65_536;

#[derive(Clone, Debug)]
pub struct TargetAnalysis {
    pub name: String,
    pub sample_rate: f32,
    pub mono_samples: Vec<f32>,
    pub gate_frames: usize,
    pub fundamental_hz: f32,
    pub start_hz: f32,
    pub pitch_drop_fast_s: f32,
    pub pitch_drop_slow_s: f32,
    pub decay_s: f32,
    pub mode_count: usize,
    pub noise_share: f32,
    pub used_dgen_analysis: bool,
}

pub fn load_and_analyze_target(
    path: &Path,
    target_sr: f32,
    dgen_tool: Option<&Path>,
) -> Result<TargetAnalysis, String> {
    let (raw_mono, src_sr) = load_wav_mono(path)?;
    if raw_mono.is_empty() {
        return Err(format!("Target sample {} is empty", path.display()));
    }
    let resampled = if (src_sr - target_sr).abs() > 1.0 {
        resample_linear(&raw_mono, src_sr, target_sr)
    } else {
        raw_mono
    };
    let trimmed = trim_onset(&resampled, target_sr);
    let cropped_len = trimmed.len().min(MAX_EXPLORER_FRAMES).max(2048);
    let mut mono_samples = vec![0.0f32; cropped_len];
    let copy_len = trimmed.len().min(cropped_len);
    mono_samples[..copy_len].copy_from_slice(&trimmed[..copy_len]);

    let gate_frames = estimate_gate_frames(&mono_samples, target_sr);
    let audio_decay_s = estimate_decay_s(&mono_samples, target_sr);
    let name = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Sample")
        .to_string();

    if let Some(tool) = dgen_tool {
        if let Ok(dgen) = run_dgen_analyze(tool, path) {
            return Ok(TargetAnalysis {
                name,
                sample_rate: target_sr,
                mono_samples,
                gate_frames,
                fundamental_hz: dgen.fundamental_hz.clamp(24.0, 2000.0),
                start_hz: dgen.start_hz.clamp(24.0, 6000.0),
                pitch_drop_fast_s: dgen.drop_fast_s.clamp(0.001, 0.25),
                pitch_drop_slow_s: dgen.drop_slow_s.clamp(0.002, 0.4),
                decay_s: audio_decay_s.max(dgen.decay_s).clamp(0.03, 4.0),
                mode_count: dgen.mode_count,
                noise_share: dgen.noise_share.clamp(0.0, 1.0),
                used_dgen_analysis: true,
            });
        }
    }

    // Pure-Rust fallback when DGenLisp `analyze` is unavailable or fails.
    let f0 = estimate_pitch_autocorr(&mono_samples, target_sr).unwrap_or(110.0);
    let decay_s = audio_decay_s;
    Ok(TargetAnalysis {
        name,
        sample_rate: target_sr,
        mono_samples,
        gate_frames,
        fundamental_hz: f0,
        start_hz: f0,
        pitch_drop_fast_s: 0.005,
        pitch_drop_slow_s: 0.025,
        decay_s,
        mode_count: 1,
        noise_share: 0.0,
        used_dgen_analysis: false,
    })
}

struct DGenAnalyzeSummary {
    fundamental_hz: f32,
    start_hz: f32,
    drop_fast_s: f32,
    drop_slow_s: f32,
    decay_s: f32,
    mode_count: usize,
    noise_share: f32,
}

fn run_dgen_analyze(tool: &Path, wav_path: &Path) -> Result<DGenAnalyzeSummary, String> {
    let output = Command::new(tool)
        .arg("analyze")
        .arg("--target")
        .arg(wav_path)
        .output()
        .map_err(|e| format!("failed to launch DGenLisp analyze: {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "DGenLisp analyze exited {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    let val: serde_json::Value = serde_json::from_slice(&output.stdout)
        .map_err(|e| format!("invalid DGenLisp analyze JSON: {e}"))?;
    let sample = val
        .get("sample")
        .ok_or_else(|| "missing 'sample' in DGenLisp analyze output".to_string())?;
    let drop = sample
        .get("drop")
        .ok_or_else(|| "missing 'drop' in DGenLisp analyze output".to_string())?;
    let f = drop.get("F").and_then(|v| v.as_f64()).unwrap_or(110.0) as f32;
    let f_start = drop
        .get("fStartHz")
        .and_then(|v| v.as_f64())
        .unwrap_or(f as f64) as f32;
    let t1 = drop.get("T").and_then(|v| v.as_f64()).unwrap_or(0.02) as f32;
    let t2 = drop
        .get("T2")
        .and_then(|v| v.as_f64())
        .filter(|&v| v > 0.0)
        .unwrap_or(t1 as f64) as f32;

    let modes = sample
        .get("modes")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let decay_s = modes
        .iter()
        .max_by(|a, b| {
            let ea = a.get("energy").and_then(|v| v.as_f64()).unwrap_or(0.0);
            let eb = b.get("energy").and_then(|v| v.as_f64()).unwrap_or(0.0);
            ea.total_cmp(&eb)
        })
        .and_then(|m| m.get("D").and_then(|v| v.as_f64()))
        .unwrap_or(0.25) as f32;
    let noise_share = sample
        .get("check")
        .and_then(|c| c.get("noiseShare"))
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0) as f32;

    Ok(DGenAnalyzeSummary {
        fundamental_hz: f,
        start_hz: f_start.max(f),
        drop_fast_s: t1.min(t2),
        drop_slow_s: t1.max(t2),
        decay_s,
        mode_count: modes.len(),
        noise_share,
    })
}

pub fn load_wav_mono(path: &Path) -> Result<(Vec<f32>, f32), String> {
    if let Ok(mut reader) = hound::WavReader::open(path) {
        let spec = reader.spec();
        let ch = spec.channels.max(1) as usize;
        let sr = spec.sample_rate as f32;
        let interleaved: Result<Vec<f32>, String> = match spec.sample_format {
            hound::SampleFormat::Float => reader
                .samples::<f32>()
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| format!("failed reading float WAV: {e}")),
            hound::SampleFormat::Int => {
                let max_val = ((1i64 << (spec.bits_per_sample.saturating_sub(1))) as f32).max(1.0);
                reader
                    .samples::<i32>()
                    .map(|s| s.map(|v| v as f32 / max_val))
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|e| format!("failed reading int WAV: {e}"))
            }
        };
        if let Ok(samples) = interleaved {
            let frames = samples.len() / ch;
            let mut mono = Vec::with_capacity(frames);
            let inv_ch = 1.0 / ch as f32;
            for f in 0..frames {
                let mut acc = 0.0f32;
                for c in 0..ch {
                    acc += samples[f * ch + c];
                }
                mono.push(acc * inv_ch);
            }
            return Ok((mono, sr));
        }
    }
    // Fall back to eseqlisp's permissive WAV decoder for files with extended or
    // non-standard fmt chunks (e.g. vintage drum machine WAVs).
    let decoded = eseqlisp::audio::sample::load_wav_file(path)
        .map_err(|e| format!("failed to open WAV {}: {e}", path.display()))?;
    let ch = (decoded.channels as usize).max(1);
    let frames = decoded.samples.len() / ch;
    let mut mono = Vec::with_capacity(frames);
    let inv_ch = 1.0 / ch as f32;
    for f in 0..frames {
        let mut acc = 0.0f32;
        for c in 0..ch {
            acc += decoded.samples[f * ch + c];
        }
        mono.push(acc * inv_ch);
    }
    Ok((mono, decoded.sample_rate as f32))
}

fn resample_linear(samples: &[f32], src_sr: f32, dst_sr: f32) -> Vec<f32> {
    if samples.len() <= 1 || src_sr <= 0.0 || dst_sr <= 0.0 {
        return samples.to_vec();
    }
    let ratio = src_sr as f64 / dst_sr as f64;
    let out_len = ((samples.len() as f64 / ratio).round() as usize).max(1);
    let mut out = Vec::with_capacity(out_len);
    for i in 0..out_len {
        let pos = i as f64 * ratio;
        let idx = (pos.floor() as usize).min(samples.len() - 1);
        let next = (idx + 1).min(samples.len() - 1);
        let frac = (pos - idx as f64) as f32;
        out.push(samples[idx] * (1.0 - frac) + samples[next] * frac);
    }
    out
}

fn trim_onset(samples: &[f32], sr: f32) -> &[f32] {
    let peak = samples
        .iter()
        .copied()
        .map(f32::abs)
        .fold(0.0f32, f32::max);
    if peak <= 1e-6 {
        return samples;
    }
    let thresh = peak * 0.01; // -40 dB
    let onset = samples
        .iter()
        .position(|&x| x.abs() >= thresh)
        .unwrap_or(0);
    let pre_roll = (0.002 * sr).round() as usize;
    let start = onset.saturating_sub(pre_roll);
    &samples[start..]
}

fn estimate_gate_frames(samples: &[f32], sr: f32) -> usize {
    let peak = samples.iter().copied().map(f32::abs).fold(0.0f32, f32::max);
    if peak <= 1e-6 {
        return (0.25 * sr) as usize;
    }
    let thresh = peak * 0.05; // -26 dB sustained body end
    let last = samples
        .iter()
        .rposition(|&x| x.abs() >= thresh)
        .unwrap_or(samples.len() / 2);
    last.clamp((0.02 * sr) as usize, samples.len())
}

fn estimate_decay_s(samples: &[f32], sr: f32) -> f32 {
    let win = (0.01 * sr) as usize;
    if samples.len() <= win {
        return 0.1;
    }
    let mut e_sum = 0.0f64;
    let mut t_sum = 0.0f64;
    for (i, &x) in samples.iter().enumerate() {
        let e = (x as f64) * (x as f64);
        e_sum += e;
        t_sum += e * (i as f64 / sr as f64);
    }
    if e_sum <= 1e-12 {
        return 0.2;
    }
    ((t_sum / e_sum) * 1.5).clamp(0.02, 2.5) as f32
}

pub fn estimate_pitch_autocorr(samples: &[f32], sr: f32) -> Option<f32> {
    // Analyze settled body window (skip first 15 ms transient when long enough)
    let skip = ((0.015 * sr) as usize).min(samples.len() / 4);
    let len = (samples.len().saturating_sub(skip)).min(8192);
    if len < 1024 {
        return None;
    }
    let s = &samples[skip..skip + len];
    let min_lag = (sr / 800.0).floor() as usize;
    let max_lag = ((sr / 30.0).ceil() as usize).min(len / 2);
    if min_lag >= max_lag {
        return None;
    }

    let mut best_lag = 0usize;
    let mut best_corr = 0.0f64;
    for lag in min_lag..=max_lag {
        let n = len - lag;
        let mut dot = 0.0f64;
        let mut e0 = 0.0f64;
        let mut e1 = 0.0f64;
        for i in 0..n {
            let a = s[i] as f64;
            let b = s[i + lag] as f64;
            dot += a * b;
            e0 += a * a;
            e1 += b * b;
        }
        let denom = (e0 * e1).sqrt();
        if denom > 1e-12 {
            let corr = dot / denom;
            if corr > best_corr {
                best_corr = corr;
                best_lag = lag;
            }
        }
    }
    if best_corr > 0.35 && best_lag > 0 {
        Some(sr / best_lag as f32)
    } else {
        None
    }
}
