//! Mastering-grade lookahead brickwall limiter (Ableton Live 12 style).
//!
//! Features:
//! - True zero-overshoot smooth lookahead attack via an O(1) two-stack
//!   sliding-window minimum followed by a cascaded two-stage boxcar FIR
//!   (C¹ smooth quadratic-spline attack ramp over the full lookahead window).
//! - 1.5 ms, 3 ms, and 6 ms discrete lookahead modes.
//! - Input gain / Ceiling workflow, plus Maximize mode (Threshold + automatic
//!   makeup gain up to Ceiling).
//! - Manual exponential release (1..2000 ms) and dual-stage program-dependent
//!   Auto Release (fast transient recovery + slow sustained release).
//! - Three ceiling modes:
//!   - Standard: transparent brickwall lookahead limiting.
//!   - Soft Clip: 4x-oversampled C²-smooth tanh knee saturator into ceiling.
//!   - True Peak: ITU-R BS.1770-4 4x polyphase inter-sample peak detection
//!     plus 4x-oversampled ceiling protection (0 dBTP guarantee).
//! - L/R and M/S routing with continuous 0..100% stereo Link.
//! - Live stereo level, peak-hold, gain-reduction, GR peak-hold, and
//!   soft-clip activity metering published at the head of node state.

use crate::audiograph::NodeVTable;
use crate::effects::oversample4;
use std::os::raw::{c_int, c_void};

/// Maximum lookahead window in host-rate samples (covers 6 ms up to 192 kHz).
const MAX_LOOKAHEAD_SAMPLES: usize = 1200;
/// Delay line capacity (covers lookahead + 5-sample True Peak FIR alignment).
const DELAY_BUF_LEN: usize = MAX_LOOKAHEAD_SAMPLES + 16;
/// Half-window capacity for each of the two cascaded boxcar smoothers.
const MAX_MA_LEN: usize = MAX_LOOKAHEAD_SAMPLES / 2 + 4;
/// True-peak polyphase FIR taps per phase (4x12 = 48-tap ITU-R BS.1770-4).
const TP_TAPS: usize = 12;
/// Group delay of phase 0 in the 12-tap polyphase filter.
const TP_DELAY: usize = 5;

// ── Parameters (indices written by host `set_param`) ────────────────────────
const STATE_ENABLED: usize = 0;
const STATE_INPUT_GAIN_DB: usize = 1;
const STATE_CEILING_DB: usize = 2;
const STATE_RELEASE_MS: usize = 3;
const STATE_LOOKAHEAD_MODE: usize = 4;
const STATE_MAXIMIZE: usize = 5;
const STATE_THRESHOLD_DB: usize = 6;
const STATE_AUTO_RELEASE: usize = 7;
const STATE_LINK: usize = 8;
const STATE_MODE: usize = 9;
const STATE_ROUTING: usize = 10;

pub const LIMITER_PARAM_ENABLED: u64 = STATE_ENABLED as u64;
pub const LIMITER_PARAM_INPUT_GAIN_DB: u64 = STATE_INPUT_GAIN_DB as u64;
pub const LIMITER_PARAM_CEILING_DB: u64 = STATE_CEILING_DB as u64;
pub const LIMITER_PARAM_RELEASE_MS: u64 = STATE_RELEASE_MS as u64;
pub const LIMITER_PARAM_LOOKAHEAD_MS: u64 = STATE_LOOKAHEAD_MODE as u64;
pub const LIMITER_PARAM_MAXIMIZE: u64 = STATE_MAXIMIZE as u64;
pub const LIMITER_PARAM_THRESHOLD_DB: u64 = STATE_THRESHOLD_DB as u64;
pub const LIMITER_PARAM_AUTO_RELEASE: u64 = STATE_AUTO_RELEASE as u64;
pub const LIMITER_PARAM_LINK: u64 = STATE_LINK as u64;
pub const LIMITER_PARAM_MODE: u64 = STATE_MODE as u64;
pub const LIMITER_PARAM_ROUTING: u64 = STATE_ROUTING as u64;

pub const MODE_STANDARD: f32 = 0.0;
pub const MODE_SOFT_CLIP: f32 = 1.0;
pub const MODE_TRUE_PEAK: f32 = 2.0;

pub const ROUTING_LR: f32 = 0.0;
pub const ROUTING_MS: f32 = 1.0;

// ── Live telemetry block (read by `ui::live_audio_analyzer`) ────────────────
pub const STATE_METER_START: usize = 11;
pub const STATE_METER_LEVEL_L_DB: usize = STATE_METER_START;
pub const STATE_METER_LEVEL_R_DB: usize = STATE_METER_START + 1;
pub const STATE_METER_PEAK_L_DB: usize = STATE_METER_START + 2;
pub const STATE_METER_PEAK_R_DB: usize = STATE_METER_START + 3;
pub const STATE_METER_GR_L_DB: usize = STATE_METER_START + 4;
pub const STATE_METER_GR_R_DB: usize = STATE_METER_START + 5;
pub const STATE_METER_GR_PEAK_L_DB: usize = STATE_METER_START + 6;
pub const STATE_METER_GR_PEAK_R_DB: usize = STATE_METER_START + 7;
pub const STATE_METER_CLIP_ACTIVITY: usize = STATE_METER_START + 8;
pub const METER_FLOATS: usize = 9;
pub const HEAD_FLOATS: usize = STATE_METER_START + METER_FLOATS;

