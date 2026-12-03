//! Perceptual audio scoring for the Synth Explorer.
//!
//! Combines:
//! - 32 log-frequency band dB envelopes (`60 Hz .. 20 kHz`, 4-frame smoothed,
//!   70 dB floor) with 2x emphasis on the first 50 ms attack window.
//! - Multi-resolution STFT distance (windows `256, 512, 1024, 2048`, hop `w/4`,
//!   log-magnitude + 0.1 linear magnitude).
//! - Analytical peak/RMS alignment so output volume knobs never distort search.
//! - Compact 2D timbral coordinates (`brightness`, `decay_ms`) computed from
//!   the same FFT pass for SDF garden placement.

use rustfft::num_complex::Complex;
use rustfft::{Fft, FftPlanner};
use std::f32::consts::PI;
use std::sync::Arc;

const BAND_WIN: usize = 1024;
const BAND_HOP: usize = 256;
const NUM_BANDS: usize = 32;
const BAND_LO_HZ: f32 = 60.0;
const BAND_HI_HZ: f32 = 20_000.0;
const BAND_FLOOR_DB: f32 = -70.0;
const MR_WINDOWS: [usize; 4] = [256, 512, 1024, 2048];
const LOG_EPS: f32 = 1e-3;
const LINEAR_WEIGHT: f32 = 0.1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScoreMode {
    /// Fast 32-band dB envelope loss only (1 FFT instead of 5): ~5x faster and
    /// smoother for global Sobol prior screening and Stage-1 coarse CMA-ES.
    BandOnly,
    /// Full perceptual loss: 32-band dB envelope + 4-window MR-STFT + crest guard.
    Full,
}

#[derive(Default)]
struct BandScratch {
    fft_buf: Vec<Complex<f32>>,
    fft_scratch: Vec<Complex<f32>>,
    raw_energy: Vec<f32>,
    frame_energy: Vec<f32>,
    smooth: Vec<f32>,
    out_db: Vec<f32>,
}

/// Per-worker reusable scratch buffers so parallel scoring allocates zero
/// temporary vectors per candidate.
#[derive(Default)]
pub struct ScoreScratch {
    aligned: Vec<f32>,
    band: BandScratch,
}

#[derive(Clone, Debug)]
pub struct PerceptualScore {
    pub total: f32,
    pub band_db: f32,
    pub mr_stft: f32,
    /// Normalized spectral brightness in `0..1` (log centroid `60..16000 Hz`).
    pub brightness: f32,
    /// Effective amplitude decay time in milliseconds (`10..2000 ms`).
    pub decay_ms: f32,
    pub peak: f32,
    pub rms: f32,
}

impl PerceptualScore {
    pub fn silent() -> Self {
        Self {
            total: 100.0,
            band_db: 70.0,
            mr_stft: 10.0,
            brightness: 0.5,
            decay_ms: 0.0,
            peak: 0.0,
            rms: 0.0,
        }
    }
}

struct MrPlan {
    size: usize,
    hop: usize,
    bins: usize,
    hann: Vec<f32>,
    inv_scale: f32,
    fft: Arc<dyn Fft<f32>>,
    target_mag: Vec<f32>,
    target_log: Vec<f32>,
}

pub struct PerceptualTarget {
    pub sample_rate: f32,
    pub frame_count: usize,
    pub target_rms: f32,
    pub target_crest_db: f32,
    pub target_brightness: f32,
    pub target_decay_ms: f32,
    band_hann: Vec<f32>,
    band_fft: Arc<dyn Fft<f32>>,
    /// For each band `0..NUM_BANDS`, `(bin_start..bin_end)` in `[0..BAND_WIN/2+1]`.
    band_bin_ranges: [(usize, usize); NUM_BANDS],
    band_centers_log: [f32; NUM_BANDS],
    target_band_db: Vec<f32>,
    band_frame_weights: Vec<f32>,
    mr_plans: Vec<MrPlan>,
}

