//! Roland RE-201 Space Echo emulation.
//!
//! Architecture: a mono echo loop (the real unit sums its inputs into a single
//! record head) feeding a fixed-rate-write tape buffer with three playback
//! heads read at speed-dependent delays. The REPEAT RATE control changes the
//! virtual tape speed, so head delays are `head_distance / speed`; smoothing
//! the speed glides all read positions through the buffer, which repitches
//! material already "on tape" exactly like the hardware's motor swoop.
//!
//! Inside the feedback loop: germanium-ish preamp clip on the input, a record
//! stage at 2× oversampling (HF pre-emphasis → monotonic biased-tanh magnetic
//! saturation → exact-inverse de-emphasis) so highs saturate first and
//! self-oscillation blooms dark without linear passband ripple, a post-record
//! sub-sonic DC blocker, speed-tracking playback HF loss, and magnetic/coupling
//! highpass rolloffs so feedback lives in the warm midrange instead of booming
//! in the sub-bass. Head bump and Baxandall-style bass/treble shelves sit
//! post-feedback on the echo output (matching the RE-201 topology) so tone
//! sculpting never destabilizes feedback. Wow/flutter (flutter deepens with
//! loop energy — motor strain), a periodic tape-splice gain dip + thump, hiss
//! and head crosstalk scale with "age".
//!
//! The RE-201 spring voice retains its fitted stretched-allpass tanks, with
//! rate reduction when their bandwidth permits it. The independent Grampian
//! voice uses two dispersive propagation paths and boundary scattering at
//! host rate (see `spring::grampian`). Both hang off the preamp + echo bus;
//! the Grampian's stereo width mixes its pickups rather than duplicating and
//! detuning the tank. Its silence detector accounts for queued wave packets.

use crate::audiograph::NodeVTable;
use crate::effects::spring::{
    grampian, spring_tank_process, SpringCoeffs, SpringParams, SPRING_TANK_STATE_LEN,
};
use std::os::raw::{c_int, c_void};

const TAPE_BUF_LEN: usize = 131072;

// Head delays at nominal speed (speed_ratio = 1.0). Equidistant heads, so the
// repeats land at a 1:2:3 ratio like the hardware.
const HEAD_MS: [f32; 3] = [69.0, 138.0, 207.0];
// Tape speed range. At max speed head 1 reads ~50 ms, at min speed head 3
// reads ~510 ms — the documented RE-201 per-mode ranges.
const MIN_SPEED: f32 = 0.406;
const MAX_SPEED: f32 = 1.38;
// Virtual splice loop: 5.4 s of tape at nominal speed.
const SPLICE_LOOP_S: f32 = 5.4;
// Splice dip length in seconds-of-tape (4 ms at nominal speed).
const SPLICE_DIP_S: f32 = 0.004;

// The spring tanks run at half the host rate when the tank's fitted
// bandwidth allows it: the reduced Nyquist must clear the input lowpass by
// enough margin that the resampling filters never touch the spring band.
// This helper is only for the RE-201; Grampian always runs at host rate.
fn spring_decim(base: &SpringParams, sr: f32) -> usize {
    if sr * 0.5 >= 4.8 * base.f_lp {
        2
    } else {
        1
    }
}
// Silence gate: the tanks are skipped entirely once both their feed and
// their output envelope sit below -80 dBFS (fast attack, ~150 ms release).
const SPRING_GATE_THRESH: f32 = 1.0e-4;

// ── Parameter slots ──
const STATE_ENABLED: usize = 0;
const STATE_MODE: usize = 1; // 0..11 mode selector
const STATE_RATE: usize = 2; // repeat rate knob 0..1 (free mode)
const STATE_SYNC: usize = 3;
const STATE_SYNC_DIV: usize = 4;
const STATE_SYNC_OFFSET: usize = 5;
const STATE_INTENSITY: usize = 6;
const STATE_BASS: usize = 7; // -1..1
const STATE_TREBLE: usize = 8; // -1..1
const STATE_ECHO_VOL: usize = 9;
const STATE_REVERB_VOL: usize = 10;
const STATE_DRY: usize = 11;
const STATE_INPUT_DB: usize = 12;
const STATE_WOW_FLUTTER: usize = 13;
const STATE_AGE: usize = 14;
const STATE_BPM: usize = 15;
const STATE_SAMPLE_RATE: usize = 16;

// Host-modulation depth slots (4 modulator slots × 4 targets).
const STATE_MOD_RATE_DEPTH_1: usize = 17;
const STATE_MOD_INTENSITY_DEPTH_1: usize = 21;
const STATE_MOD_ECHO_DEPTH_1: usize = 25;
const STATE_MOD_REVERB_DEPTH_1: usize = 29;

// ── Runtime state ──
const STATE_SMOOTH_SPEED: usize = 33;
const STATE_SMOOTH_INTENSITY: usize = 34;
const STATE_SMOOTH_ECHO: usize = 35;
const STATE_SMOOTH_REVERB: usize = 36;
const STATE_SMOOTH_BASS: usize = 37;
const STATE_SMOOTH_TREBLE: usize = 38;
const STATE_SMOOTH_DRY: usize = 39;
const STATE_WRITE_POS: usize = 40;
const STATE_WOW_PHASE: usize = 41;
const STATE_FLUT_PHASE1: usize = 42;
const STATE_FLUT_PHASE2: usize = 43;
const STATE_LOOP_ENV: usize = 44;
const STATE_SPLICE_PHASE: usize = 45;
const STATE_THUMP: usize = 46;
const STATE_NOISE_COUNTER: usize = 47;
const STATE_HISS_LP: usize = 48;
const STATE_PREAMP_DC_X1: usize = 49;
const STATE_PREAMP_DC_Y1: usize = 50;
const STATE_PRE_EMPH_LP: usize = 51;
const STATE_DE_EMPH_LP: usize = 52;
// 2× oversampling biquads (one up, one down), z1+z2 each.
const STATE_OS_UP_Z1: usize = 53;
const STATE_OS_UP_Z2: usize = 54;
const STATE_OS_DOWN_Z1: usize = 55;
const STATE_OS_DOWN_Z2: usize = 56;
const STATE_LOSS_Z1: usize = 57;
const STATE_LOSS_Z2: usize = 58;
const STATE_BUMP_LP: usize = 59;
const STATE_BUMP_SUB_LP: usize = 60;
const STATE_BASS_LP: usize = 61;
const STATE_TREBLE_LP: usize = 62;
const STATE_FB_PREV: usize = 63;
const STATE_LOOP_DC_X1: usize = 64;
const STATE_LOOP_DC_Y1: usize = 65;

// Spring tension macro (0..1, 0.5 = the tuned re201 fit) + its smoother.
const STATE_TENSION: usize = 66;
const STATE_SMOOTH_TENSION: usize = 67;

// Spring type selector: 0 = the RE-201 fit, 1 = the independent Grampian
// waveguide. Their coefficients and runtime state are deliberately separate.
const STATE_SPRING_TYPE: usize = 68;
// Stereo width of playback heads and Grampian pickups (0 = mono).
const STATE_STEREO_WIDTH: usize = 69;
const STATE_SMOOTH_WIDTH: usize = 70;
// Side-channel copy of the playback EQ chain (the width pan runs the head
// difference signal through the same in-loop EQ so L/R stay tonally matched).
const STATE_SIDE_LOSS_Z1: usize = 71;
const STATE_SIDE_LOSS_Z2: usize = 72;
const STATE_SIDE_BUMP_LP: usize = 73;
const STATE_SIDE_BUMP_SUB_LP: usize = 74;
const STATE_SIDE_BASS_LP: usize = 75;
const STATE_SIDE_TREBLE_LP: usize = 76;
// Tone shelves on each tank's output, so bass/treble shape the reverb too
// (on the output rather than the feed — the tank's own band-limit would eat
// input-side EQ).
const STATE_SPRING_BASS_LP_A: usize = 77;
const STATE_SPRING_TREBLE_LP_A: usize = 78;
const STATE_SPRING_BASS_LP_B: usize = 79;
const STATE_SPRING_TREBLE_LP_B: usize = 80;

// Half-rate spring resampling + silence gate state.
// The tanks run at sr / SPRING_DECIM (they're band-limited far below host
// Nyquist), with 4th-order anti-alias / anti-image lowpasses at the boundary.
const STATE_SPRING_PHASE: usize = 81; // decimation tick counter
const STATE_SPRING_AA_Z1: usize = 82; // down-going AA filter (2 biquads)
const STATE_SPRING_AA_Z2: usize = 83;
const STATE_SPRING_AA_Z3: usize = 84;
const STATE_SPRING_AA_Z4: usize = 85;
const STATE_SPRING_UP_A_Z1: usize = 86; // tank A anti-image filter
const STATE_SPRING_UP_A_Z2: usize = 87;
const STATE_SPRING_UP_A_Z3: usize = 88;
const STATE_SPRING_UP_A_Z4: usize = 89;
const STATE_SPRING_UP_B_Z1: usize = 90; // tank B anti-image filter
const STATE_SPRING_UP_B_Z2: usize = 91;
const STATE_SPRING_UP_B_Z3: usize = 92;
const STATE_SPRING_UP_B_Z4: usize = 93;
const STATE_GATE_IN_ENV: usize = 94; // spring feed envelope (fast attack)
const STATE_GATE_OUT_ENV: usize = 95; // spring output envelope

// Spring tank state: flat blocks owned by `crate::effects::spring` (scalars + delay
// buffers per tank).
const STATE_SPRING_A: usize = 96;
const STATE_SPRING_B: usize = STATE_SPRING_A + SPRING_TANK_STATE_LEN;

const STATE_SPRING_TYPE_MIX: usize = STATE_SPRING_B + SPRING_TANK_STATE_LEN;
// 1.0 while the previous processed block ran the spring bus (a reverb mode,
// node enabled). A 0 -> 1 edge means the whole spring stage was dormant (an
// echo-only mode or bypass, where neither voice runs and the crossfade is
// frozen), so both voices restart from rest instead of resuming a stale tail.
const STATE_SPRING_ACTIVE: usize = STATE_SPRING_TYPE_MIX + 1;
const STATE_GRAMPIAN: usize = STATE_SPRING_ACTIVE + 1;
const STATE_TAPE_OFFSET: usize = STATE_GRAMPIAN + grampian::STATE_LEN;
/// Frames the input has been silent and the tape, heads and springs below
/// -120 dB (`effects::tail_sleep`). Runtime only, never a param.
const STATE_QUIET_FRAMES: usize = STATE_TAPE_OFFSET + TAPE_BUF_LEN;
// In-loop magnetic playback & feedback-coupling highpass states (appended
// after runtime tail-sleep state so all param slot indices stay stable).
const STATE_PLAY_HP: usize = STATE_QUIET_FRAMES + 1;
const STATE_SIDE_PLAY_HP: usize = STATE_PLAY_HP + 1;
const STATE_FB_HP: usize = STATE_SIDE_PLAY_HP + 1;
const STATE_END: usize = STATE_FB_HP + 1;

pub const SPACE_ECHO_STATE_SIZE: usize = STATE_END;

pub const SPACE_ECHO_PARAM_ENABLED: u64 = STATE_ENABLED as u64;
pub const SPACE_ECHO_PARAM_MODE: u64 = STATE_MODE as u64;
pub const SPACE_ECHO_PARAM_RATE: u64 = STATE_RATE as u64;
pub const SPACE_ECHO_PARAM_SYNC: u64 = STATE_SYNC as u64;
pub const SPACE_ECHO_PARAM_SYNC_DIV: u64 = STATE_SYNC_DIV as u64;
pub const SPACE_ECHO_PARAM_SYNC_OFFSET: u64 = STATE_SYNC_OFFSET as u64;
pub const SPACE_ECHO_PARAM_INTENSITY: u64 = STATE_INTENSITY as u64;
pub const SPACE_ECHO_PARAM_BASS: u64 = STATE_BASS as u64;
pub const SPACE_ECHO_PARAM_TREBLE: u64 = STATE_TREBLE as u64;
pub const SPACE_ECHO_PARAM_ECHO_VOL: u64 = STATE_ECHO_VOL as u64;
pub const SPACE_ECHO_PARAM_REVERB_VOL: u64 = STATE_REVERB_VOL as u64;
pub const SPACE_ECHO_PARAM_DRY: u64 = STATE_DRY as u64;
pub const SPACE_ECHO_PARAM_INPUT_DB: u64 = STATE_INPUT_DB as u64;
pub const SPACE_ECHO_PARAM_WOW_FLUTTER: u64 = STATE_WOW_FLUTTER as u64;
pub const SPACE_ECHO_PARAM_AGE: u64 = STATE_AGE as u64;
pub const SPACE_ECHO_PARAM_BPM: u64 = STATE_BPM as u64;
pub const SPACE_ECHO_PARAM_TENSION: u64 = STATE_TENSION as u64;
pub const SPACE_ECHO_PARAM_SPRING_TYPE: u64 = STATE_SPRING_TYPE as u64;
pub const SPACE_ECHO_PARAM_STEREO_WIDTH: u64 = STATE_STEREO_WIDTH as u64;
pub const SPACE_ECHO_PARAM_MOD_RATE_DEPTH_1: u64 = STATE_MOD_RATE_DEPTH_1 as u64;
pub const SPACE_ECHO_PARAM_MOD_RATE_DEPTH_2: u64 = STATE_MOD_RATE_DEPTH_1 as u64 + 1;
pub const SPACE_ECHO_PARAM_MOD_RATE_DEPTH_3: u64 = STATE_MOD_RATE_DEPTH_1 as u64 + 2;
pub const SPACE_ECHO_PARAM_MOD_RATE_DEPTH_4: u64 = STATE_MOD_RATE_DEPTH_1 as u64 + 3;
pub const SPACE_ECHO_PARAM_MOD_INTENSITY_DEPTH_1: u64 = STATE_MOD_INTENSITY_DEPTH_1 as u64;
pub const SPACE_ECHO_PARAM_MOD_INTENSITY_DEPTH_2: u64 = STATE_MOD_INTENSITY_DEPTH_1 as u64 + 1;
pub const SPACE_ECHO_PARAM_MOD_INTENSITY_DEPTH_3: u64 = STATE_MOD_INTENSITY_DEPTH_1 as u64 + 2;
pub const SPACE_ECHO_PARAM_MOD_INTENSITY_DEPTH_4: u64 = STATE_MOD_INTENSITY_DEPTH_1 as u64 + 3;
pub const SPACE_ECHO_PARAM_MOD_ECHO_DEPTH_1: u64 = STATE_MOD_ECHO_DEPTH_1 as u64;
pub const SPACE_ECHO_PARAM_MOD_ECHO_DEPTH_2: u64 = STATE_MOD_ECHO_DEPTH_1 as u64 + 1;
pub const SPACE_ECHO_PARAM_MOD_ECHO_DEPTH_3: u64 = STATE_MOD_ECHO_DEPTH_1 as u64 + 2;
pub const SPACE_ECHO_PARAM_MOD_ECHO_DEPTH_4: u64 = STATE_MOD_ECHO_DEPTH_1 as u64 + 3;
pub const SPACE_ECHO_PARAM_MOD_REVERB_DEPTH_1: u64 = STATE_MOD_REVERB_DEPTH_1 as u64;
pub const SPACE_ECHO_PARAM_MOD_REVERB_DEPTH_2: u64 = STATE_MOD_REVERB_DEPTH_1 as u64 + 1;
pub const SPACE_ECHO_PARAM_MOD_REVERB_DEPTH_3: u64 = STATE_MOD_REVERB_DEPTH_1 as u64 + 2;
pub const SPACE_ECHO_PARAM_MOD_REVERB_DEPTH_4: u64 = STATE_MOD_REVERB_DEPTH_1 as u64 + 3;

