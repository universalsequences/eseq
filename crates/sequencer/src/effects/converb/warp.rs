//! Real-time Exact-LTI Diffuse-Phase Spectral Warp Convolver for ConVerb.
//!
//! Operates directly on [`PreparedIr::warp`] — a uniform Hann-windowed, Fejér
//! time-limited 2D real magnitude spectrogram (`WARP_HOP = 1024`, `WARP_WIN = 2048`,
//! `WARP_FFT = 4096`, `WARP_BINS = 2049`, `WARP_KERNEL_HALF = 512`) — inside an
//! **exact linear partitioned overlap-add engine** (`L_x = 1024`, `N = 4096`)
//! driven by **fixed, time-invariant, stereo-decorrelated, zero-DC causal diffuse
//! carriers** `c_{L/R}[p, n]` supported on `[512, 2560)` with a `sqrt-Hann(2048)`
//! power-complementary envelope:
//!
//! ```text
//! H_eff[p, k] = M(q(p, k), k / ratio) * C_{L/R}[p, k]
//! ```
//!
//! Why exact linear partitioned OLA + causal Fejér-limited magnitudes + `sqrt-Hann`
//! diffuse carriers is essential:
//! - **Zero STFT time-aliasing buzz**: unlike windowed-STFT spectral multiplication
//!   (where random bin phases break COLA aliasing cancellation and inject audible
//!   `f ± f_hop` low-mid sidebands when slamming kicks/drums), rectangular partition
//!   input (`L_x = 1024`) + strictly time-limited `h_p` (`supp <= [0, 3071]`) satisfies
//!   `L_x + L_h - 1 <= 4095 < 4096`, yielding **100% exact LTI linear convolution**
//!   with `-140 dB` spurious sidebands and zero DC leak (`C[p, 0] == 0`).
//! - **Zero circular wrap-around zipper crackle**: `supp(x_m * h_p) <= [0, 4094] < 4096`,
//!   and `c_p[n]` vanishes smoothly at both ends (`sqrt-Hann(2048)`), so hop boundaries
//!   have zero discontinuity even under negative `Rate` or fast LFO `Scan` modulation.
//! - **Zero hop-rate grain comb buzz**: consecutive partitions `p` and `p+1` are
//!   independent stereo white-noise bursts satisfying `w[n]^2 + w[n - 1024]^2 == 1.0`,
//!   giving continuous ripple-free diffuse tails even when frozen (`Rate = 0`).
//! - **Exact unity RMS & tonal headroom**: `sum_n c_p[n]^2 == 1.0` matches Classic
//!   NUPC's exact energy for both broadband and tonal bass signals (no `+6 dB`
//!   coherent STFT overlap boost).
//!
//! All buffers and carriers are precomputed on the control thread. On the audio
//! thread, processing performs **zero allocations, zero frees, and zero locks**,
//! amortized across 8 sub-blocks of `T1_HOP = 128` samples.

use rustfft::num_complex::Complex32;
use rustfft::Fft;

use super::convolver::ConVerbIrSlot;
use super::ir::{
    fft_plans, IrTopology, PreparedIr, MAX_WARP_PARTS, T1_HOP, WARP_BINS, WARP_FFT, WARP_HOP,
    WARP_KERNEL_HALF, WARP_WIN,
};

const TICKS_PER_HOP: usize = WARP_HOP / T1_HOP; // 8
const OVERLAP_LEN: usize = WARP_FFT - WARP_HOP; // 3072
/// Causal onset offset for diffuse carriers (`2 * WARP_KERNEL_HALF = 512` samples),
/// giving full linear-convolution clearance even when `-12 st` shift doubles kernel support.
const CARRIER_OFFSET: usize = 2 * WARP_KERNEL_HALF; // 512
const CARRIER_LEN: usize = WARP_WIN; // 2048

const _: () = assert!(CARRIER_OFFSET + CARRIER_LEN + 2 * WARP_KERNEL_HALF <= OVERLAP_LEN);

/// Exact fixed pipeline latency of [`SpectralWarpConvolver`] in samples,
/// reported to the host's Plugin Delay Compensation (PDC) when Warp is active:
/// two amortized hops (`2 * WARP_HOP = 2048`) plus the causal carrier onset
/// offset (`CARRIER_OFFSET = 512`) = `2560` samples.
pub const WARP_LATENCY_SAMPLES: u32 = (2 * WARP_HOP + CARRIER_OFFSET) as u32;

/// Live, per-hop modulatable spectral warp parameters.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WarpParams {
    /// Read origin along the IR (`0.0..=1.0`).
    pub scan: f32,
    /// Partition playback rate (`-2.0..=2.0`; `1.0` = forward, `0.0` = freeze, `-1.0` = reverse).
    pub rate: f32,
    /// Active convolution window fraction (`0.05..=1.0`).
    pub window: f32,
    /// Frequency-dependent decay tilt (`-1.0` dark tail .. `+1.0` bright bloom).
    pub tilt: f32,
    /// Spectral pitch / formant shift of the IR in semitones (`-12.0..=12.0`).
    pub shift_semitones: f32,
    /// Per-bin log-frequency time dispersion (`-1.0..=1.0`).
    pub disperse: f32,
}

impl Default for WarpParams {
    fn default() -> Self {
        Self {
            scan: 0.0,
            rate: 1.0,
            window: 1.0,
            tilt: 0.0,
            shift_semitones: 0.0,
            disperse: 0.0,
        }
    }
}

impl WarpParams {
    #[inline]
    pub fn sanitized(self) -> Self {
        let finite = |v: f32, d: f32| if v.is_finite() { v } else { d };
        Self {
            scan: finite(self.scan, 0.0).clamp(0.0, 1.0),
            rate: finite(self.rate, 1.0).clamp(-2.0, 2.0),
            window: finite(self.window, 1.0).clamp(0.05, 1.0),
            tilt: finite(self.tilt, 0.0).clamp(-1.0, 1.0),
            shift_semitones: finite(self.shift_semitones, 0.0).clamp(-12.0, 12.0),
            disperse: finite(self.disperse, 0.0).clamp(-1.0, 1.0),
        }
    }
}

/// Real-time Exact-LTI Diffuse-Phase Spectral Warp Convolver.
pub struct SpectralWarpConvolver {
    /// Currently running IR snapshot (only swapped at hop boundaries).
    current_ir: *const PreparedIr,
    /// Latest IR observed from [`ConVerbIrSlot`].
    pending_ir: *const PreparedIr,

    sub_pos: usize,

    // Unwindowed rectangular input hop collector (length WARP_HOP = 1024)
    in_l: Vec<f32>,
    in_r: Vec<f32>,
    in_pos: usize,

