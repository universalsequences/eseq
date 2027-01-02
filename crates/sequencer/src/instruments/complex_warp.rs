//! Complex & Complex Pro time stretch & pitch shift for full mixes and stems.
//!
//! Architecture: **3-Band Multi-Resolution STN (Sinusoid / Transient / Noise)
//! Hybrid Phase Vocoder** with zero-latency non-causal lookahead (since source
//! PCM lives in memory):
//!
//! - **3-band multi-resolution STFT (`4096 / 2048 / 512`)**:
//!   - **Low band (`N = 4096`, `DC .. 380 Hz`)**: ~10.8 Hz bin spacing at
//!     44.1 kHz resolves bass fundamentals cleanly.
//!   - **Mid band (`N = 2048`, `220 .. 3400 Hz`, 8x overlap)**: ~21.5 Hz bin
//!     spacing resolves dense polyphonic chords, vocals, keys, and guitars
//!     without midrange warbling.
//!   - **High band (`N = 512`, `2000 Hz .. Nyquist`)**: ~11.6 ms window keeps
//!     hi-hats, vocal sibilance, plucks, and snare snap razor-sharp.
//! - **Symmetric Hann (`sin^2`) analysis & synthesis windows**: -31.5 dB
//!   sidelobes and -18 dB/oct rolloff drastically reduce bass-to-mid leakage
//!   compared to half-sine windows while remaining exact analytical COLA.
//! - **2D spectrogram median STN decomposition (`M_S + M_T + M_N = 1`)**:
//!   - **Sinusoids (`M_S`)**: stretched with **cross-frame peak-tracked stereo
//!     identity phase locking** (peaks match previous peaks within `±2` bins,
//!     eliminating vibrato/glide valley jumps) and **continuous phase-predicted
//!     crossover coupling** across `LO↔MID` and `MID↔HI` (no periodic
//!     crossover phase snapping).
//!   - **Transients (`M_T`)**: full-bandwidth **time-aligned transient
//!     preservation** across ALL 3 bands (including 50–250 Hz kicks, snare
//!     bodies, and hi-hats) driven by a shared scale-invariant dual-band
//!     log-energy onset tracker. Every overlapping STFT frame shifts `M_T` by
//!     the exact linear phase + window-ratio correction so transients
//!     reconstruct at 1:1 unity timing with zero pre-echo, smearing, or doubling.
//!   - **Noise / Reverb / Cymbal air (`M_N`)**: stretched with stereo-coherent
//!     decorrelated phase (smoothly zero at unity) and exact analytical
//!     incoherent-COLA gain compensation, eliminating metallic/watery
//!     "stem-split" sinusoidal artifacts while preserving stereo width and
//!     energy balance.
//! - **True-envelope Formant Preservation (`Complex Pro`)**: when
//!   `formant_preserve` is enabled and `pitch_ratio != 1.0`, extracts a
//!   peak-connected smoothed log-magnitude spectral envelope and transfers
//!   `Env(f * pitch) / Env(f)` so transposed vocals and full mixes keep their
//!   natural timbre.
//! - **Zero audio-thread allocations & sliceable priming**: all buffers are
//!   pre-allocated on construction; `begin_prime` / `prime_step` produce
//!   bit-identical output to one-shot `reset_mapped`.

use std::f32::consts::PI as PI_F32;
use std::f64::consts::{PI, TAU};
use std::sync::{Arc, OnceLock};

use rustfft::num_complex::Complex32;
use rustfft::{Fft, FftPlanner};

pub use crate::instruments::beats_warp::{one_pole_coeff, RATIO_SMOOTH_SECONDS};

const N_LO: usize = 4096;
const HALF_LO: usize = N_LO / 2;

const N_MID: usize = 2048;
const HALF_MID: usize = N_MID / 2;

const N_HI: usize = 512;
const HALF_HI: usize = N_HI / 2;

/// Exact power-of-2 hop ratios locked to `hop_hi`:
/// - `hop_hi  = 128` base (4x overlap on 512, 2.9 ms hop)
/// - `hop_mid = 256` base (8x overlap on 2048, 5.8 ms hop)
/// - `hop_lo  = 1024` base (4x overlap on 4096, 23.2 ms hop)
const MID_HOP_MUL: usize = 2;
const LO_HOP_MUL: usize = 8;

const BASE_HOP_HI: usize = N_HI / 4; // 128
const MIN_HOP_HI: usize = N_HI / 16; // 32
const MAX_HOP_HI: usize = BASE_HOP_HI; // 128

/// Ring buffer capacity (power of 2, > 2 * N_LO).
const OLA_CAP: usize = 8192;

/// 3-band raised-cosine crossovers (source sample-rate coordinates, Hz).
const XOVER_LO_MID_START: f32 = 220.0;
const XOVER_LO_MID_END: f32 = 380.0;
const XOVER_MID_HI_START: f32 = 2000.0;
const XOVER_MID_HI_END: f32 = 3400.0;

/// Temporal history length for the 2D spectrogram median STN classifier.
const STN_HIST: usize = 5;

/// Synthesis-sample step and ring capacity for the shared onset tracker.
const TRANSIENT_STEP: i64 = 64;
const TRANSIENT_RING_CAP: usize = 16;
const TRANSIENT_BASE_HIST: usize = 8;

/// Short fade-out at non-looping region end (seconds).
const END_FADE_SECONDS: f32 = 0.010;

struct ComplexFftPlans {
    lo_fwd: Arc<dyn Fft<f32>>,
    lo_inv: Arc<dyn Fft<f32>>,
    mid_fwd: Arc<dyn Fft<f32>>,
    mid_inv: Arc<dyn Fft<f32>>,
    hi_fwd: Arc<dyn Fft<f32>>,
    hi_inv: Arc<dyn Fft<f32>>,
    scratch_len: usize,
    win_lo: Box<[f32]>,
    win_mid: Box<[f32]>,
    win_hi: Box<[f32]>,
}

fn fft_plans() -> &'static ComplexFftPlans {
    static PLANS: OnceLock<ComplexFftPlans> = OnceLock::new();
    PLANS.get_or_init(|| {
        let mut planner = FftPlanner::<f32>::new();
        let lo_fwd = planner.plan_fft_forward(N_LO);
        let lo_inv = planner.plan_fft_inverse(N_LO);
        let mid_fwd = planner.plan_fft_forward(N_MID);
        let mid_inv = planner.plan_fft_inverse(N_MID);
        let hi_fwd = planner.plan_fft_forward(N_HI);
        let hi_inv = planner.plan_fft_inverse(N_HI);
        let scratch_len = lo_fwd
            .get_inplace_scratch_len()
            .max(lo_inv.get_inplace_scratch_len())
            .max(mid_fwd.get_inplace_scratch_len())
            .max(mid_inv.get_inplace_scratch_len())
            .max(hi_fwd.get_inplace_scratch_len())
            .max(hi_inv.get_inplace_scratch_len());
        let win_lo = make_hann(N_LO);
        let win_mid = make_hann(N_MID);
        let win_hi = make_hann(N_HI);
        ComplexFftPlans {
            lo_fwd,
            lo_inv,
            mid_fwd,
            mid_inv,
            hi_fwd,
            hi_inv,
            scratch_len,
            win_lo,
            win_mid,
            win_hi,
        }
    })
}

/// Symmetric strictly-positive Hann window (`sin^2(pi * (n + 0.5) / N)`).
///
/// Gives -31.5 dB first sidelobe and -18 dB/oct rolloff for analysis (much
/// lower bass-to-mid leakage than half-sine), and `w_ana * w_syn = sin^4`
/// satisfies exact analytical COLA at 4x, 8x, and 16x overlap while smooth
/// arbitrary-hop normalization is handled by `ola_norm`.
fn make_hann(n: usize) -> Box<[f32]> {
    let mut w = vec![0.0_f32; n];
    let inv = PI_F32 / n as f32;
    for (i, slot) in w.iter_mut().enumerate() {
        let s = ((i as f32 + 0.5) * inv).sin();
        *slot = s * s;
    }
    w.into_boxed_slice()
}

/// Evaluate the symmetric Hann window at local offset `tau in [-N/2, N/2]`.
#[inline]
fn hann_at_offset(tau: f64, n: usize) -> f32 {
    let x = (tau + 0.5 * n as f64) / n as f64;
    if !(0.0..=1.0).contains(&x) {
        return 0.0;
    }
    let s = (PI * x).sin() as f32;
    s * s
}

/// Principal argument wrapped to `(-pi, pi]`.
#[inline]
fn princarg(phase: f64) -> f64 {
    const INV_TAU: f64 = 1.0 / TAU;
    let mut p = phase - TAU * (phase * INV_TAU).round();
    if p <= -PI {
        p += TAU;
    } else if p > PI {
        p -= TAU;
    }
    p
}

/// Smooth raised-cosine ramp from 0 (`x <= lo`) to 1 (`x >= hi`).
#[inline]
fn smooth_ramp(x: f32, lo: f32, hi: f32) -> f32 {
    if x <= lo {
        0.0
    } else if x >= hi {
        1.0
    } else {
        let t = (x - lo) / (hi - lo);
        0.5 * (1.0 - (PI_F32 * t).cos())
    }
}

/// Fast branchless median of 5 floats.
#[inline]
fn median5(mut a: [f32; 5]) -> f32 {
    #[inline]
    fn cmp_swap(x: &mut [f32; 5], i: usize, j: usize) {
        if x[i] > x[j] {
            x.swap(i, j);
        }
    }
    cmp_swap(&mut a, 0, 1);
    cmp_swap(&mut a, 3, 4);
    cmp_swap(&mut a, 0, 3);
    cmp_swap(&mut a, 1, 4);
    cmp_swap(&mut a, 1, 2);
    cmp_swap(&mut a, 2, 3);
    cmp_swap(&mut a, 1, 2);
    a[2]
}

/// Fast branchless median of 9 floats (sized to reject a full Hann main lobe
/// even for worst-case half-bin-offset sinusoids).
#[inline]
fn median9(mut a: [f32; 9]) -> f32 {
    #[inline]
    fn cmp_swap(x: &mut [f32; 9], i: usize, j: usize) {
        if x[i] > x[j] {
            x.swap(i, j);
        }
    }
    cmp_swap(&mut a, 1, 2);
    cmp_swap(&mut a, 4, 5);
    cmp_swap(&mut a, 7, 8);
    cmp_swap(&mut a, 0, 1);
    cmp_swap(&mut a, 3, 4);
    cmp_swap(&mut a, 6, 7);
    cmp_swap(&mut a, 1, 2);
    cmp_swap(&mut a, 4, 5);
    cmp_swap(&mut a, 7, 8);
    cmp_swap(&mut a, 0, 3);
    cmp_swap(&mut a, 5, 8);
    cmp_swap(&mut a, 4, 7);
    cmp_swap(&mut a, 3, 6);
    cmp_swap(&mut a, 1, 4);
    cmp_swap(&mut a, 2, 5);
    cmp_swap(&mut a, 4, 7);
    cmp_swap(&mut a, 4, 2);
    cmp_swap(&mut a, 6, 4);
    cmp_swap(&mut a, 4, 2);
    a[4]
}

/// Deterministic xorshift32 hash mapping `(frame, bin)` to an angle in `[-pi, pi]`.
#[inline]
fn noise_phase(frame: u32, bin: usize) -> f32 {
    let mut x = frame.wrapping_mul(0x9E37_79B9) ^ (bin as u32).wrapping_mul(0x85EB_CA6B);
    x ^= x >> 16;
    x = x.wrapping_mul(0x7FEB_352D);
    x ^= x >> 15;
    x = x.wrapping_mul(0x846C_A68B);
    x ^= x >> 16;
    let u = (x as f32) * (1.0 / 4_294_967_296.0);
    (u * 2.0 - 1.0) * PI_F32
}

/// 4-point Catmull-Rom / cubic Hermite interpolation (`t in [0, 1)`).
#[inline]
fn hermite(y0: f32, y1: f32, y2: f32, y3: f32, t: f32) -> f32 {
    if t <= 0.0 {
        return y1;
    }
    let c0 = y1;
    let c1 = 0.5 * (y2 - y0);
    let c2 = y0 - 2.5 * y1 + 2.0 * y2 - 0.5 * y3;
    let c3 = 0.5 * (y3 - y0) + 1.5 * (y1 - y2);
    ((c3 * t + c2) * t + c1) * t + c0
}

/// Choose high-band synthesis hop (`32..=128`) so analysis overlap stays
/// `>= 4x` on all 3 bands even up to 4x compression.
#[inline]
fn choose_hop_hi(stretch_speed: f64) -> usize {
    let s = stretch_speed.abs().max(1.0);
    ((BASE_HOP_HI as f64 / s).round() as usize).clamp(MIN_HOP_HI, MAX_HOP_HI)
}

/// Anti-aliasing frequency-domain rolloff mask for pitch-up resampling (`pitch > 1.0`).
#[inline]
fn anti_alias_gain(k: usize, half_n: usize, pitch_ratio: f32) -> f32 {
    if pitch_ratio <= 1.001 {
        return 1.0;
    }
    let k_nyq = (half_n as f32) / pitch_ratio;
    let k_f = k as f32;
    if k_f >= k_nyq {
        return 0.0;
    }
    let roll_start = (k_nyq * 0.94).min(k_nyq - 4.0).max(0.0);
    if k_f <= roll_start {
        return 1.0;
    }
    let t = ((k_f - roll_start) / (k_nyq - roll_start).max(1e-3)).clamp(0.0, 1.0);
    0.5 * (1.0 + (PI_F32 * t).cos())
}

