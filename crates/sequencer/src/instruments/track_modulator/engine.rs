//! The Modulator track's signal generator: one graph node, four modes.
//!
//! * `MODE_SIMPLE`: the original rise/fall slew towards the note's gate.
//! * `MODE_ADSR`: attack / decay / sustain / release over the note.
//! * `MODE_CURVE`: a drawn breakpoint curve, either a fixed length that a
//!   note plays its share of, or stretched to fit each note.
//! * `MODE_LFO`: a free-running or tempo-synced waveform, optionally
//!   restarted by and gated to notes.
//!
//! The node also hosts its own four modulation slots ("mods for the
//! modulator"): a voice-modulator kernel embedded at `STATE_KERNEL`, fed the
//! node's own gate, trigger and note pitch, whose slot outputs offset the
//! destinations in `MOD_DESTS` through per-destination depth cells. Nothing
//! runs for it while every slot source is off.
//!
//! Every cell below `STATE_RUNTIME` that a descriptor param points at is
//! saved-project contract (p-locks are identified by node cell): add new
//! params in the reserved gaps, never move one.

use std::os::raw::{c_int, c_void};

use crate::audiograph::{GraphBlockEvent, NodeVTable, GBE_PULSE};
use crate::instruments::voice_modulator as vm;

pub const STATE_VALUE: usize = 0;
const STATE_SAMPLE_RATE: usize = 1;
const STATE_GATE: usize = 2;
pub(super) const STATE_RISE_MS: usize = 3;
pub(super) const STATE_FALL_MS: usize = 4;
const STATE_PULSE_SAMPLES: usize = 5;
const STATE_TRIGGER: usize = 6;
const STATE_PULSE_REMAINING: usize = 7;
const STATE_PULSE_LEVEL: usize = 8;
const STATE_PULSE_ELAPSED: usize = 9;
const STATE_FALL_ELAPSED: usize = 10;
const STATE_FALL_SAMPLES: usize = 11;
pub const STATE_DISPLAY_PHASE: usize = 12;
pub(super) const STATE_ENABLED: usize = 13;
const STATE_TIMELINE_COUNT: usize = 14;

pub(super) const STATE_MODE: usize = 15;
pub(super) const STATE_ADSR_ATTACK_MS: usize = 16;
pub(super) const STATE_ADSR_DECAY_MS: usize = 17;
pub(super) const STATE_ADSR_SUSTAIN: usize = 18;
pub(super) const STATE_ADSR_RELEASE_MS: usize = 19;
pub(super) const STATE_LFO_RATE_HZ: usize = 20;
pub(super) const STATE_LFO_SYNC: usize = 21;
pub(super) const STATE_LFO_DIV: usize = 22;
pub(super) const STATE_LFO_SHAPE: usize = 23;
pub(super) const STATE_LFO_WIDTH: usize = 24;
pub(super) const STATE_LFO_PHASE: usize = 25;
pub(super) const STATE_LFO_RETRIG: usize = 26;
pub(super) const STATE_LFO_GATED: usize = 27;
pub(super) const STATE_LFO_AMOUNT: usize = 28;
pub(super) const STATE_CURVE_TIME: usize = 29;
pub(super) const STATE_CURVE_SYNC: usize = 30;
pub(super) const STATE_CURVE_DIV: usize = 31;
pub(super) const STATE_CURVE_MS: usize = 32;
pub(super) const STATE_CURVE_RELEASE_MS: usize = 33;
pub(super) const STATE_CURVE_LOOP: usize = 34;
pub(super) const STATE_CURVE_COUNT: usize = 35;
// 36..64 reserved for future scalar params; 64..192 stays empty (below).

/// Breakpoints, `CURVE_POINT_STRIDE` cells each: x (0..1 along the curve), y
/// (0..1 output) and the bend of the segment that leaves the point.
///
/// They start past the kernel's own index range on purpose. A p-lock is
/// identified by `(node, cell)`, and an embedded mod param's identity is
/// `(this node, its kernel index)`: keeping this node's own params below the
/// kernel's first param (`vm::PARAM_SLOT_BASE`) or above its last cell means
/// the two can never name the same pair.
pub(super) const STATE_CURVE_POINTS: usize = 192;
const _: () = assert!(STATE_CURVE_COUNT < vm::PARAM_SLOT_BASE && STATE_CURVE_POINTS >= vm::KERNEL_STATE_SIZE);
pub const CURVE_MAX_POINTS: usize = 16;
pub(super) const CURVE_POINT_STRIDE: usize = 3;
pub(super) const CURVE_POINT_X: usize = 0;
pub(super) const CURVE_POINT_Y: usize = 1;
pub(super) const CURVE_POINT_BEND: usize = 2;

/// Modulation depth cells, `vm::SLOT_COUNT` per destination in `MOD_DESTS`
/// order. Room for `MOD_DEST_CAPACITY` destinations.
pub(super) const STATE_DEPTH_BASE: usize = STATE_CURVE_POINTS + CURVE_MAX_POINTS * CURVE_POINT_STRIDE;
const MOD_DEST_CAPACITY: usize = 24;

const STATE_RUNTIME: usize = STATE_DEPTH_BASE + MOD_DEST_CAPACITY * vm::SLOT_COUNT;
const RT_PULSE_TOTAL: usize = STATE_RUNTIME;
const RT_NOTE_HZ: usize = STATE_RUNTIME + 1;
const RT_LIVE_PREV_GATE: usize = STATE_RUNTIME + 2;
const RT_SLICE_START: usize = STATE_RUNTIME + 3;
const RT_ENV: usize = STATE_RUNTIME + 4;
const RT_ENV_STAGE: usize = STATE_RUNTIME + 5;
const RT_RELEASE_FROM: usize = STATE_RUNTIME + 6;
const RT_RELEASE_POS: usize = STATE_RUNTIME + 7;
const RT_CURVE_POS: usize = STATE_RUNTIME + 8;
const RT_CURVE_STAGE: usize = STATE_RUNTIME + 9;
const RT_CURVE_VALUE: usize = STATE_RUNTIME + 10;
const RT_LFO_PHASE: usize = STATE_RUNTIME + 11;
const RT_LFO_ANCHOR: usize = STATE_RUNTIME + 12;
const RT_LFO_RNG: usize = STATE_RUNTIME + 13;
const RT_LFO_HOLD: usize = STATE_RUNTIME + 14;
const RT_LFO_PREV_HOLD: usize = STATE_RUNTIME + 15;
const RT_KERNEL_PREV_GATE: usize = STATE_RUNTIME + 16;
const RT_LAST_RESET: usize = STATE_RUNTIME + 17;
const RT_LAST_MODE: usize = STATE_RUNTIME + 18;
const RUNTIME_CELLS: usize = 32;