impl PerceptualTarget {
    pub fn new(raw_target: &[f32], sample_rate: f32) -> Self {
        let mut planner = FftPlanner::<f32>::new();
        let aligned = normalize_peak(raw_target, 0.9);
        let frame_count = aligned.len();
        let target_rms = rms_of(&aligned);
        let target_peak = aligned
            .iter()
            .copied()
            .filter(|x| x.is_finite())
            .map(f32::abs)
            .fold(0.0f32, f32::max);
        let target_crest_db = 20.0 * (target_peak.max(1e-9) / target_rms.max(1e-9)).log10();

        let band_hann = hann_window(BAND_WIN);
        let band_fft = planner.plan_fft_forward(BAND_WIN);
        let (band_bin_ranges, band_centers_log) = build_band_ranges(sample_rate);

        let mut init_scratch = BandScratch::default();
        let (target_brightness, target_decay_ms) = compute_band_envelope_into(
            &aligned,
            sample_rate,
            &band_hann,
            &band_fft,
            &band_bin_ranges,
            &band_centers_log,
            &mut init_scratch,
        );
        let target_band_db = init_scratch.out_db;
        let n_band_frames = target_band_db.len() / NUM_BANDS;
        let attack_frames = ((0.050 * sample_rate) / BAND_HOP as f32).ceil() as usize;
        let band_frame_weights: Vec<f32> = (0..n_band_frames)
            .map(|f| if f < attack_frames { 2.0 } else { 1.0 })
            .collect();

        let mut mr_plans = Vec::new();
        for &size in &MR_WINDOWS {
            if size > frame_count {
                continue;
            }
            let hop = (size / 4).max(1);
            let bins = size / 2 + 1;
            let hann = hann_window(size);
            let sum: f32 = hann.iter().sum();
            let inv_scale = 1.0 / (sum * 0.5).max(1e-12);
            let fft = planner.plan_fft_forward(size);
            let (target_mag, target_log) =
                compute_stft(&aligned, size, hop, bins, &hann, inv_scale, &fft);
            mr_plans.push(MrPlan {
                size,
                hop,
                bins,
                hann,
                inv_scale,
                fft,
                target_mag,
                target_log,
            });
        }

        Self {
            sample_rate,
            frame_count,
            target_rms,
            target_crest_db,
            target_brightness,
            target_decay_ms,
            band_hann,
            band_fft,
            band_bin_ranges,
            band_centers_log,
            target_band_db,
            band_frame_weights,
            mr_plans,
        }
    }

    pub fn score(&self, candidate: &[f32]) -> PerceptualScore {
        let mut scratch = ScoreScratch::default();
        self.score_with_mode(candidate, ScoreMode::Full, &mut scratch)
    }