// Same division table as Str8 Delay so the UI labels match.
const SYNC_BEATS: [f32; 11] = [
    0.125,
    0.25,
    1.0 / 6.0,
    0.5,
    1.0 / 3.0,
    0.75,
    1.0,
    2.0 / 3.0,
    1.5,
    2.0,
    4.0,
];

// Mode selector: (active head bitmask, reverb on). Positions 1-6 of the
// hardware are echo-only, 7-11 add reverb, 12 is reverb only.
const MODES: [(u8, bool); 12] = [
    (0b001, false),
    (0b010, false),
    (0b100, false),
    (0b011, false),
    (0b110, false),
    (0b111, false),
    (0b001, true),
    (0b010, true),
    (0b100, true),
    (0b011, true),
    (0b110, true),
    (0b000, true),
];

#[inline]
fn db_to_amp(db: f32) -> f32 {
    (10.0_f32).powf(db / 20.0)
}

#[inline]
fn synced_ms(div_idx: f32, offset: f32, bpm: f32) -> f32 {
    let idx = (div_idx.round() as usize).min(SYNC_BEATS.len() - 1);
    let beats = SYNC_BEATS[idx];
    let base_ms = beats * 60.0 / bpm.max(20.0) * 1000.0;
    base_ms * (1.0 + offset.clamp(-0.5, 0.5))
}

// Target tape speed ratio. Free mode maps the knob exponentially across the
// emulated motor range (knob up = faster motor = shorter repeats). In sync
// mode the selected division belongs to the first active playback head; later
// active heads retain the hardware's 1:2:3 spacing. Tempo sync is allowed to
// extend beyond the hardware motor range so the displayed division remains
// the actual delay time instead of being silently octave-folded.
fn target_speed(sync: f32, head_mask: u8, knob: f32, div: f32, offset: f32, bpm: f32) -> f32 {
    if sync > 0.5 {
        let Some(reference_head) = (0..HEAD_MS.len()).find(|head| head_mask & (1 << head) != 0)
        else {
            // Reverb-only mode has no echo timing to synchronize.
            return MIN_SPEED * (MAX_SPEED / MIN_SPEED).powf(knob.clamp(0.0, 1.0));
        };
        let ms = synced_ms(div, offset, bpm).max(1.0);
        HEAD_MS[reference_head] / ms
    } else {
        MIN_SPEED * (MAX_SPEED / MIN_SPEED).powf(knob.clamp(0.0, 1.0))
    }
}

// INTENSITY knob → loop gain. C¹-smooth taper: 0..0.75 gives clean decaying
// repeats, 0.75..0.93 sweeps into long floating dub trails (still decaying
// cleanly across single- and multi-head modes), and 0.93..1.00 crosses smoothly
// into warm saturated self-oscillation up to 1.26 so even wow/flutter-smeared
// 3-head modes bloom effortlessly at full intensity.
#[inline]
fn intensity_gain(knob: f32) -> f32 {
    let k = knob.clamp(0.0, 1.0);
    if k < 0.75 {
        k / 0.75 * 0.60
    } else {
        let t = (k - 0.75) / 0.25;
        0.60 + 0.20 * t + 0.46 * t * t
    }
}

// Magnetic tape saturation parameters: monotonic, bounded biased tanh with
// exact zero-DC at silence and unity small-signal gain.
const TAPE_DRIVE: f32 = 1.35;
const TAPE_BIAS: f32 = 0.08;

// Germanium-flavoured preamp: soft asymmetric clip with a mild even-harmonic
// term. The DC introduced by the asymmetry is blocked downstream.
#[inline]
fn preamp_clip(x: f32) -> f32 {
    let x = x + 0.04;
    x * (1.0 + 0.12 * x * x) / (1.0 + 0.4 * x.abs() + x * x)
}

#[derive(Clone, Copy)]
struct BiquadCoeffs {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
}

#[inline]
fn biquad_sample(input: f32, coeffs: BiquadCoeffs, z1: &mut f32, z2: &mut f32) -> f32 {
    let out = coeffs.b0 * input + *z1;
    *z1 = coeffs.b1 * input - coeffs.a1 * out + *z2;
    *z2 = coeffs.b2 * input - coeffs.a2 * out;
    out
}

fn lowpass_coeffs(freq: f32, sr: f32) -> BiquadCoeffs {
    let sr = super::safe_sample_rate(sr);
    let omega = std::f32::consts::TAU * super::nyquist_clamp(freq, sr, 20.0, 0.49) / sr;
    let sin = omega.sin();
    let cos = omega.cos();
    let alpha = sin * std::f32::consts::FRAC_1_SQRT_2;
    let b0 = (1.0 - cos) * 0.5;
    let b1 = 1.0 - cos;
    let b2 = (1.0 - cos) * 0.5;
    let a0 = 1.0 + alpha;
    BiquadCoeffs {
        b0: b0 / a0,
        b1: b1 / a0,
        b2: b2 / a0,
        a1: (-2.0 * cos) / a0,
        a2: (1.0 - alpha) / a0,
    }
}

#[inline]
fn one_pole_coef(freq: f32, sr: f32) -> f32 {
    1.0 - (-std::f32::consts::TAU * freq / super::safe_sample_rate(sr)).exp()
}

// Zavalishin TPT (bilinear) 1-pole highpass: exact zero at DC, exact -3 dB at
// `freq`, exact unity gain at high frequencies (never overshoots 1.0).
#[inline]
fn tpt_one_pole_k(freq: f32, sr: f32) -> f32 {
    let sr = super::safe_sample_rate(sr);
    let f = super::nyquist_clamp(freq, sr, 5.0, 0.45);
    let g = (std::f32::consts::PI * f / sr).tan();
    g / (1.0 + g)
}

#[inline]
fn tpt_highpass(x: f32, k: f32, state: &mut f32) -> f32 {
    let v = (x - *state) * k;
    let lp = v + *state;
    *state = lp + v;
    x - lp
}

// 4-point Hermite read — the read heads glide continuously, so linear
// interpolation would dull the repeats noticeably during speed swoops.
#[inline]
unsafe fn tape_read(buf: *const f32, wpos: usize, delay: f32) -> f32 {
    let d = delay.clamp(2.0, (TAPE_BUF_LEN - 4) as f32);
    let read = wpos as f32 - d + TAPE_BUF_LEN as f32;
    let base = read.floor();
    let frac = read - base;
    let i0 = (base as usize + TAPE_BUF_LEN - 1) % TAPE_BUF_LEN;
    let xm1 = *buf.add(i0);
    let x0 = *buf.add((i0 + 1) % TAPE_BUF_LEN);
    let x1 = *buf.add((i0 + 2) % TAPE_BUF_LEN);
    let x2 = *buf.add((i0 + 3) % TAPE_BUF_LEN);
    let c1 = 0.5 * (x1 - xm1);
    let c2 = xm1 - 2.5 * x0 + 2.0 * x1 - 0.5 * x2;
    let c3 = 0.5 * (x2 - xm1) + 1.5 * (x0 - x1);
    ((c3 * frac + c2) * frac + c1) * frac + x0
}

// Counter-based white noise (Wellons lowbias32 finalizer) — see tape.rs.
#[inline]
fn hash_noise(mut x: u32) -> f32 {
    x ^= x >> 16;
    x = x.wrapping_mul(0x7feb_352d);
    x ^= x >> 15;
    x = x.wrapping_mul(0x846c_a68b);
    x ^= x >> 16;
    ((x >> 8) as f32 / (1u32 << 24) as f32) * 2.0 - 1.0
}

const NOISE_COUNTER_WRAP: f32 = 8_388_608.0;

// ── Spring tanks ──
//
// The dispersive spring lives in `crate::effects::spring` (stretched-allpass loops,
// parameters fitted offline to spring_reverb_impulse.wav). Tank B is a
// detuned copy of tank A so the cross-mixed stereo output decorrelates.
const SPRING_B_DETUNE: f32 = 1.035;
// Output calibration so the new tanks sit at the same loudness as the old
// spring did at REVERB_VOL = 0.5 (impulse-response RMS match over 3 s).
const SPRING_OUT_GAIN: f32 = 0.788;
// Isolated 0.25-amplitude impulse RMS over 3 s at 48 kHz, matched to the
// historical King Tubby tank at its 0.579 return gain. This is level
// calibration, not part of the shape-fitting objective.
const GRAMPIAN_OUT_GAIN: f32 = 0.43490696;

fn spring_tank_b_params(base: &SpringParams) -> SpringParams {
    let mut p = base.clone();
    for d in p.d_loop.iter_mut() {
        *d *= SPRING_B_DETUNE;
    }
    p.d_df1 *= 0.97;
    p
}

unsafe extern "C" fn space_echo_init(
    state: *mut c_void,
    sample_rate: c_int,
    _max_block: c_int,
    _initial_state: *const c_void,
) {
    let s = state as *mut f32;
    std::ptr::write_bytes(s, 0, SPACE_ECHO_STATE_SIZE);
    *s.add(STATE_ENABLED) = 1.0;
    *s.add(STATE_MODE) = 7.0; // head 2 + reverb
    *s.add(STATE_RATE) = 0.5;
    *s.add(STATE_SYNC) = 0.0;
    *s.add(STATE_SYNC_DIV) = 6.0;
    *s.add(STATE_SYNC_OFFSET) = 0.0;
    *s.add(STATE_INTENSITY) = 0.45;
    *s.add(STATE_BASS) = 0.0;
    *s.add(STATE_TREBLE) = 0.0;
    *s.add(STATE_ECHO_VOL) = 0.8;
    *s.add(STATE_REVERB_VOL) = 0.5;
    *s.add(STATE_DRY) = 1.0;
    *s.add(STATE_INPUT_DB) = 0.0;
    *s.add(STATE_WOW_FLUTTER) = 0.35;
    *s.add(STATE_AGE) = 0.3;
    *s.add(STATE_BPM) = 120.0;
    *s.add(STATE_SAMPLE_RATE) = sample_rate as f32;
    *s.add(STATE_TENSION) = 0.5;
    *s.add(STATE_SMOOTH_TENSION) = 0.5;
    *s.add(STATE_SPRING_TYPE) = 0.0;
    *s.add(STATE_STEREO_WIDTH) = 0.7;
    *s.add(STATE_SMOOTH_WIDTH) = 0.7;
    let speed = target_speed(0.0, MODES[7].0, 0.5, 6.0, 0.0, 120.0);
    *s.add(STATE_SMOOTH_SPEED) = speed;
    *s.add(STATE_SMOOTH_INTENSITY) = intensity_gain(0.45);
    *s.add(STATE_SMOOTH_ECHO) = 0.8;
    *s.add(STATE_SMOOTH_REVERB) = 0.5;
    *s.add(STATE_SMOOTH_DRY) = 1.0;
}