/// The embedded voice-modulator kernel. A mod param (`vm::MOD_PARAM_BASE + k`
/// in the descriptor) lives at node cell `STATE_KERNEL + k`.
pub const STATE_KERNEL: usize = STATE_RUNTIME + RUNTIME_CELLS;

const STATE_TIMELINE_BASE: usize = STATE_KERNEL + vm::KERNEL_STATE_SIZE;
const TIMELINE_EVENT_WIDTH: usize = 4;
const TIMELINE_FRAME: usize = 0;
const TIMELINE_PULSE_SAMPLES: usize = 1;
const TIMELINE_PULSE_LEVEL: usize = 2;
const TIMELINE_PITCH_HZ: usize = 3;
pub const MODULATOR_TIMELINE_CAPACITY: usize = crate::sequencer::MAX_STEPS;

pub const PARAM_GATE: u64 = STATE_GATE as u64;
pub const PARAM_RISE_MS: u64 = STATE_RISE_MS as u64;
pub const PARAM_FALL_MS: u64 = STATE_FALL_MS as u64;
pub const PARAM_PULSE_SAMPLES: u64 = STATE_PULSE_SAMPLES as u64;
pub const PARAM_TRIGGER: u64 = STATE_TRIGGER as u64;
pub const PARAM_PULSE_LEVEL: u64 = STATE_PULSE_LEVEL as u64;
pub const PARAM_ENABLED: u64 = STATE_ENABLED as u64;

pub const MODULATOR_ENVELOPE_STATE_SIZE: usize =
    STATE_TIMELINE_BASE + MODULATOR_TIMELINE_CAPACITY * TIMELINE_EVENT_WIDTH;

/// Graph inputs: the track's four external modulation inputs, which the
/// embedded slots read as `ext1`..`ext4`.
pub const MODULATOR_INPUT_COUNT: usize = vm::EXT_INPUT_COUNT;

pub const MODE_SIMPLE: usize = 0;
pub const MODE_ADSR: usize = 1;
pub const MODE_CURVE: usize = 2;
pub const MODE_LFO: usize = 3;

pub const CURVE_TIME_FIXED: usize = 0;
pub const CURVE_TIME_STRETCH: usize = 1;

/// The first shape past the voice modulator's own (`vm::SHAPE_*`).
pub const LFO_SHAPE_RAND_STEP: usize = vm::SHAPE_SAW + 1;
pub const LFO_SHAPE_RAND_RAMP: usize = 5;
pub const LFO_SHAPE_RAMP_DOWN: usize = 6;
pub const LFO_SHAPE_COUNT: usize = 7;
pub const LFO_RATE_MIN_HZ: f32 = 0.01;
pub const LFO_RATE_MAX_HZ: f32 = 40.0;

pub const TIME_MAX_MS: f32 = 20_000.0;
pub const RISE_FALL_MAX_MS: f32 = 5_000.0;
/// Pitch a note carries when its trigger names none: C4, the keytrack
/// source's default center.
pub const DEFAULT_NOTE_HZ: f32 = 261.625_58;

/// No marker: the mode has no playhead to show right now.
pub const DISPLAY_PHASE_NONE: f32 = -1.0;
const DISPLAY_START_X: f32 = 0.18;
const DISPLAY_END_X: f32 = 0.82;
const DISPLAY_MAX_X: f32 = 0.90;

const STAGE_IDLE: f32 = vm::ENV_STAGE_IDLE;
const STAGE_ATTACK: f32 = vm::ENV_STAGE_ATTACK;
const STAGE_DECAY: f32 = vm::ENV_STAGE_DECAY;
const STAGE_SUSTAIN: f32 = vm::ENV_STAGE_SUSTAIN;
const STAGE_RELEASE: f32 = vm::ENV_STAGE_RELEASE;

const CURVE_IDLE: f32 = 0.0;
const CURVE_RUNNING: f32 = 1.0;
const CURVE_RELEASING: f32 = 2.0;

/// How a destination combines its slots' outputs with its base value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DestMode {
    /// `base + sum(depth * slot)`, in the destination's own units.
    Additive,
    /// `base * 2^(sum(depth * slot))`: depth in octaves, for times and rates,
    /// where an additive offset would be all-or-nothing.
    Octaves,
}

/// A parameter the embedded slots can modulate.
#[derive(Clone, Copy, Debug)]
pub struct ModDest {
    /// The descriptor name of the base param.
    pub name: &'static str,
    pub cell: usize,
    pub min: f32,
    pub max: f32,
    pub mode: DestMode,
}

pub const OCTAVE_DEPTH_RANGE: f32 = 8.0;

const fn time_dest(name: &'static str, cell: usize, max: f32) -> ModDest {
    ModDest { name, cell, min: 0.0, max, mode: DestMode::Octaves }
}

const fn linear_dest(name: &'static str, cell: usize, min: f32, max: f32) -> ModDest {
    ModDest { name, cell, min, max, mode: DestMode::Additive }
}

/// Order is saved-project contract (it fixes each depth cell): append only,
/// up to `MOD_DEST_CAPACITY`.
pub const MOD_DESTS: [ModDest; 12] = [
    time_dest("rise", STATE_RISE_MS, RISE_FALL_MAX_MS),
    time_dest("fall", STATE_FALL_MS, RISE_FALL_MAX_MS),
    time_dest("attack", STATE_ADSR_ATTACK_MS, TIME_MAX_MS),
    time_dest("decay", STATE_ADSR_DECAY_MS, TIME_MAX_MS),
    linear_dest("sustain", STATE_ADSR_SUSTAIN, 0.0, 1.0),
    time_dest("release", STATE_ADSR_RELEASE_MS, TIME_MAX_MS),
    ModDest {
        name: "lfo rate",
        cell: STATE_LFO_RATE_HZ,
        min: LFO_RATE_MIN_HZ,
        max: LFO_RATE_MAX_HZ,
        mode: DestMode::Octaves,
    },
    linear_dest("lfo width", STATE_LFO_WIDTH, 0.05, 0.95),
    linear_dest("lfo phase", STATE_LFO_PHASE, 0.0, 360.0),
    linear_dest("lfo amount", STATE_LFO_AMOUNT, 0.0, 1.0),
    time_dest("curve length", STATE_CURVE_MS, TIME_MAX_MS),
    time_dest("curve release", STATE_CURVE_RELEASE_MS, TIME_MAX_MS),
];