/// Unwrap signed source offset `target - reference` across a loop window.
#[inline]
fn unwrap_source_delta(target: f64, reference: f64, block: &ComplexBlock) -> f64 {
    let mut diff = target - reference;
    if block.region_loop {
        let len = block.end - block.start;
        if len > 1.0 {
            let wraps = (-diff / len).round();
            diff += wraps * len;
        }
    }
    diff
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BandRole {
    Low,
    Mid,
    High,
}

/// Number of recent band frames retained for continuous crossover phase
/// prediction (covers > 6x low-band hops so left-edge scheduling always finds
/// a bracketing snapshot within `|dt| <= hop / 2`).
const XOVER_HIST_CAP: usize = 8;

/// Snapshot of a coarser-resolution band's phase state at `syn_center`.
struct CrossoverSnapshot {
    syn_center: i64,
    valid: bool,
    rot: Box<[f32]>,
    rot_rate: Box<[f32]>,
    power: Box<[f32]>,
}

impl CrossoverSnapshot {
    fn new(bins: usize) -> Self {
        Self {
            syn_center: 0,
            valid: false,
            rot: vec![0.0; bins].into_boxed_slice(),
            rot_rate: vec![0.0; bins].into_boxed_slice(),
            power: vec![0.0; bins].into_boxed_slice(),
        }
    }

    fn clear(&mut self) {
        self.syn_center = 0;
        self.valid = false;
        self.rot.fill(0.0);
        self.rot_rate.fill(0.0);
        self.power.fill(0.0);
    }
}

/// Read-only view of a timestamp-matched coarser-band snapshot for continuous
/// phase-predicted crossover coupling (eliminates periodic crossover snapping).
struct CrossoverGuide<'a> {
    rot: &'a [f32],
    rot_rate: &'a [f32],
    power: &'a [f32],
    syn_center: i64,
    bin_ratio: usize,
}

/// Detected macro-transient anchor shared across all 3 bands so kicks, snares,
/// and hi-hats align to the exact same synthesis timestamp `syn`.
#[derive(Clone, Copy, Debug, Default)]
struct TransientPeak {
    ana: f64,
    syn: f64,
    valid: bool,
}

/// Lightweight, deterministic, scale-invariant dual-band onset tracker that
/// scans ahead of `next_lo_center + HALF_LO` in 64-sample steps (~1.45 ms).
struct TransientTracker {
    scan_syn: i64,
    initialized: bool,
    hist_lo: [f32; TRANSIENT_BASE_HIST],
    hist_hi: [f32; TRANSIENT_BASE_HIST],
    hist_pos: usize,
    hist_count: usize,
    prev2_score: f32,
    prev1_score: f32,
    prev1_energy: f32,
    prev1_tot: f32,
    prev2_tot: f32,
    prev1_syn: i64,
    prev1_ana: f64,
    last_peak_syn: f64,
    peaks: [TransientPeak; TRANSIENT_RING_CAP],
    peak_write: usize,
}

impl TransientTracker {
    fn new() -> Self {
        Self {
            scan_syn: 0,
            initialized: false,
            hist_lo: [-20.0; TRANSIENT_BASE_HIST],
            hist_hi: [-20.0; TRANSIENT_BASE_HIST],
            hist_pos: 0,
            hist_count: 0,
            prev2_score: 0.0,
            prev1_score: 0.0,
            prev1_energy: 0.0,
            prev1_tot: 0.0,
            prev2_tot: 0.0,
            prev1_syn: 0,
            prev1_ana: 0.0,
            last_peak_syn: -1e12,
            peaks: [TransientPeak::default(); TRANSIENT_RING_CAP],
            peak_write: 0,
        }
    }

    fn clear(&mut self, start_syn: i64) {
        self.scan_syn = start_syn;
        self.initialized = true;
        self.hist_lo.fill(-20.0);
        self.hist_hi.fill(-20.0);
        self.hist_pos = 0;
        self.hist_count = 0;
        self.prev2_score = 0.0;
        self.prev1_score = 0.0;
        self.prev1_energy = 0.0;
        self.prev1_tot = 0.0;
        self.prev2_tot = 0.0;
        self.prev1_syn = start_syn;
        self.prev1_ana = 0.0;
        self.last_peak_syn = start_syn as f64 - 1e6;
        self.peaks = [TransientPeak::default(); TRANSIENT_RING_CAP];
        self.peak_write = 0;
    }

    /// Advance transient lookahead up to `target_syn` (inclusive).
    #[allow(clippy::too_many_arguments)]
    fn scan_until(
        &mut self,
        target_syn: i64,
        read_pos: f64,
        inv_resample: f64,
        stretch_speed: f64,
        src_rate: f32,
        source_at_host_offset: &impl Fn(f64) -> f64,
        read: &impl Fn(f64) -> (f32, f32),
    ) {
        if !self.initialized {
            self.clear(target_syn - HALF_LO as i64);
        }
        // Minimum ~25 ms spacing between macro-transient anchors in synthesis space.
        let min_refractory = (src_rate.max(8000.0) * 0.025) as f64;
        let mut guard = 0usize;

        while self.scan_syn <= target_syn && guard < 256 {
            guard += 1;
            let syn_s = self.scan_syn;
            let delta_host = (syn_s as f64 - read_pos) * inv_resample;
            let ana_c = source_at_host_offset(delta_host);

            // Measure 64-sample block stereo total power (low+broadband) and
            // 1st-difference power (+6 dB/oct HF emphasis for snares/hats/plucks).
            let mut e_tot = 0.0_f32;
            let mut e_hi = 0.0_f32;
            let (mut pl, mut pr) = read(ana_c - 33.0);
            for i in 0..64 {
                let (l, r) = read(ana_c + (i as f64 - 32.0));
                e_tot += l * l + r * r;
                let dl = l - pl;
                let dr = r - pr;
                e_hi += dl * dl + dr * dr;
                pl = l;
                pr = r;
            }
            e_tot *= 1.0 / 64.0;
            e_hi *= 1.0 / 64.0;
            // Low-emphasis energy isolates kick/tom/bass attacks even when hats ring.
            let e_lo = (e_tot - 0.35 * e_hi).max(e_tot * 0.15);

            let log_lo = (e_lo + 1e-10_f32).ln();
            let log_hi = (e_hi + 1e-10_f32).ln();

            let score = if self.hist_count >= 4 {
                let n = self.hist_count.min(TRANSIENT_BASE_HIST) as f32;
                let mut sum_lo = 0.0_f32;
                let mut sum_hi = 0.0_f32;
                for i in 0..self.hist_count.min(TRANSIENT_BASE_HIST) {
                    sum_lo += self.hist_lo[i];
                    sum_hi += self.hist_hi[i];
                }
                let d_lo = (log_lo - sum_lo / n).max(0.0);
                let d_hi = (log_hi - sum_hi / n).max(0.0);
                d_lo.max(d_hi)
            } else {
                0.0
            };

            // Check if the previous block was a sharp local onset peak.
            // Require rising/sustained total energy (`prev1_tot >= 0.75 * prev2_tot`)
            // so abrupt truncation-to-zero at a region end never triggers a false onset.
            if self.prev1_score > 1.85
                && self.prev1_score >= self.prev2_score
                && self.prev1_score > score
                && self.prev1_energy > 1e-6
                && self.prev1_tot >= 0.75 * self.prev2_tot
                && (self.prev1_syn as f64 - self.last_peak_syn) >= min_refractory
            {
                // Refine onset within the 64-sample block to the peak instant.
                let mut best_off = 0.0_f64;
                let mut best_p = -1.0_f32;
                for i in -32..32 {
                    let (l, r) = read(self.prev1_ana + i as f64);
                    let p = l * l + r * r;
                    if p > best_p {
                        best_p = p;
                        best_off = i as f64;
                    }
                }
                let t0 = self.prev1_ana + best_off;
                let s0 = self.prev1_syn as f64
                    + best_off / stretch_speed.abs().clamp(0.05, 16.0);
                self.peaks[self.peak_write] = TransientPeak {
                    ana: t0,
                    syn: s0,
                    valid: true,
                };
                self.peak_write = (self.peak_write + 1) % TRANSIENT_RING_CAP;
                self.last_peak_syn = s0;
            }

            self.hist_lo[self.hist_pos] = log_lo;
            self.hist_hi[self.hist_pos] = log_hi;
            self.hist_pos = (self.hist_pos + 1) % TRANSIENT_BASE_HIST;
            if self.hist_count < TRANSIENT_BASE_HIST {
                self.hist_count += 1;
            }

            self.prev2_score = self.prev1_score;
            self.prev1_score = score;
            self.prev1_energy = e_tot.max(e_hi);
            self.prev2_tot = self.prev1_tot;
            self.prev1_tot = e_tot;
            self.prev1_syn = syn_s;
            self.prev1_ana = ana_c;
            self.scan_syn += TRANSIENT_STEP;
        }
    }

    /// Find the nearest detected transient peak inside a band window centered
    /// at `(ana_center, syn_center)`.
    fn nearest_in_window(
        &self,
        ana_center: f64,
        syn_center: f64,
        n: usize,
        block: &ComplexBlock,
    ) -> Option<(f64, f64)> {
        let max_off = 0.42 * n as f64;
        let mut best: Option<(f64, f64)> = None;
        let mut best_dist = max_off;
        for p in &self.peaks {
            if !p.valid {
                continue;
            }
            let tau_syn = p.syn - syn_center;
            if tau_syn.abs() >= best_dist {
                continue;
            }
            let tau_ana = unwrap_source_delta(p.ana, ana_center, block);
            if tau_ana.abs() >= max_off {
                continue;
            }
            best_dist = tau_syn.abs();
            best = Some((tau_ana, tau_syn));
        }
        best
    }
}

/// Per-band STFT state (pre-allocated once on construction, zero RT allocs).
struct BandState {
    n: usize,
    bins: usize,
    role: BandRole,
    prev_l: Box<[Complex32]>,
    prev_r: Box<[Complex32]>,
    prev_power: Box<[f32]>,
    rot: Box<[f32]>,
    /// Rate of change of `rot` per synthesis sample (`delta_rot / syn_hop`),
    /// used to predict continuous phase for the finer-resolution neighbor band.
    rot_rate: Box<[f32]>,
    /// Reusable per-frame work buffers.
    cur_l: Box<[Complex32]>,
    cur_r: Box<[Complex32]>,
    cur_power: Box<[f32]>,
    cur_mag: Box<[f32]>,
    new_rot: Box<[f32]>,
    new_rot_rate: Box<[f32]>,
    peaks: Box<[usize]>,
    prev_peaks: Box<[usize]>,
    prev_n_peaks: usize,
    /// 5-frame causal magnitude history for 2D median STN decomposition.
    mag_hist: Box<[f32]>,
    mag_hist_pos: usize,
    mag_hist_count: usize,
    /// Reusable scratch for True-Envelope formant preservation (`Complex Pro`).
    env_a: Box<[f32]>,
    env_b: Box<[f32]>,
    env_prefix: Box<[f32]>,
    formant_gain: Box<[f32]>,
    /// Band synthesis gain mask `[0..=N/2]`.
    mask: Box<[f32]>,
    /// Coarser-neighbor overlap weight `[0..=N/2]` for continuous crossover coupling.
    lower_overlap: Box<[f32]>,
    /// Active synthesis bin bounds inside `1..N/2`.
    active_lo: usize,
    active_hi: usize,
    /// Extended bounds for peak-picking and 9-bin vertical median neighborhood.
    peak_lo: usize,
    peak_hi: usize,
    /// Overlap-add ring accumulators (`OLA_CAP`).
    ola_l: Box<[f32]>,
    ola_r: Box<[f32]>,
    ola_norm: Box<[f32]>,
    /// Recent frame snapshots for timestamp-matched continuous crossover coupling
    /// (populated on `Low` and `Mid` bands; empty on `High`).
    xover_hist: Box<[CrossoverSnapshot]>,
    xover_hist_write: usize,
    has_prev: bool,
    prev_ana_center: f64,
    prev_syn_center: i64,
    frame_counter: u32,
}

impl BandState {
    fn new(n: usize, role: BandRole) -> Self {
        let bins = n / 2 + 1;
        let xover_hist = if role == BandRole::High {
            Vec::new().into_boxed_slice()
        } else {
            (0..XOVER_HIST_CAP)
                .map(|_| CrossoverSnapshot::new(bins))
                .collect::<Vec<_>>()
                .into_boxed_slice()
        };
        Self {
            n,
            bins,
            role,
            prev_l: vec![Complex32::new(0.0, 0.0); bins].into_boxed_slice(),
            prev_r: vec![Complex32::new(0.0, 0.0); bins].into_boxed_slice(),
            prev_power: vec![0.0; bins].into_boxed_slice(),
            rot: vec![0.0; bins].into_boxed_slice(),
            rot_rate: vec![0.0; bins].into_boxed_slice(),
            cur_l: vec![Complex32::new(0.0, 0.0); bins].into_boxed_slice(),
            cur_r: vec![Complex32::new(0.0, 0.0); bins].into_boxed_slice(),
            cur_power: vec![0.0; bins].into_boxed_slice(),
            cur_mag: vec![0.0; bins].into_boxed_slice(),
            new_rot: vec![0.0; bins].into_boxed_slice(),
            new_rot_rate: vec![0.0; bins].into_boxed_slice(),
            peaks: vec![0; bins].into_boxed_slice(),
            prev_peaks: vec![0; bins].into_boxed_slice(),
            prev_n_peaks: 0,
            mag_hist: vec![0.0; STN_HIST * bins].into_boxed_slice(),
            mag_hist_pos: 0,
            mag_hist_count: 0,
            env_a: vec![0.0; bins].into_boxed_slice(),
            env_b: vec![0.0; bins].into_boxed_slice(),
            env_prefix: vec![0.0; bins + 1].into_boxed_slice(),
            formant_gain: vec![1.0; bins].into_boxed_slice(),
            mask: vec![1.0; bins].into_boxed_slice(),
            lower_overlap: vec![0.0; bins].into_boxed_slice(),
            active_lo: 1,
            active_hi: (n / 2).saturating_sub(1),
            peak_lo: 1,
            peak_hi: (n / 2).saturating_sub(1),
            ola_l: vec![0.0; OLA_CAP].into_boxed_slice(),
            ola_r: vec![0.0; OLA_CAP].into_boxed_slice(),
            ola_norm: vec![0.0; OLA_CAP].into_boxed_slice(),
            xover_hist,
            xover_hist_write: 0,
            has_prev: false,
            prev_ana_center: 0.0,
            prev_syn_center: 0,
            frame_counter: 0,
        }
    }

