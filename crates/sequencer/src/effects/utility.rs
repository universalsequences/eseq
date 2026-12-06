//! "Utility": a clean gain/trim/pan/width/phase/mute insert (spores-spec
//! §8.1). `gain` is the target of fast macro moves (Spores' card crossfade)
//! and `trim` holds a loudness match, so the track fader stays the user's.
//!
//! Signal order: phase invert per input channel, then mid/side width, then a
//! balance pan, then gain x trim x mute. Everything that scales the signal
//! (per-channel gain, invert sign, width) glides through a per-sample
//! one-pole (5 ms time constant), so parameters may jump between blocks, or
//! sweep at macro rate, without zipper noise or clicks. The smoothers keep
//! their distance to the target, not the value: a float32 one-pole stalls
//! ~1e-5 short of its target once each step rounds away, the distance
//! decays to exactly zero.

use crate::audiograph::NodeVTable;
use std::os::raw::{c_int, c_void};

const STATE_ENABLED: usize = 0;
const STATE_GAIN_DB: usize = 1;
const STATE_TRIM_DB: usize = 2;
const STATE_PAN: usize = 3;
const STATE_WIDTH: usize = 4;
const STATE_INVERT_L: usize = 5;
const STATE_INVERT_R: usize = 6;
const STATE_MUTE: usize = 7;
const STATE_SAMPLE_RATE: usize = 8;
const STATE_SMOOTH_GAIN_L: usize = 9;
const STATE_SMOOTH_GAIN_R: usize = 10;
const STATE_SMOOTH_SIGN_L: usize = 11;
const STATE_SMOOTH_SIGN_R: usize = 12;
const STATE_SMOOTH_WIDTH: usize = 13;
/// The targets the smoothers were last aiming at (same order as SMOOTHED).
const STATE_LAST_TARGET: usize = 14;
/// Modulation depths: [`MOD_TARGETS`] x four modulator slots, target-major
/// (gain's four slots, then trim's, …).
const STATE_MOD_DEPTH: usize = STATE_LAST_TARGET + 5;
pub const UTILITY_STATE_SIZE: usize = STATE_MOD_DEPTH + MOD_TARGETS * MOD_SLOTS;

/// The modulatable params, in depth order: gain (dB), trim (dB), pan,
/// width (ratio).
pub const MOD_TARGETS: usize = 4;
pub const MOD_SLOTS: usize = 4;
/// Each target's depth range (a full-scale modulator moves it this far).
pub const MOD_DEPTH_RANGE: [f32; MOD_TARGETS] = [
    GAIN_MAX_DB - GAIN_FLOOR_DB,
    2.0 * TRIM_RANGE_DB,
    2.0,
    WIDTH_MAX,
];

/// The node param of slot `slot` (0-based)'s depth on target `target`.
pub const fn utility_param_mod_depth(target: usize, slot: usize) -> u64 {
    (STATE_MOD_DEPTH + target * MOD_SLOTS + slot) as u64
}

pub const UTILITY_PARAM_ENABLED: u64 = STATE_ENABLED as u64;
pub const UTILITY_PARAM_GAIN_DB: u64 = STATE_GAIN_DB as u64;
pub const UTILITY_PARAM_TRIM_DB: u64 = STATE_TRIM_DB as u64;
pub const UTILITY_PARAM_PAN: u64 = STATE_PAN as u64;
pub const UTILITY_PARAM_WIDTH: u64 = STATE_WIDTH as u64;
pub const UTILITY_PARAM_INVERT_L: u64 = STATE_INVERT_L as u64;
pub const UTILITY_PARAM_INVERT_R: u64 = STATE_INVERT_R as u64;
pub const UTILITY_PARAM_MUTE: u64 = STATE_MUTE as u64;

/// `gain` at or below this is silence (the knob's -inf end).
pub const GAIN_FLOOR_DB: f32 = -70.0;
pub const GAIN_MAX_DB: f32 = 12.0;
pub const TRIM_RANGE_DB: f32 = 24.0;
pub const WIDTH_MAX: f32 = 2.0;
const SMOOTH_TAU_SEC: f32 = 0.005;

#[inline]
fn finite_or(value: f32, fallback: f32) -> f32 {
    if value.is_finite() {
        value
    } else {
        fallback
    }
}