const _: () = assert!(MOD_DESTS.len() <= MOD_DEST_CAPACITY);

const DEST_RISE: usize = 0;
const DEST_FALL: usize = 1;
const DEST_ATTACK: usize = 2;
const DEST_DECAY: usize = 3;
const DEST_SUSTAIN: usize = 4;
const DEST_RELEASE: usize = 5;
const DEST_LFO_RATE: usize = 6;
const DEST_LFO_WIDTH: usize = 7;
const DEST_LFO_PHASE: usize = 8;
const DEST_LFO_AMOUNT: usize = 9;
const DEST_CURVE_MS: usize = 10;
const DEST_CURVE_RELEASE: usize = 11;

// The `DEST_*` indices are how the process loop reads `MOD_DESTS`.
const _: () = assert!(
    MOD_DESTS[DEST_RISE].cell == STATE_RISE_MS
        && MOD_DESTS[DEST_FALL].cell == STATE_FALL_MS
        && MOD_DESTS[DEST_ATTACK].cell == STATE_ADSR_ATTACK_MS
        && MOD_DESTS[DEST_DECAY].cell == STATE_ADSR_DECAY_MS
        && MOD_DESTS[DEST_SUSTAIN].cell == STATE_ADSR_SUSTAIN
        && MOD_DESTS[DEST_RELEASE].cell == STATE_ADSR_RELEASE_MS
        && MOD_DESTS[DEST_LFO_RATE].cell == STATE_LFO_RATE_HZ
        && MOD_DESTS[DEST_LFO_WIDTH].cell == STATE_LFO_WIDTH
        && MOD_DESTS[DEST_LFO_PHASE].cell == STATE_LFO_PHASE
        && MOD_DESTS[DEST_LFO_AMOUNT].cell == STATE_LFO_AMOUNT
        && MOD_DESTS[DEST_CURVE_MS].cell == STATE_CURVE_MS
        && MOD_DESTS[DEST_CURVE_RELEASE].cell == STATE_CURVE_RELEASE_MS
);

pub const fn depth_cell(dest: usize, slot: usize) -> usize {
    STATE_DEPTH_BASE + dest * vm::SLOT_COUNT + slot
}

pub const fn curve_point_cell(point: usize, field: usize) -> usize {
    STATE_CURVE_POINTS + point * CURVE_POINT_STRIDE + field
}

/// The curve a fresh Modulator starts with: a quick rise into a long fall.
pub const DEFAULT_CURVE: [(f32, f32, f32); 3] = [(0.0, 0.0, 0.0), (0.2, 1.0, 0.0), (1.0, 0.0, 0.0)];

/// Default `(x, y, bend)` of breakpoint `point`; unused points park at the
/// curve's end.
pub fn default_curve_point(point: usize) -> (f32, f32, f32) {
    DEFAULT_CURVE.get(point).copied().unwrap_or((1.0, 0.0, 0.0))
}

/// A segment's progress `t` (0..1) bent by `bend` (-1..1): 0 is a straight
/// line, positive bends hold back and finish fast, negative ones rush out and
/// ease in. Dual-maintained with the curve editor widget's drawing
/// (`eseqlisp::widget_render::curve_editor::bend_progress`).
pub fn bend_progress(t: f32, bend: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    if bend.abs() < 1e-3 {
        return t;
    }
    let exponent = 2.0_f32.powf(bend.clamp(-1.0, 1.0) * 3.0);
    t.powf(exponent)
}

/// The curve's value at `pos` (0..1). Flat before the first point and after
/// the last; an empty curve is zero.
///
/// # Safety
/// `s` must point at a modulator node state.
unsafe fn curve_value(s: *const f32, count: usize, pos: f32, segment: &mut usize) -> f32 {
    if count == 0 {
        return 0.0;
    }
    let x = |point: usize| (*s.add(curve_point_cell(point, CURVE_POINT_X))).clamp(0.0, 1.0);
    let y = |point: usize| (*s.add(curve_point_cell(point, CURVE_POINT_Y))).clamp(0.0, 1.0);
    if pos <= x(0) {
        return y(0);
    }
    let last = count - 1;
    if pos >= x(last) {
        return y(last);
    }
    // The playhead only moves forward between restarts, so the search
    // resumes from the segment the previous frame used.
    if *segment >= last || pos < x(*segment) {
        *segment = 0;
    }
    while *segment + 1 < last && pos >= x(*segment + 1) {
        *segment += 1;
    }
    let (x0, x1) = (x(*segment), x(*segment + 1));
    let span = x1 - x0;
    if span <= 1e-6 {
        return y(*segment + 1);
    }
    let bend = *s.add(curve_point_cell(*segment, CURVE_POINT_BEND));
    let t = bend_progress((pos - x0) / span, bend);
    y(*segment) + (y(*segment + 1) - y(*segment)) * t
}

fn ms_to_samples(ms: f32, sample_rate: f32) -> f32 {
    (ms.max(0.0) * 0.001 * sample_rate).max(1.0)
}

fn slew_coeff(time_ms: f32, sample_rate: f32) -> f32 {
    (1.0 / ms_to_samples(time_ms, sample_rate)).clamp(0.0, 1.0)
}

/// One LFO cycle's 0..1 value. Shapes 0..=3 are the voice modulator's.
fn lfo_shape_value(shape: usize, phase: f32, width: f32, raw_phase: f32, hold: f32, prev_hold: f32) -> f32 {
    match shape {
        LFO_SHAPE_RAND_STEP => vm::bipolar_to_unipolar(hold),
        LFO_SHAPE_RAND_RAMP => vm::bipolar_to_unipolar(prev_hold + (hold - prev_hold) * raw_phase),
        LFO_SHAPE_RAMP_DOWN => 1.0 - phase,
        _ => vm::bipolar_to_unipolar(vm::shape_value(shape, phase, width)),
    }
}