    pub fn score_with_mode(
        &self,
        candidate: &[f32],
        mode: ScoreMode,
        scratch: &mut ScoreScratch,
    ) -> PerceptualScore {
        let len = candidate.len().min(self.frame_count);
        if len == 0 {
            return PerceptualScore::silent();
        }
        let slice = &candidate[..len];
        let mut peak = 0.0f32;
        let mut sum_sq = 0.0f64;
        for &x in slice {
            if !x.is_finite() {
                return PerceptualScore::silent();
            }
            let ax = x.abs();
            if ax > peak {
                peak = ax;
            }
            sum_sq += (x as f64) * (x as f64);
        }
        let rms = (sum_sq / len as f64).sqrt() as f32;
        if peak < 1e-5 || rms < 1e-6 {
            return PerceptualScore::silent();
        }

        // Analytical scale alignment: match candidate to target RMS (capped so
        // tiny residual tails don't blow up peak above 1.15).
        let rms_scale = if self.target_rms > 1e-6 {
            self.target_rms / rms
        } else {
            0.9 / peak
        };
        let peak_cap = 1.15 / peak;
        let scale = rms_scale.min(peak_cap);

        scratch.aligned.resize(self.frame_count, 0.0);
        for (dst, &src) in scratch.aligned[..len].iter_mut().zip(slice.iter()) {
            *dst = src * scale;
        }
        if len < self.frame_count {
            scratch.aligned[len..self.frame_count].fill(0.0);
        }

        let (brightness, decay_ms) = compute_band_envelope_into(
            &scratch.aligned,
            self.sample_rate,
            &self.band_hann,
            &self.band_fft,
            &self.band_bin_ranges,
            &self.band_centers_log,
            &mut scratch.band,
        );

        let n_frames = (scratch.band.out_db.len() / NUM_BANDS).min(self.band_frame_weights.len());
        let mut band_num = 0.0f64;
        let mut band_den = 0.0f64;
        for f in 0..n_frames {
            let w = self.band_frame_weights[f] as f64;
            let row = f * NUM_BANDS;
            for b in 0..NUM_BANDS {
                let diff =
                    (scratch.band.out_db[row + b] - self.target_band_db[row + b]).abs() as f64;
                band_num += w * diff;
            }
            band_den += w * NUM_BANDS as f64;
        }
        let band_db = if band_den > 0.0 {
            (band_num / band_den) as f32
        } else {
            70.0
        };

        if mode == ScoreMode::BandOnly {
            return PerceptualScore {
                total: 0.14 * band_db,
                band_db,
                mr_stft: 0.0,
                brightness,
                decay_ms,
                peak,
                rms,
            };
        }

        let mut mr_total = 0.0f64;
        for plan in &self.mr_plans {
            let n_stft_frames = if scratch.aligned.len() >= plan.size {
                (scratch.aligned.len() - plan.size) / plan.hop + 1
            } else {
                0
            };
            if n_stft_frames == 0 {
                continue;
            }
            scratch.band.fft_buf.resize(plan.size, Complex::new(0.0, 0.0));
            let need_scratch = plan.fft.get_inplace_scratch_len();
            if scratch.band.fft_scratch.len() < need_scratch {
                scratch
                    .band
                    .fft_scratch
                    .resize(need_scratch, Complex::new(0.0, 0.0));
            }
            let mut log_diff = 0.0f64;
            let mut lin_diff = 0.0f64;
            let mut tgt_lin = 0.0f64;
            let mut count = 0usize;
            for f in 0..n_stft_frames {
                let row = f * plan.bins;
                if row + plan.bins > plan.target_log.len() {
                    break;
                }
                let start = f * plan.hop;
                for i in 0..plan.size {
                    scratch.band.fft_buf[i] =
                        Complex::new(scratch.aligned[start + i] * plan.hann[i], 0.0);
                }
                plan.fft.process_with_scratch(
                    &mut scratch.band.fft_buf[..plan.size],
                    &mut scratch.band.fft_scratch[..need_scratch],
                );
                for k in 0..plan.bins {
                    let mag = scratch.band.fft_buf[k].norm() * plan.inv_scale;
                    let lmag = (mag + LOG_EPS).ln();
                    let tmag = plan.target_mag[row + k];
                    let tlog = plan.target_log[row + k];
                    log_diff += (lmag - tlog).abs() as f64;
                    lin_diff += (mag - tmag).abs() as f64;
                    tgt_lin += tmag as f64;
                    count += 1;
                }
            }
            if count > 0 {
                let log_l1 = log_diff / count as f64;
                let lin_sc = lin_diff / tgt_lin.max(1e-6);
                mr_total += log_l1 + (LINEAR_WEIGHT as f64) * lin_sc;
            }
        }
        let mr_stft = if !self.mr_plans.is_empty() {
            (mr_total / self.mr_plans.len() as f64) as f32
        } else {
            10.0
        };

        // Crest-factor guard: keeps transient punch realistic instead of letting
        // overdrive squash peaks below the target's dynamic crest.
        let cand_crest_db = 20.0 * (peak / rms).log10();
        let crest_penalty = 0.03 * ((self.target_crest_db - 2.0) - cand_crest_db).max(0.0);

        // Combined perceptual objective matching our verified 808 & snare balance.
        let total = mr_stft + 0.14 * band_db + crest_penalty;
        PerceptualScore {
            total,
            band_db,
            mr_stft,
            brightness,
            decay_ms,
            peak,
            rms,
        }
    }
}

/// Target-independent perceptual descriptors of a rendered audio clip, used
/// when exploring without a WAV target (e.g. pure novelty/timbre search).
#[derive(Clone, Debug)]
pub struct AudioFeatures {
    pub brightness: f32,
    pub decay_ms: f32,
    pub peak: f32,
    pub rms: f32,
}

pub fn analyze_audio_features(candidate: &[f32], sample_rate: f32) -> AudioFeatures {
    let peak = candidate
        .iter()
        .copied()
        .filter(|x| x.is_finite())
        .map(f32::abs)
        .fold(0.0f32, f32::max);
    let rms = rms_of(candidate);
    if !peak.is_finite() || peak < 1e-5 {
        return AudioFeatures {
            brightness: 0.0,
            decay_ms: 0.0,
            peak: 0.0,
            rms: 0.0,
        };
    }
    let norm = normalize_peak(candidate, 0.9);
    let (band_ranges, band_centers) = build_band_ranges(sample_rate);
    let band_hann = hann_window(BAND_WIN);
    let mut planner = FftPlanner::<f32>::new();
    let band_fft = planner.plan_fft_forward(BAND_WIN);
    let (env, brightness, decay_ms) = compute_band_envelope(
        &norm,
        sample_rate,
        &band_hann,
        &band_fft,
        &band_ranges,
        &band_centers,
    );
    let _ = env;
    AudioFeatures {
        brightness,
        decay_ms,
        peak,
        rms,
    }
}

fn hann_window(size: usize) -> Vec<f32> {
    if size <= 1 {
        return vec![1.0; size];
    }
    let denom = (size - 1) as f32;
    (0..size)
        .map(|i| 0.5 - 0.5 * (2.0 * PI * i as f32 / denom).cos())
        .collect()
}

