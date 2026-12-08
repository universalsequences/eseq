//! Transparent mastering Clipper (Ableton Live style).
//!
//! Features:
//! - 4x linear-phase polyphase halfband oversampling (`oversample4`) so hard
//!   and soft clipping shave transient peaks cleanly with minimal aliasing.
//! - Hard mode: surgical brickwall peak shaving at `±ceiling`.
//! - Soft mode: C²-smooth tanh knee starting 4 dB below `ceiling`, rounding
//!   transients warmly into `±ceiling`.
//! - Lift (0..100%): smooth noise-gated upward low-level lift before clipping
//!   that raises body/tails toward the ceiling without lifting silence.
//! - Exact phase-aligned Delta (`Δ`) monitor: delays the pre-clip signal by
//!   `oversample4::LATENCY_SAMPLES` (21 host samples) so Delta outputs ONLY
//!   the pure shaved peak tips / clipping difference signal.
//! - Fine-grained scrolling meter ring (`(pre_clip_db, post_clip_db)` every
//!   `METER_STRIDE` samples) plus peak-hold clip amount in dB for the
//!   `clipper-display` widget.

use crate::audiograph::NodeVTable;
use crate::effects::oversample4;
use std::os::raw::{c_int, c_void};

// ── Parameters (indices written by host `set_param`) ────────────────────────
const STATE_ENABLED: usize = 0;
const STATE_INPUT_DB: usize = 1;
const STATE_CEILING_DB: usize = 2;
const STATE_LIFT: usize = 3;
const STATE_OUTPUT_DB: usize = 4;
const STATE_MODE: usize = 5;
const STATE_DELTA: usize = 6;

pub const CLIPPER_PARAM_ENABLED: u64 = STATE_ENABLED as u64;
pub const CLIPPER_PARAM_INPUT_DB: u64 = STATE_INPUT_DB as u64;
pub const CLIPPER_PARAM_CEILING_DB: u64 = STATE_CEILING_DB as u64;
pub const CLIPPER_PARAM_LIFT: u64 = STATE_LIFT as u64;
pub const CLIPPER_PARAM_OUTPUT_DB: u64 = STATE_OUTPUT_DB as u64;
pub const CLIPPER_PARAM_MODE: u64 = STATE_MODE as u64;
pub const CLIPPER_PARAM_DELTA: u64 = STATE_DELTA as u64;

pub const MODE_SOFT: f32 = 0.0;
pub const MODE_HARD: f32 = 1.0;

// ── Telemetry & runtime scalars ─────────────────────────────────────────────
pub const STATE_SAMPLE_RATE: usize = 7;
pub const STATE_METER_CLIP_DB: usize = 8;
pub const STATE_RING_WRITE: usize = 9;
const STATE_CLIP_HOLD_SEC: usize = 10;
const STATE_PRE_GAIN_SMOOTH: usize = 11;
const STATE_CEILING_SMOOTH: usize = 12;
const STATE_OUT_GAIN_SMOOTH: usize = 13;
const STATE_LIFT_ENV_SQ: usize = 14;
const STATE_LIFT_GAIN_SMOOTH: usize = 15;
const STATE_ACC_IN_PEAK: usize = 16;
const STATE_ACC_OUT_PEAK: usize = 17;
const STATE_ACC_COUNT: usize = 18;
const STATE_DELTA_POS: usize = 19;

/// Exact alignment delay matching `oversample4::LATENCY_SAMPLES` (21 samples).
const DELTA_RING_LEN: usize = 32;
const STATE_DELTA_L: usize = 20;
const STATE_DELTA_R: usize = STATE_DELTA_L + DELTA_RING_LEN;

const STATE_OS_L: usize = STATE_DELTA_R + DELTA_RING_LEN;
const STATE_OS_R: usize = STATE_OS_L + oversample4::STATE_LEN;