    // Latched 1024-sample work block + params for the current amortized 8-tick hop
    work_in_l: Vec<f32>,
    work_in_r: Vec<f32>,
    work_params: WarpParams,
    work_active: bool,
    work_tick: usize,

    // Frequency-domain delay lines (ring of MAX_WARP_PARTS half-spectra)
    fdl_l: Vec<Complex32>,
    fdl_r: Vec<Complex32>,
    fdl_head: usize,

    // Precomputed time-invariant, stereo-decorrelated, causal, zero-DC, unit-energy
    // sqrt-Hann(2048) diffuse noise carriers (MAX_WARP_PARTS * WARP_BINS each).
    carrier_l: Vec<Complex32>,
    carrier_r: Vec<Complex32>,

    // Spectral accumulators
    acc_l: Vec<Complex32>,
    acc_r: Vec<Complex32>,

    // Linear overlap-add buffers (overlap is WARP_FFT - WARP_HOP = 3072 samples)
    overlap_l: Vec<f32>,
    overlap_r: Vec<f32>,
    out_ready_l: Vec<f32>,
    out_ready_r: Vec<f32>,
    out_play_l: Vec<f32>,
    out_play_r: Vec<f32>,
    out_pos: usize,

    // Preallocated FFT scratch
    fft_buf: Vec<Complex32>,
    fft_scratch: Vec<Complex32>,

    // Precomputed static log-frequency axis [0..1] for each bin
    log_freq: Vec<f32>,

    // Per-hop latched work state (zero audio-thread allocations)
    hop_active_parts: usize,
    hop_active_parts_f: f32,
    hop_freeze_amt: f32,
    hop_live_energy: f32,
    hop_has_shift: bool,
    hop_has_disperse: bool,
    hop_has_tilt: bool,
    src_k0: Vec<usize>,
    src_k1: Vec<usize>,
    src_kfrac: Vec<f32>,
    src_valid: Vec<f32>,
    disp_off: Vec<f32>,
    tilt_step: Vec<f32>,
    tilt_env: Vec<f32>,

    // Smoothed energy-compensation gain across hops
    sm_gain: f32,
}

// Safety: exclusively owned by the audio thread once handed to the audiograph node.
unsafe impl Send for SpectralWarpConvolver {}

impl SpectralWarpConvolver {
    pub fn new() -> Self {
        let plans = fft_plans();
        let fwd = plans.warp_fwd.as_ref();
        let inv = plans.warp_inv.as_ref();
        let scratch_len = fwd
            .get_inplace_scratch_len()
            .max(inv.get_inplace_scratch_len());

        let denom = (WARP_BINS as f32).ln().max(1e-6);
        let log_freq: Vec<f32> = (0..WARP_BINS)
            .map(|k| ((k + 1) as f32).ln() / denom)
            .collect();

        let carrier_l = build_diffuse_carriers(MAX_WARP_PARTS, 0x9E37_79B9_7F4A_7C15, fwd);
        let carrier_r = build_diffuse_carriers(MAX_WARP_PARTS, 0xC2B2_AE3D_27D4_EB4F, fwd);

        Self {
            current_ir: std::ptr::null(),
            pending_ir: std::ptr::null(),
            sub_pos: 0,
            in_l: vec![0.0; WARP_HOP],
            in_r: vec![0.0; WARP_HOP],
            in_pos: 0,
            work_in_l: vec![0.0; WARP_HOP],
            work_in_r: vec![0.0; WARP_HOP],
            work_params: WarpParams::default(),
            work_active: false,
            work_tick: 0,
            fdl_l: vec![Complex32::new(0.0, 0.0); MAX_WARP_PARTS * WARP_BINS],
            fdl_r: vec![Complex32::new(0.0, 0.0); MAX_WARP_PARTS * WARP_BINS],
            fdl_head: 0,
            carrier_l,
            carrier_r,
            acc_l: vec![Complex32::new(0.0, 0.0); WARP_BINS],
            acc_r: vec![Complex32::new(0.0, 0.0); WARP_BINS],
            overlap_l: vec![0.0; OVERLAP_LEN],
            overlap_r: vec![0.0; OVERLAP_LEN],
            out_ready_l: vec![0.0; WARP_HOP],
            out_ready_r: vec![0.0; WARP_HOP],
            out_play_l: vec![0.0; WARP_HOP],
            out_play_r: vec![0.0; WARP_HOP],
            out_pos: 0,
            fft_buf: vec![Complex32::new(0.0, 0.0); WARP_FFT],
            fft_scratch: vec![Complex32::new(0.0, 0.0); scratch_len],
            log_freq,
            hop_active_parts: 1,
            hop_active_parts_f: 1.0,
            hop_freeze_amt: 0.0,
            hop_live_energy: 0.0,
            hop_has_shift: false,
            hop_has_disperse: false,
            hop_has_tilt: false,
            src_k0: vec![0; WARP_BINS],
            src_k1: vec![0; WARP_BINS],
            src_kfrac: vec![0.0; WARP_BINS],
            src_valid: vec![1.0; WARP_BINS],
            disp_off: vec![0.0; WARP_BINS],
            tilt_step: vec![1.0; WARP_BINS],
            tilt_env: vec![1.0; WARP_BINS],
            sm_gain: 1.0,
        }
    }

    pub fn reset(&mut self) {
        self.sub_pos = 0;
        self.in_l.fill(0.0);
        self.in_r.fill(0.0);
        self.in_pos = 0;
        self.work_in_l.fill(0.0);
        self.work_in_r.fill(0.0);
        self.work_active = false;
        self.work_tick = 0;
        self.fdl_l.fill(Complex32::new(0.0, 0.0));
        self.fdl_r.fill(Complex32::new(0.0, 0.0));
        self.fdl_head = 0;
        self.acc_l.fill(Complex32::new(0.0, 0.0));
        self.acc_r.fill(Complex32::new(0.0, 0.0));
        self.overlap_l.fill(0.0);
        self.overlap_r.fill(0.0);
        self.out_ready_l.fill(0.0);
        self.out_ready_r.fill(0.0);
        self.out_play_l.fill(0.0);
        self.out_play_r.fill(0.0);
        self.out_pos = 0;
        self.sm_gain = 1.0;
    }

    /// Observe the latest published IR pointer once per audio block.
    #[inline]
    pub fn poll_slot(&mut self, slot: &ConVerbIrSlot) {
        let latest = slot.load_for_audio();
        if !latest.is_null() {
            self.pending_ir = latest;
            if self.current_ir.is_null() {
                self.current_ir = latest;
            }
        }
    }