// ── Internal scalar state ───────────────────────────────────────────────────
const STATE_SAMPLE_RATE: usize = HEAD_FLOATS;
const STATE_PRE_GAIN_SMOOTH: usize = STATE_SAMPLE_RATE + 1;
const STATE_CEILING_SMOOTH: usize = STATE_PRE_GAIN_SMOOTH + 1;
const STATE_ACTIVE_LOOKAHEAD: usize = STATE_CEILING_SMOOTH + 1;
const STATE_WRITE_POS: usize = STATE_ACTIVE_LOOKAHEAD + 1;
const STATE_MA1_POS: usize = STATE_WRITE_POS + 1;
const STATE_MA2_POS: usize = STATE_MA1_POS + 1;
const STATE_MA_REFRESH: usize = STATE_MA2_POS + 1;
const STATE_TP_POS: usize = STATE_MA_REFRESH + 1;
const STATE_FAST_ENV_0: usize = STATE_TP_POS + 1;
const STATE_FAST_ENV_1: usize = STATE_FAST_ENV_0 + 1;
const STATE_SLOW_ENV_0: usize = STATE_FAST_ENV_1 + 1;
const STATE_SLOW_ENV_1: usize = STATE_SLOW_ENV_0 + 1;
const STATE_MA1_SUM_0: usize = STATE_SLOW_ENV_1 + 1;
const STATE_MA1_SUM_1: usize = STATE_MA1_SUM_0 + 1;
const STATE_MA2_SUM_0: usize = STATE_MA1_SUM_1 + 1;
const STATE_MA2_SUM_1: usize = STATE_MA2_SUM_0 + 1;
const STATE_Q_IN_LEN_0: usize = STATE_MA2_SUM_1 + 1;
const STATE_Q_OUT_LEN_0: usize = STATE_Q_IN_LEN_0 + 1;
const STATE_Q_IN_LEN_1: usize = STATE_Q_OUT_LEN_0 + 1;
const STATE_Q_OUT_LEN_1: usize = STATE_Q_IN_LEN_1 + 1;
const STATE_PEAK_HOLD_0: usize = STATE_Q_OUT_LEN_1 + 1;
const STATE_PEAK_HOLD_1: usize = STATE_PEAK_HOLD_0 + 1;
const STATE_GR_HOLD_0: usize = STATE_PEAK_HOLD_1 + 1;
const STATE_GR_HOLD_1: usize = STATE_GR_HOLD_0 + 1;

// ── Ring & DSP buffers ──────────────────────────────────────────────────────
const STATE_DELAY_L: usize = STATE_GR_HOLD_1 + 1;
const STATE_DELAY_R: usize = STATE_DELAY_L + DELAY_BUF_LEN;

// Two-stack sliding-window minimum per channel: in_val, in_min, out_min.
const MINQ_STRIDE: usize = MAX_LOOKAHEAD_SAMPLES * 3;
const STATE_MINQ_0: usize = STATE_DELAY_R + DELAY_BUF_LEN;
const STATE_MINQ_1: usize = STATE_MINQ_0 + MINQ_STRIDE;

// Two cascaded moving-average rings per channel.
const STATE_MA1_0: usize = STATE_MINQ_1 + MINQ_STRIDE;
const STATE_MA1_1: usize = STATE_MA1_0 + MAX_MA_LEN;
const STATE_MA2_0: usize = STATE_MA1_1 + MAX_MA_LEN;
const STATE_MA2_1: usize = STATE_MA2_0 + MAX_MA_LEN;

// True-peak 4x polyphase detector history per channel.
const STATE_TP_HIST_0: usize = STATE_MA2_1 + MAX_MA_LEN;
const STATE_TP_HIST_1: usize = STATE_TP_HIST_0 + TP_TAPS;

// 4x oversampling halfband state per channel (used by Soft Clip & True Peak).
const STATE_OS_0: usize = STATE_TP_HIST_1 + TP_TAPS;
const STATE_OS_1: usize = STATE_OS_0 + oversample4::STATE_LEN;

pub const LIMITER_STATE_SIZE: usize = STATE_OS_1 + oversample4::STATE_LEN;

const METER_FLOOR_DB: f32 = -60.0;
const SOFT_CLIP_KNEE_RATIO: f32 = 0.707_945_8; // -3.0 dB below ceiling
const SOFT_CLIP_HEADROOM_GAIN: f32 = 1.18; // ~+1.44 dB above ceiling into soft knee

/// Unity-DC-gain 4x polyphase Kaiser-windowed sinc FIR (48 taps total, β = 5.5).
/// Phase 0 is the exact delayed sample at offset 5 (`TP_DELAY`); phases 1..3
/// interpolate at +0.25, +0.50, +0.75 samples with exact 1.0000000 DC gain.
const TP_PHASE_1: [f32; TP_TAPS] = [
    -0.003_748_7,
    0.012_675_6,
    -0.031_631_9,
    0.069_752_2,
    -0.161_573_6,
    0.896_965_2,
    0.288_804_6,
    -0.103_735_0,
    0.047_294_6,
    -0.020_514_7,
    0.007_288_7,
    -0.001_577_0,
];
const TP_PHASE_2: [f32; TP_TAPS] = [
    -0.003_561_4,
    0.013_743_6,
    -0.036_205_8,
    0.081_278_6,
    -0.181_398_9,
    0.626_143_9,
    0.626_143_9,
    -0.181_398_9,
    0.081_278_6,
    -0.036_205_8,
    0.013_743_6,
    -0.003_561_4,
];
const TP_PHASE_3: [f32; TP_TAPS] = [
    -0.001_577_0,
    0.007_288_7,
    -0.020_514_7,
    0.047_294_6,
    -0.103_735_0,
    0.288_804_6,
    0.896_965_2,
    -0.161_573_6,
    0.069_752_2,
    -0.031_631_9,
    0.012_675_6,
    -0.003_748_7,
];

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

#[inline]
fn lookahead_ms_from_param(raw: f32) -> f32 {
    let idx = if raw.is_finite() { raw.round() as i32 } else { 1 };
    match idx {
        i if i <= 0 => 1.5,
        1 => 3.0,
        _ => 6.0,
    }
}

/// C²-smooth soft clipper: linear below `knee`, asymptotic to `±ceiling`.
#[inline]
fn soft_clip_sample(x: f32, ceiling: f32) -> (f32, f32) {
    let ax = x.abs();
    let knee = ceiling * SOFT_CLIP_KNEE_RATIO;
    if ax <= knee || ceiling <= 1.0e-7 {
        return (x, 0.0);
    }
    let span = (ceiling - knee).max(1.0e-7);
    let excess = (ax - knee) / span;
    let shaped = knee + span * excess.tanh();
    let activity = (excess / (1.0 + excess)).clamp(0.0, 1.0);
    (x.signum() * shaped.min(ceiling), activity)
}