    fn clear(&mut self) {
        self.prev_l.fill(Complex32::new(0.0, 0.0));
        self.prev_r.fill(Complex32::new(0.0, 0.0));
        self.prev_power.fill(0.0);
        self.rot.fill(0.0);
        self.rot_rate.fill(0.0);
        self.prev_n_peaks = 0;
        self.mag_hist.fill(0.0);
        self.mag_hist_pos = 0;
        self.mag_hist_count = 0;
        self.ola_l.fill(0.0);
        self.ola_r.fill(0.0);
        self.ola_norm.fill(0.0);
        for snap in &mut self.xover_hist {
            snap.clear();
        }
        self.xover_hist_write = 0;
        self.has_prev = false;
        self.prev_ana_center = 0.0;
        self.prev_syn_center = 0;
        self.frame_counter = 0;
    }

    /// Look up the snapshot closest in synthesis time to `syn_center`.
    fn guide_for_syn(&self, syn_center: i64, bin_ratio: usize) -> Option<CrossoverGuide<'_>> {
        let mut best: Option<&CrossoverSnapshot> = None;
        let mut best_dist = i64::MAX;
        for snap in &self.xover_hist {
            if !snap.valid {
                continue;
            }
            let d = (syn_center - snap.syn_center).abs();
            if d < best_dist {
                best_dist = d;
                best = Some(snap);
            }
        }
        best.map(|s| CrossoverGuide {
            rot: &s.rot,
            rot_rate: &s.rot_rate,
            power: &s.power,
            syn_center: s.syn_center,
            bin_ratio,
        })
    }

    fn update_crossover_mask(&mut self, src_rate: f32) {
        let sr = src_rate.max(1000.0);
        let bin_hz = sr / self.n as f32;
        let half = self.n / 2;
        let mut active_lo = half;
        let mut active_hi = 0usize;

        for k in 0..self.bins {
            let f = k as f32 * bin_hz;
            let mid_up = smooth_ramp(f, XOVER_LO_MID_START, XOVER_LO_MID_END);
            let hi_up = smooth_ramp(f, XOVER_MID_HI_START, XOVER_MID_HI_END);
            let lo_gain = 1.0 - mid_up;
            let mid_gain = mid_up * (1.0 - hi_up);
            let hi_gain = hi_up;

            let (g, lower_ov) = match self.role {
                BandRole::Low => (lo_gain, 0.0),
                BandRole::Mid => (mid_gain, lo_gain),
                BandRole::High => (hi_gain, mid_gain),
            };
            self.mask[k] = g;
            self.lower_overlap[k] = lower_ov;
            if k >= 1 && k < half && g > 0.0 {
                if active_lo == half {
                    active_lo = k;
                }
                active_hi = k;
            }
        }

        if active_hi == 0 || active_lo > active_hi {
            self.active_lo = 1;
            self.active_hi = 0;
            self.peak_lo = 1;
            self.peak_hi = 0;
        } else {
            self.active_lo = active_lo;
            self.active_hi = active_hi;
            self.peak_lo = active_lo.saturating_sub(12).max(1);
            self.peak_hi = (active_hi + 16).min(half - 1);
        }
    }

    /// Compute peak-connected smoothed True-Envelope formant gains for
    /// `Complex Pro` mode (`pitch_ratio != 1.0`), zero extra FFTs.
    fn compute_formant_gains(
        &mut self,
        n_peaks: usize,
        env_lo: usize,
        env_hi: usize,
        pitch_ratio: f32,
        src_rate: f32,
    ) {
        let half = self.n / 2;
        if env_hi < env_lo || n_peaks == 0 {
            self.formant_gain[..self.bins].fill(1.0);
            return;
        }

        // 1. Raw log-magnitude for every bin in `env_lo..=env_hi`.
        for k in env_lo..=env_hi {
            self.env_a[k] = 0.5 * (self.cur_power[k] + 1e-12_f32).ln();
        }

        // 2. Peak-hugging upper envelope: linearly connect spectral peaks so
        //    deep inter-harmonic valleys do not pull the formant contour down.
        let first_p = self.peaks[0].clamp(env_lo, env_hi);
        let first_val = self.env_a[first_p];
        for k in env_lo..first_p {
            self.env_b[k] = first_val.max(self.env_a[k]);
        }
        for pi in 0..n_peaks {
            let p0 = self.peaks[pi].clamp(env_lo, env_hi);
            let v0 = self.env_a[p0];
            self.env_b[p0] = v0;
            if pi + 1 < n_peaks {
                let p1 = self.peaks[pi + 1].clamp(env_lo, env_hi);
                if p1 > p0 {
                    let v1 = self.env_a[p1];
                    let inv_span = 1.0 / (p1 - p0) as f32;
                    for k in (p0 + 1)..p1 {
                        let t = (k - p0) as f32 * inv_span;
                        let interp = v0 + (v1 - v0) * t;
                        self.env_b[k] = interp.max(self.env_a[k]);
                    }
                }
            }
        }
        let last_p = self.peaks[n_peaks - 1].clamp(env_lo, env_hi);
        let last_val = self.env_a[last_p];
        for k in (last_p + 1)..=env_hi {
            self.env_b[k] = last_val.max(self.env_a[k]);
        }

        // 3. Two-pass octave-proportional boxcar smoothing via prefix sums
        //    (approximates a smooth Gaussian envelope across harmonics without
        //    blurring vocal formants F1/F2/F3).
        for pass in 0..2 {
            let (src, dst) = if pass == 0 {
                (&self.env_b[..], &mut self.env_a[..])
            } else {
                (&self.env_a[..], &mut self.env_b[..])
            };
            self.env_prefix[env_lo] = 0.0;
            for k in env_lo..=env_hi {
                self.env_prefix[k + 1] = self.env_prefix[k] + src[k];
            }
            for k in env_lo..=env_hi {
                let hw = ((k as f32 * 0.14).round() as usize).clamp(2, 24);
                let lo = k.saturating_sub(hw).max(env_lo);
                let hi = (k + hw).min(env_hi);
                let count = (hi - lo + 1) as f32;
                dst[k] = (self.env_prefix[hi + 1] - self.env_prefix[lo]) / count;
            }
        }

        // 4. Transfer Env(k * pitch_ratio) / Env(k), protecting sub-bass weight
        //    below 120 Hz and rolling off cleanly before the resampled Nyquist.
        let bin_hz = src_rate.max(1000.0) / self.n as f32;
        let nyq_eff = 0.88 * (half as f32) / pitch_ratio.max(1.0);
        for k in self.active_lo..=self.active_hi {
            let f_hz = k as f32 * bin_hz;
            let lo_fade = smooth_ramp(f_hz, 110.0, 230.0);
            let hi_fade = 1.0 - smooth_ramp(k as f32, nyq_eff * 0.85, nyq_eff);
            let fade = lo_fade * hi_fade;
            if fade <= 1e-4 {
                self.formant_gain[k] = 1.0;
                continue;
            }
            let k_tgt = (k as f32 * pitch_ratio).clamp(env_lo as f32, env_hi as f32);
            let i0 = (k_tgt.floor() as usize).clamp(env_lo, env_hi);
            let i1 = (i0 + 1).min(env_hi);
            let frac = k_tgt - i0 as f32;
            let env_tgt = self.env_b[i0] + (self.env_b[i1] - self.env_b[i0]) * frac;
            let delta = ((env_tgt - self.env_b[k]) * fade).clamp(-1.75, 1.75);
            self.formant_gain[k] = delta.exp();
        }
    }

    /// Analyze one stereo frame at `ana_center`, run STN decomposition +
    /// cross-frame peak-tracked stereo phase locking + transient time-alignment
    /// + noise decorrelation + optional formant preservation, and overlap-add
    /// centered at `syn_center`.
    #[allow(clippy::too_many_arguments)]
    fn process_frame(
        &mut self,
        ana_center: f64,
        syn_center: i64,
        min_syn_pos: i64,
        ana_hop: f64,
        syn_hop: f64,
        stretch_speed: f64,
        pitch_ratio: f32,
        resample_step: f32,
        formant_preserve: bool,
        src_rate: f32,
        crossover_guide: Option<&CrossoverGuide<'_>>,
        transient_anchor: Option<(f64, f64)>,
        fwd: &dyn Fft<f32>,
        inv: &dyn Fft<f32>,
        window: &[f32],
        fft_buf: &mut [Complex32],
        fft_scratch: &mut [Complex32],
        read: &impl Fn(f64) -> (f32, f32),
    ) {
        let n = self.n;
        let half = n / 2;
        let mask_n = n - 1;
        let buf = &mut fft_buf[..n];

        // 1. Window + zero-phase fftshift + stereo complex packing: Z[n] = L[n] + j*R[n].
        for i in 0..n {
            let pos = ana_center + (i as f64 - half as f64);
            let (l, r) = read(pos);
            let w = window[i];
            let idx = (i + half) & mask_n;
            buf[idx] = Complex32::new(l * w, r * w);
        }

        // 2. Forward complex FFT (both channels at once).
        fwd.process_with_scratch(buf, fft_scratch);

        // 3. Unpack L and R spectra via Hermitian symmetry through the active +
        //    vertical-median + optional formant-lookahead range.
        let active_lo = self.active_lo;
        let active_hi = self.active_hi;
        let do_formant = formant_preserve && (pitch_ratio - 1.0).abs() > 1e-3 && active_hi >= active_lo;
        let env_lo = if do_formant {
            ((active_lo as f32 * pitch_ratio.min(1.0)).floor() as usize)
                .saturating_sub(8)
                .max(1)
                .min(self.peak_lo)
        } else {
            self.peak_lo
        };
        let env_hi = if do_formant {
            ((active_hi as f32 * pitch_ratio.max(1.0)).ceil() as usize + 12)
                .min(half - 1)
                .max(self.peak_hi)
        } else {
            self.peak_hi
        };
        let unpack_lo = env_lo.saturating_sub(5).max(1);
        let unpack_hi = (env_hi + 5).min(half - 1);

        self.cur_l[0] = Complex32::new(buf[0].re, 0.0);
        self.cur_r[0] = Complex32::new(buf[0].im, 0.0);
        self.cur_power[0] = buf[0].re * buf[0].re + buf[0].im * buf[0].im;
        self.cur_mag[0] = self.cur_power[0].sqrt();

        if self.mask[half] > 0.0 {
            self.cur_l[half] = Complex32::new(buf[half].re, 0.0);
            self.cur_r[half] = Complex32::new(buf[half].im, 0.0);
            self.cur_power[half] = buf[half].re * buf[half].re + buf[half].im * buf[half].im;
            self.cur_mag[half] = self.cur_power[half].sqrt();
        } else {
            self.cur_l[half] = Complex32::new(0.0, 0.0);
            self.cur_r[half] = Complex32::new(0.0, 0.0);
            self.cur_power[half] = 0.0;
            self.cur_mag[half] = 0.0;
        }

        let hist_row_offset = self.mag_hist_pos * self.bins;
        for k in unpack_lo..=unpack_hi {
            let a = buf[k];
            let b = buf[n - k].conj();
            let xl = Complex32::new(0.5 * (a.re + b.re), 0.5 * (a.im + b.im));
            let xr = Complex32::new(0.5 * (a.im - b.im), -0.5 * (a.re - b.re));
            let p = xl.norm_sqr() + xr.norm_sqr();
            let m = p.sqrt();
            self.cur_l[k] = xl;
            self.cur_r[k] = xr;
            self.cur_power[k] = p;
            self.cur_mag[k] = m;
            self.mag_hist[hist_row_offset + k] = m;
        }
        if unpack_lo > 1 {
            self.cur_power[unpack_lo - 1] = 0.0;
            self.cur_mag[unpack_lo - 1] = 0.0;
        }
        if unpack_hi + 1 < half {
            self.cur_power[unpack_hi + 1] = 0.0;
            self.cur_mag[unpack_hi + 1] = 0.0;
        }
        self.mag_hist_pos = (self.mag_hist_pos + 1) % STN_HIST;
        if self.mag_hist_count < STN_HIST {
            self.mag_hist_count += 1;
        }

        // 4. Pick local magnitude peaks across `env_lo..=env_hi`.
        let mut n_peaks = 0usize;
        if env_hi >= env_lo {
            for k in env_lo..=env_hi {
                let p = self.cur_power[k];
                if p > 1e-14 && p > self.cur_power[k - 1] && p >= self.cur_power[k + 1] {
                    self.peaks[n_peaks] = k;
                    n_peaks += 1;
                }
            }
        }

        // 5. Phase propagation with cross-frame peak tracking & continuous
        //    phase-predicted crossover coupling (unwrapped `rot_rate`).
        let unity = (syn_hop - ana_hop).abs() < 1e-4;
        if n_peaks == 0 {
            if env_hi >= env_lo {
                self.new_rot[env_lo..=env_hi].fill(0.0);
                self.new_rot_rate[env_lo..=env_hi].fill(0.0);
            }
        } else {
            let n_f64 = n as f64;
            let inv_syn_hop = 1.0 / syn_hop.max(1.0);
            let mut region_lo = env_lo;
            let mut prev_cursor = 0usize;

            for pi in 0..n_peaks {
                let kp = self.peaks[pi];
                // Cut region at the spectral valley between consecutive peaks.
                let region_hi = if pi + 1 < n_peaks {
                    let next_kp = self.peaks[pi + 1];
                    let mut valley = kp;
                    let mut min_p = self.cur_power[kp];
                    for k in (kp + 1)..next_kp {
                        let pk = self.cur_power[k];
                        if pk < min_p {
                            min_p = pk;
                            valley = k;
                        }
                    }
                    valley
                } else {
                    env_hi
                };

                let (mut peak_rot, mut peak_rate) = if !self.has_prev {
                    let omega = TAU * (kp as f64) / n_f64;
                    let rate = if unity {
                        0.0
                    } else {
                        (omega * (syn_hop - ana_hop) * inv_syn_hop) as f32
                    };
                    (0.0_f32, rate)
                } else {
                    // Match `kp` to the nearest previous-frame peak within `±2` bins
                    // so vibrato, pitch bends, and gliding bass never jump valleys.
                    while prev_cursor < self.prev_n_peaks
                        && self.prev_peaks[prev_cursor] + 2 < kp
                    {
                        prev_cursor += 1;
                    }
                    let mut kp_prev = kp;
                    let mut best_dist = 3usize;
                    let mut best_prev_p = 0.0_f32;
                    let mut scan = prev_cursor;
                    while scan < self.prev_n_peaks && self.prev_peaks[scan] <= kp + 2 {
                        let cand = self.prev_peaks[scan];
                        let dist = cand.abs_diff(kp);
                        let cp = self.prev_power[cand];
                        if cp > 0.03 * self.cur_power[kp]
                            && (dist < best_dist || (dist == best_dist && cp > best_prev_p))
                        {
                            best_dist = dist;
                            best_prev_p = cp;
                            kp_prev = cand;
                        }
                        scan += 1;
                    }

                    let prev_p = self.prev_power[kp_prev];
                    let cur_p = self.cur_power[kp];
                    let fresh_onset = prev_p < 1e-10 && cur_p > 16.0 * prev_p;

                    if fresh_onset {
                        (0.0_f32, 0.0_f32)
                    } else if unity {
                        // Gently relax any residual rotation back toward 0 on return
                        // to unity (e.g. Spores Repitch or native BPM) without clicks.
                        let prev_r = self.rot[kp_prev] as f64;
                        let relaxed = prev_r * 0.92;
                        (relaxed as f32, ((relaxed - prev_r) * inv_syn_hop) as f32)
                    } else {
                        let (delta_rot, true_rate) = if ana_hop.abs() >= 1.0 {
                            // Zero-phase fftshift makes DFT peak phase equal to exact
                            // center-of-window phase even when `kp` glides by ±1..2 bins!
                            let cross = self.cur_l[kp] * self.prev_l[kp_prev].conj()
                                + self.cur_r[kp] * self.prev_r[kp_prev].conj();
                            if cross.norm_sqr() > 1e-24 {
                                let dphi_ana = (cross.im as f64).atan2(cross.re as f64);
                                let mid_k = 0.5 * (kp as f64 + kp_prev as f64);
                                let expected = TAU * mid_k * ana_hop / n_f64;
                                let dev = princarg(dphi_ana - expected);
                                let omega = (expected + dev) / ana_hop;
                                let dphi_syn = omega * syn_hop;
                                // Keep `true_rate` unwrapped so crossover prediction across
                                // sub-hops matches the exact instantaneous phase slope!
                                let rate = omega * (syn_hop - ana_hop) * inv_syn_hop;
                                (princarg(dphi_syn - dphi_ana), rate)
                            } else {
                                let omega = TAU * (kp as f64) / n_f64;
                                let unwrapped = omega * (syn_hop - ana_hop);
                                (princarg(unwrapped), unwrapped * inv_syn_hop)
                            }
                        } else {
                            let omega = TAU * (kp as f64) / n_f64;
                            let unwrapped = omega * (syn_hop - ana_hop);
                            (princarg(unwrapped), unwrapped * inv_syn_hop)
                        };
                        let r = princarg(self.rot[kp_prev] as f64 + delta_rot) as f32;
                        (r, true_rate as f32)
                    }
                };

                // Continuous phase-predicted crossover coupling on EVERY frame
                // (including frame 0!): predict the coarser band's exact rotation
                // at `syn_center` via `rot + unwrapped_rot_rate * dt` and lock
                // strictly across the audible crossover so bands never cancel.
                if let Some(guide) = crossover_guide {
                    let lo_w = self.lower_overlap[kp];
                    if lo_w > 0.01 {
                        let center_g = (kp * guide.bin_ratio).min(guide.rot.len() - 1);
                        let g_lo = center_g.saturating_sub(guide.bin_ratio / 2).max(1);
                        let g_hi = (center_g + guide.bin_ratio / 2).min(guide.rot.len() - 2);
                        let mut best_g = center_g;
                        let mut best_gp = guide.power[center_g];
                        for gk in g_lo..=g_hi {
                            if guide.power[gk] > best_gp {
                                best_gp = guide.power[gk];
                                best_g = gk;
                            }
                        }
                        if best_gp > 1e-14 {
                            let dt = (syn_center - guide.syn_center) as f64;
                            let target = princarg(
                                guide.rot[best_g] as f64 + guide.rot_rate[best_g] as f64 * dt,
                            );
                            let lock_alpha = smooth_ramp(lo_w, 0.01, 0.20);
                            if lock_alpha >= 0.999 {
                                peak_rot = target as f32;
                                peak_rate = guide.rot_rate[best_g];
                            } else {
                                let diff = princarg(target - peak_rot as f64);
                                peak_rot =
                                    princarg(peak_rot as f64 + diff * lock_alpha as f64) as f32;
                                peak_rate += (guide.rot_rate[best_g] - peak_rate) * lock_alpha;
                            }
                        }
                    }
                }

                for k in region_lo..=region_hi {
                    self.new_rot[k] = peak_rot;
                    self.new_rot_rate[k] = peak_rate;
                }
                region_lo = region_hi + 1;
            }
            self.new_rot[0] = 0.0;
            self.new_rot[half] = 0.0;
            self.new_rot_rate[0] = 0.0;
            self.new_rot_rate[half] = 0.0;
        }

        // 6. Optional True-Envelope formant preservation (`Complex Pro`).
        if do_formant {
            self.compute_formant_gains(n_peaks, env_lo, env_hi, pitch_ratio, src_rate);
        }

        // Persist analysis state, peaks, and phase rotations for the next hop.
        if unpack_hi >= unpack_lo {
            self.prev_l[unpack_lo..=unpack_hi].copy_from_slice(&self.cur_l[unpack_lo..=unpack_hi]);
            self.prev_r[unpack_lo..=unpack_hi].copy_from_slice(&self.cur_r[unpack_lo..=unpack_hi]);
            self.prev_power[unpack_lo..=unpack_hi]
                .copy_from_slice(&self.cur_power[unpack_lo..=unpack_hi]);
        }
        if env_hi >= env_lo {
            self.rot[env_lo..=env_hi].copy_from_slice(&self.new_rot[env_lo..=env_hi]);
            self.rot_rate[env_lo..=env_hi].copy_from_slice(&self.new_rot_rate[env_lo..=env_hi]);
        }
        if !self.xover_hist.is_empty() && env_hi >= env_lo {
            let slot = &mut self.xover_hist[self.xover_hist_write];
            slot.syn_center = syn_center;
            slot.valid = true;
            slot.rot[env_lo..=env_hi].copy_from_slice(&self.rot[env_lo..=env_hi]);
            slot.rot_rate[env_lo..=env_hi].copy_from_slice(&self.rot_rate[env_lo..=env_hi]);
            slot.power[env_lo..=env_hi].copy_from_slice(&self.cur_power[env_lo..=env_hi]);
            self.xover_hist_write = (self.xover_hist_write + 1) % self.xover_hist.len();
        }
        self.prev_peaks[..n_peaks].copy_from_slice(&self.peaks[..n_peaks]);
        self.prev_n_peaks = n_peaks;
        self.has_prev = true;
        self.prev_ana_center = ana_center;
        self.prev_syn_center = syn_center;

        // 7. STN synthesis: combine Sinusoidal (`M_S`), Time-Aligned Transient
        //    (`M_T`), and Decorrelated Noise (`M_N`) phasors in one pass, then
        //    repack Y[k] = Y_L[k] + j*Y_R[k] with conjugate symmetry for one IFFT.
        let m0 = self.mask[0];
        buf[0] = Complex32::new(self.cur_l[0].re * m0, self.cur_r[0].re * m0);

        if active_lo > 1 {
            for k in 1..active_lo {
                buf[k] = Complex32::new(0.0, 0.0);
                buf[n - k] = Complex32::new(0.0, 0.0);
            }
        }

        // Exact analytical noise decorrelation blend & incoherent-COLA energy
        // compensation (0.0 dB gain across all stretch speeds, 0 perturbation at unity).
        let noise_blend = if unity {
            0.0_f32
        } else {
            (((stretch_speed - 1.0).abs() as f32) / 0.04).clamp(0.0, 1.0)
        };
        let overlap_r = (n as f32 / syn_hop.max(1.0) as f32).max(1.0);
        let a_n = PI_F32 * noise_blend;
        let coh = if a_n < 1e-4 { 1.0 } else { a_n.sin() / a_n };
        let g_noise = (overlap_r / (1.0 + (overlap_r - 1.0) * coh * coh)).sqrt();

        // Precompute transient linear phase step & window-ratio correction if a
        // macro-transient anchor falls inside this frame.
        let (has_t_anchor, t_phase_step, t_win_gain) = if !unity {
            if let Some((tau_ana, tau_syn)) = transient_anchor {
                let w_ana = hann_at_offset(tau_ana, n);
                let w_syn = hann_at_offset(tau_syn, n);
                // Smoothly taper near window edges so noise is never amplified.
                let edge_taper =
                    1.0 - smooth_ramp(tau_ana.abs() as f32, 0.34 * n as f32, 0.42 * n as f32);
                let raw_ratio = if w_ana > 0.06 {
                    (w_syn / w_ana).min(2.5)
                } else {
                    0.0
                };
                let gain = 1.0 + (raw_ratio - 1.0) * edge_taper;
                let step = -TAU * (tau_syn - tau_ana) / n as f64;
                (true, step, gain)
            } else {
                (false, 0.0, 1.0)
            }
        } else {
            (false, 0.0, 1.0)
        };

        let stn_ready = self.mag_hist_count >= STN_HIST && !unity;
        let frame_id = self.frame_counter;
        self.frame_counter = self.frame_counter.wrapping_add(1);

        let mut last_rot = f32::NAN;
        let mut last_s = 0.0_f32;
        let mut last_c = 1.0_f32;

        if active_hi >= active_lo {
            for k in active_lo..=active_hi {
                let fg = if do_formant { self.formant_gain[k] } else { 1.0 };
                let gain = self.mask[k] * anti_alias_gain(k, half, resample_step) * fg;
                if gain <= 0.0 {
                    buf[k] = Complex32::new(0.0, 0.0);
                    buf[n - k] = Complex32::new(0.0, 0.0);
                    continue;
                }

                // 2D spectrogram median STN partition (`m_s + m_t + m_n == 1`).
                // Thresholds cleanly separate stationary Rayleigh noise (`r_s ≈ 0.50`)
                // into `m_n` while keeping tonal partials (`r_s >= 0.80`) in `m_s` and
                // sharp broadband transients (`r_t >= 0.82`) in `m_t`.
                let (m_s, m_t, m_n) = if stn_ready {
                    let h = median5([
                        self.mag_hist[k],
                        self.mag_hist[self.bins + k],
                        self.mag_hist[2 * self.bins + k],
                        self.mag_hist[3 * self.bins + k],
                        self.mag_hist[4 * self.bins + k],
                    ]);
                    let mut v_arr = [0.0_f32; 9];
                    for (j, slot) in v_arr.iter_mut().enumerate() {
                        let idx = (k as isize + j as isize - 4)
                            .clamp(unpack_lo as isize, unpack_hi as isize)
                            as usize;
                        *slot = self.cur_mag[idx];
                    }
                    let v = median9(v_arr);
                    let denom = h + v + 1e-12;
                    let r_s = h / denom;
                    let r_t = 1.0 - r_s;
                    let ms = smooth_ramp(r_s, 0.62, 0.80);
                    let mt = smooth_ramp(r_t, 0.64, 0.82);
                    let mn = (1.0 - ms - mt).max(0.0);
                    (ms, mt, mn)
                } else {
                    (1.0_f32, 0.0_f32, 0.0_f32)
                };

                // Sinusoidal phasor.
                let mut rot_re = 0.0_f32;
                let mut rot_im = 0.0_f32;
                if m_s > 0.0 {
                    let r = self.rot[k];
                    if r != last_rot {
                        let (s, c) = r.sin_cos();
                        last_rot = r;
                        last_s = s;
                        last_c = c;
                    }
                    rot_re += last_c * m_s;
                    rot_im += last_s * m_s;
                }

                // Transient phasor (time-aligned 1:1 to macro-transient anchor).
                let t_scale = if has_t_anchor { t_win_gain } else { 1.0 };
                if m_t > 0.0 {
                    if has_t_anchor {
                        let ang = princarg(t_phase_step * k as f64) as f32;
                        let (ts, tc) = ang.sin_cos();
                        let tg = m_t * t_win_gain;
                        rot_re += tc * tg;
                        rot_im += ts * tg;
                    } else {
                        rot_re += m_t;
                    }
                }

                // Noise phasor (stereo-coherent decorrelated phase + exact gain).
                if m_n > 0.0 {
                    let ang = noise_phase(frame_id, k) * noise_blend;
                    let (ns, nc) = ang.sin_cos();
                    let ng = m_n * g_noise;
                    rot_re += nc * ng;
                    rot_im += ns * ng;
                }

                // In STN transition bins where coherent (`m_s`/`m_t`) and random-phase
                // noise (`m_n`) coexist, preserve target magnitude so uncorrelated
                // phasor addition never creates a -3 dB energy dip.
                if m_n > 0.0 && m_n < 1.0 && noise_blend > 0.0 {
                    let norm = (rot_re * rot_re + rot_im * rot_im).sqrt();
                    let target_norm = m_s + m_t * t_scale + m_n * g_noise;
                    if norm > 1e-4 {
                        let corr = 1.0 + (target_norm / norm - 1.0) * noise_blend;
                        rot_re *= corr;
                        rot_im *= corr;
                    }
                }

                let rot = Complex32::new(rot_re * gain, rot_im * gain);
                let yl = self.cur_l[k] * rot;
                let yr = self.cur_r[k] * rot;
                buf[k] = Complex32::new(yl.re - yr.im, yl.im + yr.re);
                buf[n - k] = Complex32::new(yl.re + yr.im, -yl.im + yr.re);
            }
            if active_hi + 1 < half {
                buf[active_hi + 1..n - active_hi].fill(Complex32::new(0.0, 0.0));
            }
        } else {
            buf[1..n].fill(Complex32::new(0.0, 0.0));
        }

        let mh = self.mask[half] * anti_alias_gain(half, half, resample_step);
        buf[half] = Complex32::new(self.cur_l[half].re * mh, self.cur_r[half].re * mh);

        // 8. Inverse complex FFT (both channels at once).
        inv.process_with_scratch(buf, fft_scratch);

        // 9. Un-fftshift, apply synthesis window + 1/N scale, overlap-add into band ring.
        // Skip samples strictly before `min_syn_pos` so pre-roll priming never
        // leaves uncleared residues behind `finalized_until` in the circular ring.
        let inv_n = 1.0 / n as f32;
        let base_pos = syn_center - half as i64;
        for i in 0..n {
            let s = base_pos + i as i64;
            if s < min_syn_pos {
                continue;
            }
            let src_idx = (i + half) & mask_n;
            let w = window[i];
            let scale = w * inv_n;
            let ring_idx = s.rem_euclid(OLA_CAP as i64) as usize;
            let z = buf[src_idx];
            self.ola_l[ring_idx] += z.re * scale;
            self.ola_r[ring_idx] += z.im * scale;
            self.ola_norm[ring_idx] += w * w;
        }
    }
}