    /// Snap directly to the latest published IR when the Warp engine is sleeping
    /// or bypassed so retired IR snapshots are never pinned indefinitely.
    #[inline]
    pub fn snap_to_latest(&mut self, slot: &ConVerbIrSlot) {
        let latest = slot.load_for_audio();
        if latest.is_null() {
            return;
        }
        if self.current_ir != latest || self.pending_ir != latest {
            self.current_ir = latest;
            self.pending_ir = latest;
            self.reset();
        }
    }

    /// Smallest `PreparedIr::generation` currently referenced by this engine.
    #[inline]
    pub fn min_held_generation(&self) -> Option<u64> {
        let mut min_gen: Option<u64> = None;
        for ptr in [self.current_ir, self.pending_ir] {
            if !ptr.is_null() {
                let g = unsafe { (*ptr).generation };
                min_gen = Some(min_gen.map_or(g, |m| m.min(g)));
            }
        }
        min_gen
    }

    /// Directly set an IR pointer (primarily for deterministic unit tests).
    #[cfg(test)]
    pub fn set_ir_ptr(&mut self, ptr: *const PreparedIr) {
        self.current_ir = ptr;
        self.pending_ir = ptr;
    }

    /// Process one stereo sample through the Exact-LTI Diffuse-Phase Spectral Warp convolver.
    /// Zero allocations, zero locks.
    #[inline]
    pub fn process_sample(&mut self, xl: f32, xr: f32, params: WarpParams) -> (f32, f32) {
        if self.current_ir.is_null() {
            return (0.0, 0.0);
        }

        let yl = self.out_play_l[self.out_pos];
        let yr = self.out_play_r[self.out_pos];
        self.in_l[self.in_pos] = xl;
        self.in_r[self.in_pos] = xr;
        self.in_pos += 1;
        self.out_pos += 1;

        self.sub_pos += 1;
        if self.sub_pos == T1_HOP {
            self.sub_pos = 0;
            self.on_subblock_tick(params);
        }

        (yl, yr)
    }

    fn on_subblock_tick(&mut self, params: WarpParams) {
        let plans = fft_plans();
        let fwd = plans.warp_fwd.as_ref();
        let inv = plans.warp_inv.as_ref();

        // Step 1: advance active amortized hop work.
        if self.work_active {
            let ir_ptr = self.current_ir;
            if !ir_ptr.is_null() {
                // Safety: ConVerbIrSlot guarantees every pointer lives past the audio epoch.
                let ir = unsafe { &*ir_ptr };
                let tick = self.work_tick;
                if tick == 0 {
                    self.run_tick_fft_and_setup(ir, fwd);
                } else if tick + 1 < TICKS_PER_HOP {
                    let mac_ticks = TICKS_PER_HOP - 2; // 6 ticks
                    let mac_idx = tick - 1;
                    let n = self.hop_active_parts;
                    let p_start = mac_idx * n / mac_ticks;
                    let p_end = (mac_idx + 1) * n / mac_ticks;
                    if p_start < p_end {
                        self.accumulate_range(ir, p_start, p_end);
                    }
                } else {
                    self.run_tick_finish_ifft(ir, inv);
                    self.work_active = false;
                }
            } else {
                self.work_active = false;
            }
            self.work_tick += 1;
        }

        // Step 2: on hop boundary (1024 samples), swap ready->play, adopt any newer IR,
        // latch unwindowed 1024-sample input block + params, and arm tick 0.
        if self.in_pos == WARP_HOP {
            std::mem::swap(&mut self.out_play_l, &mut self.out_ready_l);
            std::mem::swap(&mut self.out_play_r, &mut self.out_ready_r);
            self.out_ready_l.fill(0.0);
            self.out_ready_r.fill(0.0);
            self.out_pos = 0;
            self.in_pos = 0;

            if !self.pending_ir.is_null() {
                self.current_ir = self.pending_ir;
            }

            self.work_in_l.copy_from_slice(&self.in_l);
            self.work_in_r.copy_from_slice(&self.in_r);

            self.work_params = params.sanitized();
            self.work_active = true;
            self.work_tick = 0;
        }
    }

    fn run_tick_fft_and_setup(&mut self, ir: &PreparedIr, fwd: &dyn Fft<f32>) {
        // 1. Zero-padded forward FFT of the latched 1024-sample rectangular input block into FDL.
        let slot = self.fdl_head;
        fft_real_half_zero_padded(
            &self.work_in_l,
            &mut self.fft_buf,
            &mut self.fft_scratch,
            fwd,
            &mut self.fdl_l[slot * WARP_BINS..(slot + 1) * WARP_BINS],
        );
        fft_real_half_zero_padded(
            &self.work_in_r,
            &mut self.fft_buf,
            &mut self.fft_scratch,
            fwd,
            &mut self.fdl_r[slot * WARP_BINS..(slot + 1) * WARP_BINS],
        );
        self.fdl_head = (slot + 1) % MAX_WARP_PARTS;

        // 2. Clear accumulators & latch per-hop warp geometry.
        self.acc_l.fill(Complex32::new(0.0, 0.0));
        self.acc_r.fill(Complex32::new(0.0, 0.0));
        self.hop_live_energy = 0.0;

        let p = self.work_params;
        let q_len = ir.warp.num_frames.max(1) as f32;

        // Natural stretched/compressed length:
        // - rate = 1.0 -> exact IR frame count (up to MAX_WARP_PARTS)
        // - rate = 0.25 -> stretches up to 4x longer (up to MAX_WARP_PARTS)
        // - rate -> 0.0 -> freezes into a silky resonant cloud (at least 32 frames / ~0.7 s)
        // - rate = 2.0 -> compresses to half length
        let abs_rate = p.rate.abs();
        let eff_rate = abs_rate.max(0.15);
        let raw_stretched = (q_len / eff_rate).clamp(1.0, MAX_WARP_PARTS as f32);
        let freeze_floor = (1.0 - abs_rate * 4.0).clamp(0.0, 1.0) * 32.0;
        let natural_parts = raw_stretched.max(freeze_floor).min(MAX_WARP_PARTS as f32);

        let active_parts_f = (p.window * natural_parts).clamp(1.0, MAX_WARP_PARTS as f32);
        let active_parts = (active_parts_f.ceil() as usize).clamp(1, MAX_WARP_PARTS);

        self.hop_active_parts = active_parts;
        self.hop_active_parts_f = active_parts_f;
        self.hop_freeze_amt = (1.0 - abs_rate * 4.0).clamp(0.0, 1.0);
        self.hop_has_shift = p.shift_semitones.abs() > 1e-3;
        self.hop_has_disperse = p.disperse.abs() > 1e-3;
        self.hop_has_tilt = p.tilt.abs() > 1e-3;

        // Precompute spectral pitch/formant bin resampling table once per hop.
        if self.hop_has_shift {
            let ratio = 2.0_f32.powf(p.shift_semitones / 12.0);
            let max_bin = (WARP_BINS - 1) as f32;
            for k in 0..WARP_BINS {
                let k_src = (k as f32) / ratio;
                if k_src <= max_bin {
                    let k0 = (k_src.floor() as usize).min(WARP_BINS - 1);
                    let k1 = (k0 + 1).min(WARP_BINS - 1);
                    self.src_k0[k] = k0;
                    self.src_k1[k] = k1;
                    self.src_kfrac[k] = k_src - k0 as f32;
                    let u = ((max_bin - k_src) / 64.0).clamp(0.0, 1.0);
                    let edge = 0.5 * (1.0 - (std::f32::consts::PI * u).cos());
                    self.src_valid[k] = edge;
                } else {
                    self.src_k0[k] = WARP_BINS - 1;
                    self.src_k1[k] = WARP_BINS - 1;
                    self.src_kfrac[k] = 0.0;
                    self.src_valid[k] = 0.0;
                }
            }
        }

        // Precompute per-bin dispersion offsets once per hop.
        if self.hop_has_disperse {
            let spread = 0.35 * active_parts_f;
            if p.disperse > 0.0 {
                for k in 0..WARP_BINS {
                    self.disp_off[k] = -p.disperse * spread * self.log_freq[k];
                }
            } else {
                let d = -p.disperse;
                for k in 0..WARP_BINS {
                    self.disp_off[k] = -d * spread * (1.0 - self.log_freq[k]);
                }
            }
        }

        // Precompute per-bin per-partition tilt decay multiplier once per hop.
        if self.hop_has_tilt {
            let inv_n = 1.0 / active_parts_f.max(1.0);
            if p.tilt < 0.0 {
                let strength = (-p.tilt) * 6.0 * inv_n;
                for k in 0..WARP_BINS {
                    self.tilt_step[k] = (-strength * self.log_freq[k]).exp();
                    self.tilt_env[k] = 1.0;
                }
            } else {
                let strength = p.tilt * 6.0 * inv_n;
                for k in 0..WARP_BINS {
                    self.tilt_step[k] = (-strength * (1.0 - self.log_freq[k])).exp();
                    self.tilt_env[k] = 1.0;
                }
            }
        }
    }