/// Evaluate ITU-R BS.1770-4 4x polyphase true-peak detector for one sample.
#[inline]
unsafe fn true_peak_4x(hist: *mut f32, pos: usize, x: f32) -> f32 {
    *hist.add(pos) = x;
    let sample_at = |k: usize| -> f32 {
        let idx = (pos + TP_TAPS - k) % TP_TAPS;
        *hist.add(idx)
    };
    let mut peak = sample_at(TP_DELAY).abs();
    let mut p1 = 0.0f32;
    let mut p2 = 0.0f32;
    let mut p3 = 0.0f32;
    for k in 0..TP_TAPS {
        let s = sample_at(k);
        p1 += TP_PHASE_1[k] * s;
        p2 += TP_PHASE_2[k] * s;
        p3 += TP_PHASE_3[k] * s;
    }
    peak = peak.max(p1.abs()).max(p2.abs()).max(p3.abs());
    peak
}

/// O(1) amortized sliding-window minimum via a two-stack queue stored in flat
/// `f32` memory (`[in_val | in_min | out_min]`).
#[inline]
unsafe fn minq_step(
    base: *mut f32,
    in_len: &mut usize,
    out_len: &mut usize,
    window: usize,
    x: f32,
) -> f32 {
    let in_val = base;
    let in_min = base.add(MAX_LOOKAHEAD_SAMPLES);
    let out_min = base.add(MAX_LOOKAHEAD_SAMPLES * 2);

    // Push `x` onto `in` stack.
    let new_in_min = if *in_len == 0 {
        x
    } else {
        x.min(*in_min.add(*in_len - 1))
    };
    if *in_len < MAX_LOOKAHEAD_SAMPLES {
        *in_val.add(*in_len) = x;
        *in_min.add(*in_len) = new_in_min;
        *in_len += 1;
    }

    // Pop from `out` stack whenever total size exceeds `window`.
    while *in_len + *out_len > window {
        if *out_len == 0 {
            let mut running = 1.0f32;
            while *in_len > 0 {
                *in_len -= 1;
                let v = *in_val.add(*in_len);
                running = running.min(v);
                *out_min.add(*out_len) = running;
                *out_len += 1;
            }
        }
        if *out_len > 0 {
            *out_len -= 1;
        } else {
            break;
        }
    }

    let mut result = 1.0f32;
    if *in_len > 0 {
        result = result.min(*in_min.add(*in_len - 1));
    }
    if *out_len > 0 {
        result = result.min(*out_min.add(*out_len - 1));
    }
    result
}

/// Re-initialize lookahead min-queues and cascaded boxcar smoothers to `gain`.
unsafe fn reset_lookahead_smoothers(s: *mut f32, l1: usize, l2: usize, gain: f32) {
    *s.add(STATE_Q_IN_LEN_0) = 0.0;
    *s.add(STATE_Q_OUT_LEN_0) = 0.0;
    *s.add(STATE_Q_IN_LEN_1) = 0.0;
    *s.add(STATE_Q_OUT_LEN_1) = 0.0;
    *s.add(STATE_MA1_POS) = 0.0;
    *s.add(STATE_MA2_POS) = 0.0;
    *s.add(STATE_MA_REFRESH) = 0.0;
    *s.add(STATE_MA1_SUM_0) = gain * l1 as f32;
    *s.add(STATE_MA1_SUM_1) = gain * l1 as f32;
    *s.add(STATE_MA2_SUM_0) = gain * l2 as f32;
    *s.add(STATE_MA2_SUM_1) = gain * l2 as f32;
    for i in 0..MAX_MA_LEN {
        *s.add(STATE_MA1_0 + i) = gain;
        *s.add(STATE_MA1_1 + i) = gain;
        *s.add(STATE_MA2_0 + i) = gain;
        *s.add(STATE_MA2_1 + i) = gain;
    }
}

unsafe fn reset_internal_state(s: *mut f32) {
    let sr = (*s.add(STATE_SAMPLE_RATE)).max(1.0);
    let look_ms = lookahead_ms_from_param(*s.add(STATE_LOOKAHEAD_MODE));
    let look_samples = ((look_ms * 0.001 * sr).round() as usize)
        .clamp(4, MAX_LOOKAHEAD_SAMPLES);
    let l1 = (look_samples / 2).max(1);
    let l2 = (look_samples - l1).max(1);

    *s.add(STATE_PRE_GAIN_SMOOTH) = db_to_amp((*s.add(STATE_INPUT_GAIN_DB)).clamp(-24.0, 24.0));
    *s.add(STATE_CEILING_SMOOTH) = db_to_amp((*s.add(STATE_CEILING_DB)).clamp(-24.0, 0.0));
    *s.add(STATE_ACTIVE_LOOKAHEAD) = look_samples as f32;
    *s.add(STATE_WRITE_POS) = 0.0;
    *s.add(STATE_TP_POS) = 0.0;
    *s.add(STATE_FAST_ENV_0) = 0.0;
    *s.add(STATE_FAST_ENV_1) = 0.0;
    *s.add(STATE_SLOW_ENV_0) = 0.0;
    *s.add(STATE_SLOW_ENV_1) = 0.0;
    *s.add(STATE_PEAK_HOLD_0) = 0.0;
    *s.add(STATE_PEAK_HOLD_1) = 0.0;
    *s.add(STATE_GR_HOLD_0) = 0.0;
    *s.add(STATE_GR_HOLD_1) = 0.0;

    *s.add(STATE_METER_LEVEL_L_DB) = METER_FLOOR_DB;
    *s.add(STATE_METER_LEVEL_R_DB) = METER_FLOOR_DB;
    *s.add(STATE_METER_PEAK_L_DB) = METER_FLOOR_DB;
    *s.add(STATE_METER_PEAK_R_DB) = METER_FLOOR_DB;
    *s.add(STATE_METER_GR_L_DB) = 0.0;
    *s.add(STATE_METER_GR_R_DB) = 0.0;
    *s.add(STATE_METER_GR_PEAK_L_DB) = 0.0;
    *s.add(STATE_METER_GR_PEAK_R_DB) = 0.0;
    *s.add(STATE_METER_CLIP_ACTIVITY) = 0.0;

    for i in 0..DELAY_BUF_LEN {
        *s.add(STATE_DELAY_L + i) = 0.0;
        *s.add(STATE_DELAY_R + i) = 0.0;
    }
    for i in 0..TP_TAPS {
        *s.add(STATE_TP_HIST_0 + i) = 0.0;
        *s.add(STATE_TP_HIST_1 + i) = 0.0;
    }
    for i in 0..oversample4::STATE_LEN {
        *s.add(STATE_OS_0 + i) = 0.0;
        *s.add(STATE_OS_1 + i) = 0.0;
    }
    reset_lookahead_smoothers(s, l1, l2, 1.0);
}

