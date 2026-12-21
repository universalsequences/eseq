//! Complex-mode time stretch & pitch shift (Ableton "Complex" style) for
//! harmonic and polyphonic musical audio.
//!
//! Architecture: **Dual-Resolution Stereo-Phase-Coherent Phase Vocoder** with
//! zero-latency non-causal lookahead (since source PCM lives in memory):
//!
//! - **Low band (`N = 4096`, hop `256..=1024`)**: ~10.8 Hz bin spacing at
//!   44.1 kHz resolves bass fundamentals, tight low-mid chords, and pads
//!   without warbling or main-lobe beating.
//! - **High band (`N = 1024`, hop `64..=256`, locked 4:1 to low band)**:
//!   ~23 ms window / ~5.8 ms hop keeps piano hammers, acoustic plucks, vocal
//!   consonants, and upper-harmonic attacks crisp with minimal pre-echo.
//! - **Zero-phase raised-cosine crossover (`350 Hz .. 1050 Hz`) with 4:1
//!   phase anchoring**: every 4th high-band frame coincides with a low-band
//!   frame and anchors its crossover rotations to the low band's exact phase
//!   rotations, eliminating crossover comb-filtering and long-term drift.
//! - **Zero-phase windowing (`fftshift`) + valley-partitioned Identity Phase
//!   Locking**: eliminates hollow/phasiness artifacts while preserving exact
//!   local harmonic structure and handling vibrato/glides cleanly.
//! - **Stereo cross-spectral phase locking**: computes one shared rotation
//!   angle per peak from the stereo cross-spectrum
//!   `X_L * conj(X_L_prev) + X_R * conj(X_R_prev)` and rotates L and R by the
//!   exact same phasor, preserving inter-channel phase difference, stereo
//!   width, and mono compatibility.
//! - **Selective per-peak transient phase reset**: snaps newly emerging sharp
//!   upper-band attacks back to zero rotation for punchy transients without
//!   clicking sustained notes ringing underneath.
//! - **Adaptive synthesis hop + exact per-sample COLA normalization**: keeps
//!   analysis overlap >= 4x even on 2x–4x speedups and smooth live BPM sweeps.
//! - **Frequency-domain brickwall anti-aliasing + 4-point cubic Hermite output
//!   resampling**: supports simultaneous pitch shifting (`transpose` / `speed`)
//!   and time stretching without aliasing.
//! - **Zero audio-thread allocations**: all buffers are pre-allocated on
//!   construction; FFT plans are immutable and shared via `OnceLock`.

use std::f32::consts::PI as PI_F32;
use std::f64::consts::{PI, TAU};
use std::sync::{Arc, OnceLock};

use rustfft::num_complex::Complex32;
use rustfft::{Fft, FftPlanner};

pub use crate::instruments::beats_warp::{one_pole_coeff, RATIO_SMOOTH_SECONDS};

const N_LO: usize = 4096;
const HALF_LO: usize = N_LO / 2;
const BINS_LO: usize = HALF_LO + 1;

const N_HI: usize = 1024;
const HALF_HI: usize = N_HI / 2;
const BINS_HI: usize = HALF_HI + 1;

/// Exact 4:1 ratio between low-band and high-band window / hop sizes.
const BAND_RATIO: usize = N_LO / N_HI; // 4

const BASE_HOP_HI: usize = N_HI / 4; // 256
const MIN_HOP_HI: usize = N_HI / 16; // 64
const MAX_HOP_HI: usize = BASE_HOP_HI; // 256

/// Ring buffer capacity (power of 2, > 2 * N_LO).
const OLA_CAP: usize = 8192;
const OLA_MASK: usize = OLA_CAP - 1;

/// Smooth raised-cosine crossover band in Hz (source sample-rate coordinates).
const CROSSOVER_LO_HZ: f32 = 350.0;
const CROSSOVER_HI_HZ: f32 = 1050.0;

/// Short fade-out at non-looping region end (seconds).
const END_FADE_SECONDS: f32 = 0.010;

struct ComplexFftPlans {
    lo_fwd: Arc<dyn Fft<f32>>,
    lo_inv: Arc<dyn Fft<f32>>,
    hi_fwd: Arc<dyn Fft<f32>>,
    hi_inv: Arc<dyn Fft<f32>>,
    scratch_len: usize,
    win_lo: Box<[f32]>,
    win_hi: Box<[f32]>,
}