/// Per-block configuration for [`ComplexWarp`].
#[derive(Clone, Copy, Debug)]
pub struct ComplexBlock {
    pub start: f64,
    /// Exclusive region end (source frames).
    pub end: f64,
    pub src_sample_rate: f32,
    pub host_sample_rate: f32,
    /// Source frames per host frame at unity tempo & pitch (`src_rate / host_rate`).
    pub src_per_host: f32,
    /// Tempo ratio (`project_bpm / sample_bpm`).
    pub target_ratio: f32,
    /// `one_pole_coeff(host_sample_rate, RATIO_SMOOTH_SECONDS)`.
    pub ratio_coeff: f32,
    /// Pitch multiplier (`2^(transpose / 12) * speed.abs()`).
    pub pitch_ratio: f32,
    /// Region loop: wraps seamlessly across `[start, end)`.
    pub region_loop: bool,
    /// Preserve vocal/instrument spectral formants when `pitch_ratio != 1.0`
    /// (Ableton "Complex Pro" mode).
    pub formant_preserve: bool,
}

/// Per-frame output from [`ComplexWarp`].
#[derive(Clone, Copy, Debug, Default)]
pub struct ComplexOut {
    pub left: f32,
    pub right: f32,
    /// Non-looping playback has faded out past `block.end`.
    pub finished: bool,
    /// Current source timeline position (for UI playhead / retrigger tail).
    pub read_head: f64,
}