pub const STATE_METER_RING: usize = STATE_OS_R + oversample4::STATE_LEN;
/// `(pre_clip_db, post_clip_db)` pairs recorded every `METER_STRIDE` samples:
/// ~2.7 s of scrolling history at 48 kHz.
pub const METER_RING_LEN: usize = 1024;
pub const METER_STRIDE: usize = 128;
pub const CLIPPER_STATE_SIZE: usize = STATE_METER_RING + METER_RING_LEN * 2;

const LEVEL_FLOOR_DB: f32 = -60.0;
const SOFT_KNEE_RATIO: f32 = 0.630_957_37; // -4.0 dB below ceiling

#[inline]
fn db_to_amp(db: f32) -> f32 {
    (10.0_f32).powf(db / 20.0)
}

#[inline]
fn amp_to_db(amp: f32) -> f32 {
    20.0 * amp.max(1.0e-9).log10()
}

#[inline]
fn time_coef(ms: f32, sample_rate: f32) -> f32 {
    1.0 - (-1.0 / (ms.max(0.05) * 0.001 * sample_rate.max(1.0))).exp()
}

/// C²-smooth soft clipper: linear below `-4 dB` under ceiling, asymptotic to `±ceiling`.
#[inline]
fn soft_clip(x: f32, ceiling: f32) -> f32 {
    let ax = x.abs();
    let knee = ceiling * SOFT_KNEE_RATIO;
    if ax <= knee || ceiling <= 1.0e-7 {
        return x;
    }
    let span = (ceiling - knee).max(1.0e-7);
    let excess = (ax - knee) / span;
    x.signum() * (knee + span * excess.tanh()).min(ceiling)
}

unsafe fn reset_internal_state(s: *mut f32) {
    *s.add(STATE_METER_CLIP_DB) = 0.0;
    *s.add(STATE_RING_WRITE) = 0.0;
    *s.add(STATE_CLIP_HOLD_SEC) = 0.0;
    *s.add(STATE_PRE_GAIN_SMOOTH) = db_to_amp((*s.add(STATE_INPUT_DB)).clamp(-24.0, 24.0));
    *s.add(STATE_CEILING_SMOOTH) = db_to_amp((*s.add(STATE_CEILING_DB)).clamp(-18.0, 0.0));
    *s.add(STATE_OUT_GAIN_SMOOTH) = db_to_amp((*s.add(STATE_OUTPUT_DB)).clamp(-24.0, 24.0));
    *s.add(STATE_LIFT_ENV_SQ) = 0.0;
    *s.add(STATE_LIFT_GAIN_SMOOTH) = 1.0;
    *s.add(STATE_ACC_IN_PEAK) = 0.0;
    *s.add(STATE_ACC_OUT_PEAK) = 0.0;
    *s.add(STATE_ACC_COUNT) = 0.0;
    *s.add(STATE_DELTA_POS) = 0.0;

    for i in 0..DELTA_RING_LEN {
        *s.add(STATE_DELTA_L + i) = 0.0;
        *s.add(STATE_DELTA_R + i) = 0.0;
    }
    for i in 0..oversample4::STATE_LEN {
        *s.add(STATE_OS_L + i) = 0.0;
        *s.add(STATE_OS_R + i) = 0.0;
    }
    for i in 0..METER_RING_LEN {
        *s.add(STATE_METER_RING + i * 2) = LEVEL_FLOOR_DB;
        *s.add(STATE_METER_RING + i * 2 + 1) = LEVEL_FLOOR_DB;
    }
}

unsafe extern "C" fn clipper_init(
    state: *mut c_void,
    sample_rate: c_int,
    _max_block: c_int,
    _initial_state: *const c_void,
) {
    let s = state as *mut f32;
    std::ptr::write_bytes(s, 0, CLIPPER_STATE_SIZE);
    *s.add(STATE_ENABLED) = 1.0;
    *s.add(STATE_INPUT_DB) = 0.0;
    *s.add(STATE_CEILING_DB) = -0.3;
    *s.add(STATE_LIFT) = 0.0;
    *s.add(STATE_OUTPUT_DB) = 0.0;
    *s.add(STATE_MODE) = MODE_HARD;
    *s.add(STATE_DELTA) = 0.0;
    *s.add(STATE_SAMPLE_RATE) = (sample_rate as f32).max(1.0);
    reset_internal_state(s);
}