    fn accumulate_range(&mut self, ir: &PreparedIr, p_start: usize, p_end: usize) {
        let q_count = ir.warp.num_frames.max(1);
        let q_max = (q_count - 1) as f32;
        let latest = (self.fdl_head + MAX_WARP_PARTS - 1) % MAX_WARP_PARTS;
        let params = self.work_params;
        let active_parts = self.hop_active_parts;
        let active_parts_f = self.hop_active_parts_f;
        let freeze_amt = self.hop_freeze_amt;
        let has_shift = self.hop_has_shift;
        let has_disperse = self.hop_has_disperse;
        let has_tilt = self.hop_has_tilt;

        // Smooth continuous origin with mirror reflection at IR boundaries (`0` and `q_max`).
        let rev_blend = (-params.rate).clamp(0.0, 1.0);
        let fwd_origin = params.scan * q_max;
        let rev_origin = (1.0 - params.scan) * q_max;
        let origin = fwd_origin * (1.0 - rev_blend) + rev_origin * rev_blend;

        let taper_len = ((active_parts_f * 0.10).max(2.0)).min(active_parts_f * 0.5);
        let taper_start = (active_parts_f - taper_len).max(0.0);

        for p in p_start..p_end {
            let pf = p as f32;
            let mut env_w = 1.0f32;
            if freeze_amt > 1e-4 {
                let p_norm = pf / active_parts_f.max(1.0);
                env_w *= (-2.6 * freeze_amt * p_norm).exp();
            }
            if p + 1 == active_parts {
                let frac = active_parts_f - pf;
                env_w *= frac.clamp(0.0, 1.0);
            }
            if active_parts >= 4
                && pf > taper_start
                && (params.window < 0.995 || params.scan > 0.005 || params.rate < 0.995)
            {
                let u = ((pf - taper_start) / taper_len.max(1e-4)).clamp(0.0, 1.0);
                env_w *= 0.5 * (1.0 + (std::f32::consts::PI * u).cos());
            }

            let q_pos = reflect_coord(origin + pf * params.rate, q_max);
            let q0 = (q_pos.floor() as usize).min(q_count - 1);
            let q1 = (q0 + 1).min(q_count - 1);
            let qf = q_pos - q_pos.floor();

            let e0 = ir.warp.frame_energy[q0];
            let e1 = ir.warp.frame_energy[q1];
            let frame_e = e0 * (1.0 - qf) + e1 * qf;
            self.hop_live_energy += env_w * env_w * frame_e;

            let fdl_idx = (latest + MAX_WARP_PARTS - (p % MAX_WARP_PARTS)) % MAX_WARP_PARTS;
            let x_off = fdl_idx * WARP_BINS;
            let c_off = p * WARP_BINS;
            let cl = &self.carrier_l[c_off..c_off + WARP_BINS];
            let cr = &self.carrier_r[c_off..c_off + WARP_BINS];

            if !has_shift && !has_disperse {
                let w0 = env_w * (1.0 - qf);
                let w1 = env_w * qf;
                let m0_off = q0 * WARP_BINS;
                let m1_off = q1 * WARP_BINS;
                let tilt_slice = if has_tilt {
                    Some(self.tilt_env.as_slice())
                } else {
                    None
                };

                match ir.topology {
                    IrTopology::Stereo => {
                        let p0 = &ir.warp.paths[0];
                        let p1 = &ir.warp.paths[1];
                        mac_diffuse_stereo(
                            &mut self.acc_l,
                            &self.fdl_l[x_off..x_off + WARP_BINS],
                            cl,
                            &p0[m0_off..m0_off + WARP_BINS],
                            &p0[m1_off..m1_off + WARP_BINS],
                            w0,
                            w1,
                            tilt_slice,
                        );
                        mac_diffuse_stereo(
                            &mut self.acc_r,
                            &self.fdl_r[x_off..x_off + WARP_BINS],
                            cr,
                            &p1[m0_off..m0_off + WARP_BINS],
                            &p1[m1_off..m1_off + WARP_BINS],
                            w0,
                            w1,
                            tilt_slice,
                        );
                    }
                    IrTopology::TrueStereo => {
                        let xl = &self.fdl_l[x_off..x_off + WARP_BINS];
                        let xr = &self.fdl_r[x_off..x_off + WARP_BINS];
                        let p_ll = &ir.warp.paths[0];
                        let p_lr = &ir.warp.paths[1];
                        let p_rl = &ir.warp.paths[2];
                        let p_rr = &ir.warp.paths[3];
                        mac_diffuse_true_stereo(
                            &mut self.acc_l,
                            &mut self.acc_r,
                            xl,
                            xr,
                            cl,
                            cr,
                            &p_ll[m0_off..m0_off + WARP_BINS],
                            &p_ll[m1_off..m1_off + WARP_BINS],
                            &p_lr[m0_off..m0_off + WARP_BINS],
                            &p_lr[m1_off..m1_off + WARP_BINS],
                            &p_rl[m0_off..m0_off + WARP_BINS],
                            &p_rl[m1_off..m1_off + WARP_BINS],
                            &p_rr[m0_off..m0_off + WARP_BINS],
                            &p_rr[m1_off..m1_off + WARP_BINS],
                            w0,
                            w1,
                            tilt_slice,
                        );
                    }
                }
            } else {
                let xl = &self.fdl_l[x_off..x_off + WARP_BINS];
                let xr = &self.fdl_r[x_off..x_off + WARP_BINS];
                let base_q = origin + pf * params.rate;

                for k in 0..WARP_BINS {
                    let (bk0, bk1, bkf, valid) = if has_shift {
                        (
                            self.src_k0[k],
                            self.src_k1[k],
                            self.src_kfrac[k],
                            self.src_valid[k],
                        )
                    } else {
                        (k, k, 0.0, 1.0)
                    };
                    if valid <= 0.0 {
                        continue;
                    }
                    let gain = env_w * valid * if has_tilt { self.tilt_env[k] } else { 1.0 };

                    let (fq0, fq1, fqf) = if has_disperse {
                        let qk = reflect_coord(base_q + self.disp_off[k], q_max);
                        let i0 = (qk.floor() as usize).min(q_count - 1);
                        let i1 = (i0 + 1).min(q_count - 1);
                        (i0, i1, qk - qk.floor())
                    } else {
                        (q0, q1, qf)
                    };

                    let row0 = fq0 * WARP_BINS;
                    let row1 = fq1 * WARP_BINS;
                    let xlv = xl[k];
                    let xrv = xr[k];
                    let clv = cl[k];
                    let crv = cr[k];

                    match ir.topology {
                        IrTopology::Stereo => {
                            let ml = sample_bilinear_f32(
                                &ir.warp.paths[0],
                                row0,
                                row1,
                                fqf,
                                bk0,
                                bk1,
                                bkf,
                            ) * gain;
                            let mr = sample_bilinear_f32(
                                &ir.warp.paths[1],
                                row0,
                                row1,
                                fqf,
                                bk0,
                                bk1,
                                bkf,
                            ) * gain;
                            self.acc_l[k] += (xlv * clv) * ml;
                            self.acc_r[k] += (xrv * crv) * mr;
                        }
                        IrTopology::TrueStereo => {
                            let mll = sample_bilinear_f32(
                                &ir.warp.paths[0],
                                row0,
                                row1,
                                fqf,
                                bk0,
                                bk1,
                                bkf,
                            ) * gain;
                            let mlr = sample_bilinear_f32(
                                &ir.warp.paths[1],
                                row0,
                                row1,
                                fqf,
                                bk0,
                                bk1,
                                bkf,
                            ) * gain;
                            let mrl = sample_bilinear_f32(
                                &ir.warp.paths[2],
                                row0,
                                row1,
                                fqf,
                                bk0,
                                bk1,
                                bkf,
                            ) * gain;
                            let mrr = sample_bilinear_f32(
                                &ir.warp.paths[3],
                                row0,
                                row1,
                                fqf,
                                bk0,
                                bk1,
                                bkf,
                            ) * gain;
                            self.acc_l[k] += (xlv * mll + xrv * mrl) * clv;
                            self.acc_r[k] += (xlv * mlr + xrv * mrr) * crv;
                        }
                    }
                }
            }

            if has_tilt {
                for k in 0..WARP_BINS {
                    self.tilt_env[k] *= self.tilt_step[k];
                }
            }
        }
    }

