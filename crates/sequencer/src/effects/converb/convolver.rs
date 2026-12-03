//! Zero-latency 3-tier Non-Uniform Partitioned Convolver (NUPC) with clickless
//! dual-slot equal-power crossfading and lock-free host→audio IR swapping.
//!
//! ## Partition Schedule (contiguous, 0-sample overall latency)
//!
//! - **Tier 0 (Head FIR)**: `m in [0, 128)` — direct per-sample dot product against
//!   a 128-sample input ring buffer.
//! - **Tier 1 (`B1 = 128`, `N1 = 256` FFT)**: `m in [128, 2048)` — 15 partitions,
//!   computed at each 128-sample boundary and emitted during the next 128 samples.
//! - **Tier 2 (`B2 = 1024`, `N2 = 2048` FFT)**: `m in [2048, 8192)` — 6 partitions,
//!   amortized across 8 sub-blocks of 128 samples so no callback spikes.
//! - **Tier 3 (`B3 = 4096`, `N3 = 8192` FFT)**: `m in [8192, 20s)` — up to ~233
//!   partitions at 48 kHz (up to ~467 at 96 kHz), amortized across 32 sub-blocks of
//!   128 samples.
//!
//! ## Real-time & Memory Safety
//!
//! All scratch/FDL/overlap buffers inside [`ConvolverEngine`] are pre-allocated on
//! the control thread before the audio node starts (capacity sized for the host
//! sample rate's 20-second ceiling). On the audio thread, [`ConvolverCore::process_block`]
//! performs **zero allocations, zero frees, and zero locks**.
//!
//! When the user loads a new IR or drags `Size`/`Decay`/`Attack`, a coalescing
//! background worker builds a new [`PreparedIr`] and publishes it through
//! [`ConVerbIrSlot`]. The audio thread adopts it into the inactive slot of
//! [`DualConvolver`] and equal-power crossfades over ~30 ms. Retired `PreparedIr`
//! snapshots are reclaimed on the control thread after the audio thread advances
//! past the swap epoch.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicPtr, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

use rustfft::num_complex::Complex32;
use rustfft::Fft;

use super::ir::{
    fft_plans, ChannelPartitions, IrShape, IrTopology, PreparedIr, RawIr, HEAD_LEN,
    MAX_IR_SECONDS, T1_BINS, T1_FFT, T1_HOP, T1_MAX_PARTS, T2_BINS, T2_FFT, T2_HOP,
    T2_MAX_PARTS, T3_BINS, T3_FFT, T3_HOP, T3_START,
};

/// Crossfade duration when swapping to a new `PreparedIr` (~30 ms).
const XFADE_SECONDS: f32 = 0.030;

/// Frequency-domain delay line + preallocated scratch for one FFT tier.
struct TierEngine {
    hop: usize,
    fft_len: usize,
    bins: usize,
    /// Number of 128-sample ticks over which one hop's work is amortized.
    /// `1` = non-amortized (Tier 1); `8` = Tier 2; `32` = Tier 3.
    ticks_per_hop: usize,
    max_parts: usize,

    // Input accumulation (2 channels: L, R)
    in_l: Vec<f32>,
    in_r: Vec<f32>,
    in_pos: usize,

    // Latched work input for amortized tiers (ticks_per_hop > 1)
    work_in_l: Vec<f32>,
    work_in_r: Vec<f32>,
    work_active: bool,
    work_tick: usize,

    // Frequency-domain delay lines (ring of `max_parts` half-spectra)
    fdl_l: Vec<Complex32>,
    fdl_r: Vec<Complex32>,
    fdl_head: usize, // next slot to write

    // Spectral accumulators (L and R outputs)
    acc_l: Vec<Complex32>,
    acc_r: Vec<Complex32>,

    // Time-domain overlap-add buffers (each length `hop`)
    overlap_l: Vec<f32>,
    overlap_r: Vec<f32>,
    out_ready_l: Vec<f32>,
    out_ready_r: Vec<f32>,
    out_play_l: Vec<f32>,
    out_play_r: Vec<f32>,
    out_pos: usize,

    // Preallocated FFT working buffers (no audio-thread allocations)
    fft_buf: Vec<Complex32>,
    fft_scratch: Vec<Complex32>,
}

impl TierEngine {
    fn new(
        hop: usize,
        fft_len: usize,
        bins: usize,
        ticks_per_hop: usize,
        max_parts: usize,
        fwd: &dyn Fft<f32>,
        inv: &dyn Fft<f32>,
    ) -> Self {
        let scratch_len = fwd
            .get_inplace_scratch_len()
            .max(inv.get_inplace_scratch_len());
        let fdl_cap = max_parts.max(1);
        Self {
            hop,
            fft_len,
            bins,
            ticks_per_hop,
            max_parts: fdl_cap,
            in_l: vec![0.0; hop],
            in_r: vec![0.0; hop],
            in_pos: 0,
            work_in_l: vec![0.0; hop],
            work_in_r: vec![0.0; hop],
            work_active: false,
            work_tick: 0,
            fdl_l: vec![Complex32::new(0.0, 0.0); fdl_cap * bins],
            fdl_r: vec![Complex32::new(0.0, 0.0); fdl_cap * bins],
            fdl_head: 0,
            acc_l: vec![Complex32::new(0.0, 0.0); bins],
            acc_r: vec![Complex32::new(0.0, 0.0); bins],
            overlap_l: vec![0.0; hop],
            overlap_r: vec![0.0; hop],
            out_ready_l: vec![0.0; hop],
            out_ready_r: vec![0.0; hop],
            out_play_l: vec![0.0; hop],
            out_play_r: vec![0.0; hop],
            out_pos: 0,
            fft_buf: vec![Complex32::new(0.0, 0.0); fft_len],
            fft_scratch: vec![Complex32::new(0.0, 0.0); scratch_len],
        }
    }

    fn reset(&mut self) {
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
    }