unsafe extern "C" fn space_echo_process(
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
    let mod_inputs = [*inp.add(2), *inp.add(3), *inp.add(4), *inp.add(5)];
    let out0 = *out.add(0);
    let out1 = *out.add(1);

    // A stored sample rate that is not a sample rate means this node's state was
    // never initialised (or was clobbered by a stale param layout writing into
    // the sample-rate slot). Every delay time and filter coefficient below is
    // derived from it, so pass the input through untouched rather than run the
    // whole echo on garbage.
    if *s.add(STATE_ENABLED) <= 0.5 || !super::sample_rate_is_usable(*s.add(STATE_SAMPLE_RATE)) {
        // Bypass leaves the spring voices dormant; re-enabling must not
        // resurrect whatever tail they were holding.
        *s.add(STATE_SPRING_ACTIVE) = 0.0;
        crate::effects::silence::passthrough(inp, out, 2, nframes);
        return;
    }

    let sr = super::safe_sample_rate(*s.add(STATE_SAMPLE_RATE));
    let bpm = *s.add(STATE_BPM);
    let mode_idx = (*s.add(STATE_MODE)).round().clamp(0.0, 11.0) as usize;
    let (head_mask, reverb_on) = MODES[mode_idx];
    let rate_knob = (*s.add(STATE_RATE)).clamp(0.0, 1.0);
    let sync = *s.add(STATE_SYNC);
    let sync_div = *s.add(STATE_SYNC_DIV);
    let sync_offset = *s.add(STATE_SYNC_OFFSET);
    let intensity_knob = (*s.add(STATE_INTENSITY)).clamp(0.0, 1.0);
    let bass = (*s.add(STATE_BASS)).clamp(-1.0, 1.0);
    let treble = (*s.add(STATE_TREBLE)).clamp(-1.0, 1.0);
    let echo_vol = (*s.add(STATE_ECHO_VOL)).clamp(0.0, 1.5);
    let reverb_vol = if reverb_on {
        (*s.add(STATE_REVERB_VOL)).clamp(0.0, 1.5)
    } else {
        0.0
    };
    let dry_level = (*s.add(STATE_DRY)).clamp(0.0, 1.0);
    let input_gain = db_to_amp((*s.add(STATE_INPUT_DB)).clamp(-12.0, 24.0));
    let wf_amt = (*s.add(STATE_WOW_FLUTTER)).clamp(0.0, 1.0);
    let age = (*s.add(STATE_AGE)).clamp(0.0, 1.0);
    let width = (*s.add(STATE_STEREO_WIDTH)).clamp(0.0, 1.0);

    let mod_rate_depths = [
        *s.add(STATE_MOD_RATE_DEPTH_1),
        *s.add(STATE_MOD_RATE_DEPTH_1 + 1),
        *s.add(STATE_MOD_RATE_DEPTH_1 + 2),
        *s.add(STATE_MOD_RATE_DEPTH_1 + 3),
    ];
    let mod_intensity_depths = [
        *s.add(STATE_MOD_INTENSITY_DEPTH_1),
        *s.add(STATE_MOD_INTENSITY_DEPTH_1 + 1),
        *s.add(STATE_MOD_INTENSITY_DEPTH_1 + 2),
        *s.add(STATE_MOD_INTENSITY_DEPTH_1 + 3),
    ];
    let mod_echo_depths = [
        *s.add(STATE_MOD_ECHO_DEPTH_1),
        *s.add(STATE_MOD_ECHO_DEPTH_1 + 1),
        *s.add(STATE_MOD_ECHO_DEPTH_1 + 2),
        *s.add(STATE_MOD_ECHO_DEPTH_1 + 3),
    ];
    let mod_reverb_depths = [
        *s.add(STATE_MOD_REVERB_DEPTH_1),
        *s.add(STATE_MOD_REVERB_DEPTH_1 + 1),
        *s.add(STATE_MOD_REVERB_DEPTH_1 + 2),
        *s.add(STATE_MOD_REVERB_DEPTH_1 + 3),
    ];
    let rate_mod_active = mod_rate_depths.iter().any(|d| d.abs() > 1e-6);

    // Tail sleep: silent input and a tape loop, heads and springs that have
    // held only decayed residue for a whole tape length. Age > 0 injects hiss
    // and splice thumps into the loop forever, which is sound, so an aged
    // machine never sleeps.
    let Some(counts_quiet) = super::tail_sleep::sleep_or_count(
        s.add(STATE_QUIET_FRAMES), inp, 2, out, 2, nframes, TAPE_BUF_LEN as f32, age == 0.0,
    ) else {
        return;
    };
    let mut internal_peak = 0.0f32;

    // Per-block coefficients. The loss cutoff tracks tape speed within the
    // physical motor range: slower tape loses more highs, while long tempo-sync
    // divisions keep the slow-motor voicing instead of collapsing into mud.
    let mut smooth_speed = (*s.add(STATE_SMOOTH_SPEED)).max(f32::MIN_POSITIVE);
    if sync <= 0.5 {
        smooth_speed = smooth_speed.clamp(MIN_SPEED, MAX_SPEED);
    }
    let base_target_speed = target_speed(sync, head_mask, rate_knob, sync_div, sync_offset, bpm);
    let tone_speed = smooth_speed.clamp(MIN_SPEED, MAX_SPEED);
    let loss_lp = lowpass_coeffs(5200.0 * tone_speed.powf(0.7), sr);
    let play_hp_k = tpt_one_pole_k(65.0, sr);
    let fb_hp_k = tpt_one_pole_k(135.0, sr);
    let fs_os = sr * 2.0;
    let os_lp = lowpass_coeffs(sr * 0.45, fs_os);
    // Record pre-emphasis (+6 dB above 2.8 kHz) and its exact discrete-time
    // inverse de-emphasis so small-signal loop response has zero passband peak.
    let emph_coef = one_pole_coef(2800.0, fs_os);
    let emph_inv_denom = 1.0 / (2.0 - emph_coef);
    let tape_bias_tanh = TAPE_BIAS.tanh();
    let tape_sat_norm = 1.0 / (TAPE_DRIVE * (1.0 - tape_bias_tanh * tape_bias_tanh));
    // Post-feedback output head-bump (~78 Hz shoulder on the 65 Hz playback
    // rolloff) and Baxandall-style bass/treble shelves.
    let bump_coef = one_pole_coef(110.0, sr);
    let bump_sub_coef = one_pole_coef(55.0, sr);
    let bump_gain = db_to_amp(2.0) - 1.0;
    let bass_coef = one_pole_coef(250.0, sr);
    let bass_gain = db_to_amp(bass * 8.0) - 1.0;
    let treble_coef = one_pole_coef(2200.0, sr);
    let treble_gain = db_to_amp(treble * 8.0) - 1.0;

    // Motor inertia (~120 ms) for the speed glide; 20 Hz for level params.
    let speed_smooth = 1.0 - (-1.0 / (0.12 * sr)).exp();
    let param_smooth = one_pole_coef(20.0, sr);
    let env_coef = one_pole_coef(5.0, sr);

    // Wow/flutter (transport modulation, shared by all heads).
    let wow_depth = wf_amt * 3.0 * 0.001 * sr;
    let flutter_depth_base = wf_amt * 0.3 * 0.001 * sr;
    let wow_inc = 0.55 * smooth_speed / sr;
    let flut_inc1 = 5.8 / sr;
    let flut_inc2 = 10.4 / sr;

    // Splice geometry in tape-time.
    let splice_inc_per_speed = 1.0 / (SPLICE_LOOP_S * sr);
    let splice_dip_width = SPLICE_DIP_S / SPLICE_LOOP_S;
    let splice_depth = 0.15 + 0.5 * age;
    let thump_amp = 0.03 * age;
    let thump_decay = 1.0 - one_pole_coef(120.0, sr);

    let hiss_gain = age * age * 0.015;
    let hiss_coef = one_pole_coef(9000.0, sr);
    let crosstalk = 0.01 * (0.3 + 0.7 * age);
    let preamp_dc_r = (-std::f32::consts::TAU * 10.0 / sr).exp();
    let loop_dc_r = (-std::f32::consts::TAU * 25.0 / sr).exp();

    // Spring coefficients (per-block: a handful of transcendentals). The
    // tension knob is smoothed across blocks so coefficient steps stay small.
    let tension_knob = (*s.add(STATE_TENSION)).clamp(0.0, 1.0);
    let mut smooth_tension = *s.add(STATE_SMOOTH_TENSION);
    let tension_slew = 1.0 - (-(nf as f32) / (0.1 * sr)).exp();
    smooth_tension += tension_slew * (tension_knob - smooth_tension);
    *s.add(STATE_SMOOTH_TENSION) = smooth_tension;
    let spring_type = (*s.add(STATE_SPRING_TYPE)).round().clamp(0.0, 1.0) as usize;
    let mut spring_type_mix = *s.add(STATE_SPRING_TYPE_MIX);
    let type_fade_step = 1.0 / (0.020 * sr);
    let spring_was_active = *s.add(STATE_SPRING_ACTIVE) > 0.5;
    *s.add(STATE_SPRING_ACTIVE) = if reverb_on { 1.0 } else { 0.0 };
    if reverb_on && !spring_was_active {
        // The whole spring bus was dormant (echo-only mode or bypass): the
        // selected voice's delay lines, the gate envelopes and the crossfade
        // were all frozen mid-flight. Start both voices from rest and seat
        // the crossfade on the current type.
        std::ptr::write_bytes(
            s.add(STATE_SPRING_BASS_LP_A),
            0,
            STATE_SPRING_A - STATE_SPRING_BASS_LP_A,
        );
        std::ptr::write_bytes(s.add(STATE_SPRING_A), 0, 2 * SPRING_TANK_STATE_LEN);
        std::ptr::write_bytes(s.add(STATE_GRAMPIAN), 0, grampian::STATE_LEN);
        spring_type_mix = if spring_type == 1 { 1.0 } else { 0.0 };
        *s.add(STATE_SPRING_TYPE_MIX) = spring_type_mix;
    } else if reverb_on && spring_type == 1 && spring_type_mix == 0.0 {
        // Reactivating a dormant voice starts from rest, never a frozen tail.
        std::ptr::write_bytes(s.add(STATE_GRAMPIAN), 0, grampian::STATE_LEN);
    } else if reverb_on && spring_type == 0 && spring_type_mix == 1.0 {
        std::ptr::write_bytes(s.add(STATE_SPRING_A), 0, 2 * SPRING_TANK_STATE_LEN);
        std::ptr::write_bytes(s.add(STATE_SPRING_PHASE), 0, STATE_GATE_IN_ENV - STATE_SPRING_PHASE);
    }
    let spring_base = SpringParams::re201();
    let spring_out_gain = SPRING_OUT_GAIN;
    let decim = spring_decim(&spring_base, sr);
    let grampian_coeffs = if spring_type == 1 || spring_type_mix > 0.0 {
        match grampian::Coeffs::new(&grampian::Params::default(), sr, smooth_tension) {
            Ok(coeffs) => Some(coeffs),
            Err(_) => {
                // Same corrupted/unsupported-state contract as the sample-rate
                // guard above: never unwind through the audio C ABI or silently
                // substitute a different spring model.
                std::ptr::copy_nonoverlapping(in0 as *const f32, out0, nf);
                std::ptr::copy_nonoverlapping(in1 as *const f32, out1, nf);
                return;
            }
        }
    } else { None };
    let spring_params = spring_base.with_tension(smooth_tension);
    let sr_spring = sr / decim as f32;
    let spring_coef_a = SpringCoeffs::new(&spring_params, sr_spring);
    let spring_coef_b = SpringCoeffs::new(&spring_tank_b_params(&spring_params), sr_spring);
    // Anti-alias / anti-image lowpass for the tank rate change, applied as
    // two biquad passes (4th order) each way, cut just under the reduced
    // Nyquist. The spring's own band-limit sits well below the cutoff.
    let resamp_lp = lowpass_coeffs(sr_spring * 0.44, sr);
    let gate_decay = (-1.0 / (0.15 * sr)).exp();

    let mut smooth_intensity = *s.add(STATE_SMOOTH_INTENSITY);
    let mut smooth_echo = *s.add(STATE_SMOOTH_ECHO);
    let mut smooth_reverb = *s.add(STATE_SMOOTH_REVERB);
    let mut smooth_bass = *s.add(STATE_SMOOTH_BASS);
    let mut smooth_treble = *s.add(STATE_SMOOTH_TREBLE);
    let mut smooth_dry = *s.add(STATE_SMOOTH_DRY);
    let mut smooth_width = *s.add(STATE_SMOOTH_WIDTH);
    let mut wpos = (*s.add(STATE_WRITE_POS)) as usize % TAPE_BUF_LEN;
    let mut wow_phase = *s.add(STATE_WOW_PHASE);
    let mut flut_phase1 = *s.add(STATE_FLUT_PHASE1);
    let mut flut_phase2 = *s.add(STATE_FLUT_PHASE2);
    let mut loop_env = *s.add(STATE_LOOP_ENV);
    let mut splice_phase = *s.add(STATE_SPLICE_PHASE);
    let mut thump = *s.add(STATE_THUMP);
    let mut noise_counter = *s.add(STATE_NOISE_COUNTER);
    let mut hiss_lp = *s.add(STATE_HISS_LP);
    let mut preamp_dc_x1 = *s.add(STATE_PREAMP_DC_X1);
    let mut preamp_dc_y1 = *s.add(STATE_PREAMP_DC_Y1);
    let mut pre_emph_lp = *s.add(STATE_PRE_EMPH_LP);
    let mut de_emph_lp = *s.add(STATE_DE_EMPH_LP);
    let mut os_up_z1 = *s.add(STATE_OS_UP_Z1);
    let mut os_up_z2 = *s.add(STATE_OS_UP_Z2);
    let mut os_down_z1 = *s.add(STATE_OS_DOWN_Z1);
    let mut os_down_z2 = *s.add(STATE_OS_DOWN_Z2);
    let mut loss_z1 = *s.add(STATE_LOSS_Z1);
    let mut loss_z2 = *s.add(STATE_LOSS_Z2);
    let mut play_hp = *s.add(STATE_PLAY_HP);
    let mut fb_hp = *s.add(STATE_FB_HP);
    let mut bump_lp = *s.add(STATE_BUMP_LP);
    let mut bump_sub_lp = *s.add(STATE_BUMP_SUB_LP);
    let mut bass_lp = *s.add(STATE_BASS_LP);
    let mut treble_lp = *s.add(STATE_TREBLE_LP);
    let mut fb_prev = *s.add(STATE_FB_PREV);
    let mut loop_dc_x1 = *s.add(STATE_LOOP_DC_X1);
    let mut loop_dc_y1 = *s.add(STATE_LOOP_DC_Y1);
    let mut side_loss_z1 = *s.add(STATE_SIDE_LOSS_Z1);
    let mut side_loss_z2 = *s.add(STATE_SIDE_LOSS_Z2);
    let mut side_play_hp = *s.add(STATE_SIDE_PLAY_HP);
    let mut side_bump_lp = *s.add(STATE_SIDE_BUMP_LP);
    let mut side_bump_sub_lp = *s.add(STATE_SIDE_BUMP_SUB_LP);
    let mut side_bass_lp = *s.add(STATE_SIDE_BASS_LP);
    let mut side_treble_lp = *s.add(STATE_SIDE_TREBLE_LP);
    let mut spring_bass_lp_a = *s.add(STATE_SPRING_BASS_LP_A);
    let mut spring_treble_lp_a = *s.add(STATE_SPRING_TREBLE_LP_A);
    let mut spring_bass_lp_b = *s.add(STATE_SPRING_BASS_LP_B);
    let mut spring_treble_lp_b = *s.add(STATE_SPRING_TREBLE_LP_B);
    let mut spring_phase = *s.add(STATE_SPRING_PHASE);
    let mut spring_aa_z1 = *s.add(STATE_SPRING_AA_Z1);
    let mut spring_aa_z2 = *s.add(STATE_SPRING_AA_Z2);
    let mut spring_aa_z3 = *s.add(STATE_SPRING_AA_Z3);
    let mut spring_aa_z4 = *s.add(STATE_SPRING_AA_Z4);
    let mut spring_up_a_z1 = *s.add(STATE_SPRING_UP_A_Z1);
    let mut spring_up_a_z2 = *s.add(STATE_SPRING_UP_A_Z2);
    let mut spring_up_a_z3 = *s.add(STATE_SPRING_UP_A_Z3);
    let mut spring_up_a_z4 = *s.add(STATE_SPRING_UP_A_Z4);
    let mut spring_up_b_z1 = *s.add(STATE_SPRING_UP_B_Z1);
    let mut spring_up_b_z2 = *s.add(STATE_SPRING_UP_B_Z2);
    let mut spring_up_b_z3 = *s.add(STATE_SPRING_UP_B_Z3);
    let mut spring_up_b_z4 = *s.add(STATE_SPRING_UP_B_Z4);
    let mut gate_in_env = *s.add(STATE_GATE_IN_ENV);
    let mut gate_out_env = *s.add(STATE_GATE_OUT_ENV);

    let tape = s.add(STATE_TAPE_OFFSET);
    let spring_a_state =
        std::slice::from_raw_parts_mut(s.add(STATE_SPRING_A), SPRING_TANK_STATE_LEN);
    let spring_b_state =
        std::slice::from_raw_parts_mut(s.add(STATE_SPRING_B), SPRING_TANK_STATE_LEN);
    let grampian_state =
        std::slice::from_raw_parts_mut(s.add(STATE_GRAMPIAN), grampian::STATE_LEN);

    let target_intensity = intensity_gain(intensity_knob);
    let active_heads = head_mask.count_ones().max(1) as f32;
    // Compromise between coherent 1/N and incoherent 1/sqrt(N) normalization:
    // multi-head modes still decay cleanly below self-oscillation (even with
    // zero wow/flutter) yet sustain smoothly into lush self-oscillation at max
    // intensity when wow/flutter decorrelates the heads.
    let fb_norm = 1.0 / active_heads.powf(0.72);
    // Equal-power output scaling keeps perceived loudness consistent when
    // switching between 1-, 2-, and 3-head modes.
    let out_norm = 1.0 / active_heads.sqrt();

    // Stereo pan per head, scaled by the width knob: a single active head
    // stays centered (like the hardware), a pair splits L/R so the repeats
    // alternate, and all three sweep L → C → R across the echo taps.
    // Positive pan = left (the side signal is added to L, subtracted from R).
    let head_pan: [f32; 3] = match head_mask {
        0b011 => [1.0, -1.0, 0.0],
        0b110 => [0.0, 1.0, -1.0],
        0b111 => [1.0, 0.0, -1.0],
        _ => [0.0, 0.0, 0.0],
    };

    for i in 0..nf {
        // ── Parameter smoothing + host modulation ──
        let intensity_mod = mod_inputs
            .iter()
            .zip(mod_intensity_depths)
            .map(|(input, depth)| (*input.add(i)).clamp(0.0, 1.0) * depth)
            .sum::<f32>();
        let echo_mod = mod_inputs
            .iter()
            .zip(mod_echo_depths)
            .map(|(input, depth)| (*input.add(i)).clamp(0.0, 1.0) * depth)
            .sum::<f32>();
        let reverb_mod = mod_inputs
            .iter()
            .zip(mod_reverb_depths)
            .map(|(input, depth)| (*input.add(i)).clamp(0.0, 1.0) * depth)
            .sum::<f32>();
        smooth_intensity += param_smooth * (target_intensity - smooth_intensity);
        smooth_echo += param_smooth * (echo_vol - smooth_echo);
        smooth_reverb += param_smooth * (reverb_vol - smooth_reverb);
        smooth_bass += param_smooth * (bass_gain - smooth_bass);
        smooth_treble += param_smooth * (treble_gain - smooth_treble);
        smooth_dry += param_smooth * (dry_level - smooth_dry);
        smooth_width += param_smooth * (width - smooth_width);
        let loop_gain = (smooth_intensity + intensity_mod.clamp(-1.0, 1.0) * 1.15).clamp(0.0, 1.32);

        // Rate modulation goes through the same motor smoother, so modulating
        // it produces tape-style pitch warble rather than zipper noise.
        let speed_target = if rate_mod_active {
            let rate_mod = mod_inputs
                .iter()
                .zip(mod_rate_depths)
                .map(|(input, depth)| (*input.add(i)).clamp(0.0, 1.0) * depth)
                .sum::<f32>();
            target_speed(
                sync,
                head_mask,
                rate_knob + rate_mod,
                sync_div,
                sync_offset,
                bpm,
            )
        } else {
            base_target_speed
        };
        smooth_speed += speed_smooth * (speed_target - smooth_speed);

        // ── Input path ──
        let dry_l = *in0.add(i);
        let dry_r = *in1.add(i);
        let mono = 0.5 * (dry_l + dry_r) * input_gain;
        let pre = preamp_clip(mono);
        // DC block (the asymmetric clip rides on a small offset).
        let pre = {
            let y = pre - preamp_dc_x1 + preamp_dc_r * preamp_dc_y1;
            preamp_dc_x1 = pre;
            preamp_dc_y1 = y;
            y
        };

        // Hiss is injected into the loop so it regenerates with intensity.
        let cbits = noise_counter as u32;
        let noise = hash_noise(cbits ^ 0x5EAC_E101);
        hiss_lp += hiss_coef * (noise - hiss_lp);
        noise_counter += 1.0;
        if noise_counter >= NOISE_COUNTER_WRAP {
            noise_counter = 0.0;
        }

        // Splice thump (decaying low-frequency bump injected into the loop).
        thump *= thump_decay;
        let loop_in = pre + loop_gain * fb_prev + hiss_lp * hiss_gain + thump;

        // ── Record stage at 2× oversampling ──
        // Pre-emphasis (+6 dB above 2.8 kHz) → monotonic biased-tanh magnetic
        // saturation → exact-inverse de-emphasis. HF saturates first so
        // runaway feedback blooms dark with zero small-signal passband peak.
        let mut rec = 0.0;
        for k_os in 0..2 {
            let stuffed = if k_os == 0 { loop_in * 2.0 } else { 0.0 };
            let up = biquad_sample(stuffed, os_lp, &mut os_up_z1, &mut os_up_z2);
            pre_emph_lp += emph_coef * (up - pre_emph_lp);
            let emphasized = up + (up - pre_emph_lp);
            let saturated =
                ((emphasized * TAPE_DRIVE + TAPE_BIAS).tanh() - tape_bias_tanh) * tape_sat_norm;
            let deemphasized = (saturated + (1.0 - emph_coef) * de_emph_lp) * emph_inv_denom;
            de_emph_lp += emph_coef * (deemphasized - de_emph_lp);
            rec = biquad_sample(deemphasized, os_lp, &mut os_down_z1, &mut os_down_z2);
        }
        // In-loop DC & sub-sonic block keeps bias-asymmetry residue off tape.
        let rec = {
            let y = rec - loop_dc_x1 + loop_dc_r * loop_dc_y1;
            loop_dc_x1 = rec;
            loop_dc_y1 = y;
            y
        };

        // ── Splice gain dip ──
        splice_phase += splice_inc_per_speed * smooth_speed;
        if splice_phase >= 1.0 {
            splice_phase -= 1.0;
            thump += thump_amp;
        }
        let rec = if splice_phase < splice_dip_width {
            let w = splice_phase / splice_dip_width;
            let dip = 0.5 * (1.0 - (std::f32::consts::TAU * w).cos());
            rec * (1.0 - splice_depth * dip)
        } else {
            rec
        };

        *tape.add(wpos) = rec;

        // ── Playback heads ──
        loop_env += env_coef * (fb_prev.abs() - loop_env);
        let wow_lfo = (std::f32::consts::TAU * wow_phase).sin();
        let flut_lfo = 0.6 * (std::f32::consts::TAU * flut_phase1).sin()
            + 0.4 * (std::f32::consts::TAU * flut_phase2).sin();
        let flutter_depth = flutter_depth_base * (1.0 + 2.0 * loop_env.min(1.0));
        let transport_mod = wow_depth * wow_lfo + flutter_depth * flut_lfo;
        wow_phase = (wow_phase + wow_inc).fract();
        flut_phase1 = (flut_phase1 + flut_inc1).fract();
        flut_phase2 = (flut_phase2 + flut_inc2).fract();

        let mut heads = [0.0f32; 3];
        for (h, head) in heads.iter_mut().enumerate() {
            if head_mask & (1 << h) != 0 {
                let delay = HEAD_MS[h] / smooth_speed * 0.001 * sr + transport_mod;
                *head = tape_read(tape as *const f32, wpos, delay);
            }
        }
        // Adjacent-head crosstalk (active heads bleed into each other's sum
        // only matters audibly when one neighbor is muted, so read it cheap:
        // bleed from the tape even for inactive neighbors).
        let mut echo_sum = 0.0;
        for h in 0..3 {
            if head_mask & (1 << h) != 0 {
                let mut v = heads[h];
                if h > 0 {
                    let delay = HEAD_MS[h - 1] / smooth_speed * 0.001 * sr + transport_mod;
                    v += crosstalk * tape_read(tape as *const f32, wpos, delay);
                }
                if h < 2 {
                    let delay = HEAD_MS[h + 1] / smooth_speed * 0.001 * sr + transport_mod;
                    v += crosstalk * tape_read(tape as *const f32, wpos, delay);
                }
                echo_sum += v;
            }
        }

        // ── Playback loss (inside the loop: repeats band-limit cumulatively) ──
        let after_loss = biquad_sample(echo_sum, loss_lp, &mut loss_z1, &mut loss_z2);
        let after_play_hp = tpt_highpass(after_loss, play_hp_k, &mut play_hp);

        // Feedback tap sits BEFORE head-bump and Bass/Treble tone shelves
        // (matching the RE-201 topology) and passes through a feedback coupling
        // HPF so sub-bass clears across repeats while mids bloom cleanly.
        // Normalize by head count so multi-head modes regenerate at the same
        // rate as a single head.
        fb_prev = tpt_highpass(after_play_hp * fb_norm, fb_hp_k, &mut fb_hp);

        // ── Output head-bump + Bass/Treble tone stack (post-feedback) ──
        bump_lp += bump_coef * (after_play_hp - bump_lp);
        bump_sub_lp += bump_sub_coef * (bump_lp - bump_sub_lp);
        let after_bump = after_play_hp + bump_gain * (bump_lp - bump_sub_lp);
        bass_lp += bass_coef * (after_bump - bass_lp);
        let after_bass = after_bump + smooth_bass * bass_lp;
        treble_lp += treble_coef * (after_bass - treble_lp);
        let echo = after_bass + smooth_treble * (after_bass - treble_lp);

        // Stereo width: the panned-head difference signal runs through the same
        // playback and output EQ so L/R stay tonally matched; the feedback tap
        // above stays mono, so width never changes regeneration behavior.
        let side_in = smooth_width
            * (head_pan[0] * heads[0] + head_pan[1] * heads[1] + head_pan[2] * heads[2]);
        let side_loss = biquad_sample(side_in, loss_lp, &mut side_loss_z1, &mut side_loss_z2);
        let side_play = tpt_highpass(side_loss, play_hp_k, &mut side_play_hp);
        side_bump_lp += bump_coef * (side_play - side_bump_lp);
        side_bump_sub_lp += bump_sub_coef * (side_bump_lp - side_bump_sub_lp);
        let side_bump = side_play + bump_gain * (side_bump_lp - side_bump_sub_lp);
        side_bass_lp += bass_coef * (side_bump - side_bass_lp);
        let side_bass = side_bump + smooth_bass * side_bass_lp;
        side_treble_lp += treble_coef * (side_bass - side_treble_lp);
        let side = side_bass + smooth_treble * (side_bass - side_treble_lp);

        // ── Spring reverb (fed from preamp + pre-tone echo, per the RE-201 bus) ──
        // RE-201 uses rate reduction and its envelope gate; Grampian runs at
        // host rate with delay-aware activity detection. Both real engines
        // run during type crossfades, before the shared return tone controls.
        let (tank_a, tank_b) = if reverb_on {
            let spring_in = (pre + after_bump * out_norm) * 0.7;
            spring_type_mix = if spring_type == 1 {
                (spring_type_mix + type_fade_step).min(1.0)
            } else { (spring_type_mix - type_fade_step).max(0.0) };
            gate_in_env = spring_in.abs().max(gate_in_env * gate_decay);
            if grampian_coeffs.is_some() || gate_in_env > SPRING_GATE_THRESH || gate_out_env > SPRING_GATE_THRESH {
                let (re_a, re_b) = if spring_type_mix == 1.0 {
                    (0.0, 0.0)
                } else if decim == 1 {
                    (
                        spring_out_gain
                            * spring_tank_process(spring_in, &spring_coef_a, spring_a_state),
                        spring_out_gain
                            * spring_tank_process(spring_in, &spring_coef_b, spring_b_state),
                    )
                } else {
                    let aa =
                        biquad_sample(spring_in, resamp_lp, &mut spring_aa_z1, &mut spring_aa_z2);
                    let aa = biquad_sample(aa, resamp_lp, &mut spring_aa_z3, &mut spring_aa_z4);
                    spring_phase += 1.0;
                    let (up_a, up_b) = if spring_phase >= decim as f32 {
                        spring_phase = 0.0;
                        let ta = spring_out_gain
                            * spring_tank_process(aa, &spring_coef_a, spring_a_state);
                        let tb = spring_out_gain
                            * spring_tank_process(aa, &spring_coef_b, spring_b_state);
                        (decim as f32 * ta, decim as f32 * tb)
                    } else {
                        (0.0, 0.0)
                    };
                    let a =
                        biquad_sample(up_a, resamp_lp, &mut spring_up_a_z1, &mut spring_up_a_z2);
                    let a = biquad_sample(a, resamp_lp, &mut spring_up_a_z3, &mut spring_up_a_z4);
                    let b =
                        biquad_sample(up_b, resamp_lp, &mut spring_up_b_z1, &mut spring_up_b_z2);
                    let b = biquad_sample(b, resamp_lp, &mut spring_up_b_z3, &mut spring_up_b_z4);
                    (a, b)
                };
                let (gram_a, gram_b) = if spring_type_mix > 0.0 {
                    // Both real engines run during a 20 ms type crossfade;
                    // there is no frozen-sample substitute for the old tail.
                    let (mid, side) = grampian::process(spring_in,
                        grampian_coeffs.as_ref().expect("active Grampian coefficients"), grampian_state);
                    (GRAMPIAN_OUT_GAIN * (mid + smooth_width * side),
                     GRAMPIAN_OUT_GAIN * (mid - smooth_width * side))
                } else { (0.0, 0.0) };
                let raw_a = (1.0 - spring_type_mix) * re_a + spring_type_mix * gram_a;
                let raw_b = (1.0 - spring_type_mix) * re_b + spring_type_mix * gram_b;
                gate_out_env = (raw_a.abs() + raw_b.abs()).max(gate_out_env * gate_decay);
                // Bass/treble shelves on the tank outputs, so the tone knobs
                // shape the reverb too (matters most in reverb-only mode, where
                // the EQ'd echo path is silent).
                spring_bass_lp_a += bass_coef * (raw_a - spring_bass_lp_a);
                let a_bass = raw_a + smooth_bass * spring_bass_lp_a;
                spring_treble_lp_a += treble_coef * (a_bass - spring_treble_lp_a);
                let a = a_bass + smooth_treble * (a_bass - spring_treble_lp_a);
                spring_bass_lp_b += bass_coef * (raw_b - spring_bass_lp_b);
                let b_bass = raw_b + smooth_bass * spring_bass_lp_b;
                spring_treble_lp_b += treble_coef * (b_bass - spring_treble_lp_b);
                let b = b_bass + smooth_treble * (b_bass - spring_treble_lp_b);
                (a, b)
            } else {
                gate_out_env *= gate_decay;
                (0.0, 0.0)
            }
        } else {
            (0.0, 0.0)
        };

        let echo_gain = (smooth_echo + echo_mod).clamp(0.0, 1.5) * out_norm;
        let echo_out_l = (echo + side) * echo_gain;
        let echo_out_r = (echo - side) * echo_gain;
        let rev_gain = (smooth_reverb + reverb_mod).clamp(0.0, 1.5);
        internal_peak = internal_peak
            .max(rec.abs())
            .max(echo.abs())
            .max(side.abs())
            .max(tank_a.abs())
            .max(tank_b.abs());
        *out0.add(i) = dry_l * smooth_dry + echo_out_l + (0.85 * tank_a + 0.35 * tank_b) * rev_gain;
        *out1.add(i) = dry_r * smooth_dry + echo_out_r + (0.35 * tank_a + 0.85 * tank_b) * rev_gain;

        wpos = (wpos + 1) % TAPE_BUF_LEN;
    }

    super::tail_sleep::note_block(
        s.add(STATE_QUIET_FRAMES),
        counts_quiet,
        internal_peak,
        nf,
    );
    *s.add(STATE_SMOOTH_SPEED) = smooth_speed;
    *s.add(STATE_SMOOTH_INTENSITY) = smooth_intensity;
    *s.add(STATE_SMOOTH_ECHO) = smooth_echo;
    *s.add(STATE_SMOOTH_REVERB) = smooth_reverb;
    *s.add(STATE_SMOOTH_BASS) = smooth_bass;
    *s.add(STATE_SMOOTH_TREBLE) = smooth_treble;
    *s.add(STATE_SMOOTH_DRY) = smooth_dry;
    *s.add(STATE_WRITE_POS) = wpos as f32;
    *s.add(STATE_WOW_PHASE) = wow_phase;
    *s.add(STATE_FLUT_PHASE1) = flut_phase1;
    *s.add(STATE_FLUT_PHASE2) = flut_phase2;
    *s.add(STATE_LOOP_ENV) = loop_env;
    *s.add(STATE_SPLICE_PHASE) = splice_phase;
    *s.add(STATE_THUMP) = thump;
    *s.add(STATE_NOISE_COUNTER) = noise_counter;
    *s.add(STATE_HISS_LP) = hiss_lp;
    *s.add(STATE_PREAMP_DC_X1) = preamp_dc_x1;
    *s.add(STATE_PREAMP_DC_Y1) = preamp_dc_y1;
    *s.add(STATE_PRE_EMPH_LP) = pre_emph_lp;
    *s.add(STATE_DE_EMPH_LP) = de_emph_lp;
    *s.add(STATE_OS_UP_Z1) = os_up_z1;
    *s.add(STATE_OS_UP_Z2) = os_up_z2;
    *s.add(STATE_OS_DOWN_Z1) = os_down_z1;
    *s.add(STATE_OS_DOWN_Z2) = os_down_z2;
    *s.add(STATE_LOSS_Z1) = loss_z1;
    *s.add(STATE_LOSS_Z2) = loss_z2;
    *s.add(STATE_PLAY_HP) = play_hp;
    *s.add(STATE_FB_HP) = fb_hp;
    *s.add(STATE_BUMP_LP) = bump_lp;
    *s.add(STATE_BUMP_SUB_LP) = bump_sub_lp;
    *s.add(STATE_BASS_LP) = bass_lp;
    *s.add(STATE_TREBLE_LP) = treble_lp;
    *s.add(STATE_FB_PREV) = fb_prev;
    *s.add(STATE_LOOP_DC_X1) = loop_dc_x1;
    *s.add(STATE_LOOP_DC_Y1) = loop_dc_y1;
    *s.add(STATE_SMOOTH_WIDTH) = smooth_width;
    *s.add(STATE_SIDE_LOSS_Z1) = side_loss_z1;
    *s.add(STATE_SIDE_LOSS_Z2) = side_loss_z2;
    *s.add(STATE_SIDE_PLAY_HP) = side_play_hp;
    *s.add(STATE_SIDE_BUMP_LP) = side_bump_lp;
    *s.add(STATE_SIDE_BUMP_SUB_LP) = side_bump_sub_lp;
    *s.add(STATE_SIDE_BASS_LP) = side_bass_lp;
    *s.add(STATE_SIDE_TREBLE_LP) = side_treble_lp;
    *s.add(STATE_SPRING_BASS_LP_A) = spring_bass_lp_a;
    *s.add(STATE_SPRING_TREBLE_LP_A) = spring_treble_lp_a;
    *s.add(STATE_SPRING_BASS_LP_B) = spring_bass_lp_b;
    *s.add(STATE_SPRING_TREBLE_LP_B) = spring_treble_lp_b;
    *s.add(STATE_SPRING_PHASE) = spring_phase;
    *s.add(STATE_SPRING_AA_Z1) = spring_aa_z1;
    *s.add(STATE_SPRING_AA_Z2) = spring_aa_z2;
    *s.add(STATE_SPRING_AA_Z3) = spring_aa_z3;
    *s.add(STATE_SPRING_AA_Z4) = spring_aa_z4;
    *s.add(STATE_SPRING_UP_A_Z1) = spring_up_a_z1;
    *s.add(STATE_SPRING_UP_A_Z2) = spring_up_a_z2;
    *s.add(STATE_SPRING_UP_A_Z3) = spring_up_a_z3;
    *s.add(STATE_SPRING_UP_A_Z4) = spring_up_a_z4;
    *s.add(STATE_SPRING_UP_B_Z1) = spring_up_b_z1;
    *s.add(STATE_SPRING_UP_B_Z2) = spring_up_b_z2;
    *s.add(STATE_SPRING_UP_B_Z3) = spring_up_b_z3;
    *s.add(STATE_SPRING_UP_B_Z4) = spring_up_b_z4;
    *s.add(STATE_GATE_IN_ENV) = gate_in_env;
    *s.add(STATE_GATE_OUT_ENV) = gate_out_env;
    *s.add(STATE_SPRING_TYPE_MIX) = spring_type_mix;
}