unsafe extern "C" fn modulator_envelope_init(
    state: *mut c_void,
    sample_rate: c_int,
    _max_block: c_int,
    _init_msg: *const c_void,
) {
    let s = state as *mut f32;
    let sample_rate = (sample_rate as f32).max(1.0);
    for i in 0..STATE_TIMELINE_BASE {
        *s.add(i) = 0.0;
    }
    *s.add(STATE_SAMPLE_RATE) = sample_rate;
    *s.add(STATE_RISE_MS) = 1.0;
    *s.add(STATE_FALL_MS) = 1.0;
    *s.add(STATE_PULSE_SAMPLES) = 1.0;
    *s.add(STATE_PULSE_LEVEL) = 1.0;
    *s.add(STATE_DISPLAY_PHASE) = DISPLAY_START_X;
    *s.add(STATE_ENABLED) = 1.0;
    *s.add(STATE_TIMELINE_COUNT) = 0.0;

    *s.add(STATE_MODE) = MODE_SIMPLE as f32;
    *s.add(STATE_ADSR_ATTACK_MS) = 5.0;
    *s.add(STATE_ADSR_DECAY_MS) = 200.0;
    *s.add(STATE_ADSR_SUSTAIN) = 0.6;
    *s.add(STATE_ADSR_RELEASE_MS) = 300.0;
    *s.add(STATE_LFO_RATE_HZ) = 1.0;
    *s.add(STATE_LFO_DIV) = crate::effects::SyncDivision::Quarter as usize as f32;
    *s.add(STATE_LFO_WIDTH) = 0.5;
    *s.add(STATE_LFO_AMOUNT) = 1.0;
    *s.add(STATE_LFO_GATED) = 1.0;
    *s.add(STATE_CURVE_SYNC) = 1.0;
    *s.add(STATE_CURVE_DIV) = crate::effects::SyncDivision::Whole as usize as f32;
    *s.add(STATE_CURVE_MS) = 1000.0;
    *s.add(STATE_CURVE_RELEASE_MS) = 20.0;
    *s.add(STATE_CURVE_COUNT) = DEFAULT_CURVE.len() as f32;
    for point in 0..CURVE_MAX_POINTS {
        let (x, y, bend) = default_curve_point(point);
        *s.add(curve_point_cell(point, CURVE_POINT_X)) = x;
        *s.add(curve_point_cell(point, CURVE_POINT_Y)) = y;
        *s.add(curve_point_cell(point, CURVE_POINT_BEND)) = bend;
    }
    *s.add(RT_NOTE_HZ) = DEFAULT_NOTE_HZ;
    *s.add(RT_LFO_RNG) = 0x2468_ace1u32 as f32;
    vm::init_embedded_kernel(s.add(STATE_KERNEL), sample_rate);
}

/// The destinations after modulation, for one chunk.
#[derive(Clone, Copy)]
struct Effective {
    values: [f32; MOD_DESTS.len()],
}

impl Effective {
    /// `slots` is `None` while no slot is on: the base values, untouched.
    unsafe fn read(s: *const f32, slots: Option<&[f32; vm::SLOT_COUNT]>) -> Self {
        let mut values = [0.0; MOD_DESTS.len()];
        for (dest, info) in MOD_DESTS.iter().enumerate() {
            let base = *s.add(info.cell);
            let mut value = base;
            if let Some(slots) = slots {
                let mut sum = 0.0;
                for (slot, slot_value) in slots.iter().enumerate() {
                    sum += *s.add(depth_cell(dest, slot)) * slot_value.clamp(0.0, 1.0);
                }
                if sum != 0.0 {
                    value = match info.mode {
                        DestMode::Additive => base + sum,
                        DestMode::Octaves => base * 2.0_f32.powf(sum),
                    };
                }
            }
            values[dest] = if value.is_finite() { value.clamp(info.min, info.max) } else { info.min };
        }
        Self { values }
    }
}

const CHUNK: usize = vm::RENDER_CHUNK;

/// What the note timeline says about each frame of a chunk.
struct ChunkNotes {
    /// What the output follows: the pulse's level while one runs, else the
    /// live gate.
    target: [f32; CHUNK],
    held: [bool; CHUNK],
    pulsing: [bool; CHUNK],
    note_on: [bool; CHUNK],
    /// The running pulse's elapsed and total samples (total 0: open-ended).
    elapsed: [f32; CHUNK],
    total: [f32; CHUNK],
    /// The pulse ran out on this frame.
    ended: [bool; CHUNK],
    level: [f32; CHUNK],
    bar_phase: [f32; CHUNK],
    clock_advancing: [bool; CHUNK],
    bar_count: [f32; CHUNK],
}