    /// Push one stereo sample and read one stereo output sample for this tier.
    #[inline(always)]
    fn push_and_read(&mut self, xl: f32, xr: f32) -> (f32, f32) {
        let yl = self.out_play_l[self.out_pos];
        let yr = self.out_play_r[self.out_pos];
        self.in_l[self.in_pos] = xl;
        self.in_r[self.in_pos] = xr;
        self.in_pos += 1;
        self.out_pos += 1;
        (yl, yr)
    }

    /// Run a complete immediate (non-amortized) FFT + MAC + IFFT step (Tier 1).
    fn process_immediate(
        &mut self,
        ir: &PreparedIr,
        fwd: &dyn Fft<f32>,
        inv: &dyn Fft<f32>,
    ) {
        debug_assert_eq!(self.in_pos, self.hop);
        self.in_pos = 0;
        self.out_pos = 0;

        let n_parts = ir.max_t1_parts().min(self.max_parts);
        if n_parts == 0 {
            self.out_play_l.fill(0.0);
            self.out_play_r.fill(0.0);
            return;
        }

        // 1. Forward FFT L and R into FDL slot `fdl_head`.
        let slot = self.fdl_head;
        fft_real_half(
            &self.in_l,
            &mut self.fft_buf,
            &mut self.fft_scratch,
            fwd,
            &mut self.fdl_l[slot * self.bins..(slot + 1) * self.bins],
        );
        fft_real_half(
            &self.in_r,
            &mut self.fft_buf,
            &mut self.fft_scratch,
            fwd,
            &mut self.fdl_r[slot * self.bins..(slot + 1) * self.bins],
        );
        self.fdl_head = (slot + 1) % self.max_parts;

        // 2. Spectral MAC over active partitions.
        self.acc_l.fill(Complex32::new(0.0, 0.0));
        self.acc_r.fill(Complex32::new(0.0, 0.0));
        self.accumulate_range(ir, 0, n_parts, 1);

        // 3. Inverse FFT + overlap-add straight into `out_play`.
        ifft_half_ola(
            &self.acc_l,
            &mut self.fft_buf,
            &mut self.fft_scratch,
            inv,
            self.hop,
            &mut self.overlap_l,
            &mut self.out_play_l,
        );
        ifft_half_ola(
            &self.acc_r,
            &mut self.fft_buf,
            &mut self.fft_scratch,
            inv,
            self.hop,
            &mut self.overlap_r,
            &mut self.out_play_r,
        );
    }

    /// Called at every 128-sample tick for amortized tiers (Tier 2 and Tier 3).
    ///
    /// Order within a tick:
    /// 1. If a previous hop's amortized work is active, execute its current tick (`0..ticks_per_hop`).
    ///    On the final tick (`ticks_per_hop - 1`), `out_ready` is populated.
    /// 2. If `in_pos == hop` (i.e. we just finished collecting a full hop), swap `out_ready`
    ///    into `out_play` for the next hop, latch `in -> work_in`, and arm `work_tick = 0`.
    fn on_subblock_tick(
        &mut self,
        ir: &PreparedIr,
        tier_id: u8,
        fwd: &dyn Fft<f32>,
        inv: &dyn Fft<f32>,
    ) {
        let active_parts = match tier_id {
            2 => ir.max_t2_parts().min(self.max_parts),
            3 => ir.max_t3_parts().min(self.max_parts),
            _ => 0,
        };

        // Step 1: advance active amortized job by one tick.
        if self.work_active {
            let tick = self.work_tick;
            if active_parts == 0 {
                if tick + 1 == self.ticks_per_hop {
                    self.out_ready_l.fill(0.0);
                    self.out_ready_r.fill(0.0);
                    self.work_active = false;
                }
            } else if tick == 0 {
                // Tick 0: forward FFT of latched work_in into FDL, clear accumulators.
                let slot = self.fdl_head;
                fft_real_half(
                    &self.work_in_l,
                    &mut self.fft_buf,
                    &mut self.fft_scratch,
                    fwd,
                    &mut self.fdl_l[slot * self.bins..(slot + 1) * self.bins],
                );
                fft_real_half(
                    &self.work_in_r,
                    &mut self.fft_buf,
                    &mut self.fft_scratch,
                    fwd,
                    &mut self.fdl_r[slot * self.bins..(slot + 1) * self.bins],
                );
                self.fdl_head = (slot + 1) % self.max_parts;
                self.acc_l.fill(Complex32::new(0.0, 0.0));
                self.acc_r.fill(Complex32::new(0.0, 0.0));
            } else if tick + 1 < self.ticks_per_hop {
                // Middle ticks `1 .. ticks_per_hop - 1`: evenly split partition MACs.
                let mac_ticks = self.ticks_per_hop - 2;
                let mac_idx = tick - 1;
                let p_start = mac_idx * active_parts / mac_ticks;
                let p_end = (mac_idx + 1) * active_parts / mac_ticks;
                if p_start < p_end {
                    self.accumulate_range(ir, p_start, p_end, tier_id);
                }
            } else {
                // Final tick (`ticks_per_hop - 1`): inverse FFT + overlap-add into `out_ready`.
                ifft_half_ola(
                    &self.acc_l,
                    &mut self.fft_buf,
                    &mut self.fft_scratch,
                    inv,
                    self.hop,
                    &mut self.overlap_l,
                    &mut self.out_ready_l,
                );
                ifft_half_ola(
                    &self.acc_r,
                    &mut self.fft_buf,
                    &mut self.fft_scratch,
                    inv,
                    self.hop,
                    &mut self.overlap_r,
                    &mut self.out_ready_r,
                );
                self.work_active = false;
            }
            self.work_tick += 1;
        }

        // Step 2: on hop boundary, publish `out_ready -> out_play` and latch new `in -> work_in`.
        if self.in_pos == self.hop {
            std::mem::swap(&mut self.out_play_l, &mut self.out_ready_l);
            std::mem::swap(&mut self.out_play_r, &mut self.out_ready_r);
            self.out_ready_l.fill(0.0);
            self.out_ready_r.fill(0.0);
            self.out_pos = 0;

            self.work_in_l.copy_from_slice(&self.in_l);
            self.work_in_r.copy_from_slice(&self.in_r);
            self.in_pos = 0;
            self.work_active = true;
            self.work_tick = 0;
        }
    }