/// Deterministic offline access to the production node, for spring fitting and
/// musical auditions without opening an audio device. Character noise and wow
/// are disabled; all signal routing, preamp, tape, tone and spring DSP are real.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SpaceEchoRenderSettings {
    pub sample_rate: u32,
    /// Zero-based hardware mode: 11 is reverb-only.
    pub mode: usize,
    pub grampian: bool,
    pub tension: f32,
    pub width: f32,
    pub input_db: f32,
    pub intensity: f32,
    pub echo: f32,
    pub reverb: f32,
    pub dry: f32,
    pub block_size: usize,
}

impl Default for SpaceEchoRenderSettings {
    fn default() -> Self {
        Self { sample_rate: 48000, mode: 11, grampian: true, tension: 0.5,
            width: 0.0, input_db: 0.0, intensity: 0.45, echo: 0.8,
            reverb: 1.0, dry: 0.0, block_size: 128 }
    }
}

pub fn render_space_echo(input: &[[f32; 2]], settings: &SpaceEchoRenderSettings)
    -> Result<Vec<[f32; 2]>, String>
{
    let p = settings;
    if !(8000..=192000).contains(&p.sample_rate) || p.mode >= MODES.len()
        || !(1..=8192).contains(&p.block_size)
        || [p.tension, p.width, p.intensity, p.echo, p.reverb, p.dry].iter()
            .any(|x| !x.is_finite() || !(0.0..=1.0).contains(x))
        || !p.input_db.is_finite() || !(-12.0..=24.0).contains(&p.input_db)
        || input.iter().flatten().any(|x| !x.is_finite()) {
        return Err("invalid Space Echo offline render settings or input".into());
    }
    let mut state = vec![0.0f32; SPACE_ECHO_STATE_SIZE];
    unsafe { space_echo_init(state.as_mut_ptr().cast(), p.sample_rate as c_int,
        p.block_size as c_int, std::ptr::null()); }
    for (slot, value) in [
        (STATE_MODE, p.mode as f32), (STATE_SPRING_TYPE, if p.grampian { 1.0 } else { 0.0 }),
        (STATE_TENSION, p.tension), (STATE_SMOOTH_TENSION, p.tension),
        (STATE_SPRING_TYPE_MIX, if p.grampian { 1.0 } else { 0.0 }),
        (STATE_STEREO_WIDTH, p.width), (STATE_SMOOTH_WIDTH, p.width),
        (STATE_INPUT_DB, p.input_db), (STATE_INTENSITY, p.intensity),
        (STATE_SMOOTH_INTENSITY, intensity_gain(p.intensity)),
        (STATE_ECHO_VOL, p.echo), (STATE_SMOOTH_ECHO, p.echo),
        (STATE_REVERB_VOL, p.reverb), (STATE_SMOOTH_REVERB, p.reverb),
        (STATE_DRY, p.dry), (STATE_SMOOTH_DRY, p.dry),
        (STATE_AGE, 0.0), (STATE_WOW_FLUTTER, 0.0),
    ] { state[slot] = value; }
    let mut channels = vec![vec![0.0f32; p.block_size]; 6];
    let mut left = vec![0.0f32; p.block_size];
    let mut right = left.clone();
    let mut result = Vec::with_capacity(input.len());
    for block in input.chunks(p.block_size) {
        for (i, frame) in block.iter().enumerate() {
            channels[0][i] = frame[0]; channels[1][i] = frame[1];
        }
        let inputs: Vec<*mut f32> = channels.iter_mut().map(|c| c.as_mut_ptr()).collect();
        let outputs = [left.as_mut_ptr(), right.as_mut_ptr()];
        unsafe { space_echo_process(inputs.as_ptr(), outputs.as_ptr(), block.len() as c_int,
            state.as_mut_ptr().cast(), std::ptr::null_mut()); }
        result.extend((0..block.len()).map(|i| [left[i], right[i]]));
    }
    Ok(result)
}