fn normalize_peak(samples: &[f32], target_peak: f32) -> Vec<f32> {
    let peak = samples
        .iter()
        .copied()
        .filter(|x| x.is_finite())
        .map(f32::abs)
        .fold(0.0f32, f32::max);
    if peak <= 1e-8 {
        return samples.to_vec();
    }
    let scale = target_peak / peak;
    samples.iter().map(|&x| x * scale).collect()
}

fn rms_of(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum: f64 = samples.iter().map(|&x| (x as f64) * (x as f64)).sum();
    (sum / samples.len() as f64).sqrt() as f32
}

fn build_band_ranges(sample_rate: f32) -> ([(usize, usize); NUM_BANDS], [f32; NUM_BANDS]) {
    let nyquist = sample_rate * 0.5;
    let hi_hz = BAND_HI_HZ.min(nyquist * 0.98);
    let lo_ln = BAND_LO_HZ.ln();
    let hi_ln = hi_hz.ln();
    let n_bins = BAND_WIN / 2 + 1;
    let hz_per_bin = sample_rate / BAND_WIN as f32;

    let mut ranges = [(0usize, 1usize); NUM_BANDS];
    let mut centers = [0.0f32; NUM_BANDS];
    for b in 0..NUM_BANDS {
        let f0 = (lo_ln + (hi_ln - lo_ln) * (b as f32 / NUM_BANDS as f32)).exp();
        let f1 = (lo_ln + (hi_ln - lo_ln) * ((b + 1) as f32 / NUM_BANDS as f32)).exp();
        let b0 = ((f0 / hz_per_bin).floor() as usize).min(n_bins - 1);
        let b1 = ((f1 / hz_per_bin).ceil() as usize).max(b0 + 1).min(n_bins);
        ranges[b] = (b0, b1);
        centers[b] = (b as f32 + 0.5) / NUM_BANDS as f32;
    }
    (ranges, centers)
}

fn compute_band_envelope(
    signal: &[f32],
    sample_rate: f32,
    hann: &[f32],
    fft: &Arc<dyn Fft<f32>>,
    band_ranges: &[(usize, usize); NUM_BANDS],
    band_centers_log: &[f32; NUM_BANDS],
) -> (Vec<f32>, f32, f32) {
    let mut scratch = BandScratch::default();
    let (brightness, decay_ms) = compute_band_envelope_into(
        signal,
        sample_rate,
        hann,
        fft,
        band_ranges,
        band_centers_log,
        &mut scratch,
    );
    (scratch.out_db, brightness, decay_ms)
}