    fn accumulate_range(&mut self, ir: &PreparedIr, p_start: usize, p_end: usize, tier_id: u8) {
        let bins = self.bins;
        let max_parts = self.max_parts;
        // Most-recently-pushed FDL slot is `(fdl_head + max_parts - 1) % max_parts`.
        let latest = (self.fdl_head + max_parts - 1) % max_parts;

        fn get_tier(ch: &ChannelPartitions, tier_id: u8) -> (&[Complex32], usize) {
            match tier_id {
                1 => (&ch.t1, ch.t1_parts),
                2 => (&ch.t2, ch.t2_parts),
                _ => (&ch.t3, ch.t3_parts),
            }
        }

        match ir.topology {
            IrTopology::Stereo => {
                let (h_ll, n_ll) = get_tier(&ir.paths[0], tier_id);
                let (h_rr, n_rr) = get_tier(&ir.paths[1], tier_id);
                for p in p_start..p_end {
                    let fdl_idx = (latest + max_parts - (p % max_parts)) % max_parts;
                    let x_off = fdl_idx * bins;
                    let h_off = p * bins;
                    if p < n_ll {
                        mac_complex_slice(
                            &mut self.acc_l,
                            &self.fdl_l[x_off..x_off + bins],
                            &h_ll[h_off..h_off + bins],
                        );
                    }
                    if p < n_rr {
                        mac_complex_slice(
                            &mut self.acc_r,
                            &self.fdl_r[x_off..x_off + bins],
                            &h_rr[h_off..h_off + bins],
                        );
                    }
                }
            }
            IrTopology::TrueStereo => {
                let (h_ll, n_ll) = get_tier(&ir.paths[0], tier_id);
                let (h_lr, n_lr) = get_tier(&ir.paths[1], tier_id);
                let (h_rl, n_rl) = get_tier(&ir.paths[2], tier_id);
                let (h_rr, n_rr) = get_tier(&ir.paths[3], tier_id);
                for p in p_start..p_end {
                    let fdl_idx = (latest + max_parts - (p % max_parts)) % max_parts;
                    let x_off = fdl_idx * bins;
                    let h_off = p * bins;
                    let xl = &self.fdl_l[x_off..x_off + bins];
                    let xr = &self.fdl_r[x_off..x_off + bins];
                    if p < n_ll {
                        mac_complex_slice(&mut self.acc_l, xl, &h_ll[h_off..h_off + bins]);
                    }
                    if p < n_rl {
                        mac_complex_slice(&mut self.acc_l, xr, &h_rl[h_off..h_off + bins]);
                    }
                    if p < n_lr {
                        mac_complex_slice(&mut self.acc_r, xl, &h_lr[h_off..h_off + bins]);
                    }
                    if p < n_rr {
                        mac_complex_slice(&mut self.acc_r, xr, &h_rr[h_off..h_off + bins]);
                    }
                }
            }
        }
    }
}

#[inline(always)]
fn mac_complex_slice(acc: &mut [Complex32], x: &[Complex32], h: &[Complex32]) {
    for ((a, &xv), &hv) in acc.iter_mut().zip(x.iter()).zip(h.iter()) {
        a.re += xv.re * hv.re - xv.im * hv.im;
        a.im += xv.re * hv.im + xv.im * hv.re;
    }
}

fn fft_real_half(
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
    half_out.copy_from_slice(&fft_buf[..half_out.len()]);
}

fn ifft_half_ola(
    half_in: &[Complex32],
    fft_buf: &mut [Complex32],
    scratch: &mut [Complex32],
    inv: &dyn Fft<f32>,
    hop: usize,
    overlap: &mut [f32],
    out: &mut [f32],
) {
    let fft_len = fft_buf.len();
    let bins = half_in.len();
    // Reconstruct conjugate-symmetric full spectrum for real IFFT.
    fft_buf[..bins].copy_from_slice(half_in);
    fft_buf[0].im = 0.0;
    fft_buf[bins - 1].im = 0.0;
    for k in 1..(bins - 1) {
        let c = half_in[k];
        fft_buf[fft_len - k] = Complex32::new(c.re, -c.im);
    }
    inv.process_with_scratch(fft_buf, scratch);
    let scale = 1.0 / fft_len as f32;
    for i in 0..hop {
        out[i] = fft_buf[i].re * scale + overlap[i];
        overlap[i] = fft_buf[hop + i].re * scale;
    }
}

/// One complete zero-latency stereo/true-stereo 3-tier convolver instance.
pub struct ConvolverEngine {
    // Tier 0: direct FIR ring buffer (length HEAD_LEN = 128)
    head_hist_l: [f32; HEAD_LEN],
    head_hist_r: [f32; HEAD_LEN],
    head_pos: usize,

    // Sub-block counter (ticks every T1_HOP = 128 samples)
    sub_pos: usize,

    tier1: TierEngine,
    tier2: TierEngine,
    tier3: TierEngine,
}

impl ConvolverEngine {
    /// Allocate all runtime buffers up front for up to `MAX_IR_SECONDS` at `sample_rate`.
    pub fn new(sample_rate: u32) -> Self {
        let sr = sample_rate.max(1);
        let max_samples = ((MAX_IR_SECONDS as f64) * (sr as f64)).ceil() as usize;
        let max_t3_parts = max_samples
            .saturating_sub(T3_START)
            .div_ceil(T3_HOP)
            .max(1);
        let plans = fft_plans();
        Self {
            head_hist_l: [0.0; HEAD_LEN],
            head_hist_r: [0.0; HEAD_LEN],
            head_pos: 0,
            sub_pos: 0,
            tier1: TierEngine::new(
                T1_HOP,
                T1_FFT,
                T1_BINS,
                1,
                T1_MAX_PARTS,
                plans.t1_fwd.as_ref(),
                plans.t1_inv.as_ref(),
            ),
            tier2: TierEngine::new(
                T2_HOP,
                T2_FFT,
                T2_BINS,
                T2_HOP / T1_HOP,
                T2_MAX_PARTS,
                plans.t2_fwd.as_ref(),
                plans.t2_inv.as_ref(),
            ),
            tier3: TierEngine::new(
                T3_HOP,
                T3_FFT,
                T3_BINS,
                T3_HOP / T1_HOP,
                max_t3_parts,
                plans.t3_fwd.as_ref(),
                plans.t3_inv.as_ref(),
            ),
        }
    }