unsafe extern "C" fn modulator_envelope_process(
    inp: *const *mut f32,
    out: *const *mut f32,
    nframes: c_int,
    state: *mut c_void,
    _buffers: *mut c_void,
) {
    let nf = nframes as usize;
    let s = state as *mut f32;
    let k = s.add(STATE_KERNEL);
    let out0 = *out.add(0);
    let sample_rate = (*s.add(STATE_SAMPLE_RATE)).max(1.0);
    let enabled = (*s.add(STATE_ENABLED)).clamp(0.0, 1.0);
    if enabled <= 0.5 {
        for i in 0..nf {
            *out0.add(i) = 0.0;
        }
        *s.add(STATE_VALUE) = 0.0;
        *s.add(STATE_TRIGGER) = 0.0;
        *s.add(STATE_PULSE_REMAINING) = 0.0;
        *s.add(STATE_PULSE_ELAPSED) = 0.0;
        *s.add(STATE_FALL_ELAPSED) = 0.0;
        *s.add(STATE_FALL_SAMPLES) = 0.0;
        *s.add(STATE_DISPLAY_PHASE) = DISPLAY_START_X;
        *s.add(RT_ENV) = 0.0;
        *s.add(RT_ENV_STAGE) = STAGE_IDLE;
        *s.add(RT_CURVE_STAGE) = CURVE_IDLE;
        *s.add(RT_CURVE_VALUE) = 0.0;
        for slot in 0..vm::SLOT_COUNT {
            *k.add(vm::STATE_DISPLAY_SLOT_VALUE + slot) = 0.0;
            *k.add(vm::STATE_DISPLAY_SLOT_PHASE + slot) = vm::DISPLAY_PHASE_NONE;
        }
        // Bars keep passing while the track is off; stay on the grid for
        // when it comes back.
        if nf > 0 {
            let clock = vm::BlockTransportClock {
                phase_in: std::ptr::null(),
                phase_inc_in: std::ptr::null(),
                param_phase: *k.add(vm::PARAM_TRANSPORT_BAR_PHASE),
                param_phase_inc: *k.add(vm::PARAM_TRANSPORT_BAR_PHASE_INC),
                event_slice_start: (*s.add(RT_SLICE_START)).max(0.0) as usize,
            };
            let mut bars = vm::BarTracker::load(k);
            vm::skip_block(&mut bars, &clock, nf);
            bars.store(k);
        }
        return;
    }
    if nf == 0 {
        return;
    }

    let mode = ((*s.add(STATE_MODE)).round().max(0.0) as usize).min(MODE_LFO);
    let mut value = *s.add(STATE_VALUE);
    let mut pulse_remaining = (*s.add(STATE_PULSE_REMAINING)).max(0.0);
    let mut pulse_elapsed = (*s.add(STATE_PULSE_ELAPSED)).max(0.0);
    let mut pulse_total = (*s.add(RT_PULSE_TOTAL)).max(0.0);
    let mut level = (*s.add(STATE_PULSE_LEVEL)).clamp(0.0, 1.0);
    let mut note_hz = *s.add(RT_NOTE_HZ);
    let mut live_prev = *s.add(RT_LIVE_PREV_GATE);
    let mut fall_elapsed = (*s.add(STATE_FALL_ELAPSED)).max(0.0);
    let mut fall_samples = (*s.add(STATE_FALL_SAMPLES)).max(0.0);
    let mut display_phase = *s.add(STATE_DISPLAY_PHASE);
    let mut env = *s.add(RT_ENV);
    let mut env_stage = *s.add(RT_ENV_STAGE);
    let mut release_from = *s.add(RT_RELEASE_FROM);
    let mut release_pos = *s.add(RT_RELEASE_POS);
    let mut curve_pos = *s.add(RT_CURVE_POS);
    let mut curve_stage = *s.add(RT_CURVE_STAGE);
    let mut curve_out = *s.add(RT_CURVE_VALUE);
    let mut lfo_phase = *s.add(RT_LFO_PHASE);
    let mut lfo_anchor = *s.add(RT_LFO_ANCHOR);
    let mut lfo_hold = *s.add(RT_LFO_HOLD);
    let mut lfo_prev_hold = *s.add(RT_LFO_PREV_HOLD);
    let mut lfo_rng = (*s.add(RT_LFO_RNG)) as u32;
    if lfo_rng == 0 {
        lfo_rng = 0x2468_ace1;
    }
    let mut kernel_prev_gate = *s.add(RT_KERNEL_PREV_GATE);
    let slice_start = (*s.add(RT_SLICE_START)).max(0.0) as usize;

    // A mode switch starts the new mode from rest rather than from whatever
    // its state held the last time it ran.
    if *s.add(RT_LAST_MODE) != mode as f32 {
        *s.add(RT_LAST_MODE) = mode as f32;
        env = 0.0;
        env_stage = STAGE_IDLE;
        curve_stage = CURVE_IDLE;
        curve_out = 0.0;
        display_phase = if mode == MODE_SIMPLE { DISPLAY_START_X } else { DISPLAY_PHASE_NONE };
    }

    let mut pending_trigger = *s.add(STATE_TRIGGER) > 0.0;
    *s.add(STATE_TRIGGER) = 0.0;

    let bpm = (*k.add(vm::PARAM_BPM)).clamp(20.0, 400.0);
    let mut bars = vm::BarTracker::load(k);
    let reset_counter = *k.add(vm::PARAM_RESET_COUNTER);
    let block_clock = |start: usize| vm::BlockTransportClock {
        phase_in: std::ptr::null(),
        phase_inc_in: std::ptr::null(),
        param_phase: *k.add(vm::PARAM_TRANSPORT_BAR_PHASE),
        param_phase_inc: *k.add(vm::PARAM_TRANSPORT_BAR_PHASE_INC),
        event_slice_start: slice_start + start,
    };
    if reset_counter != *s.add(RT_LAST_RESET) {
        *s.add(RT_LAST_RESET) = reset_counter;
        vm::reset_slot_cycles(k);
        bars.reset(if nf > 0 { block_clock(0).frame(0).0 } else { 0.0 });
        lfo_phase = 0.0;
        lfo_anchor = 0.0;
    }

    let sources: [usize; vm::SLOT_COUNT] = std::array::from_fn(|slot| vm::slot_source(k, slot));
    let mods_on = sources.iter().any(|source| *source != vm::SOURCE_OFF);
    let ext_inputs: [*mut f32; vm::EXT_INPUT_COUNT] = std::array::from_fn(|ext| {
        if inp.is_null() {
            std::ptr::null_mut()
        } else {
            *inp.add(ext)
        }
    });

    let event_count = (*s.add(STATE_TIMELINE_COUNT))
        .max(0.0)
        .min(MODULATOR_TIMELINE_CAPACITY as f32) as usize;
    let mut event_index = 0usize;

    let curve_count = ((*s.add(STATE_CURVE_COUNT)).round().max(0.0) as usize).min(CURVE_MAX_POINTS);
    let curve_stretch = (*s.add(STATE_CURVE_TIME)).round() as usize == CURVE_TIME_STRETCH;
    let curve_sync = *s.add(STATE_CURVE_SYNC) > 0.5;
    let curve_div = (*s.add(STATE_CURVE_DIV)).round().max(0.0) as usize;
    let curve_loop = *s.add(STATE_CURVE_LOOP) > 0.5;
    let mut curve_segment = 0usize;
    let lfo_sync = *s.add(STATE_LFO_SYNC) > 0.5;
    let lfo_div = (*s.add(STATE_LFO_DIV)).round().max(0.0) as usize;
    let lfo_shape = ((*s.add(STATE_LFO_SHAPE)).round().max(0.0) as usize).min(LFO_SHAPE_COUNT - 1);
    let lfo_retrig = *s.add(STATE_LFO_RETRIG) > 0.5;
    let lfo_gated = *s.add(STATE_LFO_GATED) > 0.5;
    let lfo_beats = vm::division_beats(lfo_div);
    // Only a synced LFO reads the transport clock per frame; otherwise bars
    // are counted by the embedded slots, or off the block's ends.
    let needs_clock = mode == MODE_LFO && lfo_sync;
    let base_effective = Effective::read(s, None);
    let live_gate = (*s.add(STATE_GATE)).clamp(0.0, 1.0);

    let mut notes = ChunkNotes {
        target: [0.0; CHUNK],
        held: [false; CHUNK],
        pulsing: [false; CHUNK],
        note_on: [false; CHUNK],
        elapsed: [0.0; CHUNK],
        total: [0.0; CHUNK],
        ended: [false; CHUNK],
        level: [0.0; CHUNK],
        bar_phase: [0.0; CHUNK],
        clock_advancing: [false; CHUNK],
        bar_count: [0.0; CHUNK],
    };
    let mut slot_values = [0.0f32; vm::SLOT_COUNT];

    let mut start = 0usize;
    while start < nf {
        let len = (nf - start).min(CHUNK);
        let clock = block_clock(start);
        let bars_at_chunk_start = bars;

        // Pass 1: the note timeline, frame by frame.
        for j in 0..len {
            let i = start + j;
            let mut note_on = false;
            if pending_trigger {
                pending_trigger = false;
                pulse_remaining = (*s.add(STATE_PULSE_SAMPLES)).max(1.0);
                pulse_total = pulse_remaining;
                pulse_elapsed = 0.0;
                note_on = true;
            }
            while event_index < event_count {
                let base = STATE_TIMELINE_BASE + event_index * TIMELINE_EVENT_WIDTH;
                let frame = (*s.add(base + TIMELINE_FRAME)).max(0.0) as usize;
                if frame != i {
                    break;
                }
                pulse_remaining = (*s.add(base + TIMELINE_PULSE_SAMPLES)).max(1.0);
                pulse_total = pulse_remaining;
                pulse_elapsed = 0.0;
                level = (*s.add(base + TIMELINE_PULSE_LEVEL)).clamp(0.0, 1.0);
                let pitch = *s.add(base + TIMELINE_PITCH_HZ);
                if pitch > 0.0 {
                    note_hz = pitch;
                }
                note_on = true;
                event_index += 1;
            }
            let pulsing = pulse_remaining > 0.0;
            if !pulsing && live_gate > 0.0 && live_prev <= 0.0 {
                // A held key: a note with no known end.
                note_on = true;
                pulse_total = 0.0;
                level = live_gate;
            }
            live_prev = live_gate;
            notes.pulsing[j] = pulsing;
            notes.target[j] = if pulsing { level } else { live_gate };
            notes.held[j] = pulsing || live_gate > 0.0;
            notes.note_on[j] = note_on;
            notes.elapsed[j] = pulse_elapsed;
            notes.total[j] = pulse_total;
            notes.level[j] = level;
            notes.ended[j] = false;
            if pulsing {
                pulse_elapsed += 1.0;
                pulse_remaining = (pulse_remaining - 1.0).max(0.0);
                notes.ended[j] = pulse_remaining <= 0.0;
            }
            if needs_clock {
                let (bar_phase, advancing) = clock.frame(j);
                bars.note_frame(bar_phase, advancing);
                notes.bar_phase[j] = bar_phase;
                notes.clock_advancing[j] = advancing;
                notes.bar_count[j] = bars.bar_count;
            }
        }

        // Pass 2: the embedded slots, when any is on.
        let effective = if mods_on {
            let mut gate = [0.0f32; CHUNK];
            let mut trigger = [0.0f32; CHUNK];
            let mut pitch = [0.0f32; CHUNK];
            for j in 0..len {
                gate[j] = if notes.held[j] { 1.0 } else { 0.0 };
                trigger[j] = if notes.note_on[j] { 1.0 } else { 0.0 };
                pitch[j] = note_hz;
            }
            let mut lanes = [[0.0f32; CHUNK]; vm::SLOT_COUNT];
            let lane_ptrs: [*mut f32; vm::SLOT_COUNT] = std::array::from_fn(|slot| lanes[slot].as_mut_ptr());
            let chunk_ext: [*mut f32; vm::EXT_INPUT_COUNT] = std::array::from_fn(|ext| {
                if ext_inputs[ext].is_null() {
                    std::ptr::null_mut()
                } else {
                    ext_inputs[ext].add(start)
                }
            });
            // The kernel counts bars itself, from where the chunk began.
            let mut kernel_bars = bars_at_chunk_start;
            let mut started = true;
            vm::render_frames(
                k,
                lane_ptrs.as_ptr(),
                &chunk_ext,
                &sources,
                gate.as_ptr(),
                trigger.as_ptr(),
                pitch.as_ptr(),
                &clock,
                &mut kernel_bars,
                &mut kernel_prev_gate,
                &mut started,
                false,
                len,
                sample_rate,
                bpm,
            );
            if !needs_clock {
                bars = kernel_bars;
            }
            vm::publish_slot_display_values(k, lane_ptrs.as_ptr(), len);
            for slot in 0..vm::SLOT_COUNT {
                slot_values[slot] = if sources[slot] == vm::SOURCE_OFF { 0.0 } else { lanes[slot][len - 1] };
            }
            Effective::read(s, Some(&slot_values))
        } else {
            kernel_prev_gate = if notes.held[len - 1] { 1.0 } else { 0.0 };
            if !needs_clock {
                vm::skip_block(&mut bars, &clock, len);
            }
            base_effective
        };
        let eff = |dest: usize| effective.values[dest];

        // Pass 3: the mode's output.
        let chunk_out = std::slice::from_raw_parts_mut(out0.add(start), len);
        match mode {
            MODE_ADSR => {
                let attack_step = 1.0 / ms_to_samples(eff(DEST_ATTACK), sample_rate);
                let decay_samples = ms_to_samples(eff(DEST_DECAY), sample_rate);
                let release_samples = ms_to_samples(eff(DEST_RELEASE), sample_rate);
                let sustain = eff(DEST_SUSTAIN);
                for j in 0..len {
                    if notes.note_on[j] {
                        env_stage = STAGE_ATTACK;
                    }
                    if !notes.held[j] && env_stage != STAGE_IDLE && env_stage != STAGE_RELEASE {
                        env_stage = STAGE_RELEASE;
                        release_from = env.max(1e-6);
                    }
                    if env_stage == STAGE_ATTACK {
                        env += attack_step;
                        if env >= 1.0 {
                            env = 1.0;
                            env_stage = STAGE_DECAY;
                        }
                    } else if env_stage == STAGE_DECAY {
                        env -= (1.0 - sustain).max(0.0) / decay_samples;
                        if env <= sustain {
                            env = sustain;
                            env_stage = STAGE_SUSTAIN;
                        }
                    } else if env_stage == STAGE_SUSTAIN {
                        env = sustain;
                    } else if env_stage == STAGE_RELEASE {
                        env -= release_from / release_samples;
                        if env <= 0.0 {
                            env = 0.0;
                            env_stage = STAGE_IDLE;
                        }
                    }
                    value = (env * notes.level[j]).clamp(0.0, 1.0);
                    chunk_out[j] = value;
                }
                // The editor's playhead: the stage (1..4) plus how far the
                // envelope is through it.
                display_phase = if env_stage == STAGE_IDLE {
                    DISPLAY_PHASE_NONE
                } else {
                    let progress = if env_stage == STAGE_ATTACK {
                        env
                    } else if env_stage == STAGE_DECAY {
                        ((1.0 - env) / (1.0 - sustain).max(1e-6)).clamp(0.0, 1.0)
                    } else if env_stage == STAGE_RELEASE {
                        (1.0 - env / release_from.max(1e-6)).clamp(0.0, 1.0)
                    } else {
                        0.0
                    };
                    env_stage + progress.min(0.999)
                };
            }
            MODE_CURVE => {
                let fixed_samples = if curve_sync {
                    (vm::division_beats(curve_div) * 60.0 / bpm * sample_rate).max(1.0)
                } else {
                    ms_to_samples(eff(DEST_CURVE_MS), sample_rate)
                };
                let release_ms = eff(DEST_CURVE_RELEASE);
                let release_step = 1.0 / ms_to_samples(release_ms, sample_rate);
                for j in 0..len {
                    if notes.note_on[j] {
                        curve_pos = 0.0;
                        curve_stage = CURVE_RUNNING;
                        curve_segment = 0;
                    }
                    if curve_stage == CURVE_RUNNING && !notes.held[j] {
                        curve_stage = CURVE_RELEASING;
                        release_from = curve_out;
                        release_pos = 0.0;
                    }
                    if curve_stage == CURVE_RUNNING {
                        curve_out = curve_value(s, curve_count, curve_pos, &mut curve_segment);
                        // Stretch fits the whole curve into the note; a note
                        // with no known length (a held key) plays it fixed.
                        let samples = if curve_stretch && notes.total[j] > 0.0 {
                            notes.total[j]
                        } else {
                            fixed_samples
                        };
                        curve_pos += 1.0 / samples;
                        if curve_pos >= 1.0 {
                            curve_pos = if curve_loop { curve_pos - curve_pos.floor() } else { 1.0 };
                        }
                    } else if curve_stage == CURVE_RELEASING {
                        if release_ms <= 0.0 {
                            release_pos = 1.0;
                        } else {
                            release_pos += release_step;
                        }
                        if release_pos >= 1.0 {
                            curve_out = 0.0;
                            curve_stage = CURVE_IDLE;
                        } else {
                            curve_out = release_from * (1.0 - release_pos);
                        }
                    } else {
                        curve_out = 0.0;
                    }
                    value = (curve_out * notes.level[j]).clamp(0.0, 1.0);
                    chunk_out[j] = value;
                }
                display_phase = if curve_stage == CURVE_RUNNING { curve_pos.clamp(0.0, 1.0) } else { DISPLAY_PHASE_NONE };
            }
            MODE_LFO => {
                let rate = if lfo_sync {
                    vm::synced_rate_hz(lfo_div, bpm)
                } else {
                    eff(DEST_LFO_RATE)
                };
                let increment = rate / sample_rate;
                let width = eff(DEST_LFO_WIDTH);
                let offset = eff(DEST_LFO_PHASE);
                let amount = eff(DEST_LFO_AMOUNT);
                let mut shown = 0.0;
                for j in 0..len {
                    let prev_phase = lfo_phase;
                    let mut restarted = false;
                    if lfo_sync && notes.clock_advancing[j] {
                        // Locked to the bar grid; retrig re-anchors the cycle
                        // at the note instead.
                        let bar_derived =
                            vm::synced_phase_from_bar_phase_beats(lfo_beats, notes.bar_phase[j], notes.bar_count[j]);
                        lfo_phase = if lfo_retrig {
                            if notes.note_on[j] {
                                lfo_anchor = bar_derived;
                                restarted = true;
                            }
                            vm::normalize_phase(bar_derived - lfo_anchor)
                        } else {
                            bar_derived
                        };
                    } else {
                        if notes.note_on[j] && lfo_retrig {
                            lfo_phase = 0.0;
                            restarted = true;
                        } else {
                            lfo_phase = vm::normalize_phase(lfo_phase + increment);
                        }
                    }
                    if restarted || lfo_phase < prev_phase {
                        lfo_prev_hold = lfo_hold;
                        lfo_hold = vm::next_rand(&mut lfo_rng);
                    }
                    shown = vm::lfo_effective_phase(lfo_phase, offset);
                    let unipolar = lfo_shape_value(lfo_shape, shown, width, lfo_phase, lfo_hold, lfo_prev_hold);
                    value = if lfo_gated && !notes.held[j] {
                        0.0
                    } else {
                        // The last trig's velocity scales the swing, as it
                        // does every other mode's level.
                        (unipolar * amount * notes.level[j]).clamp(0.0, 1.0)
                    };
                    chunk_out[j] = value;
                }
                display_phase = shown;
            }
            _ => {
                let rise = eff(DEST_RISE);
                let fall = eff(DEST_FALL);
                let up_coeff = slew_coeff(rise, sample_rate);
                let down_coeff = slew_coeff(fall, sample_rate);
                for j in 0..len {
                    if notes.note_on[j] && notes.pulsing[j] {
                        fall_elapsed = 0.0;
                        fall_samples = 0.0;
                        display_phase = DISPLAY_START_X;
                    }
                    let gate = notes.target[j];
                    let coeff = if gate >= value { up_coeff } else { down_coeff };
                    value += (gate - value) * coeff;
                    value = value.clamp(0.0, 1.0);
                    chunk_out[j] = value;

                    if notes.pulsing[j] {
                        let t = (notes.elapsed[j] / notes.total[j].max(1.0)).clamp(0.0, 1.0);
                        display_phase = DISPLAY_START_X + t * (DISPLAY_END_X - DISPLAY_START_X);
                        if notes.ended[j] {
                            fall_elapsed = 0.0;
                            fall_samples = ms_to_samples(fall, sample_rate);
                            if fall <= 0.0 {
                                display_phase = DISPLAY_MAX_X;
                            }
                        }
                    } else if fall_samples > 0.0 && fall_elapsed < fall_samples {
                        let t = (fall_elapsed / fall_samples).clamp(0.0, 1.0);
                        display_phase = DISPLAY_END_X + t * (DISPLAY_MAX_X - DISPLAY_END_X);
                        fall_elapsed += 1.0;
                        if fall_elapsed >= fall_samples {
                            display_phase = DISPLAY_MAX_X;
                        }
                    } else if gate > 0.0 {
                        display_phase = DISPLAY_END_X;
                    } else if value <= 0.0001 {
                        display_phase = DISPLAY_START_X;
                    }
                }
            }
        }
        start += len;
    }

    if !mods_on {
        for slot in 0..vm::SLOT_COUNT {
            *k.add(vm::STATE_DISPLAY_SLOT_VALUE + slot) = 0.0;
            *k.add(vm::STATE_DISPLAY_SLOT_PHASE + slot) = vm::DISPLAY_PHASE_NONE;
        }
    }
    bars.store(k);
    *s.add(STATE_VALUE) = value;
    *s.add(STATE_PULSE_REMAINING) = pulse_remaining;
    *s.add(STATE_PULSE_ELAPSED) = pulse_elapsed;
    *s.add(RT_PULSE_TOTAL) = pulse_total;
    *s.add(STATE_PULSE_LEVEL) = level;
    *s.add(RT_NOTE_HZ) = note_hz;
    *s.add(RT_LIVE_PREV_GATE) = live_prev;
    *s.add(STATE_FALL_ELAPSED) = fall_elapsed;
    *s.add(STATE_FALL_SAMPLES) = fall_samples;
    *s.add(STATE_DISPLAY_PHASE) = display_phase;
    *s.add(RT_ENV) = env;
    *s.add(RT_ENV_STAGE) = env_stage;
    *s.add(RT_RELEASE_FROM) = release_from;
    *s.add(RT_RELEASE_POS) = release_pos;
    *s.add(RT_CURVE_POS) = curve_pos;
    *s.add(RT_CURVE_STAGE) = curve_stage;
    *s.add(RT_CURVE_VALUE) = curve_out;
    *s.add(RT_LFO_PHASE) = lfo_phase;
    *s.add(RT_LFO_ANCHOR) = lfo_anchor;
    *s.add(RT_LFO_HOLD) = lfo_hold;
    *s.add(RT_LFO_PREV_HOLD) = lfo_prev_hold;
    *s.add(RT_LFO_RNG) = lfo_rng as f32;
    *s.add(RT_KERNEL_PREV_GATE) = kernel_prev_gate;
}