fn compute_band_envelope_into(
    signal: &[f32],
    sample_rate: f32,
    hann: &[f32],
    fft: &Arc<dyn Fft<f32>>,
    band_ranges: &[(usize, usize); NUM_BANDS],
    band_centers_log: &[f32; NUM_BANDS],
    scratch: &mut BandScratch,
) -> (f32, f32) {
    let pad = BAND_WIN / 2;
    let padded_len = signal.len() + 2 * pad;
    let n_frames = if padded_len >= BAND_WIN {
        (padded_len - BAND_WIN) / BAND_HOP + 1
    } else {
        1
    };

    scratch.raw_energy.resize(n_frames * NUM_BANDS, 0.0);
    scratch.frame_energy.resize(n_frames, 0.0);
    scratch.fft_buf.resize(BAND_WIN, Complex::new(0.0f32, 0.0f32));
    let need_scratch = fft.get_inplace_scratch_len();
    if scratch.fft_scratch.len() < need_scratch {
        scratch
            .fft_scratch
            .resize(need_scratch, Complex::new(0.0f32, 0.0f32));
    }

    let mut centroid_num = 0.0f64;
    let mut centroid_den = 0.0f64;

    for f in 0..n_frames {
        let start = f * BAND_HOP;
        for i in 0..BAND_WIN {
            let p_idx = start + i;
            let sample = if p_idx >= pad && p_idx - pad < signal.len() {
                signal[p_idx - pad]
            } else {
                0.0
            };
            scratch.fft_buf[i] = Complex::new(sample * hann[i], 0.0);
        }
        fft.process_with_scratch(
            &mut scratch.fft_buf[..BAND_WIN],
            &mut scratch.fft_scratch[..need_scratch],
        );

        let row = f * NUM_BANDS;
        let mut fe = 0.0f32;
        for b in 0..NUM_BANDS {
            let (b0, b1) = band_ranges[b];
            let mut sum = 0.0f32;
            for k in b0..b1 {
                sum += scratch.fft_buf[k].norm_sqr();
            }
            let avg = sum / (b1 - b0).max(1) as f32;
            scratch.raw_energy[row + b] = avg;
            fe += avg;
            centroid_num += (avg as f64) * (band_centers_log[b] as f64);
            centroid_den += avg as f64;
        }
        scratch.frame_energy[f] = fe;
    }

    // 4-frame boxcar smoothing (~23 ms) then convert to relative dB with -70 dB floor.
    scratch.smooth.resize(n_frames * NUM_BANDS, 0.0);
    let mut max_e = 1e-12f32;
    for f in 0..n_frames {
        let lo = f.saturating_sub(1);
        let hi = (f + 3).min(n_frames);
        let inv_cnt = 1.0 / (hi - lo).max(1) as f32;
        let dst = f * NUM_BANDS;
        for b in 0..NUM_BANDS {
            let mut acc = 0.0f32;
            for k in lo..hi {
                acc += scratch.raw_energy[k * NUM_BANDS + b];
            }
            let val = acc * inv_cnt;
            scratch.smooth[dst + b] = val;
            if val > max_e {
                max_e = val;
            }
        }
    }

    let ref_db = 10.0 * max_e.log10();
    scratch.out_db.resize(n_frames * NUM_BANDS, BAND_FLOOR_DB);
    for i in 0..scratch.out_db.len() {
        let db = 10.0 * scratch.smooth[i].max(1e-15).log10() - ref_db;
        scratch.out_db[i] = db.max(BAND_FLOOR_DB);
    }

    let brightness = if centroid_den > 1e-12 {
        (centroid_num / centroid_den).clamp(0.0, 1.0) as f32
    } else {
        0.5
    };

    // Energy-weighted effective decay time (ms).
    let mut e_sum = 0.0f64;
    let mut t_sum = 0.0f64;
    let dt_ms = (BAND_HOP as f64 / sample_rate as f64) * 1000.0;
    for (f, &fe) in scratch.frame_energy[..n_frames].iter().enumerate() {
        let w = fe as f64;
        e_sum += w;
        t_sum += w * (f as f64 * dt_ms);
    }
    let decay_ms = if e_sum > 1e-12 {
        ((t_sum / e_sum) * 2.0).clamp(1.0, 4000.0) as f32
    } else {
        50.0
    };

    (brightness, decay_ms)
}

fn compute_stft(
    signal: &[f32],
    size: usize,
    hop: usize,
    bins: usize,
    hann: &[f32],
    inv_scale: f32,
    fft: &Arc<dyn Fft<f32>>,
) -> (Vec<f32>, Vec<f32>) {
    let n_frames = if signal.len() >= size {
        (signal.len() - size) / hop + 1
    } else {
        0
    };
    let mut mags = vec![0.0f32; n_frames * bins];
    let mut logs = vec![0.0f32; n_frames * bins];
    let mut buf = vec![Complex::new(0.0f32, 0.0f32); size];
    let mut scratch = vec![Complex::new(0.0f32, 0.0f32); fft.get_inplace_scratch_len()];

    for f in 0..n_frames {
        let start = f * hop;
        for i in 0..size {
            buf[i] = Complex::new(signal[start + i] * hann[i], 0.0);
        }
        fft.process_with_scratch(&mut buf, &mut scratch);
        let row = f * bins;
        for k in 0..bins {
            let mag = buf[k].norm() * inv_scale;
            mags[row + k] = mag;
            logs[row + k] = (mag + LOG_EPS).ln();
        }
    }
    (mags, logs)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine_burst(freq: f32, decay_s: f32, sr: f32, frames: usize) -> Vec<f32> {
        (0..frames)
            .map(|i| {
                let t = i as f32 / sr;
                (-t / decay_s).exp() * (2.0 * PI * freq * t).sin()
            })
            .collect()
    }

    #[test]
    fn identical_signal_scores_near_zero_and_closer_pitch_wins() {
        let sr = 44_100.0;
        let frames = 16_384;
        let tgt = sine_burst(55.0, 0.25, sr, frames);
        let target = PerceptualTarget::new(&tgt, sr);

        let exact = target.score(&tgt);
        let quiet_exact: Vec<f32> = tgt.iter().map(|&x| x * 0.15).collect();
        let scaled = target.score(&quiet_exact);
        let near = target.score(&sine_burst(62.0, 0.25, sr, frames));
        let far = target.score(&sine_burst(440.0, 0.05, sr, frames));

        assert!(exact.total < 1e-3, "exact={exact:?}");
        assert!(scaled.total < 1e-3, "scale-invariant failed: {scaled:?}");
        assert!(near.total < far.total, "near={near:?} far={far:?}");
        assert!(far.brightness > exact.brightness);
    }
}