    pub fn reset(&mut self) {
        self.head_hist_l = [0.0; HEAD_LEN];
        self.head_hist_r = [0.0; HEAD_LEN];
        self.head_pos = 0;
        self.sub_pos = 0;
        self.tier1.reset();
        self.tier2.reset();
        self.tier3.reset();
    }

    /// Process one stereo sample against `ir`. Zero allocations, zero latency.
    #[inline]
    pub fn process_sample(&mut self, xl: f32, xr: f32, ir: &PreparedIr) -> (f32, f32) {
        // Tier 0: direct FIR head [0..128)
        let pos = self.head_pos;
        self.head_hist_l[pos] = xl;
        self.head_hist_r[pos] = xr;

        let (mut yl, mut yr) = self.eval_head(pos, ir);
        self.head_pos = (pos + 1) & (HEAD_LEN - 1);

        // Tiers 1, 2, 3: push input & read current sample's overlap-add output
        let (y1l, y1r) = self.tier1.push_and_read(xl, xr);
        let (y2l, y2r) = self.tier2.push_and_read(xl, xr);
        let (y3l, y3r) = self.tier3.push_and_read(xl, xr);
        yl += y1l + y2l + y3l;
        yr += y1r + y2r + y3r;

        self.sub_pos += 1;
        if self.sub_pos == T1_HOP {
            self.sub_pos = 0;
            let plans = fft_plans();
            self.tier1
                .process_immediate(ir, plans.t1_fwd.as_ref(), plans.t1_inv.as_ref());
            self.tier2.on_subblock_tick(
                ir,
                2,
                plans.t2_fwd.as_ref(),
                plans.t2_inv.as_ref(),
            );
            self.tier3.on_subblock_tick(
                ir,
                3,
                plans.t3_fwd.as_ref(),
                plans.t3_inv.as_ref(),
            );
        }

        (yl, yr)
    }

    #[inline(always)]
    fn eval_head(&self, write_pos: usize, ir: &PreparedIr) -> (f32, f32) {
        let mut yl = 0.0f32;
        let mut yr = 0.0f32;
        let mask = HEAD_LEN - 1;
        match ir.topology {
            IrTopology::Stereo => {
                let h_ll = &ir.paths[0].head;
                let h_rr = &ir.paths[1].head;
                for m in 0..HEAD_LEN {
                    let idx = (write_pos.wrapping_sub(m)) & mask;
                    yl += self.head_hist_l[idx] * h_ll[m];
                    yr += self.head_hist_r[idx] * h_rr[m];
                }
            }
            IrTopology::TrueStereo => {
                let h_ll = &ir.paths[0].head;
                let h_lr = &ir.paths[1].head;
                let h_rl = &ir.paths[2].head;
                let h_rr = &ir.paths[3].head;
                for m in 0..HEAD_LEN {
                    let idx = (write_pos.wrapping_sub(m)) & mask;
                    let sl = self.head_hist_l[idx];
                    let sr = self.head_hist_r[idx];
                    yl += sl * h_ll[m] + sr * h_rl[m];
                    yr += sl * h_lr[m] + sr * h_rr[m];
                }
            }
        }
        (yl, yr)
    }
}

/// Dual-slot equal-power crossfading convolver for click-free live IR/shape swaps.
///
/// The audio thread holds raw pointers into [`ConVerbIrSlot`]-published [`PreparedIr`]
/// snapshots; it never clones or drops an `Arc`.
pub struct DualConvolver {
    engines: [ConvolverEngine; 2],
    /// Raw pointer to the `PreparedIr` each engine slot is currently running.
    slot_ir: [*const PreparedIr; 2],
    active: usize,
    xfade_pos: usize,
    xfade_len: usize,
}

// Safety: DualConvolver is exclusively accessed by the audio thread once handed
// to the audiograph node (and initialized/reset on control thread before running).
unsafe impl Send for DualConvolver {}

impl DualConvolver {
    pub fn new(sample_rate: u32) -> Self {
        let xfade_len = ((sample_rate.max(1) as f32) * XFADE_SECONDS).round().max(16.0) as usize;
        Self {
            engines: [
                ConvolverEngine::new(sample_rate),
                ConvolverEngine::new(sample_rate),
            ],
            slot_ir: [std::ptr::null(), std::ptr::null()],
            active: 0,
            xfade_pos: xfade_len,
            xfade_len,
        }
    }

    pub fn reset(&mut self) {
        self.engines[0].reset();
        self.engines[1].reset();
        self.xfade_pos = self.xfade_len;
    }

    /// Check the lock-free slot once per block and trigger a crossfade if a newer
    /// `PreparedIr` has been published.
    #[inline]
    pub fn poll_slot(&mut self, slot: &ConVerbIrSlot) {
        let latest = slot.load_for_audio();
        if latest.is_null() {
            return;
        }
        let active_ptr = self.slot_ir[self.active];
        if active_ptr.is_null() {
            // First IR adoption: no crossfade needed.
            self.slot_ir[self.active] = latest;
            self.engines[self.active].reset();
            self.xfade_pos = self.xfade_len;
            return;
        }
        if latest != active_ptr {
            // Start crossfading into the other engine slot.
            // If a previous crossfade is still in progress, promote the incoming slot
            // only if we already passed halfway; otherwise replace the incoming slot
            // so the active audible stream stays continuous.
            let incoming = 1 - self.active;
            if self.xfade_pos < self.xfade_len && self.xfade_pos * 2 >= self.xfade_len {
                // Past midpoint: snap active to old incoming, reuse old active for latest.
                self.active = incoming;
                let next_incoming = 1 - self.active;
                self.engines[next_incoming].reset();
                self.slot_ir[next_incoming] = latest;
                self.xfade_pos = 0;
            } else if self.slot_ir[incoming] != latest {
                self.engines[incoming].reset();
                self.slot_ir[incoming] = latest;
                self.xfade_pos = 0;
            }
        }
    }