unsafe extern "C" fn modulator_envelope_begin_event_slice(
    state: *mut c_void,
    _block_serial: u64,
    slice_start: c_int,
    _slice_nframes: c_int,
) {
    let s = state as *mut f32;
    *s.add(STATE_TIMELINE_COUNT) = 0.0;
    *s.add(RT_SLICE_START) = slice_start.max(0) as f32;
}

/// A `GBE_PULSE`: aux is `[pulse samples, level]`, then optionally the
/// note's pitch in Hz for the keytrack source (absent: the last note's).
unsafe extern "C" fn modulator_envelope_schedule_event(
    state: *mut c_void,
    event: *const GraphBlockEvent,
) -> bool {
    if event.is_null() {
        return false;
    }
    let event = &*event;
    if event.kind != GBE_PULSE || event.aux_count < 2 {
        return false;
    }
    let s = state as *mut f32;
    let count = (*s.add(STATE_TIMELINE_COUNT)).max(0.0) as usize;
    if count >= MODULATOR_TIMELINE_CAPACITY {
        return false;
    }
    let base = STATE_TIMELINE_BASE + count * TIMELINE_EVENT_WIDTH;
    *s.add(base + TIMELINE_FRAME) = event.frame_offset as f32;
    *s.add(base + TIMELINE_PULSE_SAMPLES) = event.aux[0].max(1.0);
    *s.add(base + TIMELINE_PULSE_LEVEL) = event.aux[1].clamp(0.0, 1.0);
    *s.add(base + TIMELINE_PITCH_HZ) = if event.aux_count >= 3 { event.aux[2].max(0.0) } else { 0.0 };
    *s.add(STATE_TIMELINE_COUNT) = (count + 1) as f32;
    true
}