/// Linear amplitude of `gain` dB (silence at the floor) plus `trim` dB.
pub fn gain_amp(gain_db: f32, trim_db: f32) -> f32 {
    let gain_db = finite_or(gain_db, 0.0).min(GAIN_MAX_DB);
    if gain_db <= GAIN_FLOOR_DB {
        return 0.0;
    }
    let trim_db = finite_or(trim_db, 0.0).clamp(-TRIM_RANGE_DB, TRIM_RANGE_DB);
    10.0_f32.powf((gain_db + trim_db) / 20.0)
}

/// Balance pan law: unity at centre; moving towards one side fades the
/// other channel on a quarter cosine (-3 dB at +-0.5, silent at +-1). The
/// near side never boosts.
pub fn pan_gains(pan: f32) -> (f32, f32) {
    let pan = finite_or(pan, 0.0).clamp(-1.0, 1.0);
    let half_pi = std::f32::consts::FRAC_PI_2;
    let left = if pan > 0.0 { (pan * half_pi).cos() } else { 1.0 };
    let right = if pan < 0.0 { (-pan * half_pi).cos() } else { 1.0 };
    (left, right)
}

unsafe fn targets(s: *const f32) -> [f32; 5] {
    let mute = *s.add(STATE_MUTE) > 0.5;
    let amp = if mute {
        0.0
    } else {
        gain_amp(*s.add(STATE_GAIN_DB), *s.add(STATE_TRIM_DB))
    };
    let (pan_l, pan_r) = pan_gains(*s.add(STATE_PAN));
    let sign = |idx: usize| if *s.add(idx) > 0.5 { -1.0 } else { 1.0 };
    [
        amp * pan_l,
        amp * pan_r,
        sign(STATE_INVERT_L),
        sign(STATE_INVERT_R),
        finite_or(*s.add(STATE_WIDTH), 1.0).clamp(0.0, WIDTH_MAX),
    ]
}

/// Per smoother: the remaining distance to its target (value = target - distance).
const SMOOTHED: [usize; 5] = [
    STATE_SMOOTH_GAIN_L,
    STATE_SMOOTH_GAIN_R,
    STATE_SMOOTH_SIGN_L,
    STATE_SMOOTH_SIGN_R,
    STATE_SMOOTH_WIDTH,
];

unsafe extern "C" fn utility_init(
    state: *mut c_void,
    sample_rate: c_int,
    _max_block: c_int,
    _initial_state: *const c_void,
) {
    let s = state as *mut f32;
    *s.add(STATE_ENABLED) = 1.0;
    *s.add(STATE_GAIN_DB) = 0.0;
    *s.add(STATE_TRIM_DB) = 0.0;
    *s.add(STATE_PAN) = 0.0;
    *s.add(STATE_WIDTH) = 1.0;
    *s.add(STATE_INVERT_L) = 0.0;
    *s.add(STATE_INVERT_R) = 0.0;
    *s.add(STATE_MUTE) = 0.0;
    *s.add(STATE_SAMPLE_RATE) = sample_rate as f32;
    for depth in 0..MOD_TARGETS * MOD_SLOTS {
        *s.add(STATE_MOD_DEPTH + depth) = 0.0;
    }
    // Start settled on the defaults: a freshly inserted Utility is unity.
    let t = targets(s);
    for (j, slot) in SMOOTHED.iter().enumerate() {
        *s.add(*slot) = 0.0;
        *s.add(STATE_LAST_TARGET + j) = t[j];
    }
}