unsafe extern "C" fn clipper_reset(state: *mut c_void) {
    if state.is_null() {
        return;
    }
    reset_internal_state(state as *mut f32);
}

unsafe extern "C" fn clipper_process(
    inp: *const *mut f32,
    out: *const *mut f32,
    nframes: c_int,
    state: *mut c_void,
    _buffers: *mut c_void,
) {
    let s = state as *mut f32;
    let nf = nframes as usize;
    let in0 = *inp.add(0);
    let in1 = *inp.add(1);
    let out0 = *out.add(0);
    let out1 = *out.add(1);

    if *s.add(STATE_ENABLED) <= 0.5 {
        crate::effects::silence::passthrough(inp, out, 2, nframes);
        *s.add(STATE_METER_CLIP_DB) = 0.0;
        return;
    }

    let sr = (*s.add(STATE_SAMPLE_RATE)).max(1.0);
    let target_pre_gain = db_to_amp((*s.add(STATE_INPUT_DB)).clamp(-24.0, 24.0));
    let ceiling_db = (*s.add(STATE_CEILING_DB)).clamp(-18.0, 0.0);
    let target_ceiling = db_to_amp(ceiling_db);
    let lift = (*s.add(STATE_LIFT)).clamp(0.0, 1.0);
    let target_out_gain = db_to_amp((*s.add(STATE_OUTPUT_DB)).clamp(-24.0, 24.0));
    let hard_mode = *s.add(STATE_MODE) >= 0.5;
    let delta_mode = *s.add(STATE_DELTA) > 0.5;

    let param_coef = time_coef(4.0, sr);
    let rms_coef = time_coef(18.0, sr);
    let lift_atk_coef = time_coef(12.0, sr);
    let lift_rel_coef = time_coef(85.0, sr);

    let mut pre_gain = *s.add(STATE_PRE_GAIN_SMOOTH);
    let mut ceiling = *s.add(STATE_CEILING_SMOOTH);
    let mut out_gain = *s.add(STATE_OUT_GAIN_SMOOTH);
    let mut lift_env_sq = *s.add(STATE_LIFT_ENV_SQ);
    let mut lift_gain = *s.add(STATE_LIFT_GAIN_SMOOTH);
    let mut acc_in = *s.add(STATE_ACC_IN_PEAK);
    let mut acc_out = *s.add(STATE_ACC_OUT_PEAK);
    let mut acc_count = *s.add(STATE_ACC_COUNT) as usize;
    let mut ring_write = (*s.add(STATE_RING_WRITE) as usize) % METER_RING_LEN;
    let mut delta_pos = (*s.add(STATE_DELTA_POS) as usize) % DELTA_RING_LEN;

    let delta_l = s.add(STATE_DELTA_L);
    let delta_r = s.add(STATE_DELTA_R);
    let os_l = s.add(STATE_OS_L);
    let os_r = s.add(STATE_OS_R);
    let ring = s.add(STATE_METER_RING);

    let mut block_clip_db = 0.0f32;

    for i in 0..nf {
        pre_gain += param_coef * (target_pre_gain - pre_gain);
        ceiling += param_coef * (target_ceiling - ceiling);
        out_gain += param_coef * (target_out_gain - out_gain);

        let x0 = *in0.add(i) * pre_gain;
        let x1 = *in1.add(i) * pre_gain;

        // Smooth noise-gated upward low-level Lift before clipping.
        let energy = 0.5 * (x0 * x0 + x1 * x1);
        lift_env_sq += rms_coef * (energy - lift_env_sq);
        let target_lift_gain = if lift > 1.0e-4 {
            let env_db = amp_to_db(lift_env_sq.max(0.0).sqrt());
            // Smooth gate fades Lift out cleanly below -54 dBFS so noise floor stays quiet.
            let gate = ((env_db + 54.0) / 14.0).clamp(0.0, 1.0);
            let headroom = (ceiling_db - env_db).clamp(0.0, 24.0);
            let lift_db = lift * 0.42 * headroom * gate;
            db_to_amp(lift_db)
        } else {
            1.0
        };
        let l_coef = if target_lift_gain < lift_gain {
            lift_atk_coef
        } else {
            lift_rel_coef
        };
        lift_gain += l_coef * (target_lift_gain - lift_gain);

        let pre_l = x0 * lift_gain;
        let pre_r = x1 * lift_gain;

        // Store pre-clip stereo signal in 21-sample alignment ring matching
        // `oversample4::LATENCY_SAMPLES` so Delta and the display align cleanly.
        *delta_l.add(delta_pos) = pre_l;
        *delta_r.add(delta_pos) = pre_r;
        let aligned_idx = (delta_pos + DELTA_RING_LEN - oversample4::LATENCY_SAMPLES) % DELTA_RING_LEN;
        let aligned_pre_l = *delta_l.add(aligned_idx);
        let aligned_pre_r = *delta_r.add(aligned_idx);
        delta_pos = (delta_pos + 1) % DELTA_RING_LEN;

        let active_ceiling = ceiling.min(target_ceiling).max(1.0e-6);

        // 4x oversampled Soft or Hard clipping.
        let (clip_l, clip_r) = if hard_mode {
            let yl = oversample4::process(os_l, pre_l, |sub| sub.clamp(-active_ceiling, active_ceiling))
                .clamp(-active_ceiling, active_ceiling);
            let yr = oversample4::process(os_r, pre_r, |sub| sub.clamp(-active_ceiling, active_ceiling))
                .clamp(-active_ceiling, active_ceiling);
            (yl, yr)
        } else {
            let yl = oversample4::process(os_l, pre_l, |sub| soft_clip(sub, active_ceiling))
                .clamp(-active_ceiling, active_ceiling);
            let yr = oversample4::process(os_r, pre_r, |sub| soft_clip(sub, active_ceiling))
                .clamp(-active_ceiling, active_ceiling);
            (yl, yr)
        };

        let pre_peak = aligned_pre_l.abs().max(aligned_pre_r.abs());
        let post_peak = clip_l.abs().max(clip_r.abs());
        acc_in = acc_in.max(pre_peak);
        acc_out = acc_out.max(post_peak);

        if pre_peak > active_ceiling {
            let shaved_db = (amp_to_db(pre_peak) - amp_to_db(post_peak.max(1.0e-7))).max(0.0);
            block_clip_db = block_clip_db.max(shaved_db);
        }

        acc_count += 1;
        if acc_count >= METER_STRIDE {
            let in_db = amp_to_db(acc_in).clamp(LEVEL_FLOOR_DB, 12.0);
            let out_db = amp_to_db(acc_out).clamp(LEVEL_FLOOR_DB, 12.0);
            *ring.add(ring_write * 2) = in_db;
            *ring.add(ring_write * 2 + 1) = out_db;
            ring_write = (ring_write + 1) % METER_RING_LEN;
            acc_in = 0.0;
            acc_out = 0.0;
            acc_count = 0;
        }

        if delta_mode {
            *out0.add(i) = (aligned_pre_l - clip_l) * out_gain;
            *out1.add(i) = (aligned_pre_r - clip_r) * out_gain;
        } else {
            *out0.add(i) = clip_l * out_gain;
            *out1.add(i) = clip_r * out_gain;
        }
    }

    *s.add(STATE_PRE_GAIN_SMOOTH) = pre_gain;
    *s.add(STATE_CEILING_SMOOTH) = ceiling;
    *s.add(STATE_OUT_GAIN_SMOOTH) = out_gain;
    *s.add(STATE_LIFT_ENV_SQ) = lift_env_sq;
    *s.add(STATE_LIFT_GAIN_SMOOTH) = lift_gain;
    *s.add(STATE_ACC_IN_PEAK) = acc_in;
    *s.add(STATE_ACC_OUT_PEAK) = acc_out;
    *s.add(STATE_ACC_COUNT) = acc_count as f32;
    *s.add(STATE_RING_WRITE) = ring_write as f32;
    *s.add(STATE_DELTA_POS) = delta_pos as f32;

    // Peak-hold clip amount readout (1.4s hold, then smooth falloff).
    let block_sec = nf as f32 / sr;
    let mut shown_clip = *s.add(STATE_METER_CLIP_DB);
    let mut hold = *s.add(STATE_CLIP_HOLD_SEC);
    if block_clip_db >= shown_clip {
        shown_clip = block_clip_db;
        hold = 1.4;
    } else if hold > 0.0 {
        hold = (hold - block_sec).max(0.0);
    } else {
        shown_clip = (shown_clip - 12.0 * block_sec).max(block_clip_db);
    }
    *s.add(STATE_METER_CLIP_DB) = shown_clip;
    *s.add(STATE_CLIP_HOLD_SEC) = hold;
}