    /// Snap directly to the latest published IR without crossfading.
    /// Called only when the Classic convolver is silent/sleeping or bypassed
    /// (e.g. `tail_sleep`, `Algo` routing, or `Warp` fully engaged) so retired IRs
    /// are never pinned indefinitely by an idle slot.
    #[inline]
    pub fn snap_to_latest(&mut self, slot: &ConVerbIrSlot) {
        let latest = slot.load_for_audio();
        if latest.is_null() {
            return;
        }
        let inactive = 1 - self.active;
        if self.slot_ir[self.active] != latest || !self.slot_ir[inactive].is_null() {
            self.slot_ir[self.active] = latest;
            self.slot_ir[inactive] = std::ptr::null();
            self.xfade_pos = self.xfade_len;
            self.engines[0].reset();
            self.engines[1].reset();
        }
    }

    /// Smallest `PreparedIr::generation` currently referenced by either slot
    /// (used by [`ConVerbIrSlot`] for exact, provably safe epoch reclamation).
    #[inline]
    pub fn min_held_generation(&self) -> Option<u64> {
        let mut min_gen: Option<u64> = None;
        for &ptr in &self.slot_ir {
            if !ptr.is_null() {
                // Safety: `ConVerbIrSlot::reclaim` never drops any IR whose
                // generation >= `min_active_gen` reported by the audio thread.
                let g = unsafe { (*ptr).generation };
                min_gen = Some(min_gen.map_or(g, |m| m.min(g)));
            }
        }
        min_gen
    }

    /// Process one stereo sample through the active (and, during crossfade, incoming)
    /// convolver slot.
    #[inline]
    pub fn process_sample(&mut self, xl: f32, xr: f32) -> (f32, f32) {
        let active_ptr = self.slot_ir[self.active];
        if active_ptr.is_null() {
            return (0.0, 0.0);
        }
        // Safety: ConVerbIrSlot guarantees every pointer stays alive until after
        // the audio thread advances `audio_epoch` past the retirement epoch.
        let active_ir = unsafe { &*active_ptr };

        if self.xfade_pos >= self.xfade_len {
            return self.engines[self.active].process_sample(xl, xr, active_ir);
        }

        let incoming = 1 - self.active;
        let incoming_ptr = self.slot_ir[incoming];
        if incoming_ptr.is_null() {
            self.xfade_pos = self.xfade_len;
            return self.engines[self.active].process_sample(xl, xr, active_ir);
        }
        let incoming_ir = unsafe { &*incoming_ptr };

        let (al, ar) = self.engines[self.active].process_sample(xl, xr, active_ir);
        let (bl, br) = self.engines[incoming].process_sample(xl, xr, incoming_ir);

        let t = (self.xfade_pos as f32 + 1.0) / self.xfade_len as f32;
        let angle = t * std::f32::consts::FRAC_PI_2;
        let g_old = angle.cos();
        let g_new = angle.sin();

        self.xfade_pos += 1;
        if self.xfade_pos >= self.xfade_len {
            // Crossfade complete: incoming becomes active, old slot released.
            self.slot_ir[self.active] = std::ptr::null();
            self.active = incoming;
        }

        (al * g_old + bl * g_new, ar * g_old + br * g_new)
    }

    /// True if no IR is loaded yet.
    pub fn is_empty(&self) -> bool {
        self.slot_ir[self.active].is_null()
    }

    /// Active IR duration in seconds (used to size tail-sleep hold).
    pub fn active_ir_seconds(&self) -> f32 {
        let ptr = self.slot_ir[self.active];
        if ptr.is_null() {
            0.0
        } else {
            unsafe { (*ptr).active_seconds }
        }
    }
}

// ── Lock-free host → audio IR slot with epoch-based control-thread reclamation ──

struct RetiredIr {
    ir: Arc<PreparedIr>,
    retired_at_epoch: u64,
}

/// Lock-free bridge between the control/worker threads and a live ConVerb audio node.
///
/// The control/worker thread publishes a new `Arc<PreparedIr>` by swapping `current`
/// and pushing the previous `Arc` into `retired` tagged with `audio_epoch`. At the end
/// of every audio block, the audio thread reports the smallest `PreparedIr::generation`
/// still referenced by ANY live convolver slot (`min_active_gen`) and increments
/// `audio_epoch`. A retired IR is reclaimed **only** once:
/// 1. At least `RECLAIM_EPOCH_MARGIN` audio blocks have completed since retirement, AND
/// 2. Its generation is strictly less than `min_active_gen`.
///
/// This makes use-after-free impossible even if `tail_sleep`, `Warp`, or `Algo`-only
/// routing pauses a convolver mid-crossfade indefinitely.
pub struct ConVerbIrSlot {
    current: AtomicPtr<PreparedIr>,
    audio_epoch: AtomicU64,
    /// Smallest `PreparedIr::generation` still held by the audio thread (`0` until the
    /// audio thread has run at least once; `u64::MAX` when no IR is held).
    min_active_gen: AtomicU64,
    /// Current running algorithm latency in samples (`0` in Classic/Algo mode,
    /// `WARP_LATENCY_SAMPLES` in Warp mode), queried by `EffectDescriptor::latency_samples`.
    reported_latency: AtomicU32,
    retired: Mutex<VecDeque<RetiredIr>>,
    /// Keeps the currently-published `Arc` alive alongside `current`.
    live_guard: Mutex<Option<Arc<PreparedIr>>>,
    next_gen: AtomicU64,
}

const RECLAIM_EPOCH_MARGIN: u64 = 2;