unsafe extern "C" fn utility_process(
    inp: *const *mut f32,
    out: *const *mut f32,
    nframes: c_int,
    state: *mut c_void,
    _buffers: *mut c_void,
) {
    let s = state as *mut f32;
    if *s.add(STATE_ENABLED) <= 0.5 {
        crate::effects::silence::passthrough(inp, out, 2, nframes);
        return;
    }
    let nf = nframes.max(0) as usize;
    let in0 = *inp.add(0);
    let in1 = *inp.add(1);
    let out0 = *out.add(0);
    let out1 = *out.add(1);

    let sr = finite_or(*s.add(STATE_SAMPLE_RATE), 48_000.0).max(1.0);
    let k = 1.0 - (-1.0 / (SMOOTH_TAU_SEC * sr)).exp();
    let decay = 1.0 - k;
    let base = targets(s);

    // Modulation (inputs 2.. are the four slots' signals, 0..1): only the
    // depths set cost anything. A modulated target follows its signal
    // sample by sample; the smoothers glide every jump between blocks.
    let mut depths = [[0.0f32; MOD_SLOTS]; MOD_TARGETS];
    let mut modulated = false;
    for (target_idx, row) in depths.iter_mut().enumerate() {
        for (slot, depth) in row.iter_mut().enumerate() {
            *depth = finite_or(
                *s.add(utility_param_mod_depth(target_idx, slot) as usize),
                0.0,
            );
            modulated |= *depth != 0.0;
        }
    }
    // The host wires the four inputs; read them only when a depth is set.
    let mod_inputs: [*mut f32; MOD_SLOTS] = if modulated {
        std::array::from_fn(|slot| *inp.add(2 + slot))
    } else {
        [std::ptr::null_mut(); MOD_SLOTS]
    };
    let modulated = modulated && nf > 0 && mod_inputs.iter().all(|input| !input.is_null());

    // Only the modulated groups recompute: the level (gain and trim, one
    // powf), the pan law (cos) and the width (an add). Gain at its floor
    // (-inf) stays silent whatever modulates it.
    let row_set = |row: usize| depths[row].iter().any(|depth| *depth != 0.0);
    let (amp_mod, pan_mod, width_mod) = (row_set(0) || row_set(1), row_set(2), row_set(3));
    let silent = *s.add(STATE_MUTE) > 0.5 || finite_or(*s.add(STATE_GAIN_DB), 0.0) <= GAIN_FLOOR_DB;
    let (gain_db, trim_db, pan, width) = (
        *s.add(STATE_GAIN_DB),
        *s.add(STATE_TRIM_DB),
        *s.add(STATE_PAN),
        finite_or(*s.add(STATE_WIDTH), 1.0),
    );
    let base_amp = if silent {
        0.0
    } else {
        gain_amp(gain_db, trim_db)
    };
    let base_pan = pan_gains(pan);
    let target_at = |i: usize| -> [f32; 5] {
        if !modulated {
            return base;
        }
        let signals: [f32; MOD_SLOTS] =
            std::array::from_fn(|slot| finite_or(*mod_inputs[slot].add(i), 0.0).clamp(0.0, 1.0));
        let offset = |row: usize| {
            depths[row]
                .iter()
                .zip(signals)
                .map(|(depth, signal)| depth * signal)
                .sum::<f32>()
        };
        let amp = if amp_mod && !silent {
            gain_amp(gain_db + offset(0), trim_db + offset(1))
        } else {
            base_amp
        };
        let (pan_l, pan_r) = if pan_mod {
            pan_gains(pan + offset(2))
        } else {
            base_pan
        };
        let width = if width_mod {
            (width + offset(3)).clamp(0.0, WIDTH_MAX)
        } else {
            base[4]
        };
        [amp * pan_l, amp * pan_r, base[2], base[3], width]
    };

    // A target that moved since the last block (a param, or modulation
    // switching on or off) widens the distance by the move, so the output
    // continues from where it was. The last target kept is the last
    // sample's effective one.
    let first = target_at(0);
    let mut dist = [0.0f32; 5];
    for (j, slot) in SMOOTHED.iter().enumerate() {
        let last = finite_or(*s.add(STATE_LAST_TARGET + j), first[j]);
        dist[j] = finite_or(*s.add(*slot), 0.0) + (first[j] - last);
    }

    let mut v = [0.0f32; 5];
    let mut target = first;
    for i in 0..nf {
        if modulated && i > 0 {
            target = target_at(i);
        }
        for j in 0..5 {
            dist[j] *= decay;
            if dist[j].abs() < 1.0e-12 {
                dist[j] = 0.0;
            }
            v[j] = target[j] - dist[j];
        }
        let l = *in0.add(i) * v[2];
        let r = *in1.add(i) * v[3];
        let mid = 0.5 * (l + r);
        let side = 0.5 * (l - r) * v[4];
        *out0.add(i) = (mid + side) * v[0];
        *out1.add(i) = (mid - side) * v[1];
    }

    for (j, slot) in SMOOTHED.iter().enumerate() {
        *s.add(*slot) = dist[j];
        *s.add(STATE_LAST_TARGET + j) = target[j];
    }
}