pub fn space_echo_vtable() -> NodeVTable {
    NodeVTable {
        process: Some(space_echo_process),
        init: Some(space_echo_init),
        reset: None,
        migrate: None,
        ..NodeVTable::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SR: i32 = 48_000;

    fn init_state() -> Vec<f32> {
        let mut state = vec![0.0f32; SPACE_ECHO_STATE_SIZE];
        unsafe {
            space_echo_init(
                state.as_mut_ptr().cast::<c_void>(),
                SR,
                512,
                std::ptr::null(),
            );
        }
        state
    }

    fn render_with_mods(
        state: &mut [f32],
        left: &[f32],
        right: &[f32],
        mod1: f32,
    ) -> (Vec<f32>, Vec<f32>) {
        let frames = left.len();
        let mut in_l = left.to_vec();
        let mut in_r = right.to_vec();
        let mut m1 = vec![mod1; frames];
        let mut m2 = vec![0.0; frames];
        let mut m3 = vec![0.0; frames];
        let mut m4 = vec![0.0; frames];
        let inputs = [
            in_l.as_mut_ptr(),
            in_r.as_mut_ptr(),
            m1.as_mut_ptr(),
            m2.as_mut_ptr(),
            m3.as_mut_ptr(),
            m4.as_mut_ptr(),
        ];
        let mut out_l = vec![0.0; frames];
        let mut out_r = vec![0.0; frames];
        let outputs = [out_l.as_mut_ptr(), out_r.as_mut_ptr()];
        unsafe {
            space_echo_process(
                inputs.as_ptr(),
                outputs.as_ptr(),
                frames as c_int,
                state.as_mut_ptr().cast::<c_void>(),
                std::ptr::null_mut(),
            );
        }
        (out_l, out_r)
    }

    fn render(state: &mut [f32], left: &[f32], right: &[f32]) -> (Vec<f32>, Vec<f32>) {
        render_with_mods(state, left, right, 0.0)
    }

    fn rms(samples: &[f32]) -> f32 {
        (samples.iter().map(|x| x * x).sum::<f32>() / samples.len() as f32).sqrt()
    }

    // Quiet-test baseline: zero out character noise sources and the stereo
    // width so single-channel assertions see the plain mono echo path.
    fn clean_state() -> Vec<f32> {
        let mut state = init_state();
        state[STATE_AGE] = 0.0;
        state[STATE_WOW_FLUTTER] = 0.0;
        state[STATE_STEREO_WIDTH] = 0.0;
        state[STATE_SMOOTH_WIDTH] = 0.0;
        state
    }

    // eseq-ur4: a node whose sample-rate state slot was zeroed (or clobbered by
    // a stale param layout writing a knob value into it) used to reach
    // `freq.clamp(20.0, sr * 0.49)` with `max` below `min`, and f32::clamp
    // panics on an inverted range. The process fn is `extern "C"`, so that
    // panic aborted the whole app from an audio worker thread on Play.
    #[test]
    fn zeroed_sample_rate_state_passes_audio_through_instead_of_aborting() {
        for bogus_sr in [0.0f32, 0.5, 1.0, -48_000.0, f32::NAN] {
            let mut state = clean_state();
            state[STATE_SAMPLE_RATE] = bogus_sr;
            let left = impulse(256);
            let right = impulse(256);
            let (out_l, out_r) = render(&mut state, &left, &right);
            assert_eq!(out_l, left, "sr={bogus_sr}");
            assert_eq!(out_r, right, "sr={bogus_sr}");
        }
    }

    // The coefficient helpers are shared by every read head, so harden them
    // directly too: no inverted clamp, and a finite result for any input.
    #[test]
    fn lowpass_coeffs_stay_finite_for_unusable_sample_rates() {
        for bogus_sr in [0.0f32, 0.5, 1.0, -48_000.0, f32::NAN, f32::INFINITY] {
            let coeffs = lowpass_coeffs(8_000.0, bogus_sr);
            for c in [coeffs.b0, coeffs.b1, coeffs.b2, coeffs.a1, coeffs.a2] {
                assert!(c.is_finite(), "sr={bogus_sr} coeff={c}");
            }
        }
    }

    fn impulse(frames: usize) -> Vec<f32> {
        let mut v = vec![0.0; frames];
        v[0] = 1.0;
        v
    }

    fn sine(freq: f32, amp: f32, frames: usize) -> Vec<f32> {
        (0..frames)
            .map(|i| amp * (std::f32::consts::TAU * freq * i as f32 / SR as f32).sin())
            .collect()
    }

    // Local peaks above a threshold, at least `min_gap` apart.
    fn echo_peaks(samples: &[f32], threshold: f32, min_gap: usize) -> Vec<usize> {
        let mut peaks = Vec::new();
        let mut i = 1;
        while i < samples.len() - 1 {
            let a = samples[i].abs();
            if a > threshold && a >= samples[i - 1].abs() && a >= samples[i + 1].abs() {
                if peaks.last().map_or(true, |&p: &usize| i - p > min_gap) {
                    peaks.push(i);
                    i += min_gap;
                    continue;
                }
            }
            i += 1;
        }
        peaks
    }

    // Echo-only heads 1+2 with dry muted, speed pinned to nominal.
    fn width_test_state(width: f32) -> Vec<f32> {
        let mut state = clean_state();
        state[STATE_MODE] = 3.0;
        state[STATE_INTENSITY] = 0.0;
        state[STATE_SMOOTH_INTENSITY] = 0.0;
        state[STATE_DRY] = 0.0;
        state[STATE_SMOOTH_DRY] = 0.0;
        let knob = (1.0 / MIN_SPEED).ln() / (MAX_SPEED / MIN_SPEED).ln();
        state[STATE_RATE] = knob;
        state[STATE_SMOOTH_SPEED] = 1.0;
        state[STATE_STEREO_WIDTH] = width;
        state[STATE_SMOOTH_WIDTH] = width;
        state
    }

    fn peak_near(samples: &[f32], ms: f32) -> f32 {
        let center = (ms * 0.001 * SR as f32) as usize;
        samples[center.saturating_sub(200)..(center + 200).min(samples.len())]
            .iter()
            .fold(0.0f32, |m, x| m.max(x.abs()))
    }

    #[test]
    fn zero_width_paired_heads_stay_mono() {
        let mut state = width_test_state(0.0);
        let frames = SR as usize / 2;
        let (out_l, out_r) = render(&mut state, &impulse(frames), &impulse(frames));
        assert_eq!(out_l, out_r);
    }

    #[test]
    fn width_pans_head_1_left_and_head_2_right() {
        let mut state = width_test_state(1.0);
        let frames = SR as usize / 2;
        let (out_l, out_r) = render(&mut state, &impulse(frames), &impulse(frames));
        let (l1, r1) = (peak_near(&out_l, 69.0), peak_near(&out_r, 69.0));
        let (l2, r2) = (peak_near(&out_l, 138.0), peak_near(&out_r, 138.0));
        assert!(l1 > 3.0 * r1, "head 1 should lean left: L {l1} vs R {r1}");
        assert!(r2 > 3.0 * l2, "head 2 should lean right: L {l2} vs R {r2}");
    }

    #[test]
    fn width_never_changes_the_mono_sum() {
        let frames = SR as usize / 2;
        let mut narrow = width_test_state(0.0);
        let (nl, nr) = render(&mut narrow, &impulse(frames), &impulse(frames));
        let mut wide = width_test_state(1.0);
        let (wl, wr) = render(&mut wide, &impulse(frames), &impulse(frames));
        for i in 0..frames {
            let mid_n = 0.5 * (nl[i] + nr[i]);
            let mid_w = 0.5 * (wl[i] + wr[i]);
            assert!(
                (mid_n - mid_w).abs() < 1e-5,
                "mono sum diverged at {i}: {mid_n} vs {mid_w}"
            );
        }
    }

    #[test]
    fn single_head_stays_centered_at_full_width() {
        let mut state = width_test_state(1.0);
        state[STATE_MODE] = 1.0; // head 2 only
        let frames = SR as usize / 2;
        let (out_l, out_r) = render(&mut state, &impulse(frames), &impulse(frames));
        assert_eq!(out_l, out_r);
    }

    #[test]
    fn grampian_production_width_preserves_mono_and_block_partition() {
        let mut input = vec![[0.0; 2]; 24000];
        input[0] = [0.5; 2];
        input[701] = [-0.25, 0.1];
        let settings = SpaceEchoRenderSettings::default();
        let mono = render_space_echo(&input, &settings).unwrap();
        assert!(mono.iter().all(|v| v[0] == v[1] && v[0].is_finite()));
        let mut wide_settings = settings.clone();
        wide_settings.width = 1.0;
        let wide = render_space_echo(&input, &wide_settings).unwrap();
        assert!(wide.iter().any(|v| (v[0] - v[1]).abs() > 1e-3));
        for (a, b) in mono.iter().zip(&wide) {
            assert!((a[0] - (b[0] + b[1]) * 0.5).abs() < 2e-6);
        }
        let mut other_blocks = settings.clone();
        other_blocks.block_size = 31;
        assert_eq!(mono, render_space_echo(&input, &other_blocks).unwrap());
        // Exercise tape -> spring routing as well as the reverb-only mode.
        other_blocks.mode = 7;
        other_blocks.block_size = 128;
        let echoes = render_space_echo(&input, &other_blocks).unwrap();
        assert!(echoes.iter().zip(&mono).any(|(a,b)| (a[0]-b[0]).abs() > 1e-3));
    }

    #[test]
    fn grampian_type_crossfade_does_not_resurrect_a_dormant_tail() {
        let mut state = clean_state();
        state[STATE_MODE] = 11.0;
        state[STATE_DRY] = 0.0;
        state[STATE_SMOOTH_DRY] = 0.0;
        state[STATE_SPRING_TYPE] = 1.0;
        state[STATE_SPRING_TYPE_MIX] = 1.0;
        let (excited, _) = render(&mut state, &impulse(4800), &impulse(4800));
        assert!(rms(&excited) > 1e-4);
        state[STATE_SPRING_TYPE] = 0.0;
        let silence = vec![0.0; 48000];
        let (left, right) = render(&mut state, &silence, &silence);
        assert!(left.iter().chain(&right).all(|x| x.is_finite() && x.abs() < 1.0));
        assert_eq!(state[STATE_SPRING_TYPE_MIX], 0.0);
        state[STATE_SPRING_TYPE] = 1.0;
        // Keep the outgoing RE-201 and preamp state identical. They can have
        // a legitimate tail from the DC-blocker's post-impulse residual; only
        // the dormant Grampian's stored energy must be forgotten.
        let mut cleared = state.clone();
        cleared[STATE_GRAMPIAN..STATE_GRAMPIAN + grampian::STATE_LEN].fill(0.0);
        let actual = render(&mut state, &silence, &silence);
        let expected = render(&mut cleared, &silence, &silence);
        assert_eq!(actual, expected, "old Grampian tail returned");
        assert_eq!(state[STATE_SPRING_TYPE_MIX], 1.0);
    }

    #[test]
    fn grampian_production_automation_remains_bounded() {
        let mut state = clean_state();
        state[STATE_MODE] = 11.0;
        state[STATE_SPRING_TYPE] = 1.0;
        state[STATE_DRY] = 0.0;
        state[STATE_SMOOTH_DRY] = 0.0;
        for block in 0..400 {
            state[STATE_TENSION] = if block % 50 < 25 { 0.0 } else { 1.0 };
            state[STATE_STEREO_WIDTH] = (block % 100) as f32 / 99.0;
            let input = if block % 31 == 0 { impulse(128) } else { vec![0.0; 128] };
            let (left, right) = render(&mut state, &input, &input);
            assert!(left.iter().chain(&right).all(|x| x.is_finite() && x.abs() < 4.0));
        }
    }

    #[test]
    fn tone_knobs_shape_reverb_only_mode() {
        let run = |treble: f32| {
            let mut state = clean_state();
            state[STATE_MODE] = 11.0; // reverb only
            state[STATE_DRY] = 0.0;
            state[STATE_SMOOTH_DRY] = 0.0;
            state[STATE_TREBLE] = treble;
            state[STATE_SMOOTH_TREBLE] = db_to_amp(treble * 8.0) - 1.0;
            let frames = SR as usize;
            let (out_l, _) = render(&mut state, &impulse(frames), &impulse(frames));
            // First-difference RMS emphasizes the treble band the shelf acts on.
            let hf: Vec<f32> = out_l.windows(2).map(|w| w[1] - w[0]).collect();
            rms(&hf)
        };
        let dark = run(-1.0);
        let bright = run(1.0);
        assert!(
            bright > dark * 1.5,
            "treble knob should shape the reverb-only tail: dark {dark} vs bright {bright}"
        );
    }

    #[test]
    fn tail_sleep_needs_a_new_machine_and_wakes_like_a_never_sleeping_one() {
        use crate::effects::tail_sleep::test_support::{burst, sleep_and_wake, Instance};
        // Echo only (mode 5), and echo + the Grampian spring (mode 7). The
        // RE-201 spring fit rings for tens of seconds near its -80 dB gate,
        // so it is left out to keep the test short; it sleeps the same way.
        for (mode, spring_type) in [(5.0, 0.0), (7.0, 1.0)] {
            let mut a = init_state();
            let mut b = init_state();
            for state in [&mut a, &mut b] {
                // Age 0: no hiss or splice thumps, so the loop can fall silent.
                state[STATE_AGE] = 0.0;
                state[STATE_WOW_FLUTTER] = 0.0;
                state[STATE_MODE] = mode;
                state[STATE_INTENSITY] = 0.2;
                state[STATE_SPRING_TYPE] = spring_type;
            }
            let hold = TAPE_BUF_LEN as f32;
            let sleeper = Instance { state: a.as_mut_ptr().cast(), quiet: &mut a[STATE_QUIET_FRAMES] };
            let reference = Instance { state: b.as_mut_ptr().cast(), quiet: &mut b[STATE_QUIET_FRAMES] };
            let report = unsafe {
                sleep_and_wake(space_echo_process, &sleeper, &reference, 6, &burst(4800, 0.5, 23), 2048,
                    300, hold, &burst(2048, 0.5, 29))
            };
            assert!(report.slept_blocks > 20, "mode {mode}: {report:?}");
            assert!(report.slept_output_exact_zero, "mode {mode}: {report:?}");
            assert!(report.reference_peak_while_asleep <= 1e-5, "mode {mode}: {report:?}");
            assert!(report.wake_reference_peak > 0.1, "mode {mode}: {report:?}");
            assert!(report.wake_max_diff <= 1e-4, "mode {mode}: {report:?}");
            assert_eq!(report.quiet_after_wake, 0.0);
        }
    }

    #[test]
    fn an_aged_machine_hisses_on_and_never_sleeps() {
        let mut state = init_state();
        assert!(state[STATE_AGE] > 0.0);
        let silence = vec![0.0f32; 2048];
        let mut last_peak = 0.0f32;
        for _ in 0..(3 * TAPE_BUF_LEN / 2048) {
            let (out_l, _) = render(&mut state, &silence, &silence);
            last_peak = out_l.iter().fold(0.0, |p, v| p.max(v.abs()));
        }
        assert!(last_peak > 1e-6, "tape hiss must keep playing: {last_peak}");
        assert_eq!(state[STATE_QUIET_FRAMES], 0.0);
    }

    #[test]
    fn bypass_copies_input_exactly() {
        let mut state = init_state();
        state[STATE_ENABLED] = 0.0;
        let left = vec![0.1, -0.2, 0.3, -0.4];
        let right = vec![-0.1, 0.2, -0.3, 0.4];
        let (out_l, out_r) = render(&mut state, &left, &right);
        assert_eq!(out_l, left);
        assert_eq!(out_r, right);
    }

    #[test]
    fn head_delays_follow_the_1_2_3_ratio() {
        // Mode 6 (all heads, echo only is index 5), no feedback, dry muted.
        let mut state = clean_state();
        state[STATE_MODE] = 5.0;
        state[STATE_INTENSITY] = 0.0;
        state[STATE_SMOOTH_INTENSITY] = 0.0;
        state[STATE_DRY] = 0.0;
        state[STATE_SMOOTH_DRY] = 0.0;
        // Pin speed to nominal: knob for ratio 1.0 in the exponential map.
        let knob = (1.0 / MIN_SPEED).ln() / (MAX_SPEED / MIN_SPEED).ln();
        state[STATE_RATE] = knob;
        state[STATE_SMOOTH_SPEED] = 1.0;

        let frames = SR as usize / 2 + 4096;
        let (out_l, _) = render(&mut state, &impulse(frames), &impulse(frames));
        let peaks = echo_peaks(&out_l, 0.02, 800);
        assert!(peaks.len() >= 3, "expected 3 head echoes, got {peaks:?}");
        let expected = [69.0, 138.0, 207.0];
        for (peak, ms) in peaks.iter().zip(expected) {
            let got_ms = *peak as f32 * 1000.0 / SR as f32;
            assert!(
                (got_ms - ms).abs() < 4.0,
                "head echo at {got_ms} ms, expected {ms} ms (peaks {peaks:?})"
            );
        }
    }

    #[test]
    fn repeat_rate_scales_all_heads_together() {
        let run = |knob: f32| {
            let mut state = clean_state();
            state[STATE_MODE] = 5.0;
            state[STATE_INTENSITY] = 0.0;
            state[STATE_SMOOTH_INTENSITY] = 0.0;
            state[STATE_DRY] = 0.0;
            state[STATE_SMOOTH_DRY] = 0.0;
            state[STATE_RATE] = knob;
            state[STATE_SMOOTH_SPEED] = target_speed(0.0, MODES[5].0, knob, 6.0, 0.0, 120.0);
            let frames = SR as usize + 8192;
            let (out_l, _) = render(&mut state, &impulse(frames), &impulse(frames));
            echo_peaks(&out_l, 0.02, 800)
        };
        let slow = run(0.1);
        let fast = run(0.9);
        assert!(slow.len() >= 3 && fast.len() >= 3);
        let ratio = slow[0] as f32 / fast[0] as f32;
        for h in 0..3 {
            let r = slow[h] as f32 / fast[h] as f32;
            assert!(
                (r / ratio - 1.0).abs() < 0.05,
                "head {h} scaled by {r}, expected ~{ratio}"
            );
        }
        assert!(ratio > 1.5, "slow/fast delay ratio {ratio} too small");
    }

    #[test]
    fn sync_puts_each_single_selected_head_on_the_division() {
        // 1/8 @ 60 BPM = 500 ms. This is deliberately slower than the
        // hardware motor range for head 1: sync must still honor the division
        // rather than folding it to a faster octave.
        for mode_idx in 0..3 {
            let mut state = clean_state();
            let head_mask = MODES[mode_idx].0;
            state[STATE_MODE] = mode_idx as f32;
            state[STATE_INTENSITY] = 0.0;
            state[STATE_SMOOTH_INTENSITY] = 0.0;
            state[STATE_DRY] = 0.0;
            state[STATE_SMOOTH_DRY] = 0.0;
            state[STATE_SYNC] = 1.0;
            state[STATE_SYNC_DIV] = 3.0; // 1/8
            state[STATE_BPM] = 60.0;
            state[STATE_SMOOTH_SPEED] = target_speed(1.0, head_mask, 0.5, 3.0, 0.0, 60.0);

            let frames = SR as usize;
            let (out_l, _) = render(&mut state, &impulse(frames), &impulse(frames));
            let peaks = echo_peaks(&out_l, 0.02, 800);
            assert!(!peaks.is_empty(), "mode {} produced no echo", mode_idx + 1);
            let got_ms = peaks[0] as f32 * 1000.0 / SR as f32;
            assert!(
                (got_ms - 500.0).abs() < 5.0,
                "mode {} synced at {got_ms} ms, expected 500 ms",
                mode_idx + 1
            );
        }
    }

    #[test]
    fn sync_anchors_multi_head_modes_to_the_first_active_head() {
        let division_ms = synced_ms(3.0, 0.0, 60.0); // 1/8 = 500 ms

        for mode_idx in 3..6 {
            let head_mask = MODES[mode_idx].0;
            let first_head = (0..HEAD_MS.len())
                .find(|head| head_mask & (1 << head) != 0)
                .unwrap();
            let speed = target_speed(1.0, head_mask, 0.5, 3.0, 0.0, 60.0);
            let first_head_ms = HEAD_MS[first_head] / speed;
            assert!(
                (first_head_ms - division_ms).abs() < 0.001,
                "mode {} first head synced at {first_head_ms} ms, expected {division_ms} ms",
                mode_idx + 1
            );
        }
    }

    #[test]
    fn self_oscillation_sustains_and_stays_bounded() {
        let mut state = init_state();
        state[STATE_MODE] = 1.0;
        state[STATE_INTENSITY] = 1.0;
        state[STATE_DRY] = 0.0;

        // Excite with a short burst, then run on silence.
        let burst = sine(660.0, 0.8, 4096);
        let _ = render(&mut state, &burst, &burst);
        let silence = vec![0.0; SR as usize * 5];
        let (out_l, out_r) = render(&mut state, &silence, &silence);
        for v in out_l.iter().chain(out_r.iter()) {
            assert!(v.is_finite(), "non-finite sample: {v}");
            assert!(v.abs() < 4.0, "runaway sample: {v}");
        }
        let tail = &out_l[out_l.len() - SR as usize..];
        assert!(
            rms(tail) > 0.01,
            "self-oscillation died out, tail rms {}",
            rms(tail)
        );
    }

    #[test]
    fn multi_head_modes_decay_like_single_head_modes() {
        // Below the self-oscillation threshold every mode must decay; before
        // feedback normalization the 1+2 / 2+3 modes regenerated 2× hotter
        // and ran away where single heads decayed.
        let tail_rms = |mode: f32| {
            let mut state = clean_state();
            state[STATE_MODE] = mode;
            state[STATE_INTENSITY] = 0.8; // loop gain ~0.97, decaying
            state[STATE_SMOOTH_INTENSITY] = intensity_gain(0.8);
            state[STATE_DRY] = 0.0;
            state[STATE_SMOOTH_DRY] = 0.0;
            let burst = sine(660.0, 0.5, 4096);
            let _ = render(&mut state, &burst, &burst);
            let silence = vec![0.0; SR as usize * 4];
            let (out_l, _) = render(&mut state, &silence, &silence);
            for v in &out_l {
                assert!(v.is_finite(), "mode {mode}: non-finite sample");
                assert!(v.abs() < 4.0, "mode {mode}: runaway sample {v}");
            }
            rms(&out_l[out_l.len() - SR as usize..])
        };
        let single = tail_rms(0.0);
        let pair = tail_rms(3.0);
        let all = tail_rms(5.0);
        assert!(single < 0.05, "single head should decay, tail {single}");
        assert!(pair < 0.05, "1+2 mode should decay, tail {pair}");
        assert!(all < 0.05, "all-heads mode should decay, tail {all}");
    }

    #[test]
    fn repeats_get_progressively_darker() {
        // Broadband click through head 1 with feedback; later repeats should
        // have less high-frequency content relative to lows.
        let mut state = clean_state();
        state[STATE_MODE] = 0.0;
        state[STATE_INTENSITY] = 0.6;
        state[STATE_SMOOTH_INTENSITY] = intensity_gain(0.6);
        state[STATE_DRY] = 0.0;
        state[STATE_SMOOTH_DRY] = 0.0;
        state[STATE_SMOOTH_SPEED] = 1.0;
        let knob = (1.0 / MIN_SPEED).ln() / (MAX_SPEED / MIN_SPEED).ln();
        state[STATE_RATE] = knob;

        let frames = SR as usize;
        let (out_l, _) = render(&mut state, &impulse(frames), &impulse(frames));

        // Repeat windows around 69 ms and 3×69 ms.
        let window = |center_ms: f32| {
            let c = (center_ms * SR as f32 / 1000.0) as usize;
            &out_l[c - 600..c + 600]
        };
        let tilt = |w: &[f32]| {
            // Crude spectral tilt: RMS of the first difference (HF proxy)
            // over RMS of the signal (broadband).
            let d: Vec<f32> = w.windows(2).map(|p| p[1] - p[0]).collect();
            rms(&d) / rms(w).max(1e-9)
        };
        let first = tilt(window(69.0));
        let third = tilt(window(207.0));
        assert!(
            third < first * 0.97,
            "third repeat tilt {third} should be darker than first {first}"
        );
    }

    #[test]
    fn speed_change_glides_instead_of_jumping() {
        // Echoes of a sine should pass through intermediate delays when the
        // rate knob moves — the read heads glide, so the echo of a constant
        // tone shifts pitch rather than crossfading.
        let mut state = clean_state();
        state[STATE_MODE] = 0.0;
        state[STATE_INTENSITY] = 0.0;
        state[STATE_SMOOTH_INTENSITY] = 0.0;
        state[STATE_DRY] = 0.0;
        state[STATE_SMOOTH_DRY] = 0.0;
        state[STATE_RATE] = 0.8;
        state[STATE_SMOOTH_SPEED] = target_speed(0.0, MODES[0].0, 0.8, 6.0, 0.0, 120.0);

        // Feed a steady tone so the tape is full of it.
        let tone = sine(1000.0, 0.5, SR as usize);
        let _ = render(&mut state, &tone, &tone);
        // Drop the speed sharply and keep feeding the tone; during the glide
        // the echo is read faster/slower than written → frequency shifts.
        state[STATE_RATE] = 0.2;
        let tone2 = sine(1000.0, 0.5, SR as usize / 2);
        let (out_l, _) = render(&mut state, &tone2, &tone2);

        // Measure dominant frequency early in the glide via zero crossings.
        let seg = &out_l[2000..10000];
        let crossings = seg.windows(2).filter(|w| w[0] < 0.0 && w[1] >= 0.0).count();
        let freq = crossings as f32 * SR as f32 / seg.len() as f32;
        assert!(
            (freq - 1000.0).abs() > 30.0,
            "echo frequency {freq} should be shifted during the speed glide"
        );
    }

    #[test]
    fn spring_reverb_rings_disperses_and_decays() {
        let mut state = clean_state();
        state[STATE_MODE] = 11.0; // reverb only
        state[STATE_DRY] = 0.0;
        state[STATE_SMOOTH_DRY] = 0.0;
        state[STATE_REVERB_VOL] = 1.0;
        state[STATE_SMOOTH_REVERB] = 1.0;

        let frames = SR as usize * 5;
        let (out_l, _) = render(&mut state, &impulse(frames), &impulse(frames));

        let early = rms(&out_l[2400..4800]); // ~50-100 ms
        let late = rms(&out_l[SR as usize..SR as usize + 4800]); // ~1 s
        assert!(early > 1.0e-4, "spring produced no early energy: {early}");
        assert!(
            late < early,
            "spring should decay: early {early} late {late}"
        );
        let tail = rms(&out_l[frames - 4800..]);
        assert!(tail < 1.0e-3, "spring tail did not die out: {tail}");

        // Dispersion: a low-frequency band's energy should arrive later than
        // a high band's. Compare centroid-in-time of band-filtered outputs.
        let band_centroid = |freq: f32| {
            let mut z1 = 0.0;
            let mut z2 = 0.0;
            let coefs = lowpass_coeffs(freq, SR as f32);
            let mut num = 0.0;
            let mut den = 0.0;
            for (n, &x) in out_l[..SR as usize / 4].iter().enumerate() {
                let y = biquad_sample(x, coefs, &mut z1, &mut z2);
                let e = y * y;
                num += n as f32 * e;
                den += e;
            }
            num / den.max(1e-12)
        };
        let low_centroid = band_centroid(400.0);
        let broadband_centroid = band_centroid(8000.0);
        assert!(
            low_centroid > broadband_centroid,
            "spring chirp: low band centroid {low_centroid} should lag broadband {broadband_centroid}"
        );
    }

    /// The RE-201 voice's envelope gate (`SPRING_GATE_THRESH`): a dead tail
    /// is cut to exact silence, and the gate reopens on new input. Type 0
    /// only — the Grampian ignores the gate and sleeps on its own detector
    /// (see `grampian_sleeps_to_exact_silence_after_its_tail`).
    #[test]
    fn spring_gate_silences_dead_tails_and_reopens() {
        let mut state = clean_state();
        state[STATE_MODE] = 11.0; // reverb only
        state[STATE_DRY] = 0.0;
        state[STATE_SMOOTH_DRY] = 0.0;
        state[STATE_REVERB_VOL] = 1.0;
        state[STATE_SMOOTH_REVERB] = 1.0;
        state[STATE_SPRING_TYPE] = 0.0;
        assert_eq!(state[STATE_SPRING_TYPE_MIX], 0.0, "RE-201 voice must be seated");
        // The RE-201 tail crosses the -80 dBFS gate threshold after ~13.5 s.
        let frames = SR as usize * 15;
        let (out_l, _) = render(&mut state, &impulse(frames), &impulse(frames));
        let tail = &out_l[frames - SR as usize / 2..];
        assert!(
            tail.iter().all(|x| *x == 0.0),
            "gated tail should be exactly silent"
        );
        // The level right before the gate closed must already be inaudible.
        let last_nz = out_l.iter().rposition(|x| *x != 0.0).unwrap();
        let cutoff = out_l[last_nz.saturating_sub(2400)..=last_nz]
            .iter()
            .fold(0.0f32, |m, x| m.max(x.abs()));
        assert!(cutoff < 3.0e-4, "gate cut an audible tail: peak {cutoff}");
        // A new impulse reopens the gate with no warm-up gap.
        let half = SR as usize / 2;
        let (out2, _) = render(&mut state, &impulse(half), &impulse(half));
        assert!(
            rms(&out2) > 2.0e-4,
            "gate failed to reopen: rms {}",
            rms(&out2)
        );
    }

    /// The Grampian has no envelope gate: it preserves low modes and its
    /// own silence detector clears it at -100 rather than -80 dBFS. Its
    /// measured tail falls below that floor after ~6 s, after which the
    /// output is exactly zero and a new impulse wakes it with no gap.
    #[test]
    fn grampian_sleeps_to_exact_silence_after_its_tail() {
        let mut state = clean_state();
        state[STATE_MODE] = 11.0; // reverb only
        state[STATE_DRY] = 0.0;
        state[STATE_SMOOTH_DRY] = 0.0;
        state[STATE_REVERB_VOL] = 1.0;
        state[STATE_SMOOTH_REVERB] = 1.0;
        state[STATE_SPRING_TYPE] = 1.0;
        let frames = SR as usize * 8;
        let (out_l, _) = render(&mut state, &impulse(frames), &impulse(frames));
        let tail = &out_l[frames - SR as usize / 2..];
        assert!(tail.iter().all(|x| *x == 0.0), "dormant Grampian should be exactly silent");
        let last_nz = out_l.iter().rposition(|x| *x != 0.0).unwrap();
        let cutoff = out_l[last_nz.saturating_sub(2400)..=last_nz]
            .iter()
            .fold(0.0f32, |m, x| m.max(x.abs()));
        assert!(cutoff < 3.0e-4, "Grampian slept on an audible tail: peak {cutoff}");
        let half = SR as usize / 2;
        let (out2, _) = render(&mut state, &impulse(half), &impulse(half));
        assert!(rms(&out2) > 2.0e-4, "Grampian failed to wake: rms {}", rms(&out2));
    }

    /// The spring bus goes dormant through an echo-only mode or bypass too,
    /// not only through the type crossfade endpoints: neither voice runs and
    /// the crossfade is frozen, so re-entry must clear the selected voice
    /// rather than resume the tail it was holding minutes ago.
    #[test]
    fn dormant_spring_tail_is_cleared_on_mode_and_bypass_reentry() {
        let spring_range = |state: &[f32]| {
            let mut cleared = state.to_vec();
            cleared[STATE_SPRING_BASS_LP_A..STATE_SPRING_A].fill(0.0);
            cleared[STATE_SPRING_A..STATE_SPRING_A + 2 * SPRING_TANK_STATE_LEN].fill(0.0);
            cleared[STATE_GRAMPIAN..STATE_GRAMPIAN + grampian::STATE_LEN].fill(0.0);
            cleared
        };
        let silence = vec![0.0; 4800];
        for spring_type in [0.0f32, 1.0] {
            for bypass in [false, true] {
                let mut state = clean_state();
                state[STATE_MODE] = 11.0;
                state[STATE_DRY] = 0.0;
                state[STATE_SMOOTH_DRY] = 0.0;
                // Echo return off so the echo-only mode is audibly silent
                // (the tape still runs and still feeds the spring bus).
                state[STATE_ECHO_VOL] = 0.0;
                state[STATE_SMOOTH_ECHO] = 0.0;
                state[STATE_SPRING_TYPE] = spring_type;
                state[STATE_SPRING_TYPE_MIX] = spring_type;
                let (excited, _) = render(&mut state, &impulse(4800), &impulse(4800));
                assert!(rms(&excited) > 1e-4);
                // Go dormant while the tail is still ringing.
                if bypass {
                    state[STATE_ENABLED] = 0.0;
                } else {
                    state[STATE_MODE] = 4.0; // heads 2+3, no reverb
                }
                let (dormant, _) = render(&mut state, &silence, &silence);
                assert!(rms(&dormant) < 1e-6, "dormant spring leaked: type {spring_type}");
                assert_eq!(state[STATE_SPRING_TYPE_MIX], spring_type, "crossfade is frozen");
                // Re-enter: the held tail must be forgotten, everything else kept.
                state[STATE_ENABLED] = 1.0;
                state[STATE_MODE] = 11.0;
                let mut cleared = spring_range(&state);
                let actual = render(&mut state, &silence, &silence);
                let expected = render(&mut cleared, &silence, &silence);
                assert_eq!(
                    actual, expected,
                    "old spring tail returned: type {spring_type} bypass {bypass}"
                );
                assert_eq!(state[STATE_SPRING_TYPE_MIX], spring_type);
            }
        }
    }

    #[test]
    fn reverb_is_muted_in_echo_only_modes() {
        let mut state = clean_state();
        state[STATE_MODE] = 0.0; // head 1, no reverb
        state[STATE_DRY] = 0.0;
        state[STATE_SMOOTH_DRY] = 0.0;
        state[STATE_ECHO_VOL] = 0.0;
        state[STATE_SMOOTH_ECHO] = 0.0;
        state[STATE_REVERB_VOL] = 1.5;
        state[STATE_SMOOTH_REVERB] = 0.0;
        let frames = SR as usize;
        let (out_l, _) = render(&mut state, &impulse(frames), &impulse(frames));
        assert!(
            rms(&out_l) < 1.0e-5,
            "echo-only mode leaked reverb: rms {}",
            rms(&out_l)
        );
    }

    #[test]
    fn splice_thump_is_periodic_with_age() {
        let mut state = init_state();
        state[STATE_MODE] = 0.0;
        state[STATE_AGE] = 1.0;
        state[STATE_WOW_FLUTTER] = 0.0;
        state[STATE_INTENSITY] = 0.0;
        state[STATE_DRY] = 0.0;
        state[STATE_ECHO_VOL] = 1.5;
        state[STATE_SMOOTH_SPEED] = 1.0;
        let knob = (1.0 / MIN_SPEED).ln() / (MAX_SPEED / MIN_SPEED).ln();
        state[STATE_RATE] = knob;

        // Silence in: only hiss + thumps come out. The thump is low-frequency,
        // the hiss broadband — isolate it with a 120 Hz lowpass before taking
        // the envelope, and skip the startup transient. The thump period at
        // speed 1.0 is 5.4 s (wraps land at ~5.4 s and ~10.8 s).
        let frames = SR as usize * 12;
        let silence = vec![0.0; frames];
        let (out_l, _) = render(&mut state, &silence, &silence);
        let lp = lowpass_coeffs(120.0, SR as f32);
        let mut z1 = 0.0;
        let mut z2 = 0.0;
        let mut env = 0.0;
        let coef = one_pole_coef(30.0, SR as f32);
        let envelope: Vec<f32> = out_l
            .iter()
            .map(|x| {
                let y = biquad_sample(*x, lp, &mut z1, &mut z2);
                env += coef * (y.abs() - env);
                env
            })
            .collect();
        // Thumps wrap at 5.4 s and 10.8 s (plus the ~69 ms head delay). Find
        // the envelope argmax in a window around each and check the spacing.
        let argmax_in = |from_s: f32, to_s: f32| {
            let a = (from_s * SR as f32) as usize;
            let b = (to_s * SR as f32) as usize;
            let (idx, peak) = envelope[a..b]
                .iter()
                .enumerate()
                .max_by(|x, y| x.1.total_cmp(y.1))
                .unwrap();
            (a + idx, *peak)
        };
        let (first, first_peak) = argmax_in(4.0, 7.0);
        let (second, second_peak) = argmax_in(9.4, 12.0);
        let noise_floor = envelope[(2.0 * SR as f32) as usize..(4.0 * SR as f32) as usize]
            .iter()
            .cloned()
            .fold(0.0, f32::max);
        assert!(
            first_peak > noise_floor * 1.5 && second_peak > noise_floor * 1.5,
            "thumps ({first_peak}, {second_peak}) should clear the hiss floor {noise_floor}"
        );
        let period_s = (second - first) as f32 / SR as f32;
        assert!(
            (period_s - 5.4).abs() < 0.3,
            "splice period {period_s} s, expected ~5.4 s"
        );
    }

    #[test]
    fn modulation_inputs_affect_intensity_and_volumes() {
        // Intensity modulation adds repeat energy.
        let mut state = clean_state();
        state[STATE_MODE] = 0.0;
        state[STATE_INTENSITY] = 0.0;
        state[STATE_SMOOTH_INTENSITY] = 0.0;
        state[STATE_DRY] = 0.0;
        state[STATE_SMOOTH_DRY] = 0.0;
        state[STATE_MOD_INTENSITY_DEPTH_1] = 0.8;
        let frames = SR as usize;
        let (base, _) = render(&mut state.clone(), &impulse(frames), &impulse(frames));
        let (modded, _) = render_with_mods(&mut state, &impulse(frames), &impulse(frames), 1.0);
        let tail_start = SR as usize / 4;
        let base_tail: f32 = base[tail_start..].iter().map(|x| x.abs()).sum();
        let mod_tail: f32 = modded[tail_start..].iter().map(|x| x.abs()).sum();
        assert!(
            mod_tail > base_tail + 0.05,
            "intensity modulation should add repeats: {mod_tail} vs {base_tail}"
        );

        // Echo volume modulation changes output level.
        let mut state = clean_state();
        state[STATE_MODE] = 0.0;
        state[STATE_INTENSITY] = 0.0;
        state[STATE_SMOOTH_INTENSITY] = 0.0;
        state[STATE_DRY] = 0.0;
        state[STATE_SMOOTH_DRY] = 0.0;
        state[STATE_ECHO_VOL] = 0.2;
        state[STATE_SMOOTH_ECHO] = 0.2;
        state[STATE_MOD_ECHO_DEPTH_1] = 1.0;
        let (base, _) = render(&mut state.clone(), &impulse(frames), &impulse(frames));
        let (modded, _) = render_with_mods(&mut state, &impulse(frames), &impulse(frames), 1.0);
        assert!(
            rms(&modded) > rms(&base) * 2.0,
            "echo volume modulation should boost output"
        );

        // Rate modulation moves the echo earlier (mod pushes knob up = faster).
        let mut state = clean_state();
        state[STATE_MODE] = 0.0;
        state[STATE_INTENSITY] = 0.0;
        state[STATE_SMOOTH_INTENSITY] = 0.0;
        state[STATE_DRY] = 0.0;
        state[STATE_SMOOTH_DRY] = 0.0;
        state[STATE_RATE] = 0.3;
        state[STATE_SMOOTH_SPEED] = target_speed(0.0, MODES[0].0, 0.3, 6.0, 0.0, 120.0);
        state[STATE_MOD_RATE_DEPTH_1] = 0.6;
        let (base, _) = render(&mut state.clone(), &impulse(frames), &impulse(frames));
        let mut state2 = state.clone();
        // With rate mod the smoothed speed glides up, so the echo lands sooner.
        state2[STATE_SMOOTH_SPEED] = target_speed(0.0, MODES[0].0, 0.9, 6.0, 0.0, 120.0);
        let (modded, _) = render_with_mods(&mut state2, &impulse(frames), &impulse(frames), 1.0);
        let first_peak = |buf: &[f32]| echo_peaks(buf, 0.02, 800).first().copied().unwrap_or(0);
        assert!(
            first_peak(&modded) + 1000 < first_peak(&base),
            "rate modulation should shorten the echo delay"
        );
    }

    #[test]
    fn everything_maxed_stays_finite() {
        let mut state = init_state();
        state[STATE_MODE] = 9.0; // heads 1+2 + reverb
        state[STATE_INTENSITY] = 1.0;
        state[STATE_INPUT_DB] = 24.0;
        state[STATE_WOW_FLUTTER] = 1.0;
        state[STATE_AGE] = 1.0;
        state[STATE_ECHO_VOL] = 1.5;
        state[STATE_REVERB_VOL] = 1.5;
        state[STATE_BASS] = 1.0;
        state[STATE_TREBLE] = 1.0;
        let drive = sine(660.0, 1.0, SR as usize * 2);
        let (out_l, out_r) = render(&mut state, &drive, &drive);
        for v in out_l.iter().chain(out_r.iter()) {
            assert!(v.is_finite(), "non-finite sample: {v}");
            assert!(v.abs() < 16.0, "runaway sample: {v}");
        }
    }

    #[test]
    fn pre_and_de_emphasis_are_exact_linear_inverses() {
        let fs_os = SR as f32 * 2.0;
        let emph_coef = one_pole_coef(2800.0, fs_os);
        let emph_inv_denom = 1.0 / (2.0 - emph_coef);
        for freq in [100.0f32, 1000.0, 2800.0, 6000.0, 12000.0] {
            let mut pre_lp = 0.0f32;
            let mut de_lp = 0.0f32;
            let mut max_err = 0.0f32;
            for n in 0..4096 {
                let x = (std::f32::consts::TAU * freq * n as f32 / fs_os).sin();
                pre_lp += emph_coef * (x - pre_lp);
                let emph = x + (x - pre_lp);
                let de = (emph + (1.0 - emph_coef) * de_lp) * emph_inv_denom;
                de_lp += emph_coef * (de - de_lp);
                max_err = max_err.max((de - x).abs());
            }
            assert!(
                max_err < 1e-5,
                "pre/de-emphasis mismatch at {freq} Hz: max_err={max_err}"
            );
        }
    }

    #[test]
    fn tape_saturator_is_monotonic_zero_dc_and_unity_slope() {
        let bias_tanh = TAPE_BIAS.tanh();
        let norm = 1.0 / (TAPE_DRIVE * (1.0 - bias_tanh * bias_tanh));
        let sat = |x: f32| ((x * TAPE_DRIVE + TAPE_BIAS).tanh() - bias_tanh) * norm;

        assert!(sat(0.0).abs() < 1e-7, "zero input must yield zero DC");
        let eps = 1e-4f32;
        let slope = (sat(eps) - sat(-eps)) / (2.0 * eps);
        assert!(
            (slope - 1.0).abs() < 1e-4,
            "small-signal slope should be unity, got {slope}"
        );
        let mut prev = sat(-20.0);
        for i in -199..=200 {
            let x = i as f32 * 0.1;
            let y = sat(x);
            assert!(y.is_finite() && y.abs() < 1.5, "bounded at x={x}: y={y}");
            assert!(y >= prev, "non-monotonic at x={x}: {y} < {prev}");
            prev = y;
        }
    }

    #[test]
    fn tpt_highpass_blocks_dc_and_passes_highs_at_unity() {
        let k = tpt_one_pole_k(115.0, SR as f32);
        let mut s = 0.0f32;
        let mut dc_out = 0.0f32;
        for _ in 0..SR as usize {
            dc_out = tpt_highpass(1.0, k, &mut s);
        }
        assert!(dc_out.abs() < 1e-5, "DC should decay to zero, got {dc_out}");

        // At cutoff (115 Hz), magnitude should be -3.01 dB (~0.707).
        let mut s = 0.0f32;
        let n = SR as usize / 2;
        let mut out = Vec::with_capacity(n);
        for i in 0..n {
            let x = (std::f32::consts::TAU * 115.0 * i as f32 / SR as f32).sin();
            out.push(tpt_highpass(x, k, &mut s));
        }
        let gain_fc = rms(&out[n / 2..]) * std::f32::consts::SQRT_2;
        assert!(
            (gain_fc - std::f32::consts::FRAC_1_SQRT_2).abs() < 0.01,
            "gain at cutoff should be ~0.707, got {gain_fc}"
        );

        // Well above cutoff (8 kHz), gain should be unity without overshoot.
        let mut s = 0.0f32;
        let mut out = Vec::with_capacity(4096);
        for i in 0..4096 {
            let x = (std::f32::consts::TAU * 8000.0 * i as f32 / SR as f32).sin();
            out.push(tpt_highpass(x, k, &mut s));
        }
        let gain_hf = rms(&out[2048..]) * std::f32::consts::SQRT_2;
        assert!(
            (gain_hf - 1.0).abs() < 0.005,
            "high-frequency gain should be ~1.0, got {gain_hf}"
        );
    }
}

#[cfg(test)]
mod cpu_bench {
    use super::*;
    use std::os::raw::c_void;

    #[test]
    #[ignore = "eseq-4tl: manual diagnostic or benchmark; excluded from the default correctness suite"]
    fn bench_modes() {
        const SR: i32 = 48_000;
        const BLOCK: usize = 128;
        const BLOCKS: usize = 4000; // ~10.7 s of audio
        for (label, mode, spring_type) in [
            ("echo only (mode 3, heads 1+2)", 3.0f32, 0.0f32),
            ("echo+reverb re201 (mode 9)", 9.0, 0.0),
            ("echo+reverb king_tubby (mode 9)", 9.0, 1.0),
            ("reverb only (mode 11)", 11.0, 0.0),
        ] {
            let mut state = vec![0.0f32; SPACE_ECHO_STATE_SIZE];
            unsafe {
                space_echo_init(
                    state.as_mut_ptr().cast::<c_void>(),
                    SR,
                    BLOCK as i32,
                    std::ptr::null(),
                );
            }
            state[STATE_MODE] = mode;
            state[STATE_SPRING_TYPE] = spring_type;
            let mut in_l: Vec<f32> = (0..BLOCK).map(|i| (i as f32 * 0.1).sin() * 0.3).collect();
            let mut in_r = in_l.clone();
            let mut m = vec![0.0f32; BLOCK];
            let mut m2 = vec![0.0f32; BLOCK];
            let mut m3 = vec![0.0f32; BLOCK];
            let mut m4 = vec![0.0f32; BLOCK];
            let inputs = [
                in_l.as_mut_ptr(),
                in_r.as_mut_ptr(),
                m.as_mut_ptr(),
                m2.as_mut_ptr(),
                m3.as_mut_ptr(),
                m4.as_mut_ptr(),
            ];
            let mut out_l = vec![0.0f32; BLOCK];
            let mut out_r = vec![0.0f32; BLOCK];
            let outputs = [out_l.as_mut_ptr(), out_r.as_mut_ptr()];
            let t0 = std::time::Instant::now();
            for _ in 0..BLOCKS {
                unsafe {
                    space_echo_process(
                        inputs.as_ptr(),
                        outputs.as_ptr(),
                        BLOCK as i32,
                        state.as_mut_ptr().cast::<c_void>(),
                        std::ptr::null_mut(),
                    );
                }
            }
            let elapsed = t0.elapsed().as_secs_f64();
            let audio_s = (BLOCK * BLOCKS) as f64 / SR as f64;
            println!(
                "{label}: {:.2} ms total, {:.2}% of realtime",
                elapsed * 1000.0,
                elapsed / audio_s * 100.0
            );
        }
    }
}