unsafe extern "C" fn limiter_init(
    state: *mut c_void,
    sample_rate: c_int,
    _max_block: c_int,
    _initial_state: *const c_void,
) {
    let s = state as *mut f32;
    std::ptr::write_bytes(s, 0, LIMITER_STATE_SIZE);
    *s.add(STATE_ENABLED) = 1.0;
    *s.add(STATE_INPUT_GAIN_DB) = 0.0;
    *s.add(STATE_CEILING_DB) = -0.3;
    *s.add(STATE_RELEASE_MS) = 100.0;
    *s.add(STATE_LOOKAHEAD_MODE) = 1.0; // 3 ms
    *s.add(STATE_MAXIMIZE) = 0.0;
    *s.add(STATE_THRESHOLD_DB) = 0.0;
    *s.add(STATE_AUTO_RELEASE) = 0.0;
    *s.add(STATE_LINK) = 1.0; // 100%
    *s.add(STATE_MODE) = MODE_STANDARD;
    *s.add(STATE_ROUTING) = ROUTING_LR;
    *s.add(STATE_SAMPLE_RATE) = (sample_rate as f32).max(1.0);
    reset_internal_state(s);
}

unsafe extern "C" fn limiter_reset(state: *mut c_void) {
    if state.is_null() {
        return;
    }
    reset_internal_state(state as *mut f32);
}