/// 3-band multi-resolution STN Complex / Complex Pro warp engine.
///
/// Heap-own via `Box<ComplexWarp>` on audio tracks and sampler instances;
/// performs zero allocations in `reset`, `begin_prime`, `prime_step`, `tick`,
/// and `tick_mapped`.
pub struct ComplexWarp {
    lo: BandState,
    mid: BandState,
    hi: BandState,
    transients: TransientTracker,
    /// Finalized stereo output ring (`OLA_CAP`).
    out_l: Box<[f32]>,
    out_r: Box<[f32]>,
    /// Shared FFT scratch (sized for `N_LO`).
    fft_buf: Box<[Complex32]>,
    fft_scratch: Box<[Complex32]>,

    /// Source sample rate the crossover masks were computed for.
    mask_src_rate: f32,

    /// Current playback read coordinate in synthesis-sample space (`u_syn`).
    read_pos: f64,
    /// Every sample `< finalized_until` has been finalized into `out_l/out_r`.
    finalized_until: i64,
    /// Synthesis centers of the next frames to compute in each band.
    next_lo_center: i64,
    next_mid_center: i64,
    next_hi_center: i64,
    /// Latched hop sizes for the current 8:1 low-band cycle.
    hop_hi: usize,
    hop_mid: usize,
    hop_lo: usize,

    /// Integrated musical timeline (source frames) for free-running callers (Sampler).
    pub timeline: f64,
    /// Smoothed tempo ratio (`project_bpm / sample_bpm`).
    pub ratio: f32,
    /// Whether the engine has been primed since last clear/reset.
    primed: bool,
    /// [`Self::begin_prime`] ran and [`Self::prime_step`] has not yet
    /// finalized the samples sample 0 interpolates from.
    prime_pending: bool,
    /// End-of-region fade state (non-looping).
    ending: bool,
    end_fade_remaining: f32,
    end_fade_total: f32,
}

impl Default for ComplexWarp {
    fn default() -> Self {
        Self::new()
    }
}

impl ComplexWarp {
    pub fn new() -> Self {
        let plans = fft_plans();
        let mut engine = Self {
            lo: BandState::new(N_LO, BandRole::Low),
            mid: BandState::new(N_MID, BandRole::Mid),
            hi: BandState::new(N_HI, BandRole::High),
            transients: TransientTracker::new(),
            out_l: vec![0.0; OLA_CAP].into_boxed_slice(),
            out_r: vec![0.0; OLA_CAP].into_boxed_slice(),
            fft_buf: vec![Complex32::new(0.0, 0.0); N_LO].into_boxed_slice(),
            fft_scratch: vec![Complex32::new(0.0, 0.0); plans.scratch_len].into_boxed_slice(),
            mask_src_rate: 0.0,
            read_pos: 0.0,
            finalized_until: 0,
            next_lo_center: 0,
            next_mid_center: 0,
            next_hi_center: 0,
            hop_hi: BASE_HOP_HI,
            hop_mid: BASE_HOP_HI * MID_HOP_MUL,
            hop_lo: BASE_HOP_HI * LO_HOP_MUL,
            timeline: 0.0,
            ratio: 1.0,
            primed: false,
            prime_pending: false,
            ending: false,
            end_fade_remaining: 0.0,
            end_fade_total: 0.0,
        };
        engine.ensure_masks(44_100.0);
        engine
    }

    fn ensure_masks(&mut self, src_rate: f32) {
        let sr = src_rate.max(1000.0);
        if (self.mask_src_rate - sr).abs() > 0.5 {
            self.lo.update_crossover_mask(sr);
            self.mid.update_crossover_mask(sr);
            self.hi.update_crossover_mask(sr);
            self.mask_src_rate = sr;
        }
    }

    /// Clear all synthesis state without allocating.
    pub fn clear(&mut self) {
        self.lo.clear();
        self.mid.clear();
        self.hi.clear();
        self.transients.clear(-((HALF_LO * 2) as i64));
        self.out_l.fill(0.0);
        self.out_r.fill(0.0);
        self.read_pos = 0.0;
        self.finalized_until = 0;
        self.next_lo_center = 0;
        self.next_mid_center = 0;
        self.next_hi_center = 0;
        self.hop_hi = BASE_HOP_HI;
        self.hop_mid = BASE_HOP_HI * MID_HOP_MUL;
        self.hop_lo = BASE_HOP_HI * LO_HOP_MUL;
        self.primed = false;
        self.prime_pending = false;
        self.ending = false;
        self.end_fade_remaining = 0.0;
        self.end_fade_total = 0.0;
    }

    /// Primed and ready to tick: a [`Self::begin_prime`] still being
    /// stepped does not count.
    pub fn is_primed(&self) -> bool {
        self.primed && !self.prime_pending
    }

    /// State that cannot belong to a running Complex note (warp toggled on
    /// mid-note, region moved under it).
    pub fn is_stale(&self, block: &ComplexBlock) -> bool {
        !self.primed
            || !self.timeline.is_finite()
            || self.timeline < block.start - 1.0
            || self.ratio <= 0.0
    }

    /// Reset to `start_pos` with zero rhythmic latency (primes frames centered
    /// around `start_pos` so sample 0 aligns directly to `start_pos`).
    ///
    /// `source_at_host_offset(delta_host)` returns the source frame on the
    /// musical timeline `delta_host` host frames from now (negative during
    /// pre-roll priming, positive for lookahead).
    pub fn reset_mapped(
        &mut self,
        start_pos: f64,
        block: &ComplexBlock,
        source_at_host_offset: &impl Fn(f64) -> f64,
        read: &impl Fn(f64) -> (f32, f32),
    ) {
        self.begin_prime(start_pos, block);
        self.prime_step(usize::MAX, block, source_at_host_offset, read);
    }

    /// Start a [`Self::reset_mapped`] without synthesizing anything: priming
    /// is ~19..50 analysis frames of FFT work, too much for one callback when
    /// several voices start together. Call [`Self::prime_step`] until it
    /// returns `true`, with `source_at_host_offset` counted from the moment
    /// sample 0 is to play (the same mapping every call), then tick from
    /// that moment.
    pub fn begin_prime(&mut self, start_pos: f64, block: &ComplexBlock) {
        self.clear();
        self.ensure_masks(block.src_sample_rate);
        let ratio = block.target_ratio.clamp(0.05, 16.0);
        let (_, stretch_speed) = Self::prime_speeds(ratio, block);
        let hop_hi = choose_hop_hi(stretch_speed);
        let hop_mid = hop_hi * MID_HOP_MUL;
        let hop_lo = hop_hi * LO_HOP_MUL;

        self.timeline = start_pos;
        self.ratio = ratio;
        self.hop_hi = hop_hi;
        self.hop_mid = hop_mid;
        self.hop_lo = hop_lo;
        self.read_pos = 0.0;
        self.primed = true;
        self.prime_pending = true;

        // First center in each band covering sample s = -1 (for 4-point Hermite
        // at read_pos = 0), aligned to exact multiples of each band's hop so all
        // three bands coincide cleanly at `0`, `hop_lo`, `2 * hop_lo`, ...
        let k_lo = (HALF_LO + hop_lo - 1) / hop_lo;
        let first_lo = -(k_lo as i64) * hop_lo as i64;
        let k_mid = (HALF_MID + hop_mid - 1) / hop_mid;
        let first_mid = -(k_mid as i64) * hop_mid as i64;
        let k_hi = (HALF_HI + hop_hi - 1) / hop_hi;
        let first_hi = -(k_hi as i64) * hop_hi as i64;

        self.next_lo_center = first_lo;
        self.next_mid_center = first_mid;
        self.next_hi_center = first_hi;
        self.finalized_until = -2;
        // Start transient lookahead before the earliest analysis window edge.
        let scan_start = first_lo - HALF_LO as i64 - TRANSIENT_STEP * TRANSIENT_BASE_HIST as i64;
        self.transients.clear(scan_start);
    }

    /// Synthesize at most `max_frames` analysis frames (one band frame
    /// each) of a [`Self::begin_prime`]; `true` once the engine is ready to
    /// tick (also when no priming is pending).
    pub fn prime_step(
        &mut self,
        max_frames: usize,
        block: &ComplexBlock,
        source_at_host_offset: &impl Fn(f64) -> f64,
        read: &impl Fn(f64) -> (f32, f32),
    ) -> bool {
        if !self.prime_pending {
            return true;
        }
        let (resample_step, stretch_speed) = Self::prime_speeds(self.ratio, block);
        // Prime enough frames so samples [-1, 0, 1, 2] are 100% finalized.
        self.ensure_ready(
            2,
            max_frames,
            block,
            resample_step,
            stretch_speed,
            source_at_host_offset,
            read,
        );
        if self.finalized_until > 2 {
            self.prime_pending = false;
        }
        !self.prime_pending
    }