impl ConVerbIrSlot {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            current: AtomicPtr::new(std::ptr::null_mut()),
            audio_epoch: AtomicU64::new(0),
            min_active_gen: AtomicU64::new(0),
            reported_latency: AtomicU32::new(0),
            retired: Mutex::new(VecDeque::new()),
            live_guard: Mutex::new(None),
            next_gen: AtomicU64::new(1),
        })
    }

    #[inline]
    pub fn set_reported_latency(&self, samples: u32) {
        self.reported_latency.store(samples, Ordering::Relaxed);
    }

    #[inline]
    pub fn reported_latency(&self) -> u32 {
        self.reported_latency.load(Ordering::Relaxed)
    }

    pub fn next_generation(&self) -> u64 {
        self.next_gen.fetch_add(1, Ordering::Relaxed)
    }

    /// Publish a new prepared IR for the audio thread to adopt on its next block.
    /// Safe to call from control or background worker threads (never audio thread).
    pub fn publish(&self, ir: Arc<PreparedIr>) {
        let ptr = Arc::as_ptr(&ir) as *mut PreparedIr;
        let epoch_now = self.audio_epoch.load(Ordering::Acquire);
        let prev = {
            let mut guard = self.live_guard.lock().unwrap_or_else(|e| e.into_inner());
            self.current.store(ptr, Ordering::Release);
            guard.replace(ir)
        };
        if let Some(old) = prev {
            let mut q = self.retired.lock().unwrap_or_else(|e| e.into_inner());
            q.push_back(RetiredIr {
                ir: old,
                retired_at_epoch: epoch_now,
            });
        }
        self.reclaim();
    }

    /// Reclaim any retired IRs that the audio thread is provably no longer referencing.
    pub fn reclaim(&self) {
        let epoch_now = self.audio_epoch.load(Ordering::Acquire);
        let min_gen = self.min_active_gen.load(Ordering::Acquire);
        let mut q = self.retired.lock().unwrap_or_else(|e| e.into_inner());
        while let Some(front) = q.front() {
            if epoch_now.saturating_sub(front.retired_at_epoch) >= RECLAIM_EPOCH_MARGIN
                && front.ir.generation < min_gen
            {
                q.pop_front();
            } else {
                break;
            }
        }
    }

    /// Load the latest published IR pointer on the audio thread (lock-free).
    #[inline]
    pub fn load_for_audio(&self) -> *const PreparedIr {
        self.current.load(Ordering::Acquire)
    }

    /// Called once at the end of each audio block processed by this ConVerb node,
    /// publishing the smallest `PreparedIr::generation` still held by any engine
    /// (`u64::MAX` if none).
    #[inline]
    pub fn mark_audio_block_done(&self, min_active_gen: u64) {
        self.min_active_gen.store(min_active_gen, Ordering::Release);
        self.audio_epoch.fetch_add(1, Ordering::Release);
    }

    #[cfg(test)]
    pub fn retired_count(&self) -> usize {
        self.retired
            .lock()
            .map(|q| q.len())
            .unwrap_or(0)
    }

    /// Snapshot of the currently published `PreparedIr` for UI / inspection / undo.
    pub fn current_snapshot(&self) -> Option<Arc<PreparedIr>> {
        self.live_guard
            .lock()
            .ok()
            .and_then(|g| g.clone())
    }
}

// ── Coalescing background IR prep worker ──

struct PrepJob {
    node_id: i32,
    raw: Arc<RawIr>,
    shape: IrShape,
    slot: Arc<ConVerbIrSlot>,
    /// Optional callback invoked on the worker thread after publishing (e.g. to update
    /// UI preview peaks in the instance registry).
    on_done: Option<Box<dyn FnOnce(Arc<PreparedIr>) + Send>>,
}

struct PrepWorkerState {
    pending: Vec<PrepJob>,
}