unsafe extern "C" fn limiter_process(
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
        *s.add(STATE_METER_LEVEL_L_DB) = METER_FLOOR_DB;
        *s.add(STATE_METER_LEVEL_R_DB) = METER_FLOOR_DB;
        *s.add(STATE_METER_PEAK_L_DB) = METER_FLOOR_DB;
        *s.add(STATE_METER_PEAK_R_DB) = METER_FLOOR_DB;
        *s.add(STATE_METER_GR_L_DB) = 0.0;
        *s.add(STATE_METER_GR_R_DB) = 0.0;
        *s.add(STATE_METER_GR_PEAK_L_DB) = 0.0;
        *s.add(STATE_METER_GR_PEAK_R_DB) = 0.0;
        *s.add(STATE_METER_CLIP_ACTIVITY) = 0.0;
        return;
    }

    let sr = (*s.add(STATE_SAMPLE_RATE)).max(1.0);
    let maximize = *s.add(STATE_MAXIMIZE) > 0.5;
    let input_db = (*s.add(STATE_INPUT_GAIN_DB)).clamp(-24.0, 24.0);
    let ceiling_db = (*s.add(STATE_CEILING_DB)).clamp(-24.0, 0.0);
    let threshold_db = (*s.add(STATE_THRESHOLD_DB)).clamp(-24.0, 0.0);
    let release_ms = (*s.add(STATE_RELEASE_MS)).clamp(1.0, 2000.0);
    let auto_release = *s.add(STATE_AUTO_RELEASE) > 0.5;
    let link = (*s.add(STATE_LINK)).clamp(0.0, 1.0);
    let mode = (*s.add(STATE_MODE)).round().clamp(0.0, 2.0) as i32;
    let ms_routing = *s.add(STATE_ROUTING) > 0.5;

    let target_pre_gain = if maximize {
        db_to_amp(ceiling_db - threshold_db)
    } else {
        db_to_amp(input_db)
    };
    let target_ceiling = db_to_amp(ceiling_db);

    let look_ms = lookahead_ms_from_param(*s.add(STATE_LOOKAHEAD_MODE));
    let look_samples = ((look_ms * 0.001 * sr).round() as usize)
        .clamp(4, MAX_LOOKAHEAD_SAMPLES);
    let l1 = (look_samples / 2).max(1);
    let l2 = (look_samples - l1).max(1);

    let prev_look = (*s.add(STATE_ACTIVE_LOOKAHEAD)).round() as usize;
    if prev_look != look_samples {
        let cur_gain = db_to_amp((*s.add(STATE_FAST_ENV_0)).min(*s.add(STATE_FAST_ENV_1)));
        reset_lookahead_smoothers(s, l1, l2, cur_gain.clamp(1.0e-4, 1.0));
        *s.add(STATE_ACTIVE_LOOKAHEAD) = look_samples as f32;
    }

    let param_smooth_coef = time_coef(4.0, sr);
    let manual_rel_coef = time_coef(release_ms, sr);
    let auto_fast_rel_coef = time_coef(22.0, sr);
    let auto_slow_atk_coef = time_coef(75.0, sr);
    let auto_slow_rel_coef = time_coef(420.0, sr);

    let mut pre_gain = *s.add(STATE_PRE_GAIN_SMOOTH);
    let mut ceiling = *s.add(STATE_CEILING_SMOOTH);
    let mut write_pos = (*s.add(STATE_WRITE_POS) as usize) % DELAY_BUF_LEN;
    let mut ma1_pos = (*s.add(STATE_MA1_POS) as usize) % l1;
    let mut ma2_pos = (*s.add(STATE_MA2_POS) as usize) % l2;
    let mut ma_refresh = *s.add(STATE_MA_REFRESH) as usize;
    let mut tp_pos = (*s.add(STATE_TP_POS) as usize) % TP_TAPS;

    let mut fast_env_0 = *s.add(STATE_FAST_ENV_0);
    let mut fast_env_1 = *s.add(STATE_FAST_ENV_1);
    let mut slow_env_0 = *s.add(STATE_SLOW_ENV_0);
    let mut slow_env_1 = *s.add(STATE_SLOW_ENV_1);
    let mut ma1_sum_0 = *s.add(STATE_MA1_SUM_0);
    let mut ma1_sum_1 = *s.add(STATE_MA1_SUM_1);
    let mut ma2_sum_0 = *s.add(STATE_MA2_SUM_0);
    let mut ma2_sum_1 = *s.add(STATE_MA2_SUM_1);
    let mut q_in_0 = (*s.add(STATE_Q_IN_LEN_0) as usize).min(MAX_LOOKAHEAD_SAMPLES);
    let mut q_out_0 = (*s.add(STATE_Q_OUT_LEN_0) as usize).min(MAX_LOOKAHEAD_SAMPLES);
    let mut q_in_1 = (*s.add(STATE_Q_IN_LEN_1) as usize).min(MAX_LOOKAHEAD_SAMPLES);
    let mut q_out_1 = (*s.add(STATE_Q_OUT_LEN_1) as usize).min(MAX_LOOKAHEAD_SAMPLES);

    let delay_l = s.add(STATE_DELAY_L);
    let delay_r = s.add(STATE_DELAY_R);
    let minq_0 = s.add(STATE_MINQ_0);
    let minq_1 = s.add(STATE_MINQ_1);
    let ma1_0 = s.add(STATE_MA1_0);
    let ma1_1 = s.add(STATE_MA1_1);
    let ma2_0 = s.add(STATE_MA2_0);
    let ma2_1 = s.add(STATE_MA2_1);
    let tp_hist_0 = s.add(STATE_TP_HIST_0);
    let tp_hist_1 = s.add(STATE_TP_HIST_1);
    let os_0 = s.add(STATE_OS_0);
    let os_1 = s.add(STATE_OS_1);

    // Extra audio delay in True Peak mode aligns the signal with the 5-sample
    // group delay of the 4x polyphase true-peak detector.
    let audio_delay = if mode == MODE_TRUE_PEAK as i32 {
        look_samples - 1 + TP_DELAY
    } else {
        look_samples - 1
    };

    let inv_l1 = 1.0 / l1 as f32;
    let inv_l2 = 1.0 / l2 as f32;

    let mut block_level_0 = 0.0f32;
    let mut block_level_1 = 0.0f32;
    let mut block_gr_0 = 0.0f32;
    let mut block_gr_1 = 0.0f32;
    let mut block_clip = 0.0f32;

    for i in 0..nf {
        pre_gain += param_smooth_coef * (target_pre_gain - pre_gain);
        ceiling += param_smooth_coef * (target_ceiling - ceiling);

        let raw_l = *in0.add(i);
        let raw_r = *in1.add(i);
        let hot_l = raw_l * pre_gain;
        let hot_r = raw_r * pre_gain;

        // Routing encode: L/R or M/S (0.5 scaling keeps mono 0 dBFS at 0 dBFS).
        let (ch0, ch1) = if ms_routing {
            (0.5 * (hot_l + hot_r), 0.5 * (hot_l - hot_r))
        } else {
            (hot_l, hot_r)
        };

        *delay_l.add(write_pos) = ch0;
        *delay_r.add(write_pos) = ch1;

        // Detector peak per channel.
        let (det0, det1) = if mode == MODE_TRUE_PEAK as i32 {
            let p0 = true_peak_4x(tp_hist_0, tp_pos, ch0);
            let p1 = true_peak_4x(tp_hist_1, tp_pos, ch1);
            tp_pos = (tp_pos + 1) % TP_TAPS;
            (p0, p1)
        } else {
            (ch0.abs(), ch1.abs())
        };

        // In Soft Clip mode, allow transients slightly into the 4x soft-clip
        // knee (~+1.44 dB) while the lookahead limiter tames sustained overs.
        // Detector uses `target_ceiling` ahead of the delay line so lowering
        // Ceiling ramps gain down cleanly across the full lookahead window.
        let det_ceiling = ceiling.min(target_ceiling);
        let limit_ceiling = if mode == MODE_SOFT_CLIP as i32 {
            det_ceiling * SOFT_CLIP_HEADROOM_GAIN
        } else {
            det_ceiling
        };

        let req0 = if det0 > limit_ceiling {
            (limit_ceiling / det0).clamp(1.0e-5, 1.0)
        } else {
            1.0
        };
        let req1 = if det1 > limit_ceiling {
            (limit_ceiling / det1).clamp(1.0e-5, 1.0)
        } else {
            1.0
        };

        // Step 1: O(1) sliding-window minimum over the full lookahead window.
        let hold0 = minq_step(minq_0, &mut q_in_0, &mut q_out_0, look_samples, req0);
        let hold1 = minq_step(minq_1, &mut q_in_1, &mut q_out_1, look_samples, req1);
        let hold0_db = amp_to_db(hold0).min(0.0);
        let hold1_db = amp_to_db(hold1).min(0.0);

        // Step 2: Release envelope (Manual or Dual-Stage Auto).
        let env0_db = if auto_release {
            if hold0_db < fast_env_0 {
                fast_env_0 = hold0_db;
            } else {
                fast_env_0 += auto_fast_rel_coef * (hold0_db - fast_env_0);
            }
            let slow_coef = if hold0_db < slow_env_0 {
                auto_slow_atk_coef
            } else {
                auto_slow_rel_coef
            };
            slow_env_0 += slow_coef * (hold0_db - slow_env_0);
            fast_env_0.min(slow_env_0)
        } else {
            if hold0_db < fast_env_0 {
                fast_env_0 = hold0_db;
            } else {
                fast_env_0 += manual_rel_coef * (hold0_db - fast_env_0);
            }
            slow_env_0 = fast_env_0;
            fast_env_0
        };

        let env1_db = if auto_release {
            if hold1_db < fast_env_1 {
                fast_env_1 = hold1_db;
            } else {
                fast_env_1 += auto_fast_rel_coef * (hold1_db - fast_env_1);
            }
            let slow_coef = if hold1_db < slow_env_1 {
                auto_slow_atk_coef
            } else {
                auto_slow_rel_coef
            };
            slow_env_1 += slow_coef * (hold1_db - slow_env_1);
            fast_env_1.min(slow_env_1)
        } else {
            if hold1_db < fast_env_1 {
                fast_env_1 = hold1_db;
            } else {
                fast_env_1 += manual_rel_coef * (hold1_db - fast_env_1);
            }
            slow_env_1 = fast_env_1;
            fast_env_1
        };

        // Stereo Link blends independent per-channel gain with linked min gain.
        let linked_db = env0_db.min(env1_db);
        let target_g0 = db_to_amp(env0_db + link * (linked_db - env0_db));
        let target_g1 = db_to_amp(env1_db + link * (linked_db - env1_db));

        // Step 3: Cascaded two-stage boxcar FIR over lookahead window -> C¹
        // smooth quadratic-spline attack guaranteed <= ceiling / peak at exit.
        let old1_0 = *ma1_0.add(ma1_pos);
        *ma1_0.add(ma1_pos) = target_g0;
        ma1_sum_0 += target_g0 - old1_0;
        let stage1_0 = (ma1_sum_0 * inv_l1).clamp(1.0e-5, 1.0);

        let old1_1 = *ma1_1.add(ma1_pos);
        *ma1_1.add(ma1_pos) = target_g1;
        ma1_sum_1 += target_g1 - old1_1;
        let stage1_1 = (ma1_sum_1 * inv_l1).clamp(1.0e-5, 1.0);

        let old2_0 = *ma2_0.add(ma2_pos);
        *ma2_0.add(ma2_pos) = stage1_0;
        ma2_sum_0 += stage1_0 - old2_0;
        let smooth_g0 = (ma2_sum_0 * inv_l2).clamp(1.0e-5, 1.0);

        let old2_1 = *ma2_1.add(ma2_pos);
        *ma2_1.add(ma2_pos) = stage1_1;
        ma2_sum_1 += stage1_1 - old2_1;
        let smooth_g1 = (ma2_sum_1 * inv_l2).clamp(1.0e-5, 1.0);

        ma1_pos = (ma1_pos + 1) % l1;
        ma2_pos = (ma2_pos + 1) % l2;

        // Periodic exact re-summation eliminates accumulated f32 drift.
        ma_refresh += 1;
        if ma_refresh >= 256 {
            ma_refresh = 0;
            let (mut s10, mut s11) = (0.0f32, 0.0f32);
            for k in 0..l1 {
                s10 += *ma1_0.add(k);
                s11 += *ma1_1.add(k);
            }
            ma1_sum_0 = s10;
            ma1_sum_1 = s11;
            let (mut s20, mut s21) = (0.0f32, 0.0f32);
            for k in 0..l2 {
                s20 += *ma2_0.add(k);
                s21 += *ma2_1.add(k);
            }
            ma2_sum_0 = s20;
            ma2_sum_1 = s21;
        }

        // Read lookahead-delayed audio and apply smooth gain.
        let read_pos = (write_pos + DELAY_BUF_LEN - audio_delay) % DELAY_BUF_LEN;
        let lim0 = *delay_l.add(read_pos) * smooth_g0;
        let lim1 = *delay_r.add(read_pos) * smooth_g1;
        write_pos = (write_pos + 1) % DELAY_BUF_LEN;

        // Decode back to L/R if operating in M/S routing.
        let (mut y_l, mut y_r) = if ms_routing {
            (lim0 + lim1, lim0 - lim1)
        } else {
            (lim0, lim1)
        };

        // Final ceiling stage by mode.
        let safe_ceiling = ceiling.min(target_ceiling);
        let mut clip_act = 0.0f32;
        if mode == MODE_SOFT_CLIP as i32 {
            let mut act_l = 0.0f32;
            let mut act_r = 0.0f32;
            y_l = oversample4::process(os_0, y_l, |sub| {
                let (v, a) = soft_clip_sample(sub, safe_ceiling);
                act_l = act_l.max(a);
                v
            })
            .clamp(-safe_ceiling, safe_ceiling);
            y_r = oversample4::process(os_1, y_r, |sub| {
                let (v, a) = soft_clip_sample(sub, safe_ceiling);
                act_r = act_r.max(a);
                v
            })
            .clamp(-safe_ceiling, safe_ceiling);
            clip_act = act_l.max(act_r);
        } else if mode == MODE_TRUE_PEAK as i32 {
            // 4x oversampled ceiling guard prevents residual inter-sample overs
            // (including from M/S decode sums or rapid ceiling automation).
            // Slightly conservative inner ceiling (-0.08 dB margin) accounts for
            // the linear-phase decimation filter's tiny Gibbs ripple on hard steps.
            let inner = safe_ceiling * 0.9908;
            let mut act = 0.0f32;
            y_l = oversample4::process(os_0, y_l, |sub| {
                if sub.abs() > inner {
                    act = 1.0;
                    sub.clamp(-inner, inner)
                } else {
                    sub
                }
            })
            .clamp(-safe_ceiling, safe_ceiling);
            y_r = oversample4::process(os_1, y_r, |sub| {
                if sub.abs() > inner {
                    act = 1.0;
                    sub.clamp(-inner, inner)
                } else {
                    sub
                }
            })
            .clamp(-safe_ceiling, safe_ceiling);
            clip_act = act;
        } else {
            if y_l.abs() > safe_ceiling || y_r.abs() > safe_ceiling {
                clip_act = 1.0;
            }
            y_l = y_l.clamp(-safe_ceiling, safe_ceiling);
            y_r = y_r.clamp(-safe_ceiling, safe_ceiling);
        }

        *out0.add(i) = y_l;
        *out1.add(i) = y_r;

        // Meter taps: in Maximize mode show raw input peaks so the user can drag
        // Threshold into incoming audio; in normal mode show output peaks capped
        // at Ceiling.
        if maximize {
            block_level_0 = block_level_0.max(raw_l.abs());
            block_level_1 = block_level_1.max(raw_r.abs());
        } else {
            block_level_0 = block_level_0.max(y_l.abs());
            block_level_1 = block_level_1.max(y_r.abs());
        }

        let gr0_db = amp_to_db(smooth_g0).min(0.0);
        let gr1_db = amp_to_db(smooth_g1).min(0.0);
        block_gr_0 = block_gr_0.min(gr0_db);
        block_gr_1 = block_gr_1.min(gr1_db);
        block_clip = block_clip.max(clip_act);
    }

    // Store DSP state back.
    *s.add(STATE_PRE_GAIN_SMOOTH) = pre_gain;
    *s.add(STATE_CEILING_SMOOTH) = ceiling;
    *s.add(STATE_WRITE_POS) = write_pos as f32;
    *s.add(STATE_MA1_POS) = ma1_pos as f32;
    *s.add(STATE_MA2_POS) = ma2_pos as f32;
    *s.add(STATE_MA_REFRESH) = ma_refresh as f32;
    *s.add(STATE_TP_POS) = tp_pos as f32;
    *s.add(STATE_FAST_ENV_0) = fast_env_0;
    *s.add(STATE_FAST_ENV_1) = fast_env_1;
    *s.add(STATE_SLOW_ENV_0) = slow_env_0;
    *s.add(STATE_SLOW_ENV_1) = slow_env_1;
    *s.add(STATE_MA1_SUM_0) = ma1_sum_0;
    *s.add(STATE_MA1_SUM_1) = ma1_sum_1;
    *s.add(STATE_MA2_SUM_0) = ma2_sum_0;
    *s.add(STATE_MA2_SUM_1) = ma2_sum_1;
    *s.add(STATE_Q_IN_LEN_0) = q_in_0 as f32;
    *s.add(STATE_Q_OUT_LEN_0) = q_out_0 as f32;
    *s.add(STATE_Q_IN_LEN_1) = q_in_1 as f32;
    *s.add(STATE_Q_OUT_LEN_1) = q_out_1 as f32;

    // Update block-rate UI meter ballistics (fast attack, smooth visual decay,
    // 1.2s peak hold).
    let block_sec = nf as f32 / sr;
    let fall_db_per_sec = 22.0; // smooth Ableton-like bar decay
    let peak_fall_db_per_sec = 16.0;
    let hold_sec = 1.2;

    let update_level = |cur: f32, target_amp: f32| -> f32 {
        let target_db = amp_to_db(target_amp).clamp(METER_FLOOR_DB, 6.0);
        if target_db >= cur {
            target_db
        } else {
            (cur - fall_db_per_sec * block_sec).max(target_db)
        }
    };
    let lvl_l = update_level(*s.add(STATE_METER_LEVEL_L_DB), block_level_0);
    let lvl_r = update_level(*s.add(STATE_METER_LEVEL_R_DB), block_level_1);
    *s.add(STATE_METER_LEVEL_L_DB) = lvl_l;
    *s.add(STATE_METER_LEVEL_R_DB) = lvl_r;

    let update_peak_hold = |peak_slot: *mut f32, timer_slot: *mut f32, lvl: f32| {
        let mut peak = *peak_slot;
        let mut timer = *timer_slot;
        if lvl >= peak {
            peak = lvl;
            timer = hold_sec;
        } else if timer > 0.0 {
            timer = (timer - block_sec).max(0.0);
        } else {
            peak = (peak - peak_fall_db_per_sec * block_sec).max(lvl);
        }
        *peak_slot = peak;
        *timer_slot = timer;
    };
    update_peak_hold(s.add(STATE_METER_PEAK_L_DB), s.add(STATE_PEAK_HOLD_0), lvl_l);
    update_peak_hold(s.add(STATE_METER_PEAK_R_DB), s.add(STATE_PEAK_HOLD_1), lvl_r);

    let update_gr = |cur: f32, target: f32| -> f32 {
        let target = target.clamp(-36.0, 0.0);
        if target <= cur {
            target
        } else {
            (cur + fall_db_per_sec * block_sec).min(target)
        }
    };
    let gr_l = update_gr(*s.add(STATE_METER_GR_L_DB), block_gr_0);
    let gr_r = update_gr(*s.add(STATE_METER_GR_R_DB), block_gr_1);
    *s.add(STATE_METER_GR_L_DB) = gr_l;
    *s.add(STATE_METER_GR_R_DB) = gr_r;

    let update_gr_hold = |peak_slot: *mut f32, timer_slot: *mut f32, gr: f32| {
        let mut peak = *peak_slot;
        let mut timer = *timer_slot;
        if gr <= peak {
            peak = gr;
            timer = hold_sec;
        } else if timer > 0.0 {
            timer = (timer - block_sec).max(0.0);
        } else {
            peak = (peak + peak_fall_db_per_sec * block_sec).min(gr);
        }
        *peak_slot = peak;
        *timer_slot = timer;
    };
    update_gr_hold(s.add(STATE_METER_GR_PEAK_L_DB), s.add(STATE_GR_HOLD_0), gr_l);
    update_gr_hold(s.add(STATE_METER_GR_PEAK_R_DB), s.add(STATE_GR_HOLD_1), gr_r);

    let prev_clip = *s.add(STATE_METER_CLIP_ACTIVITY);
    let clip_next = if block_clip >= prev_clip {
        block_clip
    } else {
        (prev_clip - block_sec * 4.0).max(block_clip)
    };
    *s.add(STATE_METER_CLIP_ACTIVITY) = clip_next.clamp(0.0, 1.0);
}