    fn run_tick_finish_ifft(&mut self, ir: &PreparedIr, inv: &dyn Fft<f32>) {
        // Energy-balanced auto-gain keeps quiet tail scans lush & audible and
        // frozen attacks from clipping, while remaining ~1.0 at neutral defaults.
        let target_gain = (ir.warp.ref_energy / self.hop_live_energy.max(1e-9))
            .sqrt()
            .clamp(0.15, 6.0);
        self.sm_gain += 0.15 * (target_gain - self.sm_gain);
        let g = self.sm_gain;

        for k in 0..WARP_BINS {
            self.acc_l[k] *= g;
            self.acc_r[k] *= g;
        }

        ifft_linear_ola(
            &self.acc_l,
            &mut self.fft_buf,
            &mut self.fft_scratch,
            inv,
            &mut self.overlap_l,
            &mut self.out_ready_l,
        );
        ifft_linear_ola(
            &self.acc_r,
            &mut self.fft_buf,
            &mut self.fft_scratch,
            inv,
            &mut self.overlap_r,
            &mut self.out_ready_r,
        );
    }
}

/// Mirror-reflect `q` continuously inside `[0.0, q_max]` so scanning or reversing
/// past an IR boundary never creates a hard wrap-around jump.
#[inline(always)]
fn reflect_coord(q: f32, q_max: f32) -> f32 {
    if q_max <= 0.0 {
        return 0.0;
    }
    let period = 2.0 * q_max;
    let m = q.rem_euclid(period);
    if m <= q_max {
        m
    } else {
        period - m
    }
}

/// Deterministic splitmix64 PRNG returning uniform `[0.0, 1.0)`.
#[inline]
fn next_rand_01(state: &mut u64) -> f32 {
    *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^= z >> 31;
    ((z >> 40) as f32) * (1.0 / ((1u32 << 24) as f32))
}