/// Global single-threaded coalescing worker for interactive `Size`/`Decay`/`Attack` drags.
/// If multiple updates arrive for the same `node_id` while a previous job is running,
/// older pending jobs for that node are overwritten so only the latest knob position runs.
pub fn submit_ir_prep_async(
    node_id: i32,
    raw: Arc<RawIr>,
    shape: IrShape,
    slot: Arc<ConVerbIrSlot>,
    on_done: Option<Box<dyn FnOnce(Arc<PreparedIr>) + Send>>,
) {
    static WORKER: OnceLock<Arc<(Mutex<PrepWorkerState>, Condvar)>> = OnceLock::new();
    let shared = WORKER.get_or_init(|| {
        let state = Arc::new((
            Mutex::new(PrepWorkerState {
                pending: Vec::new(),
            }),
            Condvar::new(),
        ));
        let worker_state = Arc::clone(&state);
        let _ = std::thread::Builder::new()
            .name("converb-ir-prep".to_string())
            .spawn(move || loop {
                let job = {
                    let (lock, cv) = &*worker_state;
                    let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                    while guard.pending.is_empty() {
                        guard = cv.wait(guard).unwrap_or_else(|e| e.into_inner());
                    }
                    guard.pending.remove(0)
                };
                let gen = job.slot.next_generation();
                let prepared = Arc::new(super::ir::prepare_ir(&job.raw, job.shape, gen));
                job.slot.publish(Arc::clone(&prepared));
                if let Some(cb) = job.on_done {
                    cb(prepared);
                }
            });
        state
    });

    let (lock, cv) = &**shared;
    let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    let new_job = PrepJob {
        node_id,
        raw,
        shape,
        slot,
        on_done,
    };
    if let Some(existing) = guard.pending.iter_mut().find(|j| j.node_id == node_id) {
        *existing = new_job;
    } else {
        guard.pending.push(new_job);
    }
    cv.notify_one();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::effects::converb::ir::{prepare_ir, IrShape, RawIr};

    fn direct_convolve(x: &[f32], h: &[f32]) -> Vec<f32> {
        let mut y = vec![0.0f32; x.len()];
        for n in 0..x.len() {
            let mut acc = 0.0f64;
            let m_max = h.len().min(n + 1);
            for m in 0..m_max {
                acc += x[n - m] as f64 * h[m] as f64;
            }
            y[n] = acc as f32;
        }
        y
    }

    #[test]
    fn delta_ir_is_exact_zero_latency_passthrough() {
        let raw = RawIr::from_stereo_unnormalized(vec![1.0], vec![0.5], 48_000);
        let prep = prepare_ir(&raw, IrShape::default(), 1);
        let mut eng = ConvolverEngine::new(48_000);

        for n in 0..512 {
            let xl = if n == 0 { 1.0 } else if n == 17 { -0.75 } else { 0.0 };
            let xr = if n == 0 { 0.8 } else if n == 200 { 0.4 } else { 0.0 };
            let (yl, yr) = eng.process_sample(xl, xr, &prep);
            assert!(
                (yl - xl).abs() < 1e-6,
                "frame {n}: left mismatch got {yl}, expected {xl}"
            );
            assert!(
                (yr - xr * 0.5).abs() < 1e-6,
                "frame {n}: right mismatch got {yr}, expected {}",
                xr * 0.5
            );
        }
    }

    #[test]
    fn multi_tier_convolution_matches_direct_convolution_across_all_boundaries() {
        // Test impulses spanning every single tier boundary:
        // Tier 0: 0, 127
        // Tier 1: 128, 129, 255, 256, 2047
        // Tier 2: 2048, 3071, 3072, 8191
        // Tier 3: 8192, 12287, 12288, 16500
        let ir_len = 17_000;
        let mut hl = vec![0.0f32; ir_len];
        let mut hr = vec![0.0f32; ir_len];
        let taps_l = [
            (0, 0.9),
            (63, -0.4),
            (127, 0.35),
            (128, -0.6),
            (255, 0.25),
            (256, 0.5),
            (2047, -0.3),
            (2048, 0.8),
            (3071, -0.45),
            (3072, 0.55),
            (8191, -0.2),
            (8192, 0.75),
            (12287, -0.5),
            (12288, 0.65),
            (16500, -0.33),
        ];
        for &(idx, val) in &taps_l {
            hl[idx] = val;
            hr[idx] = -val * 0.5;
        }

        let raw = RawIr::from_stereo_unnormalized(hl.clone(), hr.clone(), 48_000);
        let prep = prepare_ir(&raw, IrShape::default(), 1);
        assert!(prep.max_t1_parts() == T1_MAX_PARTS);
        assert!(prep.max_t2_parts() == T2_MAX_PARTS);
        assert!(prep.max_t3_parts() >= 3);

        // Rich broadband deterministic input spanning > 20,000 samples.
        let n_frames = 22_000;
        let mut in_l = vec![0.0f32; n_frames];
        let mut in_r = vec![0.0f32; n_frames];
        let mut rng = 0xdead_beef_u32;
        for i in 0..n_frames {
            rng ^= rng << 13;
            rng ^= rng >> 17;
            rng ^= rng << 5;
            in_l[i] = (rng as f32 / u32::MAX as f32) * 2.0 - 1.0;
            rng ^= rng << 13;
            rng ^= rng >> 17;
            rng ^= rng << 5;
            in_r[i] = (rng as f32 / u32::MAX as f32) * 2.0 - 1.0;
        }

        let ref_l = direct_convolve(&in_l, &hl);
        let ref_r = direct_convolve(&in_r, &hr);

        let mut eng = ConvolverEngine::new(48_000);
        let mut max_err_l = 0.0f32;
        let mut max_err_r = 0.0f32;
        for i in 0..n_frames {
            let (yl, yr) = eng.process_sample(in_l[i], in_r[i], &prep);
            max_err_l = max_err_l.max((yl - ref_l[i]).abs());
            max_err_r = max_err_r.max((yr - ref_r[i]).abs());
        }
        assert!(
            max_err_l < 1e-4,
            "left multi-tier convolution error too high: {max_err_l}"
        );
        assert!(
            max_err_r < 1e-4,
            "right multi-tier convolution error too high: {max_err_r}"
        );
    }

    #[test]
    fn true_stereo_cross_channels_convolve_accurately() {
        let mut ll = vec![0.0f32; 9_000];
        let mut lr = vec![0.0f32; 9_000];
        let mut rl = vec![0.0f32; 9_000];
        let mut rr = vec![0.0f32; 9_000];
        ll[10] = 0.5;
        lr[2100] = 0.4; // L -> R in Tier 2
        rl[8200] = 0.3; // R -> L in Tier 3
        rr[200] = 0.6; // R -> R in Tier 1

        let raw = RawIr::from_true_stereo_unnormalized(ll, lr, rl, rr, 48_000);
        let prep = prepare_ir(&raw, IrShape::default(), 1);
        let mut eng = ConvolverEngine::new(48_000);

        let mut out_l = vec![0.0f32; 9_000];
        let mut out_r = vec![0.0f32; 9_000];
        for n in 0..9_000 {
            let xl = if n == 0 { 1.0 } else { 0.0 };
            let xr = if n == 5 { 1.0 } else { 0.0 };
            let (yl, yr) = eng.process_sample(xl, xr, &prep);
            out_l[n] = yl;
            out_r[n] = yr;
        }
        assert!((out_l[10] - 0.5).abs() < 1e-5);
        assert!((out_r[2100] - 0.4).abs() < 1e-5);
        assert!((out_l[8205] - 0.3).abs() < 1e-5);
        assert!((out_r[205] - 0.6).abs() < 1e-5);
    }

    #[test]
    fn shape_size_decay_and_attack_modify_ir_length_and_envelope() {
        let sr = 48_000usize;
        let len = sr * 2; // 2.0 s constant-ish burst
        let raw = RawIr::from_stereo_unnormalized(vec![0.5; len], vec![0.5; len], sr as u32);

        // Size 50% -> ~1.0 s
        let small = prepare_ir(
            &raw,
            IrShape {
                size: 0.5,
                decay_s: 20.0,
                attack_ms: 0.0,
            },
            1,
        );
        assert!((small.active_seconds - 1.0).abs() < 0.02);

        // Size 200% -> ~4.0 s
        let big = prepare_ir(
            &raw,
            IrShape {
                size: 2.0,
                decay_s: 20.0,
                attack_ms: 0.0,
            },
            2,
        );
        assert!((big.active_seconds - 4.0).abs() < 0.02);

        // Decay 0.3 s -> truncated to <= 0.3 s and drops Tier 3 partitions
        let short_decay = prepare_ir(
            &raw,
            IrShape {
                size: 1.0,
                decay_s: 0.3,
                attack_ms: 0.0,
            },
            3,
        );
        assert!(short_decay.active_seconds <= 0.305);
        assert!(short_decay.max_t3_parts() <= 2);

        // Attack 100 ms -> onset starts near 0
        let slow_atk = prepare_ir(
            &raw,
            IrShape {
                size: 1.0,
                decay_s: 20.0,
                attack_ms: 100.0,
            },
            4,
        );
        assert!(slow_atk.paths[0].head[0].abs() < 1e-5);
        assert!(slow_atk.paths[0].head[127].abs() < 0.02);
    }

    #[test]
    fn dual_convolver_crossfades_clicklessly_on_live_swap() {
        let sr = 48_000;
        let slot = ConVerbIrSlot::new();
        let ir_a = Arc::new(prepare_ir(
            &RawIr::from_stereo_unnormalized(vec![1.0], vec![1.0], sr),
            IrShape::default(),
            1,
        ));
        let ir_b = Arc::new(prepare_ir(
            &RawIr::from_stereo_unnormalized(vec![0.25], vec![0.25], sr),
            IrShape::default(),
            2,
        ));
        slot.publish(ir_a);

        let mut dual = DualConvolver::new(sr);
        dual.poll_slot(&slot);
        let (mut prev_l, _) = dual.process_sample(1.0, 1.0);
        assert!((prev_l - 1.0).abs() < 1e-5);

        // Swap to IR B mid-stream with DC input and verify smooth monotonic transition.
        slot.publish(ir_b);
        dual.poll_slot(&slot);
        let mut max_step = 0.0f32;
        for _ in 0..2048 {
            let (yl, _) = dual.process_sample(1.0, 1.0);
            max_step = max_step.max((yl - prev_l).abs());
            prev_l = yl;
        }
        assert!(
            max_step < 0.01,
            "expected smooth crossfade without click, got max sample step {max_step}"
        );
        assert!((prev_l - 0.25).abs() < 1e-4, "expected settled gain 0.25, got {prev_l}");
    }

    #[test]
    fn twenty_second_ir_cap_prepares_and_runs_cleanly() {
        let sr = 44_100;
        let len = sr * 6; // 6 s raw -> at 500% size would be 30 s, must cap to 20 s
        let mut h = vec![0.0f32; len];
        h[0] = 1.0;
        h[len - 1] = 0.5;
        let raw = RawIr::from_stereo_unnormalized(h.clone(), h, sr as u32);
        let prep = prepare_ir(
            &raw,
            IrShape {
                size: 5.0,
                decay_s: 20.0,
                attack_ms: 0.0,
            },
            1,
        );
        assert!(
            prep.active_seconds <= MAX_IR_SECONDS + 1e-3,
            "expected cap at {MAX_IR_SECONDS}s, got {}",
            prep.active_seconds
        );
        let mut eng = ConvolverEngine::new(sr as u32);
        let (yl, yr) = eng.process_sample(1.0, 1.0, &prep);
        assert!(yl.is_finite() && yr.is_finite());
    }

    #[test]
    fn long_nine_second_ir_with_over_30_tier3_parts_matches_exact_linear_convolution() {
        use rustfft::FftPlanner;

        // 44.1 kHz, 9.0 s sparse-plus-diffuse IR -> ~95 Tier 3 partitions (> 30 mac_ticks).
        let sr = 44_100usize;
        let ir_len = sr * 9;
        let mut hl = vec![0.0f32; ir_len];
        let mut rng = 0x55aa_1234u32;
        for (i, s) in hl.iter_mut().enumerate() {
            rng ^= rng << 13;
            rng ^= rng >> 17;
            rng ^= rng << 5;
            let env = (-(i as f32) / (sr as f32 * 2.5)).exp();
            *s = ((rng as f32 / u32::MAX as f32) * 2.0 - 1.0) * env * 0.01;
        }
        let raw = RawIr::from_stereo_unnormalized(hl.clone(), hl.clone(), sr as u32);
        let prep = prepare_ir(&raw, IrShape::default(), 1);
        assert!(
            prep.max_t3_parts() > 90,
            "expected > 90 Tier 3 partitions for 9s IR, got {}",
            prep.max_t3_parts()
        );

        let n_frames = sr * 2;
        let mut input = vec![0.0f32; n_frames];
        for (i, s) in input.iter_mut().enumerate() {
            let t = i as f32 / sr as f32;
            *s = (std::f32::consts::TAU * 55.0 * t).sin() * 0.7;
        }

        // Exact FFT linear convolution reference
        let fft_len = (n_frames + ir_len).next_power_of_two();
        let mut planner = FftPlanner::<f32>::new();
        let fwd = planner.plan_fft_forward(fft_len);
        let inv = planner.plan_fft_inverse(fft_len);
        let mut fx = vec![Complex32::new(0.0, 0.0); fft_len];
        let mut fh = vec![Complex32::new(0.0, 0.0); fft_len];
        for i in 0..n_frames {
            fx[i].re = input[i];
        }
        for i in 0..ir_len {
            fh[i].re = hl[i];
        }
        fwd.process(&mut fx);
        fwd.process(&mut fh);
        for i in 0..fft_len {
            fx[i] *= fh[i];
        }
        inv.process(&mut fx);

        let mut eng = ConvolverEngine::new(sr as u32);
        let mut max_err = 0.0f32;
        for i in 0..n_frames {
            let (yl, _) = eng.process_sample(input[i], input[i], &prep);
            let expected = fx[i].re / fft_len as f32;
            max_err = max_err.max((yl - expected).abs());
        }
        assert!(
            max_err < 1e-4,
            "9s Tier-3 NUPC must match exact linear convolution at 44.1 kHz, max_err={max_err}"
        );
    }
}