    /// `(resample_step, stretch_speed)` a prime at tempo `ratio` runs at.
    fn prime_speeds(ratio: f32, block: &ComplexBlock) -> (f32, f64) {
        // Synthesis OLA frames live at `src_sample_rate`, so reading them out
        // on a host at `host_sample_rate` requires stepping by `pitch_ratio * src_per_host`.
        let resample_step = (block.pitch_ratio * block.src_per_host).clamp(0.0625, 16.0);
        let stretch_speed =
            (f64::from(ratio) * f64::from(block.src_per_host)) / f64::from(resample_step);
        (resample_step, stretch_speed)
    }

    /// Reset for a free-running linear timeline (used by Sampler).
    pub fn reset(
        &mut self,
        start_pos: f64,
        block: &ComplexBlock,
        read: &impl Fn(f64) -> (f32, f32),
    ) {
        let ratio = block.target_ratio.clamp(0.05, 16.0);
        let src_step = f64::from(ratio) * f64::from(block.src_per_host);
        let source_at = |delta_host: f64| start_pos + delta_host * src_step;
        self.reset_mapped(start_pos, block, &source_at, read);
    }

    /// Compute the incremental source hop `ana_hop` between `prev_center` and
    /// `ana_center`, unwrapping cleanly across loop boundaries when looping.
    #[inline]
    fn compute_ana_hop(
        prev_center: f64,
        ana_center: f64,
        expected_hop: f64,
        block: &ComplexBlock,
    ) -> f64 {
        let mut hop = ana_center - prev_center;
        if block.region_loop {
            let len = block.end - block.start;
            if len > 1.0 {
                let wraps = ((expected_hop - hop) / len).round();
                hop += wraps * len;
            }
        }
        hop
    }

    /// Synthesize hops as needed until every sample `<= target_syn_pos` is
    /// finalized in `out_l / out_r`.
    #[allow(clippy::too_many_arguments)]
    fn ensure_ready(
        &mut self,
        target_syn_pos: i64,
        max_frames: usize,
        block: &ComplexBlock,
        resample_step: f32,
        stretch_speed: f64,
        source_at_host_offset: &impl Fn(f64) -> f64,
        read: &impl Fn(f64) -> (f32, f32),
    ) {
        let plans = fft_plans();
        let inv_resample = 1.0 / f64::from(resample_step);
        let mut guard = 0usize;

        let limit = max_frames.min(192);
        while self.finalized_until <= target_syn_pos && guard < limit {
            guard += 1;

            // Advance whichever band's left window edge (`next_center - HALF`)
            // is furthest behind so no band runs unnecessary lookahead frames
            // during priming (keeps priming compact within the 64-slice bridge).
            let lo_edge = self.next_lo_center - HALF_LO as i64;
            let mid_edge = self.next_mid_center - HALF_MID as i64;
            let hi_edge = self.next_hi_center - HALF_HI as i64;
            let next_band_role = if lo_edge <= mid_edge && lo_edge <= hi_edge {
                BandRole::Low
            } else if mid_edge <= hi_edge {
                BandRole::Mid
            } else {
                BandRole::High
            };

            let lookahead_target = match next_band_role {
                BandRole::Low => self.next_lo_center + HALF_LO as i64 + TRANSIENT_STEP * 2,
                BandRole::Mid => self.next_mid_center + HALF_MID as i64 + TRANSIENT_STEP * 2,
                BandRole::High => self.next_hi_center + HALF_HI as i64 + TRANSIENT_STEP * 2,
            };
            self.transients.scan_until(
                lookahead_target,
                self.read_pos,
                inv_resample,
                stretch_speed,
                block.src_sample_rate,
                source_at_host_offset,
                read,
            );

            let is_unity = (stretch_speed - 1.0).abs() < 1e-4;
            match next_band_role {
                BandRole::Low => {
                    let syn_c = self.next_lo_center;
                    let delta_host = (syn_c as f64 - self.read_pos) * inv_resample;
                    let raw_ana = source_at_host_offset(delta_host);
                    let ana_c = if is_unity { raw_ana } else { raw_ana.round() };
                    let syn_hop = if self.lo.has_prev {
                        (syn_c - self.lo.prev_syn_center) as f64
                    } else {
                        self.hop_lo as f64
                    };
                    let ana_hop = if self.lo.has_prev {
                        Self::compute_ana_hop(
                            self.lo.prev_ana_center,
                            ana_c,
                            syn_hop * stretch_speed,
                            block,
                        )
                    } else {
                        syn_hop * stretch_speed
                    };
                    let t_anchor = self
                        .transients
                        .nearest_in_window(ana_c, syn_c as f64, N_LO, block);
                    self.lo.process_frame(
                        ana_c,
                        syn_c,
                        self.finalized_until,
                        ana_hop,
                        syn_hop,
                        stretch_speed,
                        block.pitch_ratio,
                        resample_step,
                        block.formant_preserve,
                        block.src_sample_rate,
                        None,
                        t_anchor,
                        plans.lo_fwd.as_ref(),
                        plans.lo_inv.as_ref(),
                        &plans.win_lo,
                        &mut self.fft_buf,
                        &mut self.fft_scratch,
                        read,
                    );
                    let next_hi = choose_hop_hi(stretch_speed);
                    self.hop_hi = next_hi;
                    self.hop_mid = next_hi * MID_HOP_MUL;
                    self.hop_lo = next_hi * LO_HOP_MUL;
                    self.next_lo_center += self.hop_lo as i64;
                }
                BandRole::Mid => {
                    let syn_c = self.next_mid_center;
                    let delta_host = (syn_c as f64 - self.read_pos) * inv_resample;
                    let raw_ana = source_at_host_offset(delta_host);
                    let ana_c = if is_unity { raw_ana } else { raw_ana.round() };
                    let syn_hop = if self.mid.has_prev {
                        (syn_c - self.mid.prev_syn_center) as f64
                    } else {
                        self.hop_mid as f64
                    };
                    let ana_hop = if self.mid.has_prev {
                        Self::compute_ana_hop(
                            self.mid.prev_ana_center,
                            ana_c,
                            syn_hop * stretch_speed,
                            block,
                        )
                    } else {
                        syn_hop * stretch_speed
                    };
                    let guide = self.lo.guide_for_syn(syn_c, N_LO / N_MID);
                    let t_anchor = self
                        .transients
                        .nearest_in_window(ana_c, syn_c as f64, N_MID, block);
                    self.mid.process_frame(
                        ana_c,
                        syn_c,
                        self.finalized_until,
                        ana_hop,
                        syn_hop,
                        stretch_speed,
                        block.pitch_ratio,
                        resample_step,
                        block.formant_preserve,
                        block.src_sample_rate,
                        guide.as_ref(),
                        t_anchor,
                        plans.mid_fwd.as_ref(),
                        plans.mid_inv.as_ref(),
                        &plans.win_mid,
                        &mut self.fft_buf,
                        &mut self.fft_scratch,
                        read,
                    );
                    self.next_mid_center += self.hop_mid as i64;
                }
                BandRole::High => {
                    let syn_c = self.next_hi_center;
                    let delta_host = (syn_c as f64 - self.read_pos) * inv_resample;
                    let raw_ana = source_at_host_offset(delta_host);
                    let ana_c = if is_unity { raw_ana } else { raw_ana.round() };
                    let syn_hop = if self.hi.has_prev {
                        (syn_c - self.hi.prev_syn_center) as f64
                    } else {
                        self.hop_hi as f64
                    };
                    let ana_hop = if self.hi.has_prev {
                        Self::compute_ana_hop(
                            self.hi.prev_ana_center,
                            ana_c,
                            syn_hop * stretch_speed,
                            block,
                        )
                    } else {
                        syn_hop * stretch_speed
                    };
                    let guide = self.mid.guide_for_syn(syn_c, N_MID / N_HI);
                    let t_anchor = self
                        .transients
                        .nearest_in_window(ana_c, syn_c as f64, N_HI, block);
                    self.hi.process_frame(
                        ana_c,
                        syn_c,
                        self.finalized_until,
                        ana_hop,
                        syn_hop,
                        stretch_speed,
                        block.pitch_ratio,
                        resample_step,
                        block.formant_preserve,
                        block.src_sample_rate,
                        guide.as_ref(),
                        t_anchor,
                        plans.hi_fwd.as_ref(),
                        plans.hi_inv.as_ref(),
                        &plans.win_hi,
                        &mut self.fft_buf,
                        &mut self.fft_scratch,
                        read,
                    );
                    self.next_hi_center += self.hop_hi as i64;
                }
            }

            // Every sample strictly before all three next windows' left edges is complete.
            let complete_until = (self.next_lo_center - HALF_LO as i64)
                .min(self.next_mid_center - HALF_MID as i64)
                .min(self.next_hi_center - HALF_HI as i64);
            while self.finalized_until < complete_until {
                let idx = self.finalized_until.rem_euclid(OLA_CAP as i64) as usize;
                let lo_inv = if self.lo.ola_norm[idx] > 1e-6 {
                    1.0 / self.lo.ola_norm[idx]
                } else {
                    0.0
                };
                let mid_inv = if self.mid.ola_norm[idx] > 1e-6 {
                    1.0 / self.mid.ola_norm[idx]
                } else {
                    0.0
                };
                let hi_inv = if self.hi.ola_norm[idx] > 1e-6 {
                    1.0 / self.hi.ola_norm[idx]
                } else {
                    0.0
                };
                self.out_l[idx] = self.lo.ola_l[idx] * lo_inv
                    + self.mid.ola_l[idx] * mid_inv
                    + self.hi.ola_l[idx] * hi_inv;
                self.out_r[idx] = self.lo.ola_r[idx] * lo_inv
                    + self.mid.ola_r[idx] * mid_inv
                    + self.hi.ola_r[idx] * hi_inv;

                // Zero accumulators immediately on retirement so future writes start clean.
                self.lo.ola_l[idx] = 0.0;
                self.lo.ola_r[idx] = 0.0;
                self.lo.ola_norm[idx] = 0.0;
                self.mid.ola_l[idx] = 0.0;
                self.mid.ola_r[idx] = 0.0;
                self.mid.ola_norm[idx] = 0.0;
                self.hi.ola_l[idx] = 0.0;
                self.hi.ola_r[idx] = 0.0;
                self.hi.ola_norm[idx] = 0.0;

                self.finalized_until += 1;
            }
        }
    }

    /// Render one host frame on a caller-mapped timeline (arrangement regions,
    /// session clips, offline clip warp — including piecewise warp markers).
    pub fn tick_mapped(
        &mut self,
        block: &ComplexBlock,
        current_pos: f64,
        source_at_host_offset: &impl Fn(f64) -> f64,
        read: &impl Fn(f64) -> (f32, f32),
    ) -> ComplexOut {
        self.ensure_masks(block.src_sample_rate);
        self.ratio += (block.target_ratio.clamp(0.05, 16.0) - self.ratio) * block.ratio_coeff;
        self.timeline = current_pos;

        let resample_step = (block.pitch_ratio * block.src_per_host).clamp(0.0625, 16.0);
        let stretch_speed =
            (f64::from(self.ratio) * f64::from(block.src_per_host)) / f64::from(resample_step);

        let base = self.read_pos.floor() as i64;
        let frac = (self.read_pos - base as f64) as f32;
        self.ensure_ready(
            base + 2,
            192,
            block,
            resample_step,
            stretch_speed,
            source_at_host_offset,
            read,
        );

        let i0 = (base - 1).rem_euclid(OLA_CAP as i64) as usize;
        let i1 = base.rem_euclid(OLA_CAP as i64) as usize;
        let i2 = (base + 1).rem_euclid(OLA_CAP as i64) as usize;
        let i3 = (base + 2).rem_euclid(OLA_CAP as i64) as usize;

        let left = hermite(
            self.out_l[i0],
            self.out_l[i1],
            self.out_l[i2],
            self.out_l[i3],
            frac,
        );
        let right = hermite(
            self.out_r[i0],
            self.out_r[i1],
            self.out_r[i2],
            self.out_r[i3],
            frac,
        );

        self.read_pos += f64::from(resample_step);

        ComplexOut {
            left,
            right,
            finished: false,
            read_head: current_pos,
        }
    }