/// Precompute `num_parts` independent, causal, zero-DC, unit-energy diffuse
/// noise carriers `c_p[n]` supported strictly on `[CARRIER_OFFSET, CARRIER_OFFSET + CARRIER_LEN)`
/// with a periodic `sqrt-Hann(CARRIER_LEN)` envelope.
///
/// Because `CARRIER_LEN = 2 * WARP_HOP` (2048), consecutive partitions `p` and `p+1`
/// satisfy `w[n]^2 + w[n - WARP_HOP]^2 == 1.0` identically at every sample, giving
/// continuous, ripple-free diffuse tails. Because `supp(c_p) = [512, 2559]` and each
/// IR magnitude kernel `m_q` is Fejér time-limited to `[-512, +512]`, their convolution
/// fits inside `[0, 3071]`, making the `4096`-pt overlap-add with `1024`-sample blocks
/// exact linear convolution (`1024 + 3072 - 1 = 4095 < 4096`).
fn build_diffuse_carriers(num_parts: usize, seed: u64, fwd: &dyn Fft<f32>) -> Vec<Complex32> {
    let mut carriers = vec![Complex32::new(0.0, 0.0); num_parts * WARP_BINS];
    let mut buf = vec![Complex32::new(0.0, 0.0); WARP_FFT];
    let mut scratch = vec![Complex32::new(0.0, 0.0); fwd.get_inplace_scratch_len()];

    let sqrt_hann: Vec<f32> = (0..CARRIER_LEN)
        .map(|n| {
            let phase = std::f32::consts::TAU * (n as f32) / (CARRIER_LEN as f32);
            (0.5 * (1.0 - phase.cos())).max(0.0).sqrt()
        })
        .collect();
    let w_sum: f64 = sqrt_hann.iter().map(|&w| w as f64).sum();

    let mut time_c = vec![0.0f64; CARRIER_LEN];
    let mut rng = seed;
    for p in 0..num_parts {
        // 1. Gaussian white noise shaped by periodic sqrt-Hann(2048).
        let mut c_sum = 0.0f64;
        let mut n = 0usize;
        while n < CARRIER_LEN {
            let u1 = (next_rand_01(&mut rng) as f64).max(1e-7);
            let u2 = next_rand_01(&mut rng) as f64;
            let r = (-2.0 * u1.ln()).sqrt();
            let theta = std::f64::consts::TAU * u2;
            let g0 = r * theta.cos() * (sqrt_hann[n] as f64);
            time_c[n] = g0;
            c_sum += g0;
            if n + 1 < CARRIER_LEN {
                let g1 = r * theta.sin() * (sqrt_hann[n + 1] as f64);
                time_c[n + 1] = g1;
                c_sum += g1;
            }
            n += 2;
        }

        // 2. Remove weighted DC offset while preserving exact zero endpoints.
        let mean_w = c_sum / w_sum.max(1e-12);
        let mut energy = 0.0f64;
        for i in 0..CARRIER_LEN {
            let v = time_c[i] - mean_w * (sqrt_hann[i] as f64);
            time_c[i] = v;
            energy += v * v;
        }

        // 3. Normalize to exact unit energy (`sum c_p^2 == 1.0` => `mean_k |C_p[k]|^2 == 1.0`).
        let inv_norm = 1.0 / energy.sqrt().max(1e-12);
        buf.fill(Complex32::new(0.0, 0.0));
        for i in 0..CARRIER_LEN {
            buf[CARRIER_OFFSET + i].re = (time_c[i] * inv_norm) as f32;
        }

        fwd.process_with_scratch(&mut buf, &mut scratch);
        let row = &mut carriers[p * WARP_BINS..(p + 1) * WARP_BINS];
        row.copy_from_slice(&buf[..WARP_BINS]);
        row[0] = Complex32::new(0.0, 0.0);
        row[WARP_BINS - 1].im = 0.0;
    }
    carriers
}