pub fn clipper_vtable() -> NodeVTable {
    NodeVTable {
        process: Some(clipper_process),
        init: Some(clipper_init),
        reset: Some(clipper_reset),
        migrate: None,
        ..NodeVTable::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestClipper {
        state: Vec<f32>,
    }

    impl TestClipper {
        fn new(sample_rate: i32) -> Self {
            let mut state = vec![0.0f32; CLIPPER_STATE_SIZE];
            unsafe {
                clipper_init(
                    state.as_mut_ptr().cast(),
                    sample_rate,
                    256,
                    std::ptr::null(),
                );
            }
            Self { state }
        }

        fn set(&mut self, param: u64, value: f32) {
            self.state[param as usize] = value;
        }

        fn process(&mut self, left: &[f32], right: &[f32]) -> (Vec<f32>, Vec<f32>) {
            assert_eq!(left.len(), right.len());
            let mut out_l = vec![0.0f32; left.len()];
            let mut out_r = vec![0.0f32; right.len()];
            let mut in_l = left.to_vec();
            let mut in_r = right.to_vec();
            for chunk_start in (0..left.len()).step_by(128) {
                let len = (left.len() - chunk_start).min(128);
                let in_ptrs = [
                    unsafe { in_l.as_mut_ptr().add(chunk_start) },
                    unsafe { in_r.as_mut_ptr().add(chunk_start) },
                ];
                let out_ptrs = [
                    unsafe { out_l.as_mut_ptr().add(chunk_start) },
                    unsafe { out_r.as_mut_ptr().add(chunk_start) },
                ];
                unsafe {
                    clipper_process(
                        in_ptrs.as_ptr(),
                        out_ptrs.as_ptr(),
                        len as c_int,
                        self.state.as_mut_ptr().cast(),
                        std::ptr::null_mut(),
                    );
                }
            }
            (out_l, out_r)
        }
    }

    #[test]
    fn hard_and_soft_modes_enforce_ceiling_and_report_clip_amount() {
        for mode in [MODE_SOFT, MODE_HARD] {
            let mut clip = TestClipper::new(48_000);
            clip.set(CLIPPER_PARAM_MODE, mode);
            clip.set(CLIPPER_PARAM_INPUT_DB, 6.0);
            clip.set(CLIPPER_PARAM_CEILING_DB, -1.0);
            let n = 4096;
            let sig: Vec<f32> = (0..n)
                .map(|i| 0.8 * (2.0 * std::f32::consts::PI * 330.0 * i as f32 / 48_000.0).sin())
                .collect();
            let (out_l, out_r) = clip.process(&sig, &sig);
            let ceiling_amp = db_to_amp(-1.0);
            for (idx, (&a, &b)) in out_l.iter().zip(&out_r).enumerate() {
                assert!(a.is_finite() && b.is_finite());
                assert!(
                    a.abs() <= ceiling_amp + 1.0e-5 && b.abs() <= ceiling_amp + 1.0e-5,
                    "mode={mode} idx={idx} exceeded ceiling {ceiling_amp}: ({a}, {b})"
                );
            }
            assert!(
                clip.state[STATE_METER_CLIP_DB] > 3.5,
                "mode={mode} should report >3.5 dB shaved, got {}",
                clip.state[STATE_METER_CLIP_DB]
            );
            assert!(clip.state[STATE_RING_WRITE] > 0.0);
        }
    }

    #[test]
    fn delta_mode_is_silent_below_ceiling_and_audible_when_clipping() {
        let mut clip = TestClipper::new(48_000);
        clip.set(CLIPPER_PARAM_MODE, MODE_HARD);
        clip.set(CLIPPER_PARAM_CEILING_DB, -0.3);
        clip.set(CLIPPER_PARAM_DELTA, 1.0);
        let n = 4096;
        // Quiet signal well below ceiling -> Delta should null cleanly.
        let quiet: Vec<f32> = (0..n)
            .map(|i| 0.25 * (2.0 * std::f32::consts::PI * 220.0 * i as f32 / 48_000.0).sin())
            .collect();
        let (delta_quiet, _) = clip.process(&quiet, &quiet);
        let quiet_peak = delta_quiet[256..].iter().fold(0.0f32, |m, v| m.max(v.abs()));
        assert!(
            quiet_peak < 1.0e-3,
            "delta should null cleanly below ceiling, got peak {quiet_peak}"
        );

        // Hot signal exceeding ceiling -> Delta outputs the shaved peaks.
        clip.set(CLIPPER_PARAM_INPUT_DB, 9.0);
        let loud: Vec<f32> = (0..n)
            .map(|i| 0.6 * (2.0 * std::f32::consts::PI * 220.0 * i as f32 / 48_000.0).sin())
            .collect();
        let (delta_loud, _) = clip.process(&loud, &loud);
        let loud_peak = delta_loud[512..].iter().fold(0.0f32, |m, v| m.max(v.abs()));
        assert!(
            loud_peak > 0.4,
            "delta should output shaved peaks when clipping, got peak {loud_peak}"
        );
    }

    #[test]
    fn lift_raises_quiet_body_without_lifting_silence() {
        let n = 8192;
        let body: Vec<f32> = (0..n)
            .map(|i| 0.08 * (2.0 * std::f32::consts::PI * 200.0 * i as f32 / 48_000.0).sin())
            .collect();

        let mut dry = TestClipper::new(48_000);
        dry.set(CLIPPER_PARAM_LIFT, 0.0);
        let (dry_out, _) = dry.process(&body, &body);
        let dry_rms = (dry_out[2048..].iter().map(|v| v * v).sum::<f32>()
            / (n - 2048) as f32)
            .sqrt();

        let mut lifted = TestClipper::new(48_000);
        lifted.set(CLIPPER_PARAM_LIFT, 0.8);
        let (lifted_out, _) = lifted.process(&body, &body);
        let lifted_rms = (lifted_out[2048..].iter().map(|v| v * v).sum::<f32>()
            / (n - 2048) as f32)
            .sqrt();

        assert!(
            lifted_rms > dry_rms * 1.5,
            "lift should raise low-level body: dry={dry_rms}, lifted={lifted_rms}"
        );

        // Silence stays strictly silent even with Lift at 100%.
        let mut silent_clip = TestClipper::new(48_000);
        silent_clip.set(CLIPPER_PARAM_LIFT, 1.0);
        let zeros = vec![0.0f32; 1024];
        let (z_out, _) = silent_clip.process(&zeros, &zeros);
        assert!(z_out.iter().all(|&v| v == 0.0));
    }
}