pub fn utility_vtable() -> NodeVTable {
    NodeVTable {
        process: Some(utility_process),
        init: Some(utility_init),
        reset: None,
        migrate: None,
        ..NodeVTable::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SR: i32 = 48_000;

    fn state() -> Vec<f32> {
        let mut state = vec![0.0; UTILITY_STATE_SIZE];
        unsafe { utility_init(state.as_mut_ptr().cast(), SR, 512, std::ptr::null()) };
        state
    }

    fn run(state: &mut [f32], left: &[f32], right: &[f32]) -> (Vec<f32>, Vec<f32>) {
        let n = left.len();
        let mut in_l = left.to_vec();
        let mut in_r = right.to_vec();
        let mut out_l = vec![0.0f32; n];
        let mut out_r = vec![0.0f32; n];
        let inputs = [in_l.as_mut_ptr(), in_r.as_mut_ptr()];
        let outputs = [out_l.as_mut_ptr(), out_r.as_mut_ptr()];
        unsafe {
            utility_process(
                inputs.as_ptr(),
                outputs.as_ptr(),
                n as c_int,
                state.as_mut_ptr().cast(),
                std::ptr::null_mut(),
            );
        }
        (out_l, out_r)
    }

    /// `run` with the four modulation inputs held at `signals`.
    fn run_modulated(
        state: &mut [f32],
        left: &[f32],
        right: &[f32],
        signals: [f32; MOD_SLOTS],
    ) -> (Vec<f32>, Vec<f32>) {
        let n = left.len();
        let mut in_l = left.to_vec();
        let mut in_r = right.to_vec();
        let mut mods: Vec<Vec<f32>> = signals.iter().map(|value| vec![*value; n]).collect();
        let mut out_l = vec![0.0f32; n];
        let mut out_r = vec![0.0f32; n];
        let mut inputs = vec![in_l.as_mut_ptr(), in_r.as_mut_ptr()];
        inputs.extend(mods.iter_mut().map(|m| m.as_mut_ptr()));
        let outputs = [out_l.as_mut_ptr(), out_r.as_mut_ptr()];
        unsafe {
            utility_process(
                inputs.as_ptr(),
                outputs.as_ptr(),
                n as c_int,
                state.as_mut_ptr().cast(),
                std::ptr::null_mut(),
            );
        }
        (out_l, out_r)
    }

    /// A slot's depth moves its param by depth x signal: -6 dB of gain on
    /// slot 2 at full signal halves the level; pan on slot 1 fully right
    /// silences the left; with no depth the inputs change nothing.
    #[test]
    fn modulation_slots_move_gain_and_pan() {
        let ones = vec![1.0f32; 4096];
        let level = |out: &[f32]| out[out.len() - 1];

        let mut s = state();
        let (l, _) = run_modulated(&mut s, &ones, &ones, [1.0; MOD_SLOTS]);
        assert!(
            (level(&l) - 1.0).abs() < 1e-4,
            "no depth: unity, {}",
            level(&l)
        );

        let mut s = state();
        s[utility_param_mod_depth(0, 1) as usize] = -6.0206;
        let (l, r) = run_modulated(&mut s, &ones, &ones, [0.0, 1.0, 0.0, 0.0]);
        assert!(
            (level(&l) - 0.5).abs() < 1e-3 && (level(&r) - 0.5).abs() < 1e-3,
            "{} {}",
            level(&l),
            level(&r)
        );
        let (l, _) = run_modulated(&mut s, &ones, &ones, [0.0, 0.5, 0.0, 0.0]);
        assert!(
            (level(&l) - 10f32.powf(-3.0103 / 20.0)).abs() < 1e-3,
            "half signal, half depth: {}",
            level(&l)
        );

        let mut s = state();
        s[utility_param_mod_depth(2, 0) as usize] = 1.0;
        let (l, r) = run_modulated(&mut s, &ones, &ones, [1.0, 0.0, 0.0, 0.0]);
        assert!(
            level(&l).abs() < 1e-4 && (level(&r) - 1.0).abs() < 1e-4,
            "{} {}",
            level(&l),
            level(&r)
        );
    }

    /// Modulation switched off mid-stream glides back instead of jumping,
    /// and gain at -inf stays silent however it is modulated.
    #[test]
    fn modulation_off_glides_and_minus_inf_stays_silent() {
        let ones = vec![1.0f32; 4096];
        let mut s = state();
        s[utility_param_mod_depth(0, 0) as usize] = -12.0;
        let (l, _) = run_modulated(&mut s, &ones, &ones, [1.0, 0.0, 0.0, 0.0]);
        let held = l[l.len() - 1];
        assert!((held - 10f32.powf(-12.0 / 20.0)).abs() < 1e-3, "{held}");
        s[utility_param_mod_depth(0, 0) as usize] = 0.0;
        let (l, _) = run(&mut s, &ones[..64], &ones[..64]);
        assert!(
            (l[0] - held).abs() < 0.02,
            "first sample {} continues from {held}",
            l[0]
        );

        let mut s = state();
        s[STATE_GAIN_DB] = GAIN_FLOOR_DB;
        s[utility_param_mod_depth(0, 0) as usize] = 40.0;
        let (l, _) = run_modulated(&mut s, &ones, &ones, [1.0, 0.0, 0.0, 0.0]);
        // (From unity it glides down first.)
        assert!(
            l[l.len() - 256..].iter().all(|x| x.abs() < 1e-6),
            "-inf is silent"
        );
    }

    fn noise(n: usize, seed: u32) -> Vec<f32> {
        let mut x = seed;
        (0..n)
            .map(|_| {
                x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (x >> 8) as f32 / (1u32 << 24) as f32 * 2.0 - 1.0
            })
            .collect()
    }

    /// Settle the smoothers on the current params (1 s of silence).
    fn settle(state: &mut [f32]) {
        let z = vec![0.0f32; SR as usize];
        run(state, &z, &z);
    }

    #[test]
    fn defaults_are_unity() {
        let mut st = state();
        let (l, r) = (noise(1024, 1), noise(1024, 2));
        let (ol, or) = run(&mut st, &l, &r);
        for i in 0..l.len() {
            // mid + side with width 1 reconstructs within an ulp.
            assert!((ol[i] - l[i]).abs() <= 1e-6, "{i}: {} vs {}", ol[i], l[i]);
            assert!((or[i] - r[i]).abs() <= 1e-6, "{i}: {} vs {}", or[i], r[i]);
        }
    }

    #[test]
    fn gain_and_trim_add_in_db_and_floor_is_silence() {
        assert_eq!(gain_amp(0.0, 0.0), 1.0);
        assert!((gain_amp(-6.0, 0.0) - 0.501_187).abs() < 1e-5);
        assert!((gain_amp(-6.0, 6.0) - 1.0).abs() < 1e-6);
        assert!((gain_amp(12.0, 0.0) - 3.981_072).abs() < 1e-4);
        assert_eq!(gain_amp(GAIN_FLOOR_DB, 24.0), 0.0);
        assert_eq!(gain_amp(f32::NEG_INFINITY, 0.0), 1.0, "non-finite falls back to unity");

        let mut st = state();
        st[STATE_GAIN_DB] = -6.0;
        st[STATE_TRIM_DB] = -3.0;
        settle(&mut st);
        let (ol, _) = run(&mut st, &[1.0; 8], &[1.0; 8]);
        assert!((ol[7] - 10f32.powf(-9.0 / 20.0)).abs() < 1e-5);

        st[STATE_MUTE] = 1.0;
        settle(&mut st);
        let (ol, or) = run(&mut st, &[1.0; 8], &[1.0; 8]);
        assert!(ol[7].abs() < 1e-6 && or[7].abs() < 1e-6, "mute silences");
    }

    #[test]
    fn pan_law_is_balance_with_minus_3_db_at_half() {
        assert_eq!(pan_gains(0.0), (1.0, 1.0));
        assert_eq!(pan_gains(1.0).1, 1.0);
        assert!(pan_gains(1.0).0.abs() < 1e-6);
        assert!(pan_gains(-1.0).1.abs() < 1e-6);
        let (l, r) = pan_gains(0.5);
        assert!((20.0 * l.log10() + 3.0103).abs() < 0.01, "{l}");
        assert_eq!(r, 1.0);
        // Monotonic: the far side only ever fades.
        let mut prev = 1.0;
        for step in 0..=20 {
            let (l, _) = pan_gains(step as f32 / 20.0);
            assert!(l <= prev);
            prev = l;
        }

        let mut st = state();
        st[STATE_PAN] = -1.0;
        settle(&mut st);
        let (ol, or) = run(&mut st, &[0.5; 8], &[0.5; 8]);
        assert!((ol[7] - 0.5).abs() < 1e-6 && or[7].abs() < 1e-6);
    }

    #[test]
    fn width_zero_is_mono_and_two_doubles_the_side() {
        let (l, r) = (noise(4096, 3), noise(4096, 4));
        let mut st = state();
        st[STATE_WIDTH] = 0.0;
        settle(&mut st);
        let (ol, or) = run(&mut st, &l, &r);
        for i in 0..l.len() {
            assert!((ol[i] - or[i]).abs() < 1e-6, "width 0 must be mono");
            assert!((ol[i] - 0.5 * (l[i] + r[i])).abs() < 1e-6);
        }

        st[STATE_WIDTH] = 2.0;
        settle(&mut st);
        let (ol, or) = run(&mut st, &l, &r);
        for i in 0..l.len() {
            let mid = 0.5 * (l[i] + r[i]);
            let side = l[i] - r[i];
            assert!((ol[i] - (mid + side)).abs() < 1e-5);
            assert!((or[i] - (mid - side)).abs() < 1e-5);
        }
    }

    #[test]
    fn phase_invert_flips_each_channel() {
        let mut st = state();
        st[STATE_INVERT_R] = 1.0;
        settle(&mut st);
        let (l, r) = (noise(256, 5), noise(256, 6));
        let (ol, or) = run(&mut st, &l, &r);
        for i in 0..l.len() {
            assert!((ol[i] - l[i]).abs() < 1e-5);
            assert!((or[i] + r[i]).abs() < 1e-5);
        }
    }

    /// The card crossfade drives `gain` from a macro, written once per block.
    /// Full-scale jumps (unity <-> silence, mute, invert) every block must
    /// still glide: no sample-to-sample step on a DC input beyond what a
    /// 5 ms one-pole allows, i.e. no click and no per-block zipper.
    #[test]
    fn fast_macro_moves_glide_without_steps() {
        let mut st = state();
        let block = 64;
        let dc = vec![1.0f32; block];
        let k = 1.0 - (-1.0 / (SMOOTH_TAU_SEC * SR as f32)).exp();
        let mut prev = 1.0f32;
        let mut max_step = 0.0f32;
        let moves: [(usize, f32); 8] = [
            (STATE_GAIN_DB, GAIN_FLOOR_DB),
            (STATE_GAIN_DB, 12.0),
            (STATE_GAIN_DB, -20.0),
            (STATE_MUTE, 1.0),
            (STATE_MUTE, 0.0),
            (STATE_INVERT_L, 1.0),
            (STATE_TRIM_DB, -24.0),
            (STATE_GAIN_DB, 0.0),
        ];
        for round in 0..200 {
            let (idx, value) = moves[round % moves.len()];
            st[idx] = value;
            let (ol, _) = run(&mut st, &dc, &dc);
            for &y in &ol {
                max_step = max_step.max((y - prev).abs());
                prev = y;
            }
        }
        // Largest possible target jump is from +12 dB (x3.98) to -3.98:
        // one smoothing step moves at most k of it.
        let bound = k * 2.0 * gain_amp(12.0, 0.0) * 1.0001;
        assert!(max_step <= bound, "step {max_step} > {bound}");
        assert!(bound < 0.07, "the per-sample step stays small ({bound})");

        // And a slow sweep produces a smooth ramp: second differences stay
        // tiny (no per-block corners).
        let mut st = state();
        let mut out = Vec::new();
        for b in 0..400 {
            st[STATE_GAIN_DB] = -40.0 + 40.0 * b as f32 / 400.0;
            out.extend(run(&mut st, &dc, &dc).0);
        }
        let max_curve = out
            .windows(3)
            .map(|w| (w[2] - 2.0 * w[1] + w[0]).abs())
            .fold(0.0f32, f32::max);
        assert!(max_curve < 2e-4, "corner {max_curve}");
    }

    #[test]
    fn bypass_passes_through() {
        let mut st = state();
        st[STATE_ENABLED] = 0.0;
        st[STATE_GAIN_DB] = -20.0;
        let (l, r) = (noise(128, 7), noise(128, 8));
        let (ol, or) = run(&mut st, &l, &r);
        assert_eq!(ol, l);
        assert_eq!(or, r);
    }
}