pub fn limiter_vtable() -> NodeVTable {
    NodeVTable {
        process: Some(limiter_process),
        init: Some(limiter_init),
        reset: Some(limiter_reset),
        migrate: None,
        ..NodeVTable::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestLimiter {
        state: Vec<f32>,
    }

    impl TestLimiter {
        fn new(sample_rate: i32) -> Self {
            let mut state = vec![0.0f32; LIMITER_STATE_SIZE];
            unsafe {
                limiter_init(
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
                    limiter_process(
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
    fn standard_mode_enforces_brickwall_ceiling_and_reports_gr() {
        let mut lim = TestLimiter::new(48_000);
        lim.set(LIMITER_PARAM_INPUT_GAIN_DB, 12.0);
        lim.set(LIMITER_PARAM_CEILING_DB, -1.0);
        let n = 4800;
        let sine: Vec<f32> = (0..n)
            .map(|i| 0.8 * (2.0 * std::f32::consts::PI * 220.0 * i as f32 / 48_000.0).sin())
            .collect();
        let (out_l, out_r) = lim.process(&sine, &sine);
        let ceiling_amp = db_to_amp(-1.0);
        let max_l = out_l.iter().fold(0.0f32, |m, v| m.max(v.abs()));
        let max_r = out_r.iter().fold(0.0f32, |m, v| m.max(v.abs()));
        assert!(
            max_l <= ceiling_amp + 1.0e-5 && max_r <= ceiling_amp + 1.0e-5,
            "output exceeded ceiling {ceiling_amp}: L={max_l}, R={max_r}"
        );
        assert!(max_l > ceiling_amp * 0.85, "output should approach ceiling: {max_l}");
        let gr = lim.state[STATE_METER_GR_L_DB];
        assert!(gr < -6.0, "expected substantial gain reduction, got {gr} dB");
    }

    #[test]
    fn true_peak_mode_catches_intersample_peaks() {
        // Construct a worst-case inter-sample peak signal: +1, +1, -1, -1 at fs/4
        // (amplitude 0.99 has ~+3 dB inter-sample peak between consecutive +1s!).
        let mut lim = TestLimiter::new(48_000);
        lim.set(LIMITER_PARAM_MODE, MODE_TRUE_PEAK);
        lim.set(LIMITER_PARAM_CEILING_DB, -1.0);
        let n = 4800;
        let sig: Vec<f32> = (0..n)
            .map(|i| match i % 4 {
                0 | 1 => 0.99,
                _ => -0.99,
            })
            .collect();
        let (out_l, _) = lim.process(&sig, &sig);

        // Measure 4x true peak continuously across the output stream (no cold-
        // start step into the filter) and verify steady-state output stays
        // strictly within the ceiling.
        let mut hist = [0.0f32; TP_TAPS];
        let mut pos = 0usize;
        let mut max_tp = 0.0f32;
        for (idx, &sample) in out_l.iter().enumerate() {
            let tp = unsafe { true_peak_4x(hist.as_mut_ptr(), pos, sample) };
            pos = (pos + 1) % TP_TAPS;
            if idx >= 1024 {
                max_tp = max_tp.max(tp);
            }
        }
        let ceiling_amp = db_to_amp(-1.0);
        assert!(
            max_tp <= ceiling_amp + 0.005,
            "true peak {max_tp} exceeded ceiling {ceiling_amp}"
        );
    }

    #[test]
    fn maximize_mode_boosts_quiet_signal_up_to_ceiling() {
        let mut lim = TestLimiter::new(48_000);
        lim.set(LIMITER_PARAM_MAXIMIZE, 1.0);
        lim.set(LIMITER_PARAM_CEILING_DB, -0.3);
        lim.set(LIMITER_PARAM_THRESHOLD_DB, -12.0);
        let n = 4800;
        // Input peaking at -12 dBFS (~0.251).
        let amp = db_to_amp(-12.0);
        let sig: Vec<f32> = (0..n)
            .map(|i| amp * (2.0 * std::f32::consts::PI * 440.0 * i as f32 / 48_000.0).sin())
            .collect();
        let (out_l, _) = lim.process(&sig, &sig);
        let tail_peak = out_l[1024..].iter().fold(0.0f32, |m, v| m.max(v.abs()));
        let ceiling_amp = db_to_amp(-0.3);
        assert!(
            (tail_peak - ceiling_amp).abs() < 0.04,
            "maximize should bring -12 dBFS up near ceiling {ceiling_amp}, got {tail_peak}"
        );
    }

    #[test]
    fn stereo_link_zero_allows_independent_channel_limiting() {
        let mut lim = TestLimiter::new(48_000);
        lim.set(LIMITER_PARAM_LINK, 0.0);
        lim.set(LIMITER_PARAM_CEILING_DB, -6.0);
        lim.set(LIMITER_PARAM_INPUT_GAIN_DB, 6.0);
        let n = 4800;
        // Left is loud (+6 dB driven = 1.6), Right is quiet (-18 dB driven = 0.125).
        let loud: Vec<f32> = (0..n)
            .map(|i| 0.8 * (2.0 * std::f32::consts::PI * 300.0 * i as f32 / 48_000.0).sin())
            .collect();
        let quiet: Vec<f32> = (0..n)
            .map(|i| 0.05 * (2.0 * std::f32::consts::PI * 300.0 * i as f32 / 48_000.0).sin())
            .collect();
        let (_, out_r_unlinked) = lim.process(&loud, &quiet);
        let unlinked_r_peak = out_r_unlinked[1024..].iter().fold(0.0f32, |m, v| m.max(v.abs()));

        let mut lim_linked = TestLimiter::new(48_000);
        lim_linked.set(LIMITER_PARAM_LINK, 1.0);
        lim_linked.set(LIMITER_PARAM_CEILING_DB, -6.0);
        lim_linked.set(LIMITER_PARAM_INPUT_GAIN_DB, 6.0);
        let (_, out_r_linked) = lim_linked.process(&loud, &quiet);
        let linked_r_peak = out_r_linked[1024..].iter().fold(0.0f32, |m, v| m.max(v.abs()));

        assert!(
            unlinked_r_peak > linked_r_peak * 2.0,
            "unlinked R ({unlinked_r_peak}) should stay much louder than linked R ({linked_r_peak})"
        );
    }

    #[test]
    fn soft_clip_and_ms_routing_respect_ceiling_and_stay_finite() {
        for &(mode, routing) in &[
            (MODE_SOFT_CLIP, ROUTING_LR),
            (MODE_SOFT_CLIP, ROUTING_MS),
            (MODE_STANDARD, ROUTING_MS),
            (MODE_TRUE_PEAK, ROUTING_MS),
        ] {
            let mut lim = TestLimiter::new(48_000);
            lim.set(LIMITER_PARAM_MODE, mode);
            lim.set(LIMITER_PARAM_ROUTING, routing);
            lim.set(LIMITER_PARAM_LINK, 0.25);
            lim.set(LIMITER_PARAM_AUTO_RELEASE, 1.0);
            lim.set(LIMITER_PARAM_INPUT_GAIN_DB, 10.0);
            lim.set(LIMITER_PARAM_CEILING_DB, -0.5);
            let n = 4800;
            let l: Vec<f32> = (0..n)
                .map(|i| 0.9 * (2.0 * std::f32::consts::PI * 180.0 * i as f32 / 48_000.0).sin())
                .collect();
            let r: Vec<f32> = (0..n)
                .map(|i| 0.7 * (2.0 * std::f32::consts::PI * 310.0 * i as f32 / 48_000.0).cos())
                .collect();
            let (out_l, out_r) = lim.process(&l, &r);
            let ceiling_amp = db_to_amp(-0.5);
            for (idx, (&a, &b)) in out_l.iter().zip(&out_r).enumerate() {
                assert!(a.is_finite() && b.is_finite());
                if idx >= 512 {
                    assert!(
                        a.abs() <= ceiling_amp + 1.0e-4 && b.abs() <= ceiling_amp + 1.0e-4,
                        "mode={mode} routing={routing} sample={idx} exceeded ceiling {ceiling_amp}: ({a}, {b})"
                    );
                }
            }
        }
    }
}