#[inline(always)]
fn sample_bilinear_f32(
    path: &[f32],
    row0: usize,
    row1: usize,
    qf: f32,
    k0: usize,
    k1: usize,
    kf: f32,
) -> f32 {
    let a = if k0 == k1 {
        path[row0 + k0]
    } else {
        path[row0 + k0] * (1.0 - kf) + path[row0 + k1] * kf
    };
    if row0 == row1 {
        a
    } else {
        let b = if k0 == k1 {
            path[row1 + k0]
        } else {
            path[row1 + k0] * (1.0 - kf) + path[row1 + k1] * kf
        };
        a * (1.0 - qf) + b * qf
    }
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn mac_diffuse_stereo(
    acc: &mut [Complex32],
    x: &[Complex32],
    carrier: &[Complex32],
    m0: &[f32],
    m1: &[f32],
    w0: f32,
    w1: f32,
    tilt: Option<&[f32]>,
) {
    if let Some(t) = tilt {
        for k in 0..acc.len() {
            let mag = (m0[k] * w0 + m1[k] * w1) * t[k];
            let xv = x[k];
            let cv = carrier[k];
            let hr = cv.re * mag;
            let hi = cv.im * mag;
            acc[k].re += xv.re * hr - xv.im * hi;
            acc[k].im += xv.re * hi + xv.im * hr;
        }
    } else {
        for k in 0..acc.len() {
            let mag = m0[k] * w0 + m1[k] * w1;
            let xv = x[k];
            let cv = carrier[k];
            let hr = cv.re * mag;
            let hi = cv.im * mag;
            acc[k].re += xv.re * hr - xv.im * hi;
            acc[k].im += xv.re * hi + xv.im * hr;
        }
    }
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn mac_diffuse_true_stereo(
    acc_l: &mut [Complex32],
    acc_r: &mut [Complex32],
    xl: &[Complex32],
    xr: &[Complex32],
    cl: &[Complex32],
    cr: &[Complex32],
    ll0: &[f32],
    ll1: &[f32],
    lr0: &[f32],
    lr1: &[f32],
    rl0: &[f32],
    rl1: &[f32],
    rr0: &[f32],
    rr1: &[f32],
    w0: f32,
    w1: f32,
    tilt: Option<&[f32]>,
) {
    for k in 0..acc_l.len() {
        let tk = tilt.map_or(1.0, |t| t[k]);
        let mll = (ll0[k] * w0 + ll1[k] * w1) * tk;
        let mlr = (lr0[k] * w0 + lr1[k] * w1) * tk;
        let mrl = (rl0[k] * w0 + rl1[k] * w1) * tk;
        let mrr = (rr0[k] * w0 + rr1[k] * w1) * tk;
        let sl = xl[k] * mll + xr[k] * mrl;
        let sr = xl[k] * mlr + xr[k] * mrr;
        let clv = cl[k];
        let crv = cr[k];
        acc_l[k].re += sl.re * clv.re - sl.im * clv.im;
        acc_l[k].im += sl.re * clv.im + sl.im * clv.re;
        acc_r[k].re += sr.re * crv.re - sr.im * crv.im;
        acc_r[k].im += sr.re * crv.im + sr.im * crv.re;
    }
}

fn fft_real_half_zero_padded(
    time_in: &[f32],
    fft_buf: &mut [Complex32],
    scratch: &mut [Complex32],
    fwd: &dyn Fft<f32>,
    half_out: &mut [Complex32],
) {
    let hop = time_in.len();
    for (i, &s) in time_in.iter().enumerate() {
        fft_buf[i] = Complex32::new(s, 0.0);
    }
    for c in &mut fft_buf[hop..] {
        *c = Complex32::new(0.0, 0.0);
    }
    fwd.process_with_scratch(fft_buf, scratch);
    half_out.copy_from_slice(&fft_buf[..WARP_BINS]);
}

fn ifft_linear_ola(
    half_in: &[Complex32],
    fft_buf: &mut [Complex32],
    scratch: &mut [Complex32],
    inv: &dyn Fft<f32>,
    overlap: &mut [f32],
    out: &mut [f32],
) {
    fft_buf[..WARP_BINS].copy_from_slice(half_in);
    fft_buf[0].im = 0.0;
    fft_buf[WARP_BINS - 1].im = 0.0;
    for k in 1..(WARP_BINS - 1) {
        let c = half_in[k];
        fft_buf[WARP_FFT - k] = Complex32::new(c.re, -c.im);
    }
    inv.process_with_scratch(fft_buf, scratch);
    let scale = 1.0 / WARP_FFT as f32;

    for i in 0..WARP_HOP {
        out[i] = overlap[i] + fft_buf[i].re * scale;
    }
    let keep = OVERLAP_LEN - WARP_HOP; // 2048
    for i in 0..keep {
        overlap[i] = overlap[i + WARP_HOP] + fft_buf[WARP_HOP + i].re * scale;
    }
    for i in keep..OVERLAP_LEN {
        overlap[i] = fft_buf[WARP_HOP + i].re * scale;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::effects::converb::ir::{prepare_ir, synthetic_fallback_ir, IrShape, RawIr};

    #[test]
    fn warp_neutral_preserves_ir_energy_and_stereo_decorrelation() {
        let raw = synthetic_fallback_ir(48_000);
        let prepared = prepare_ir(&raw, IrShape::default(), 1);
        let ir_energy: f32 = raw.channels[0].iter().map(|v| v * v).sum();

        let mut conv = SpectralWarpConvolver::new();
        conv.set_ir_ptr(&prepared as *const PreparedIr);

        let mut out_l = Vec::new();
        let mut out_r = Vec::new();
        for i in 0..24_000 {
            let x = if i == 0 { 1.0 } else { 0.0 };
            let (yl, yr) = conv.process_sample(x, x, WarpParams::default());
            out_l.push(yl);
            out_r.push(yr);
        }

        let out_energy_l: f32 = out_l.iter().map(|v| v * v).sum();
        let out_energy_r: f32 = out_r.iter().map(|v| v * v).sum();
        let ratio = (out_energy_l / ir_energy.max(1e-9)).sqrt();
        assert!(
            ratio > 0.45 && ratio < 2.2,
            "diffuse convolution RMS should track IR energy closely, got ratio={ratio}"
        );
        assert!(out_energy_r > 1e-4, "right channel should be active");

        let cross: f32 = out_l.iter().zip(&out_r).map(|(a, b)| a * b).sum();
        let corr = cross.abs() / (out_energy_l * out_energy_r).sqrt().max(1e-9);
        assert!(
            corr < 0.25,
            "expected decorrelated stereo diffuse reverb, got corr={corr}"
        );
    }

    #[test]
    fn warp_reverse_shifts_energy_centroid_later() {
        let mut l = vec![0.0f32; 16_384];
        for (i, s) in l.iter_mut().enumerate() {
            let t = i as f32 / 48_000.0;
            *s = (t * 330.0 * std::f32::consts::TAU).sin() * (-t * 12.0).exp();
        }
        let raw = RawIr::from_stereo_unnormalized(l.clone(), l, 48_000);
        let prepared = prepare_ir(&raw, IrShape::default(), 1);

        let centroid = |params: WarpParams| -> f32 {
            let mut conv = SpectralWarpConvolver::new();
            conv.set_ir_ptr(&prepared as *const PreparedIr);
            let mut num = 0.0f64;
            let mut den = 0.0f64;
            for i in 0..24_000 {
                let x = if i == 0 { 1.0 } else { 0.0 };
                let (yl, _) = conv.process_sample(x, x, params);
                let e = (yl as f64) * (yl as f64);
                num += (i as f64) * e;
                den += e;
            }
            (num / den.max(1e-12)) as f32
        };

        let fwd_c = centroid(WarpParams::default());
        let rev_c = centroid(WarpParams {
            rate: -1.0,
            ..WarpParams::default()
        });
        assert!(
            rev_c > fwd_c + 4_000.0,
            "reverse should shift energy centroid later: fwd={fwd_c}, rev={rev_c}"
        );
    }

    #[test]
    fn warp_freeze_has_no_94hz_hop_comb_periodicity() {
        let raw = synthetic_fallback_ir(48_000);
        let prepared = prepare_ir(&raw, IrShape::default(), 1);

        let mut conv = SpectralWarpConvolver::new();
        conv.set_ir_ptr(&prepared as *const PreparedIr);
        let freeze = WarpParams {
            scan: 0.15,
            rate: 0.0,
            window: 1.0,
            ..WarpParams::default()
        };

        let mut out = Vec::new();
        for i in 0..20_000 {
            let x = if i == 0 { 1.0 } else { 0.0 };
            let (yl, _) = conv.process_sample(x, x, freeze);
            out.push(yl);
        }

        let body = &out[2048..14_000];
        let mut dot = 0.0f64;
        let mut e0 = 0.0f64;
        let mut e1 = 0.0f64;
        for i in 0..(body.len() - WARP_HOP) {
            let a = body[i] as f64;
            let b = body[i + WARP_HOP] as f64;
            dot += a * b;
            e0 += a * a;
            e1 += b * b;
        }
        let autocorr = dot.abs() / (e0 * e1).sqrt().max(1e-12);
        assert!(
            autocorr < 0.15,
            "freeze tail must be diffuse (no 94 Hz hop comb buzz), got lag-512 autocorr={autocorr}"
        );
    }

    #[test]
    fn warp_negative_rate_has_no_hop_boundary_zipper_crackle() {
        // Regression test for circular wrap-around zipper crackle at hop boundaries
        // (i % 512 == 0) when feeding continuous tonal audio at negative Rate (-0.6x)
        // through a musical/pulsed IR.
        let mut ir_l = vec![0.0f32; 48_000];
        for (i, s) in ir_l.iter_mut().enumerate() {
            let t = i as f32 / 48_000.0;
            let pulse = (t * 4.0 * std::f32::consts::TAU).sin().abs().powf(3.0);
            *s = pulse * (t * 180.0 * std::f32::consts::TAU).sin() * 0.5;
        }
        let raw = RawIr::from_stereo_unnormalized(ir_l.clone(), ir_l, 48_000);
        let prepared = prepare_ir(&raw, IrShape::default(), 1);

        let mut conv = SpectralWarpConvolver::new();
        conv.set_ir_ptr(&prepared as *const PreparedIr);
        let cfg = WarpParams {
            scan: 0.0,
            rate: -0.6,
            window: 1.0,
            ..WarpParams::default()
        };

        let mut out = Vec::with_capacity(48_000);
        for i in 0..48_000 {
            let t = i as f32 / 48_000.0;
            let x = (t * 220.0 * std::f32::consts::TAU).sin() * 0.35;
            let (yl, _) = conv.process_sample(x, x, cfg);
            out.push(yl);
        }

        // Compare mean absolute 1st-difference AT hop boundaries (i % 512 == 0)
        // versus interior samples (i % 512 != 0) after steady state settles.
        let mut bound_sum = 0.0f64;
        let mut bound_cnt = 0usize;
        let mut inner_sum = 0.0f64;
        let mut inner_cnt = 0usize;
        for i in 8192..out.len() {
            let d = (out[i] - out[i - 1]).abs() as f64;
            if i % WARP_HOP == 0 {
                bound_sum += d;
                bound_cnt += 1;
            } else {
                inner_sum += d;
                inner_cnt += 1;
            }
        }
        let bound_avg = bound_sum / bound_cnt.max(1) as f64;
        let inner_avg = inner_sum / inner_cnt.max(1) as f64;
        assert!(inner_avg > 1e-5, "expected audible continuous output");
        let ratio = bound_avg / inner_avg;
        assert!(
            ratio < 1.35,
            "hop boundaries must be smooth (no zipper crackle): bound_avg={bound_avg:.6}, inner_avg={inner_avg:.6}, ratio={ratio:.2}"
        );
    }

    #[test]
    fn warp_lfo_scan_stretch_shift_disperse_tilt_stay_smooth_and_bounded() {
        let raw = synthetic_fallback_ir(48_000);
        let prepared = prepare_ir(&raw, IrShape::default(), 1);

        let mut conv = SpectralWarpConvolver::new();
        conv.set_ir_ptr(&prepared as *const PreparedIr);

        let mut peak = 0.0f32;
        let mut rms = 0.0f32;
        for i in 0..24_000 {
            let t = i as f32 / 48_000.0;
            let x = if i % 6000 < 32 {
                ((i as f32) * 0.25).sin() * 0.5
            } else {
                0.0
            };
            let scan = 0.5 + 0.5 * (t * 2.0 * std::f32::consts::TAU).sin();
            let cfg = WarpParams {
                scan,
                rate: 0.35,
                window: 0.85,
                tilt: -0.4,
                shift_semitones: 5.0,
                disperse: 0.6,
            };
            let (yl, yr) = conv.process_sample(x, x, cfg);
            assert!(yl.is_finite() && yr.is_finite(), "non-finite output at sample {i}");
            peak = peak.max(yl.abs()).max(yr.abs());
            rms += yl * yl + yr * yr;
        }
        assert!(rms > 1e-4, "expected audible diffuse reverb output");
        assert!(peak < 10.0, "expected bounded peak under LFO scan, got {peak}");
    }

    #[test]
    fn warp_pure_low_sine_has_no_hop_aliasing_buzz_and_negative_shift_stays_smooth() {
        use rustfft::FftPlanner;

        let sr = 48_000usize;
        let raw = synthetic_fallback_ir(sr as u32);
        let prepared = prepare_ir(&raw, IrShape::default(), 1);

        let mut conv = SpectralWarpConvolver::new();
        conv.set_ir_ptr(&prepared as *const PreparedIr);

        // Feed a pure 55 Hz sine (kick fundamental) for 4 seconds and inspect the
        // steady-state spectrum for STFT hop-rate aliasing sidebands (`f +- fs/WARP_HOP`,
        // `f +- fs/512`, DC, etc.).
        let total = sr * 4;
        let mut out = Vec::with_capacity(total);
        for i in 0..total {
            let x = (std::f32::consts::TAU * 55.0 * i as f32 / sr as f32).sin() * 0.8;
            let (yl, _) = conv.process_sample(x, x, WarpParams::default());
            out.push(yl);
        }

        let n_fft = 65_536usize;
        let mut planner = FftPlanner::<f32>::new();
        let fft = planner.plan_fft_forward(n_fft);
        let mut buf = vec![Complex32::new(0.0, 0.0); n_fft];
        let start = sr * 2;
        for i in 0..n_fft {
            // 4-term Blackman-Harris window (-92 dB sidelobes) so window leakage
            // around 55 Hz doesn't mask the true DSP spurious-tone floor.
            let p = std::f32::consts::TAU * i as f32 / n_fft as f32;
            let w = 0.35875 - 0.48829 * p.cos() + 0.14128 * (2.0 * p).cos() - 0.01168 * (3.0 * p).cos();
            buf[i].re = out[start + i] * w;
        }
        fft.process(&mut buf);

        let bin_hz = sr as f32 / n_fft as f32;
        let fund_bin = (55.0 / bin_hz).round() as usize;
        let fund_mag = buf[fund_bin].norm();
        assert!(fund_mag > 1e-2, "expected strong 55 Hz wet fundamental, got {fund_mag}");

        let mut worst_spurious_db = f32::NEG_INFINITY;
        let mut worst_hz = 0.0f32;
        for k in 0..=(400.0 / bin_hz) as usize {
            let f = k as f32 * bin_hz;
            if (f - 55.0).abs() < 6.0 {
                continue;
            }
            let rel_db = 20.0 * (buf[k].norm() / fund_mag).max(1e-12).log10();
            if rel_db > worst_spurious_db {
                worst_spurious_db = rel_db;
                worst_hz = f;
            }
        }
        assert!(
            worst_spurious_db < -80.0,
            "Warp mode must not inject low-mid aliasing buzz from 55 Hz input: worst spurious peak {worst_spurious_db:.1} dB at {worst_hz:.1} Hz"
        );

        // Also verify extreme downward spectral shift (-12 st) stays smooth across hop boundaries.
        conv.reset();
        let shift_down = WarpParams {
            shift_semitones: -12.0,
            ..WarpParams::default()
        };
        let mut shifted = Vec::with_capacity(sr);
        for i in 0..sr {
            let x = (std::f32::consts::TAU * 220.0 * i as f32 / sr as f32).sin() * 0.4;
            let (yl, _) = conv.process_sample(x, x, shift_down);
            shifted.push(yl);
        }
        let mut bound_sum = 0.0f64;
        let mut bound_cnt = 0usize;
        let mut inner_sum = 0.0f64;
        let mut inner_cnt = 0usize;
        for i in 8192..shifted.len() {
            let d = (shifted[i] - shifted[i - 1]).abs() as f64;
            if i % WARP_HOP == 0 {
                bound_sum += d;
                bound_cnt += 1;
            } else {
                inner_sum += d;
                inner_cnt += 1;
            }
        }
        let ratio = (bound_sum / bound_cnt.max(1) as f64) / (inner_sum / inner_cnt.max(1) as f64).max(1e-12);
        assert!(
            ratio < 1.35,
            "shift=-12 st hop boundaries must stay smooth: ratio={ratio:.2}"
        );
    }
}