fn fft_plans() -> &'static ComplexFftPlans {
    static PLANS: OnceLock<ComplexFftPlans> = OnceLock::new();
    PLANS.get_or_init(|| {
        let mut planner = FftPlanner::<f32>::new();
        let lo_fwd = planner.plan_fft_forward(N_LO);
        let lo_inv = planner.plan_fft_inverse(N_LO);
        let hi_fwd = planner.plan_fft_forward(N_HI);
        let hi_inv = planner.plan_fft_inverse(N_HI);
        let scratch_len = lo_fwd
            .get_inplace_scratch_len()
            .max(lo_inv.get_inplace_scratch_len())
            .max(hi_fwd.get_inplace_scratch_len())
            .max(hi_inv.get_inplace_scratch_len());
        let win_lo = make_sqrt_hann(N_LO);
        let win_hi = make_sqrt_hann(N_HI);
        ComplexFftPlans {
            lo_fwd,
            lo_inv,
            hi_fwd,
            hi_inv,
            scratch_len,
            win_lo,
            win_hi,
        }
    })
}

/// Symmetric strictly-positive sqrt-Hann window (`sin(pi * (n + 0.5) / N)`).
/// `w_ana * w_syn = sin^2(...) = Hann`, which satisfies exact COLA for any
/// hop size dividing `N / 2` and smooth arbitrary-hop normalization via `ola_norm`.
fn make_sqrt_hann(n: usize) -> Box<[f32]> {
    let mut w = vec![0.0_f32; n];
    let inv = PI_F32 / n as f32;
    for (i, slot) in w.iter_mut().enumerate() {
        *slot = ((i as f32 + 0.5) * inv).sin();
    }
    w.into_boxed_slice()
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

/// Choose high-band synthesis hop (`64..=256`) so analysis hop `H_a <= N / 4`
/// up to 4x compression while maintaining 4x..16x synthesis overlap.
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

/// Per-band STFT state (pre-allocated once on construction).
struct BandState {
    n: usize,
    bins: usize,
    prev_l: Box<[Complex32]>,
    prev_r: Box<[Complex32]>,
    prev_power: Box<[f32]>,
    rot: Box<[f32]>,
    /// Reusable per-frame work buffers (zero RT allocation).
    cur_l: Box<[Complex32]>,
    cur_r: Box<[Complex32]>,
    cur_power: Box<[f32]>,
    new_rot: Box<[f32]>,
    peaks: Box<[usize]>,
    /// Crossover gain mask `[0..=N/2]`.
    mask: Box<[f32]>,
    /// Complement mask (used in high band to check crossover overlap).
    lo_overlap_mask: Box<[f32]>,
    /// Highest bin in `1..N/2` with nonzero crossover `mask` (skips the ~95%
    /// zeroed upper bins of the 4096-pt low band during phase propagation).
    active_hi: usize,
    /// Upper bound (inclusive, `< N/2`) for unpacking & peak picking so the
    /// last active peak still sees its neighboring spectral valley.
    peak_hi: usize,
    /// Overlap-add ring accumulators (`OLA_CAP`).
    ola_l: Box<[f32]>,
    ola_r: Box<[f32]>,
    ola_norm: Box<[f32]>,
    has_prev: bool,
    prev_ana_center: f64,
    prev_syn_center: i64,
    prev_hi_energy: f32,
}

impl BandState {
    fn new(n: usize) -> Self {
        let bins = n / 2 + 1;
        Self {
            n,
            bins,
            prev_l: vec![Complex32::new(0.0, 0.0); bins].into_boxed_slice(),
            prev_r: vec![Complex32::new(0.0, 0.0); bins].into_boxed_slice(),
            prev_power: vec![0.0; bins].into_boxed_slice(),
            rot: vec![0.0; bins].into_boxed_slice(),
            cur_l: vec![Complex32::new(0.0, 0.0); bins].into_boxed_slice(),
            cur_r: vec![Complex32::new(0.0, 0.0); bins].into_boxed_slice(),
            cur_power: vec![0.0; bins].into_boxed_slice(),
            new_rot: vec![0.0; bins].into_boxed_slice(),
            peaks: vec![0; bins].into_boxed_slice(),
            mask: vec![1.0; bins].into_boxed_slice(),
            lo_overlap_mask: vec![0.0; bins].into_boxed_slice(),
            active_hi: (n / 2).saturating_sub(1),
            peak_hi: (n / 2).saturating_sub(1),
            ola_l: vec![0.0; OLA_CAP].into_boxed_slice(),
            ola_r: vec![0.0; OLA_CAP].into_boxed_slice(),
            ola_norm: vec![0.0; OLA_CAP].into_boxed_slice(),
            has_prev: false,
            prev_ana_center: 0.0,
            prev_syn_center: 0,
            prev_hi_energy: 0.0,
        }
    }

    fn clear(&mut self) {
        self.prev_l.fill(Complex32::new(0.0, 0.0));
        self.prev_r.fill(Complex32::new(0.0, 0.0));
        self.prev_power.fill(0.0);
        self.rot.fill(0.0);
        self.ola_l.fill(0.0);
        self.ola_r.fill(0.0);
        self.ola_norm.fill(0.0);
        self.has_prev = false;
        self.prev_ana_center = 0.0;
        self.prev_syn_center = 0;
        self.prev_hi_energy = 0.0;
    }

    fn update_crossover_mask(&mut self, src_rate: f32, is_low_band: bool) {
        let sr = src_rate.max(1000.0);
        let bin_hz = sr / self.n as f32;
        let span = (CROSSOVER_HI_HZ - CROSSOVER_LO_HZ).max(1.0);
        let half = self.n / 2;
        let mut active_hi = 0usize;
        for k in 0..self.bins {
            let f = k as f32 * bin_hz;
            let hi_gain = if f <= CROSSOVER_LO_HZ {
                0.0
            } else if f >= CROSSOVER_HI_HZ {
                1.0
            } else {
                let t = (f - CROSSOVER_LO_HZ) / span;
                0.5 * (1.0 - (PI_F32 * t).cos())
            };
            let lo_gain = 1.0 - hi_gain;
            let g = if is_low_band { lo_gain } else { hi_gain };
            self.mask[k] = g;
            self.lo_overlap_mask[k] = lo_gain;
            if k >= 1 && k < half && g > 0.0 {
                active_hi = k;
            }
        }
        self.active_hi = active_hi;
        self.peak_hi = if active_hi == 0 {
            0
        } else {
            (active_hi + 16).min(half - 1)
        };
    }

    /// Analyze one stereo frame at `ana_center`, propagate valley-locked
    /// stereo-coherent phases, synthesize with band + anti-alias masks, and
    /// overlap-add centered at `syn_center`.
    #[allow(clippy::too_many_arguments)]
    fn process_frame(
        &mut self,
        ana_center: f64,
        syn_center: i64,
        min_syn_pos: i64,
        ana_hop: f64,
        syn_hop: f64,
        pitch_ratio: f32,
        src_rate: f32,
        is_high_band: bool,
        crossover_anchor: Option<&[f32]>,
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

        // 3. Unpack L and R spectra via Hermitian symmetry and compute stereo power.
        //    Only unpack through `unpack_end` (on the 4096-pt low band, ~95% of
        //    upper bins are zeroed by the crossover mask and never synthesized).
        let active_hi = self.active_hi;
        let peak_hi = self.peak_hi;
        let unpack_hi = if is_high_band {
            half - 1
        } else {
            (peak_hi + 1).min(half - 1)
        };
        let state_len = (unpack_hi + 2).min(self.bins);

        self.cur_l[0] = Complex32::new(buf[0].re, 0.0);
        self.cur_r[0] = Complex32::new(buf[0].im, 0.0);
        self.cur_power[0] = buf[0].re * buf[0].re + buf[0].im * buf[0].im;

        if is_high_band || self.mask[half] > 0.0 {
            self.cur_l[half] = Complex32::new(buf[half].re, 0.0);
            self.cur_r[half] = Complex32::new(buf[half].im, 0.0);
            self.cur_power[half] = buf[half].re * buf[half].re + buf[half].im * buf[half].im;
        } else {
            self.cur_l[half] = Complex32::new(0.0, 0.0);
            self.cur_r[half] = Complex32::new(0.0, 0.0);
            self.cur_power[half] = 0.0;
        }

        for k in 1..=unpack_hi {
            let a = buf[k];
            let b = buf[n - k].conj();
            let xl = Complex32::new(0.5 * (a.re + b.re), 0.5 * (a.im + b.im));
            let xr = Complex32::new(0.5 * (a.im - b.im), -0.5 * (a.re - b.re));
            self.cur_l[k] = xl;
            self.cur_r[k] = xr;
            self.cur_power[k] = xl.norm_sqr() + xr.norm_sqr();
        }
        if unpack_hi + 1 < half {
            self.cur_power[unpack_hi + 1] = 0.0;
        }

        // 4. Phase propagation with valley-partitioned Identity Phase Locking.
        if !self.has_prev {
            self.new_rot[..state_len].fill(0.0);
            if is_high_band {
                let k_trans = ((CROSSOVER_HI_HZ / src_rate.max(1000.0)) * n as f32)
                    .ceil()
                    .clamp(1.0, (half - 1) as f32) as usize;
                let mut e_hi = 0.0_f32;
                for k in k_trans..half {
                    e_hi += self.cur_power[k];
                }
                self.prev_hi_energy = e_hi;
            }
        } else {
            // High-band broadband transient detector (positive spectral flux above crossover).
            let mut broadband_transient = false;
            let k_trans = ((CROSSOVER_HI_HZ / src_rate.max(1000.0)) * n as f32)
                .ceil()
                .clamp(1.0, (half - 1) as f32) as usize;
            if is_high_band {
                let mut pos_flux = 0.0_f32;
                let mut total_mag = 0.0_f32;
                let mut e_hi = 0.0_f32;
                for k in k_trans..half {
                    let p = self.cur_power[k];
                    e_hi += p;
                    let m = p.sqrt();
                    let pm = self.prev_power[k].sqrt();
                    total_mag += m;
                    if m > pm {
                        pos_flux += m - pm;
                    }
                }
                broadband_transient = e_hi > 1e-7
                    && e_hi > 2.2 * self.prev_hi_energy
                    && pos_flux > 0.35 * total_mag;
                self.prev_hi_energy = e_hi;
            }

            // Pick local magnitude peaks in `1..=peak_hi`.
            let mut n_peaks = 0usize;
            for k in 1..=peak_hi {
                let p = self.cur_power[k];
                if p > 1e-14 && p > self.cur_power[k - 1] && p >= self.cur_power[k + 1] {
                    self.peaks[n_peaks] = k;
                    n_peaks += 1;
                }
            }

            if n_peaks == 0 {
                self.new_rot[..state_len].fill(0.0);
            } else {
                let unity = (syn_hop - ana_hop).abs() < 1e-4;
                let n_f64 = n as f64;
                let mut region_lo = 1usize;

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
                        peak_hi
                    };

                    // Selective per-peak transient / new-onset phase reset.
                    let prev_p = self.prev_power[kp];
                    let cur_p = self.cur_power[kp];
                    let reset_peak = (broadband_transient && kp >= k_trans && cur_p > 2.2 * prev_p)
                        || (prev_p < 1e-10 && cur_p > 16.0 * prev_p);

                    let mut peak_rot = if reset_peak {
                        0.0_f32
                    } else if unity {
                        self.rot[kp]
                    } else {
                        let delta_rot = if ana_hop.abs() >= 1.0 {
                            let cross = self.cur_l[kp] * self.prev_l[kp].conj()
                                + self.cur_r[kp] * self.prev_r[kp].conj();
                            if cross.norm_sqr() > 1e-24 {
                                let dphi_ana = (cross.im as f64).atan2(cross.re as f64);
                                let expected = TAU * (kp as f64) * ana_hop / n_f64;
                                let dev = princarg(dphi_ana - expected);
                                let omega = (expected + dev) / ana_hop;
                                let dphi_syn = omega * syn_hop;
                                princarg(dphi_syn - dphi_ana)
                            } else {
                                let omega = TAU * (kp as f64) / n_f64;
                                princarg(omega * (syn_hop - ana_hop))
                            }
                        } else {
                            let omega = TAU * (kp as f64) / n_f64;
                            princarg(omega * (syn_hop - ana_hop))
                        };
                        princarg(self.rot[kp] as f64 + delta_rot) as f32
                    };

                    // High-band crossover phase anchor on aligned 4:1 frames:
                    // keep low & high bands strictly in phase across 350..1050 Hz.
                    if let Some(lo_rot) = crossover_anchor {
                        let lo_w = self.lo_overlap_mask[kp];
                        if lo_w > 0.05 {
                            let lo_bin = (kp * BAND_RATIO).min(lo_rot.len() - 1);
                            let target = lo_rot[lo_bin];
                            if lo_w >= 0.25 {
                                peak_rot = target;
                            } else {
                                let diff = princarg(target as f64 - peak_rot as f64);
                                let alpha = (lo_w / 0.25) as f64;
                                peak_rot = princarg(peak_rot as f64 + diff * alpha) as f32;
                            }
                        }
                    }

                    for k in region_lo..=region_hi {
                        self.new_rot[k] = peak_rot;
                    }
                    region_lo = region_hi + 1;
                }
                self.new_rot[0] = 0.0;
                self.new_rot[half] = 0.0;
            }
        }

        // Persist analysis state & rotations for the next hop.
        self.prev_l[..state_len].copy_from_slice(&self.cur_l[..state_len]);
        self.prev_r[..state_len].copy_from_slice(&self.cur_r[..state_len]);
        self.prev_power[..state_len].copy_from_slice(&self.cur_power[..state_len]);
        self.rot[..state_len].copy_from_slice(&self.new_rot[..state_len]);
        self.has_prev = true;
        self.prev_ana_center = ana_center;
        self.prev_syn_center = syn_center;

        // 5. Apply shared stereo rotation + crossover mask + pitch-up anti-aliasing,
        //    then repack Y[k] = Y_L[k] + j*Y_R[k] with conjugate symmetry for one IFFT.
        let m0 = self.mask[0];
        buf[0] = Complex32::new(self.cur_l[0].re * m0, self.cur_r[0].re * m0);

        let mut last_rot = f32::NAN;
        let mut last_s = 0.0_f32;
        let mut last_c = 1.0_f32;
        for k in 1..=active_hi {
            let gain = self.mask[k] * anti_alias_gain(k, half, pitch_ratio);
            if gain <= 0.0 {
                buf[k] = Complex32::new(0.0, 0.0);
                buf[n - k] = Complex32::new(0.0, 0.0);
                continue;
            }
            let r = self.rot[k];
            if r != last_rot {
                let (s, c) = r.sin_cos();
                last_rot = r;
                last_s = s;
                last_c = c;
            }
            let rot = Complex32::new(last_c * gain, last_s * gain);
            let yl = self.cur_l[k] * rot;
            let yr = self.cur_r[k] * rot;
            buf[k] = Complex32::new(yl.re - yr.im, yl.im + yr.re);
            buf[n - k] = Complex32::new(yl.re + yr.im, -yl.im + yr.re);
        }
        if active_hi + 1 < half {
            buf[active_hi + 1..n - active_hi].fill(Complex32::new(0.0, 0.0));
        }

        let mh = self.mask[half] * anti_alias_gain(half, half, pitch_ratio);
        buf[half] = Complex32::new(self.cur_l[half].re * mh, self.cur_r[half].re * mh);

        // 6. Inverse complex FFT (both channels at once).
        inv.process_with_scratch(buf, fft_scratch);

        // 7. Un-fftshift, apply synthesis window + 1/N scale, overlap-add into band ring.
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

/// Dual-resolution stereo-coherent Complex warp engine.
///
/// Heap-own via `Box<ComplexWarp>` on audio tracks and sampler instances;
/// performs zero allocations in `reset`, `tick`, and `tick_mapped`.
pub struct ComplexWarp {
    lo: BandState,
    hi: BandState,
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
    /// Synthesis center of the next low-band frame to compute.
    next_lo_center: i64,
    /// Synthesis center of the next high-band frame to compute.
    next_hi_center: i64,
    /// High-band sub-hop index `0..BAND_RATIO` (`0` = aligned with low-band frame).
    sub_hop: usize,
    /// Latched hop sizes for the current 4-sub-hop low-band cycle.
    hop_hi: usize,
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
            lo: BandState::new(N_LO),
            hi: BandState::new(N_HI),
            out_l: vec![0.0; OLA_CAP].into_boxed_slice(),
            out_r: vec![0.0; OLA_CAP].into_boxed_slice(),
            fft_buf: vec![Complex32::new(0.0, 0.0); N_LO].into_boxed_slice(),
            fft_scratch: vec![Complex32::new(0.0, 0.0); plans.scratch_len].into_boxed_slice(),
            mask_src_rate: 0.0,
            read_pos: 0.0,
            finalized_until: 0,
            next_lo_center: 0,
            next_hi_center: 0,
            sub_hop: 0,
            hop_hi: BASE_HOP_HI,
            hop_lo: BASE_HOP_HI * BAND_RATIO,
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
            self.lo.update_crossover_mask(sr, true);
            self.hi.update_crossover_mask(sr, false);
            self.mask_src_rate = sr;
        }
    }

    /// Clear all synthesis state without allocating.
    pub fn clear(&mut self) {
        self.lo.clear();
        self.hi.clear();
        self.out_l.fill(0.0);
        self.out_r.fill(0.0);
        self.read_pos = 0.0;
        self.finalized_until = 0;
        self.next_lo_center = 0;
        self.next_hi_center = 0;
        self.sub_hop = 0;
        self.hop_hi = BASE_HOP_HI;
        self.hop_lo = BASE_HOP_HI * BAND_RATIO;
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
    /// is ~15 audio blocks of FFT work, too much for one callback when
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
        let hop_lo = hop_hi * BAND_RATIO;

        self.timeline = start_pos;
        self.ratio = ratio;
        self.hop_hi = hop_hi;
        self.hop_lo = hop_lo;
        self.read_pos = 0.0;
        self.primed = true;
        self.prime_pending = true;

        // First low-band center covering sample s = -1 (needed for 4-point Hermite at read_pos = 0).
        let k_lo = (HALF_LO + hop_lo - 1) / hop_lo;
        let first_lo = -(k_lo as i64) * hop_lo as i64;
        // Start high-band at a multiple of hop_lo covering s = -1 so sub_hop = 0 aligns 1:1 with lo.
        let k_hi_cycles = (HALF_HI + hop_lo - 1) / hop_lo;
        let first_hi = -(k_hi_cycles as i64) * hop_lo as i64;

        self.next_lo_center = first_lo;
        self.next_hi_center = first_hi;
        self.sub_hop = 0;
        self.finalized_until = -2;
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
        self.ensure_ready(2, max_frames, block, resample_step, stretch_speed, source_at_host_offset, read);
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
        let stretch_speed = (f64::from(ratio) * f64::from(block.src_per_host)) / f64::from(resample_step);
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

        let limit = max_frames.min(128);
        while self.finalized_until <= target_syn_pos && guard < limit {
            guard += 1;

            // Process whichever band needs to advance next, running low-band
            // first whenever `next_lo_center <= next_hi_center` so high-band
            // sub_hop == 0 always sees the freshly computed `lo.rot`!
            if self.next_lo_center <= self.next_hi_center {
                let syn_c = self.next_lo_center;
                let delta_host = (syn_c as f64 - self.read_pos) * inv_resample;
                let ana_c = source_at_host_offset(delta_host);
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
                self.lo.process_frame(
                    ana_c,
                    syn_c,
                    self.finalized_until,
                    ana_hop,
                    syn_hop,
                    resample_step,
                    block.src_sample_rate,
                    false,
                    None,
                    plans.lo_fwd.as_ref(),
                    plans.lo_inv.as_ref(),
                    &plans.win_lo,
                    &mut self.fft_buf,
                    &mut self.fft_scratch,
                    read,
                );
                self.next_lo_center += self.hop_lo as i64;
            } else {
                let syn_c = self.next_hi_center;
                let delta_host = (syn_c as f64 - self.read_pos) * inv_resample;
                let ana_c = source_at_host_offset(delta_host);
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
                let anchor = (self.sub_hop == 0 && self.lo.has_prev)
                    .then_some(self.lo.rot.as_ref());
                self.hi.process_frame(
                    ana_c,
                    syn_c,
                    self.finalized_until,
                    ana_hop,
                    syn_hop,
                    resample_step,
                    block.src_sample_rate,
                    true,
                    anchor,
                    plans.hi_fwd.as_ref(),
                    plans.hi_inv.as_ref(),
                    &plans.win_hi,
                    &mut self.fft_buf,
                    &mut self.fft_scratch,
                    read,
                );
                self.next_hi_center += self.hop_hi as i64;
                self.sub_hop += 1;
                if self.sub_hop >= BAND_RATIO {
                    self.sub_hop = 0;
                    // Adapt hop size cleanly at 4:1 cycle boundaries (next_lo_center == next_hi_center).
                    let next_hi = choose_hop_hi(stretch_speed);
                    self.hop_hi = next_hi;
                    self.hop_lo = next_hi * BAND_RATIO;
                }
            }

            // Every sample strictly before both next windows' left edges is complete.
            let complete_until = (self.next_lo_center - HALF_LO as i64)
                .min(self.next_hi_center - HALF_HI as i64);
            while self.finalized_until < complete_until {
                let idx = self.finalized_until.rem_euclid(OLA_CAP as i64) as usize;
                let lo_inv = if self.lo.ola_norm[idx] > 1e-6 {
                    1.0 / self.lo.ola_norm[idx]
                } else {
                    0.0
                };
                let hi_inv = if self.hi.ola_norm[idx] > 1e-6 {
                    1.0 / self.hi.ola_norm[idx]
                } else {
                    0.0
                };
                self.out_l[idx] = self.lo.ola_l[idx] * lo_inv + self.hi.ola_l[idx] * hi_inv;
                self.out_r[idx] = self.lo.ola_r[idx] * lo_inv + self.hi.ola_r[idx] * hi_inv;

                // Zero accumulators immediately on retirement so future writes start clean.
                self.lo.ola_l[idx] = 0.0;
                self.lo.ola_r[idx] = 0.0;
                self.lo.ola_norm[idx] = 0.0;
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
        self.ensure_ready(base + 2, 128, block, resample_step, stretch_speed, source_at_host_offset, read);

        let i0 = (base - 1).rem_euclid(OLA_CAP as i64) as usize;
        let i1 = base.rem_euclid(OLA_CAP as i64) as usize;
        let i2 = (base + 1).rem_euclid(OLA_CAP as i64) as usize;
        let i3 = (base + 2).rem_euclid(OLA_CAP as i64) as usize;

        let left = hermite(self.out_l[i0], self.out_l[i1], self.out_l[i2], self.out_l[i3], frac);
        let right = hermite(self.out_r[i0], self.out_r[i1], self.out_r[i2], self.out_r[i3], frac);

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
        let tl_step = f64::from(self.ratio) * f64::from(block.src_per_host) * f64::from(timeline_mul);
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
        self.ensure_ready(base + 2, 128, block, resample_step, stretch_speed, &source_at, &read_bounded);

        let i0 = (base - 1).rem_euclid(OLA_CAP as i64) as usize;
        let i1 = base.rem_euclid(OLA_CAP as i64) as usize;
        let i2 = (base + 1).rem_euclid(OLA_CAP as i64) as usize;
        let i3 = (base + 2).rem_euclid(OLA_CAP as i64) as usize;

        let mut left = hermite(self.out_l[i0], self.out_l[i1], self.out_l[i2], self.out_l[i3], frac);
        let mut right = hermite(self.out_r[i0], self.out_r[i1], self.out_r[i2], self.out_r[i3], frac);

        if self.ending {
            let t = 1.0 - (self.end_fade_remaining / self.end_fade_total).clamp(0.0, 1.0);
            let gain = 0.5 * (1.0 + (PI_F32 * t).cos());
            left *= gain;
            right *= gain;
            self.end_fade_remaining -= 1.0;
        } else {
            self.timeline += tl_step;
        }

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

    fn make_block(len: usize, ratio: f32, pitch: f32, region_loop: bool) -> ComplexBlock {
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
        }
    }

    fn render_mapped(
        src_l: &[f32],
        src_r: &[f32],
        ratio: f32,
        pitch: f32,
        out_frames: usize,
        region_loop: bool,
    ) -> (Vec<f32>, Vec<f32>) {
        let len = src_l.len();
        let block = make_block(len, ratio, pitch, region_loop);
        let read = |pos: f64| -> (f32, f32) {
            let p = if region_loop {
                pos.rem_euclid(len as f64)
            } else if pos < 0.0 || pos >= (len - 1) as f64 {
                return (0.0, 0.0);
            } else {
                pos
            };
            let i0 = p.floor() as usize;
            let i1 = if region_loop { (i0 + 1) % len } else { (i0 + 1).min(len - 1) };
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

    #[test]
    fn unity_ratio_is_transparent_and_zero_latency() {
        // Multi-harmonic musical chord spanning bass, crossover, and highs.
        let len = 44_100;
        let freqs = [110.0_f32, 220.0, 440.0, 660.0, 1320.0, 2640.0];
        let mut src_l = vec![0.0_f32; len];
        let mut src_r = vec![0.0_f32; len];
        for i in 0..len {
            let t = i as f32 / SR;
            let mut l = 0.0;
            let mut r = 0.0;
            for (fi, &f) in freqs.iter().enumerate() {
                let amp = 0.15;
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
    fn time_stretch_preserves_pitch_across_bass_crossover_and_treble() {
        let len = 88_200;
        for &freq in &[110.0_f32, 660.0_f32, 2200.0_f32] {
            let src: Vec<f32> = (0..len)
                .map(|i| (2.0 * PI_F32 * freq * i as f32 / SR).sin() * 0.7)
                .collect();
            for &ratio in &[0.5_f32, 0.75, 1.5, 2.0] {
                let (out_l, _) = render_mapped(&src, &src, ratio, 1.0, 32_768, true);
                let measured = dominant_hz(&out_l[4096..], SR);
                let cents = 1200.0 * (measured / freq).log2();
                assert!(
                    cents.abs() < 15.0,
                    "freq={freq}Hz ratio={ratio}: pitch drifted to {measured:.2}Hz ({cents:+.1} cents)"
                );
                // Verify stable amplitude (no crossover comb-filtering cancellation at 660 Hz!).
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

        // Quadrature signals have ~0 correlation and equal RMS; if stereo phase
        // drifted, correlation would swing wildly toward ±1.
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
        assert!(peak_val.abs() > 0.2, "transient peak vanished: {peak_val}");
        let err_frames = (peak_idx as isize - 44_100).abs();
        assert!(
            err_frames < 512,
            "transient landed at {peak_idx}, expected ~44100 (err={err_frames} frames)"
        );
    }

    #[test]
    fn sampler_mode_fades_out_cleanly_at_non_looping_end() {
        let len = 8_000;
        let src: Vec<f32> = (0..len)
            .map(|i| (2.0 * PI_F32 * 330.0 * i as f32 / SR).sin() * 0.5)
            .collect();
        let block = make_block(len, 0.5, 1.0, false);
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
        // 44.1 kHz source on 48 kHz host (classic CoreAudio mismatch: without
        // src_per_host in the output resample step, this shifts +1.47 semitones!)
        // and 96 kHz source on 44.1 kHz host.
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
    /// engine exactly where a one-shot reset does.
    #[test]
    fn sliced_prime_matches_one_shot_reset() {
        let sr = 48_000.0_f32;
        let len = 96_000usize;
        let src: Vec<f32> = (0..len)
            .map(|i| (2.0 * PI_F32 * 220.0 * i as f32 / sr).sin() * 0.5 + ((i * 7919) % 101) as f32 / 1000.0)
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
                assert!(slices < 128, "prime never finished at ratio {ratio}");
            }
            assert!(slices > 4, "ratio {ratio}: a prime is many slices, got {slices}");
            for i in 0..8_192 {
                let cur = start + i as f64 * step;
                let a = whole.tick_mapped(&block, cur, &|d| cur + d * step, &read);
                let b = sliced.tick_mapped(&block, cur, &|d| cur + d * step, &read);
                assert_eq!((a.left.to_bits(), a.right.to_bits()), (b.left.to_bits(), b.right.to_bits()), "ratio {ratio} frame {i}");
            }
        }
    }
}