    /// Render one host frame with an integrated musical timeline (used by
    /// Sampler, where BPM/scrub modulation integrates smoothly and non-looping
    /// notes fade out cleanly at `block.end`).
    pub fn tick_sampler(
        &mut self,
        block: &ComplexBlock,
        timeline_mul: f32,
        scrub_frames: f32,
        read: &impl Fn(f64) -> (f32, f32),
    ) -> ComplexOut {
        self.ensure_masks(block.src_sample_rate);
        self.ratio += (block.target_ratio.clamp(0.05, 16.0) - self.ratio) * block.ratio_coeff;

        // End / loop handling on the integrated timeline.
        if !self.ending && self.timeline >= block.end {
            if block.region_loop && block.end > block.start {
                let len = block.end - block.start;
                self.timeline = block.start + (self.timeline - block.end).rem_euclid(len);
            } else {
                self.ending = true;
                let fade = (block.host_sample_rate * END_FADE_SECONDS).max(1.0);
                self.end_fade_remaining = fade;
                self.end_fade_total = fade;
            }
        }

        if self.ending && self.end_fade_remaining <= 0.0 {
            return ComplexOut {
                left: 0.0,
                right: 0.0,
                finished: true,
                read_head: (self.timeline + f64::from(scrub_frames))
                    .clamp(block.start, (block.end - 1.0).max(block.start)),
            };
        }

        let resample_step = (block.pitch_ratio * block.src_per_host).clamp(0.0625, 16.0);
        let tl_step =
            f64::from(self.ratio) * f64::from(block.src_per_host) * f64::from(timeline_mul);
        let stretch_speed = (tl_step / f64::from(resample_step)).abs().max(0.01);
        let cur_tl = self.timeline + f64::from(scrub_frames);

        let source_at = |delta_host: f64| cur_tl + delta_host * tl_step;
        let read_bounded = |pos: f64| -> (f32, f32) {
            if block.region_loop && block.end > block.start {
                let len = block.end - block.start;
                let wrapped = block.start + (pos - block.start).rem_euclid(len);
                read(wrapped)
            } else if pos < block.start || pos >= block.end {
                (0.0, 0.0)
            } else {
                read(pos)
            }
        };

        let base = self.read_pos.floor() as i64;
        let frac = (self.read_pos - base as f64) as f32;
        self.ensure_ready(
            base + 2,
            192,
            block,
            resample_step,
            stretch_speed,
            &source_at,
            &read_bounded,
        );

        let i0 = (base - 1).rem_euclid(OLA_CAP as i64) as usize;
        let i1 = base.rem_euclid(OLA_CAP as i64) as usize;
        let i2 = (base + 1).rem_euclid(OLA_CAP as i64) as usize;
        let i3 = (base + 2).rem_euclid(OLA_CAP as i64) as usize;

        let mut left = hermite(
            self.out_l[i0],
            self.out_l[i1],
            self.out_l[i2],
            self.out_l[i3],
            frac,
        );
        let mut right = hermite(
            self.out_r[i0],
            self.out_r[i1],
            self.out_r[i2],
            self.out_r[i3],
            frac,
        );

        if self.ending {
            let t = 1.0 - (self.end_fade_remaining / self.end_fade_total).clamp(0.0, 1.0);
            let gain = 0.5 * (1.0 + (PI_F32 * t).cos());
            left *= gain;
            right *= gain;
            self.end_fade_remaining -= 1.0;
        }
        self.timeline += tl_step;

        self.read_pos += f64::from(resample_step);

        let read_head = cur_tl.clamp(block.start, (block.end - 1.0).max(block.start));
        let finished = self.ending && self.end_fade_remaining <= 0.0;
        ComplexOut {
            left,
            right,
            finished,
            read_head,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SR: f32 = 44_100.0;

    fn make_block(
        len: usize,
        ratio: f32,
        pitch: f32,
        region_loop: bool,
        formant_preserve: bool,
    ) -> ComplexBlock {
        ComplexBlock {
            start: 0.0,
            end: len as f64,
            src_sample_rate: SR,
            host_sample_rate: SR,
            src_per_host: 1.0,
            target_ratio: ratio,
            ratio_coeff: one_pole_coeff(SR, RATIO_SMOOTH_SECONDS),
            pitch_ratio: pitch,
            region_loop,
            formant_preserve,
        }
    }

    fn render_mapped_opts(
        src_l: &[f32],
        src_r: &[f32],
        ratio: f32,
        pitch: f32,
        out_frames: usize,
        region_loop: bool,
        formant_preserve: bool,
    ) -> (Vec<f32>, Vec<f32>) {
        let len = src_l.len();
        let block = make_block(len, ratio, pitch, region_loop, formant_preserve);
        let read = |pos: f64| -> (f32, f32) {
            let p = if region_loop {
                pos.rem_euclid(len as f64)
            } else if pos < 0.0 || pos >= (len - 1) as f64 {
                return (0.0, 0.0);
            } else {
                pos
            };
            let i0 = p.floor() as usize;
            let i1 = if region_loop {
                (i0 + 1) % len
            } else {
                (i0 + 1).min(len - 1)
            };
            let f = (p - i0 as f64) as f32;
            (
                src_l[i0] + (src_l[i1] - src_l[i0]) * f,
                src_r[i0] + (src_r[i1] - src_r[i0]) * f,
            )
        };
        let mut engine = ComplexWarp::new();
        let step = f64::from(ratio);
        engine.reset_mapped(0.0, &block, &|d| d * step, &read);

        let mut out_l = Vec::with_capacity(out_frames);
        let mut out_r = Vec::with_capacity(out_frames);
        for i in 0..out_frames {
            let cur = i as f64 * step;
            let out = engine.tick_mapped(&block, cur, &|d| cur + d * step, &read);
            out_l.push(out.left);
            out_r.push(out.right);
        }
        (out_l, out_r)
    }

    fn render_mapped(
        src_l: &[f32],
        src_r: &[f32],
        ratio: f32,
        pitch: f32,
        out_frames: usize,
        region_loop: bool,
    ) -> (Vec<f32>, Vec<f32>) {
        render_mapped_opts(src_l, src_r, ratio, pitch, out_frames, region_loop, false)
    }

    /// Measure dominant frequency of a signal via parabolic-interpolated DFT peak.
    fn dominant_hz(samples: &[f32], sr: f32) -> f32 {
        let n = samples.len().next_power_of_two().min(16_384);
        let start = (samples.len() - n) / 2;
        let slice = &samples[start..start + n];
        let mut planner = FftPlanner::<f32>::new();
        let fft = planner.plan_fft_forward(n);
        let mut buf: Vec<Complex32> = slice
            .iter()
            .enumerate()
            .map(|(i, &s)| {
                let w = 0.5 * (1.0 - (2.0 * PI_F32 * i as f32 / n as f32).cos());
                Complex32::new(s * w, 0.0)
            })
            .collect();
        fft.process(&mut buf);
        let mut best_k = 1usize;
        let mut best_mag = 0.0_f32;
        for k in 1..(n / 2) {
            let m = buf[k].norm_sqr();
            if m > best_mag {
                best_mag = m;
                best_k = k;
            }
        }
        // Parabolic interpolation on log magnitudes for sub-bin accuracy.
        let m0 = buf[best_k - 1].norm().max(1e-12).ln();
        let m1 = buf[best_k].norm().max(1e-12).ln();
        let m2 = buf[best_k + 1].norm().max(1e-12).ln();
        let delta = 0.5 * (m0 - m2) / (m0 - 2.0 * m1 + m2).abs().max(1e-12)
            * (m0 - 2.0 * m1 + m2).signum();
        let k_refined = best_k as f32 + delta.clamp(-0.5, 0.5);
        k_refined * sr / n as f32
    }

    /// Measure band RMS power in `[f_lo, f_hi]` Hz via Hann-windowed DFT.
    fn band_energy(samples: &[f32], sr: f32, f_lo: f32, f_hi: f32) -> f32 {
        let n = samples.len().next_power_of_two().min(16_384);
        let start = (samples.len() - n) / 2;
        let slice = &samples[start..start + n];
        let mut planner = FftPlanner::<f32>::new();
        let fft = planner.plan_fft_forward(n);
        let mut buf: Vec<Complex32> = slice
            .iter()
            .enumerate()
            .map(|(i, &s)| {
                let w = 0.5 * (1.0 - (2.0 * PI_F32 * i as f32 / n as f32).cos());
                Complex32::new(s * w, 0.0)
            })
            .collect();
        fft.process(&mut buf);
        let k0 = ((f_lo * n as f32 / sr).floor() as usize).max(1);
        let k1 = ((f_hi * n as f32 / sr).ceil() as usize).min(n / 2 - 1);
        let mut sum = 0.0_f64;
        for k in k0..=k1 {
            sum += buf[k].norm_sqr() as f64;
        }
        (sum / (n as f64 * n as f64)).sqrt() as f32
    }

    #[test]
    fn unity_ratio_is_transparent_and_zero_latency() {
        // Multi-harmonic musical chord spanning bass, both crossovers, and highs.
        let len = 44_100;
        let freqs = [82.0_f32, 165.0, 300.0, 440.0, 1200.0, 2700.0, 5200.0];
        let mut src_l = vec![0.0_f32; len];
        let mut src_r = vec![0.0_f32; len];
        for i in 0..len {
            let t = i as f32 / SR;
            let mut l = 0.0;
            let mut r = 0.0;
            for (fi, &f) in freqs.iter().enumerate() {
                let amp = 0.12;
                l += amp * (2.0 * PI_F32 * f * t).sin();
                r += amp * (2.0 * PI_F32 * f * t + 0.4 * fi as f32).cos();
            }
            src_l[i] = l;
            src_r[i] = r;
        }
        let (out_l, out_r) = render_mapped(&src_l, &src_r, 1.0, 1.0, 22_050, true);
        // Check right from sample 0 (zero latency!) through 0.5s.
        let mut max_err = 0.0_f32;
        for i in 0..out_l.len() {
            max_err = max_err
                .max((out_l[i] - src_l[i]).abs())
                .max((out_r[i] - src_r[i]).abs());
        }
        assert!(
            max_err < 1e-3,
            "unity Complex warp should be zero-latency COLA transparent, max_err={max_err}"
        );
    }

    #[test]
    fn time_stretch_preserves_pitch_across_bass_both_crossovers_and_treble() {
        let len = 88_200;
        // Test bass (110 Hz), LO<->MID crossover (300 Hz), midrange (660 Hz),
        // MID<->HI crossover (2600 Hz), and treble (5000 Hz).
        for &freq in &[110.0_f32, 300.0, 660.0, 2600.0, 5000.0] {
            let src: Vec<f32> = (0..len)
                .map(|i| (2.0 * PI_F32 * freq * i as f32 / SR).sin() * 0.7)
                .collect();
            for &ratio in &[0.5_f32, 0.75, 1.15, 1.5, 2.0] {
                let (out_l, _) = render_mapped(&src, &src, ratio, 1.0, 32_768, true);
                let measured = dominant_hz(&out_l[4096..], SR);
                let cents = 1200.0 * (measured / freq).log2();
                assert!(
                    cents.abs() < 15.0,
                    "freq={freq}Hz ratio={ratio}: pitch drifted to {measured:.2}Hz ({cents:+.1} cents)"
                );
                // Verify stable amplitude (no crossover comb-filtering dips!).
                let rms = (out_l[4096..].iter().map(|&x| x * x).sum::<f32>()
                    / (out_l.len() - 4096) as f32)
                    .sqrt();
                let expected_rms = 0.7 / 2.0_f32.sqrt();
                let db = 20.0 * (rms / expected_rms).log10();
                assert!(
                    db.abs() < 1.5,
                    "freq={freq}Hz ratio={ratio}: amplitude deviation {db:+.2} dB"
                );
            }
        }
    }

    #[test]
    fn transpose_shifts_pitch_cleanly_while_holding_tempo() {
        let len = 88_200;
        let base_hz = 440.0_f32;
        let src: Vec<f32> = (0..len)
            .map(|i| (2.0 * PI_F32 * base_hz * i as f32 / SR).sin() * 0.7)
            .collect();
        for &semitones in &[-12.0_f32, -5.0, 7.0, 12.0] {
            let pitch = 2.0_f32.powf(semitones / 12.0);
            let (out_l, _) = render_mapped(&src, &src, 1.0, pitch, 32_768, true);
            let measured = dominant_hz(&out_l[4096..], SR);
            let expected = base_hz * pitch;
            let cents = 1200.0 * (measured / expected).log2();
            assert!(
                cents.abs() < 15.0,
                "transpose={semitones:+}st: expected {expected:.1}Hz, got {measured:.1}Hz ({cents:+.1}c)"
            );
        }
    }

    #[test]
    fn stereo_phase_coherence_is_preserved_under_stretch() {
        // 440 Hz sine with exact 90-degree quadrature L/R stereo phase offset.
        let len = 88_200;
        let freq = 440.0_f32;
        let src_l: Vec<f32> = (0..len)
            .map(|i| (2.0 * PI_F32 * freq * i as f32 / SR).sin() * 0.6)
            .collect();
        let src_r: Vec<f32> = (0..len)
            .map(|i| (2.0 * PI_F32 * freq * i as f32 / SR).cos() * 0.6)
            .collect();
        let (out_l, out_r) = render_mapped(&src_l, &src_r, 0.65, 1.0, 32_768, true);

        let slice_l = &out_l[8192..24576];
        let slice_r = &out_r[8192..24576];
        let dot: f32 = slice_l.iter().zip(slice_r).map(|(l, r)| l * r).sum();
        let norm_l: f32 = slice_l.iter().map(|x| x * x).sum::<f32>().sqrt();
        let norm_r: f32 = slice_r.iter().map(|x| x * x).sum::<f32>().sqrt();
        let corr = dot / (norm_l * norm_r).max(1e-9);
        assert!(
            corr.abs() < 0.08,
            "stereo quadrature phase drifted: correlation={corr:+.4}"
        );
    }

    #[test]
    fn rhythmic_transient_lands_at_stretched_time_with_zero_latency() {
        // Place a sharp burst at source frame 22_050 (0.5 s).
        // Stretched at ratio = 0.5 (2x slower), it must land at host frame 44_100 (1.0 s).
        let len = 44_100;
        let mut src = vec![0.0_f32; len];
        for k in 0..64 {
            let env = (-(k as f32) / 16.0).exp();
            src[22_050 + k] = env * (2.0 * PI_F32 * 3000.0 * k as f32 / SR).sin();
        }
        let (out_l, _) = render_mapped(&src, &src, 0.5, 1.0, 66_150, false);
        let (peak_idx, peak_val) = out_l
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.abs().total_cmp(&b.1.abs()))
            .unwrap();
        assert!(peak_val.abs() > 0.25, "transient peak vanished: {peak_val}");
        let err_frames = (peak_idx as isize - 44_100).abs();
        assert!(
            err_frames < 256,
            "transient landed at {peak_idx}, expected ~44100 (err={err_frames} frames)"
        );
    }

    #[test]
    fn low_band_kick_transient_resists_pre_echo_under_stretch() {
        // Synthesize a punchy kick drum (150 Hz -> 55 Hz pitch drop + click) at 0.5 s.
        // At 0.75x tempo stretch it lands at frame 29_400. Pre-echo 15..50 ms before
        // onset must stay far below the kick peak (old 4096-pt low band had zero
        // transient handling and smeared kicks across ~45 ms!).
        let len = 44_100;
        let mut src = vec![0.0_f32; len];
        let onset = 22_050usize;
        let mut phase = 0.0_f64;
        for k in 0..4410 {
            let t = k as f64 / SR as f64;
            let f = 55.0 + 130.0 * (-t / 0.020).exp();
            phase += TAU * f / SR as f64;
            let env = (-t / 0.065).exp() as f32;
            let click = if k < 48 {
                (1.0 - k as f32 / 48.0) * 0.45
            } else {
                0.0
            };
            src[onset + k] = (phase.sin() as f32 * env * 0.85 + click).clamp(-1.0, 1.0);
        }

        let ratio = 0.75_f32;
        let expected_onset = (onset as f32 / ratio).round() as usize; // 29_400
        let (out_l, _) = render_mapped(&src, &src, ratio, 1.0, 44_100, false);

        // Peak punch near onset.
        let peak_punch = out_l[expected_onset - 512..expected_onset + 1024]
            .iter()
            .fold(0.0_f32, |acc, &x| acc.max(x.abs()));
        // Pre-echo energy 15..50 ms BEFORE onset.
        let pre_start = expected_onset - 2205;
        let pre_end = expected_onset - 660;
        let pre_rms = (out_l[pre_start..pre_end].iter().map(|&x| x * x).sum::<f32>()
            / (pre_end - pre_start) as f32)
            .sqrt();

        assert!(
            peak_punch > 0.55,
            "kick transient lost punch: peak={peak_punch:.3}"
        );
        let pre_ratio_db = 20.0 * (pre_rms / peak_punch.max(1e-6)).log10();
        assert!(
            pre_ratio_db < -20.0,
            "excessive low-band kick pre-echo: {pre_ratio_db:+.1} dB (pre_rms={pre_rms:.4}, peak={peak_punch:.3})"
        );
    }

    #[test]
    fn broadband_noise_preserves_energy_and_avoids_metallic_tonality() {
        // Stationary broadband stereo noise (simulating cymbals / reverb / air).
        // Under stretch, energy must stay within ±1.5 dB (exact incoherent-COLA
        // compensation) AND spectral flatness must remain noise-like (not collapsed
        // into sinusoidal phase-vocoder whistling!).
        let len = 88_200;
        let mut src_l = vec![0.0_f32; len];
        let mut src_r = vec![0.0_f32; len];
        let mut rng = 0x1234_5678_u32;
        for i in 0..len {
            rng ^= rng << 13;
            rng ^= rng >> 17;
            rng ^= rng << 5;
            let n1 = (rng as f32 / u32::MAX as f32) * 2.0 - 1.0;
            rng ^= rng << 13;
            rng ^= rng >> 17;
            rng ^= rng << 5;
            let n2 = (rng as f32 / u32::MAX as f32) * 2.0 - 1.0;
            src_l[i] = 0.25 * n1;
            src_r[i] = 0.25 * (0.6 * n1 + 0.8 * n2);
        }

        let in_rms = (src_l[4096..32768].iter().map(|&x| x * x).sum::<f32>()
            / (32768 - 4096) as f32)
            .sqrt();

        for &ratio in &[0.85_f32, 1.15] {
            let (out_l, out_r) = render_mapped(&src_l, &src_r, ratio, 1.0, 36_864, true);
            let slice_l = &out_l[8192..32768];
            let slice_r = &out_r[8192..32768];
            let out_rms = (slice_l.iter().map(|&x| x * x).sum::<f32>() / slice_l.len() as f32).sqrt();
            let db = 20.0 * (out_rms / in_rms).log10();
            assert!(
                db.abs() < 1.8,
                "noise ratio={ratio}: energy drifted by {db:+.2} dB"
            );

            // Stereo correlation of noise (~0.60 in input) must stay preserved!
            let dot: f32 = slice_l.iter().zip(slice_r).map(|(l, r)| l * r).sum();
            let nl: f32 = slice_l.iter().map(|x| x * x).sum::<f32>().sqrt();
            let nr: f32 = slice_r.iter().map(|x| x * x).sum::<f32>().sqrt();
            let corr = dot / (nl * nr).max(1e-9);
            assert!(
                (corr - 0.6).abs() < 0.12,
                "noise ratio={ratio}: stereo width/correlation drifted to {corr:+.3} (expected ~0.60)"
            );
        }
    }

    #[test]
    fn complex_pro_preserves_vocal_formants_under_pitch_shift() {
        // Synthesize a vowel-like harmonic stack (f0 = 150 Hz) shaped by a strong
        // formant peak at F1 = 750 Hz and deep valley at 1200 Hz, then shift UP by
        // +5 semitones (pitch = 1.335). Without formant preservation, the formant
        // shifts up to ~1000 Hz; with Complex Pro (`formant_preserve = true`), the
        // energy ratio E(650..850 Hz) / E(950..1150 Hz) stays anchored at F1!
        let len = 88_200;
        let f0 = 150.0_f32;
        let mut src = vec![0.0_f32; len];
        for h in 1..=24 {
            let f = f0 * h as f32;
            let f1 = (-((f - 750.0) / 140.0).powi(2)).exp();
            let f2 = 0.6 * (-((f - 2300.0) / 220.0).powi(2)).exp();
            let amp = 0.03 + 0.35 * f1 + 0.25 * f2;
            for (i, slot) in src.iter_mut().enumerate() {
                *slot += amp * (2.0 * PI_F32 * f * i as f32 / SR).sin();
            }
        }
        let pitch = 2.0_f32.powf(5.0 / 12.0); // +5 semitones
        let (plain_l, _) = render_mapped_opts(&src, &src, 1.0, pitch, 32_768, true, false);
        let (pro_l, _) = render_mapped_opts(&src, &src, 1.0, pitch, 32_768, true, true);

        let plain_f1 = band_energy(&plain_l[8192..], SR, 650.0, 860.0);
        let plain_shifted = band_energy(&plain_l[8192..], SR, 930.0, 1180.0);
        let pro_f1 = band_energy(&pro_l[8192..], SR, 650.0, 860.0);
        let pro_shifted = band_energy(&pro_l[8192..], SR, 930.0, 1180.0);

        let plain_ratio = plain_f1 / plain_shifted.max(1e-6);
        let pro_ratio = pro_f1 / pro_shifted.max(1e-6);
        assert!(
            pro_ratio > plain_ratio * 1.8 && pro_ratio > 1.5,
            "Complex Pro should hold F1 at 750 Hz: pro_ratio={pro_ratio:.2}, plain_ratio={plain_ratio:.2}"
        );
    }

    #[test]
    fn sampler_mode_fades_out_cleanly_at_non_looping_end() {
        let len = 8_000;
        let src: Vec<f32> = (0..len)
            .map(|i| (2.0 * PI_F32 * 330.0 * i as f32 / SR).sin() * 0.5)
            .collect();
        let block = make_block(len, 0.5, 1.0, false, false);
        let read = |pos: f64| -> (f32, f32) {
            let idx = (pos.round() as isize).clamp(0, (len - 1) as isize) as usize;
            (src[idx], src[idx])
        };
        let mut engine = ComplexWarp::new();
        engine.reset(0.0, &block, &read);

        let mut finished_at = None;
        let mut max_step = 0.0_f32;
        let mut prev = 0.0_f32;
        for i in 0..20_000 {
            let out = engine.tick_sampler(&block, 1.0, 0.0, &read);
            if i > 100 {
                max_step = max_step.max((out.left - prev).abs());
            }
            prev = out.left;
            if out.finished {
                finished_at = Some(i);
                break;
            }
        }
        let end_frame = finished_at.expect("non-looping ComplexWarp must finish");
        // At 0.5x speed, 8000 source frames takes ~16000 host frames + 441 fade frames.
        assert!(
            (15_900..=16_600).contains(&end_frame),
            "unexpected finish frame: {end_frame}"
        );
        assert!(max_step < 0.15, "click detected near end: max_step={max_step}");
    }

    #[test]
    fn mismatched_sample_rates_preserve_exact_pitch() {
        for &(src_sr, host_sr) in &[(44_100.0_f32, 48_000.0_f32), (96_000.0, 44_100.0)] {
            let len = (src_sr as usize) * 2;
            let freq = 440.0_f32;
            let src: Vec<f32> = (0..len)
                .map(|i| (2.0 * PI_F32 * freq * i as f32 / src_sr).sin() * 0.7)
                .collect();
            let src_per_host = src_sr / host_sr;

            for &ratio in &[0.75_f32, 1.0, 1.4] {
                let block = ComplexBlock {
                    start: 0.0,
                    end: len as f64,
                    src_sample_rate: src_sr,
                    host_sample_rate: host_sr,
                    src_per_host,
                    target_ratio: ratio,
                    ratio_coeff: one_pole_coeff(host_sr, RATIO_SMOOTH_SECONDS),
                    pitch_ratio: 1.0,
                    region_loop: true,
                    formant_preserve: false,
                };
                let read = |pos: f64| -> (f32, f32) {
                    let p = pos.rem_euclid(len as f64);
                    let i0 = (p.floor() as usize) % len;
                    let i1 = (i0 + 1) % len;
                    let f = (p - p.floor()) as f32;
                    let v = src[i0] + (src[i1] - src[i0]) * f;
                    (v, v)
                };
                let step = f64::from(ratio) * f64::from(src_per_host);
                let mut engine = ComplexWarp::new();
                engine.reset_mapped(0.0, &block, &|d| d * step, &read);

                let out_frames = 32_768;
                let mut out_l = Vec::with_capacity(out_frames);
                for i in 0..out_frames {
                    let cur = i as f64 * step;
                    let out = engine.tick_mapped(&block, cur, &|d| cur + d * step, &read);
                    out_l.push(out.left);
                }
                let measured = dominant_hz(&out_l[4096..], host_sr);
                let cents = 1200.0 * (measured / freq).log2();
                assert!(
                    cents.abs() < 10.0,
                    "src={src_sr}Hz host={host_sr}Hz ratio={ratio}: expected {freq}Hz, got {measured:.2}Hz ({cents:+.1} cents)"
                );
            }
        }
    }

    /// A prime sliced one analysis frame at a time (eseq-my0n0) leaves the
    /// engine exactly where a one-shot reset does, and fits comfortably inside
    /// the 64-slice bridge budget.
    #[test]
    fn sliced_prime_matches_one_shot_reset() {
        let sr = 48_000.0_f32;
        let len = 96_000usize;
        let src: Vec<f32> = (0..len)
            .map(|i| {
                (2.0 * PI_F32 * 220.0 * i as f32 / sr).sin() * 0.5
                    + ((i * 7919) % 101) as f32 / 1000.0
            })
            .collect();
        let read = |pos: f64| -> (f32, f32) {
            let i = (pos.rem_euclid(len as f64) as usize) % len;
            (src[i], -src[i])
        };
        for &ratio in &[0.8_f32, 1.0, 2.5] {
            let block = ComplexBlock {
                start: 0.0,
                end: len as f64,
                src_sample_rate: sr,
                host_sample_rate: sr,
                src_per_host: 1.0,
                target_ratio: ratio,
                ratio_coeff: one_pole_coeff(sr, RATIO_SMOOTH_SECONDS),
                pitch_ratio: 1.0,
                region_loop: true,
                formant_preserve: false,
            };
            let step = f64::from(ratio);
            let start = 5_000.0;
            let at = |d: f64| start + d * step;
            let mut whole = ComplexWarp::new();
            whole.reset_mapped(start, &block, &at, &read);
            let mut sliced = ComplexWarp::new();
            sliced.begin_prime(start, &block);
            let mut slices = 0;
            while !sliced.prime_step(1, &block, &at, &read) {
                assert!(!sliced.is_primed(), "a pending prime is not primed");
                slices += 1;
                assert!(slices < 64, "prime exceeded 64-slice bridge budget at ratio {ratio}: {slices}");
            }
            assert!(slices > 4, "ratio {ratio}: a prime is many slices, got {slices}");
            for i in 0..8_192 {
                let cur = start + i as f64 * step;
                let a = whole.tick_mapped(&block, cur, &|d| cur + d * step, &read);
                let b = sliced.tick_mapped(&block, cur, &|d| cur + d * step, &read);
                assert_eq!(
                    (a.left.to_bits(), a.right.to_bits()),
                    (b.left.to_bits(), b.right.to_bits()),
                    "ratio {ratio} frame {i}"
                );
            }
        }
    }
}