pub fn modulator_envelope_vtable() -> NodeVTable {
    NodeVTable {
        process: Some(modulator_envelope_process),
        init: Some(modulator_envelope_init),
        reset: None,
        migrate: None,
        begin_event_slice: Some(modulator_envelope_begin_event_slice),
        schedule_event: Some(modulator_envelope_schedule_event),
    }
}

#[cfg(test)]
pub(super) mod harness {
    //! Drive the node directly: init, schedule pulses, render blocks.
    use super::*;
    use crate::audiograph::GBE_AUX_CAP;

    pub struct Node {
        pub state: Vec<f32>,
    }

    impl Node {
        pub fn new(sample_rate: i32) -> Self {
            let mut state = vec![0.0f32; MODULATOR_ENVELOPE_STATE_SIZE];
            unsafe { modulator_envelope_init(state.as_mut_ptr().cast(), sample_rate, 512, std::ptr::null()) };
            Self { state }
        }

        pub fn set(&mut self, cell: usize, value: f32) -> &mut Self {
            self.state[cell] = value;
            self
        }

        pub fn mod_param(&mut self, kernel_idx: usize, value: f32) -> &mut Self {
            self.state[STATE_KERNEL + kernel_idx] = value;
            self
        }

        /// Render one block with `pulses` as `(frame, samples, level, pitch hz)`.
        pub fn render(&mut self, frames: usize, pulses: &[(u32, f32, f32, f32)]) -> Vec<f32> {
            let mut out = vec![f32::NAN; frames];
            let out_ptrs = [out.as_mut_ptr()];
            unsafe {
                modulator_envelope_begin_event_slice(self.state.as_mut_ptr().cast(), 1, 0, frames as c_int);
                for &(frame, samples, level, pitch) in pulses {
                    let mut event = GraphBlockEvent {
                        logical_id: 1,
                        frame_offset: frame,
                        sequence: 0,
                        kind: GBE_PULSE,
                        aux_count: if pitch > 0.0 { 3 } else { 2 },
                        aux: [0.0; GBE_AUX_CAP],
                    };
                    event.aux[0] = samples;
                    event.aux[1] = level;
                    event.aux[2] = pitch;
                    assert!(modulator_envelope_schedule_event(self.state.as_mut_ptr().cast(), &event));
                }
                modulator_envelope_process(
                    std::ptr::null(),
                    out_ptrs.as_ptr(),
                    frames as c_int,
                    self.state.as_mut_ptr().cast(),
                    std::ptr::null_mut(),
                );
            }
            out
        }
    }
}
