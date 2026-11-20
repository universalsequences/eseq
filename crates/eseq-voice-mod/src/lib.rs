//! The per-voice modulation kernel eseq's voice modulator and the exported
//! plugin both run: four slots of LFO / envelope / random / drift / ext over a
//! flat `f32` state (layout constants below), driven by gate, trigger and the
//! transport bar clock. Pure: no allocation, no globals, no app types. The
//! graph node (`sequencer::instruments::voice_modulator`) adds voice
//! identity, slot leases, silence declarations and stats around it.
#![allow(clippy::missing_safety_doc, clippy::too_many_arguments)]

/// Beats per cycle of each tempo-sync division, by division index (the order
/// of `sequencer::effects::SyncDivision::ALL`; a sequencer test pins it).
pub const DIVISION_BEATS: [f32; 14] = [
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
    8.0,
    16.0,
    32.0,
];

/// Beats of division `index`, clamped to the table like `SyncDivision::from_index`.
pub fn division_beats(index: usize) -> f32 {
    DIVISION_BEATS[index.min(DIVISION_BEATS.len() - 1)]
}

/// State cells the kernel itself reads and writes (a host may keep more after
/// them, as the graph node does for its output-lane cache).
pub const KERNEL_STATE_SIZE: usize = STATE_DISPLAY_SLOT_PHASE + SLOT_COUNT;

/// Zero `s[..KERNEL_STATE_SIZE]`, seed each slot's RNG and set the sample
/// rate: a fresh voice, before its params are written.
pub unsafe fn init_state(s: *mut f32, sample_rate: f32) {
    unsafe {
        for i in 0..KERNEL_STATE_SIZE {
            *s.add(i) = 0.0;
        }
        for slot in 0..SLOT_COUNT {
            *s.add(slot_state_idx(slot, IDX_RNG)) = 0x1234_5678u32.wrapping_add(slot as u32) as f32;
        }
        *s.add(IDX_SAMPLE_RATE) = sample_rate;
    }
}

pub const SLOT_COUNT: usize = 4;

pub const NUM_OUTPUTS: usize = SLOT_COUNT;

pub const INPUT_GATE: usize = 0;

pub const INPUT_PITCH: usize = 1;

pub const INPUT_VELOCITY: usize = 2;

pub const INPUT_TRIGGER: usize = 3;

pub const INPUT_EXT_BASE: usize = 4;

pub const INPUT_TRANSPORT_BAR_PHASE: usize = 8;

pub const INPUT_TRANSPORT_BAR_PHASE_INC: usize = 9;

pub const INPUT_COUNT: usize = 10;

pub const EXT_INPUT_COUNT: usize = 4;

pub const SLOT_STATE_STRIDE: usize = 11;
pub const IDX_SLOT_STATE_BASE: usize = 0;
pub const IDX_LFO_PHASE: usize = 0;
pub const IDX_ENV: usize = 1;
pub const IDX_RAND_PHASE: usize = 2;
pub const IDX_DRIFT: usize = 3;
pub const IDX_RNG: usize = 4;
pub const IDX_RAND_HOLD: usize = 5;
pub const IDX_RAND_SMOOTH: usize = 6;
pub const IDX_ENV_STAGE: usize = 7;
/// Drift: 0..1 progress from the `from` value (`IDX_DRIFT`) to the next random
/// target (`IDX_DRIFT_TARGET`); a wrap picks a new target.
pub const IDX_DRIFT_PHASE: usize = 8;
pub const IDX_DRIFT_TARGET: usize = 9;
/// Synced LFO + retrigger: the bar-derived phase captured at the last note-on,
/// subtracted so the cycle restarts at the note instead of staying locked to
/// the bar. Ignored while retrigger is off, so toggling it off re-locks.
pub const IDX_LFO_SYNC_ANCHOR: usize = 10;

pub const IDX_PREV_GATE: usize = IDX_SLOT_STATE_BASE + SLOT_STATE_STRIDE * SLOT_COUNT;
pub const IDX_LAST_RESET_COUNTER: usize = IDX_PREV_GATE + 1;
pub const IDX_SAMPLE_RATE: usize = IDX_LAST_RESET_COUNTER + 1;
pub const IDX_CUSTOM_ENGINE_ID: usize = IDX_SAMPLE_RATE + 1;
pub const IDX_CUSTOM_VOICE_IDX: usize = IDX_CUSTOM_ENGINE_ID + 1;
pub const IDX_SAMPLER_TRACK_IDX: usize = IDX_CUSTOM_VOICE_IDX + 1;
pub const IDX_SAMPLER_VOICE_IDX: usize = IDX_SAMPLER_TRACK_IDX + 1;
pub const IDX_TRANSPORT_CLOCK_SOURCE: usize = IDX_SAMPLER_VOICE_IDX + 1;
pub const IDX_EVENT_SLICE_START: usize = IDX_TRANSPORT_CLOCK_SOURCE + 1;
/// The transport only reports a phase *within* the bar, so multi-bar sync
/// divisions need the bar wraps counted here: `IDX_BAR_COUNT` advances every
/// time the bar phase wraps while the clock is advancing, and resets with the
/// mod reset counter (transport start / bar resync). Every process call
/// advances it, including the idle early returns, so a voice that sat silent
/// for a few bars counts the same wraps as one that kept sounding.
pub const IDX_PREV_BAR_PHASE: usize = IDX_EVENT_SLICE_START + 1;
pub const IDX_BAR_COUNT: usize = IDX_PREV_BAR_PHASE + 1;
pub const _: () = assert!(IDX_BAR_COUNT < PARAM_SLOT_BASE);

pub const PARAM_SLOT_BASE: usize = 64;
pub const PARAM_SLOT_STRIDE: usize = 18;
pub const PARAM_SLOT_SOURCE: usize = 0;
pub const PARAM_LFO_RATE_HZ: usize = 1;
pub const PARAM_LFO_SYNC: usize = 2;
pub const PARAM_LFO_DIV: usize = 3;
pub const PARAM_LFO_SHAPE: usize = 4;
pub const PARAM_LFO_PW: usize = 5;
pub const PARAM_LFO_RETRIGGER: usize = 6;
pub const PARAM_ENV_ATTACK_MS: usize = 7;
pub const PARAM_ENV_DECAY_MS: usize = 8;
pub const PARAM_ENV_SUSTAIN: usize = 9;
pub const PARAM_ENV_RELEASE_MS: usize = 10;
pub const PARAM_RAND_RATE_HZ: usize = 11;
pub const PARAM_RAND_SYNC: usize = 12;
pub const PARAM_RAND_DIV: usize = 13;
pub const PARAM_RAND_SLEW: usize = 14;
pub const PARAM_DRIFT_RATE: usize = 15;
pub const PARAM_DRIFT_SYNC: usize = 16;
pub const PARAM_DRIFT_DIV: usize = 17;

pub const PARAM_BPM: usize = PARAM_SLOT_BASE + PARAM_SLOT_STRIDE * SLOT_COUNT;
pub const PARAM_TRANSPORT_BAR_PHASE: usize = PARAM_BPM + 1;
pub const PARAM_TRANSPORT_BAR_PHASE_INC: usize = PARAM_TRANSPORT_BAR_PHASE + 1;
pub const PARAM_RESET_COUNTER: usize = PARAM_TRANSPORT_BAR_PHASE_INC + 1;
/// Per-slot LFO phase offset in degrees, one param per slot at
/// `PARAM_LFO_PHASE_BASE + slot`. It lives *after* the slot block rather than
/// inside it on purpose: the slot stride and every existing node param index
/// are part of the saved-project contract (`ProjectEffectSlot` remaps by node
/// index, and `EffectSlotSnapshot::sync_to_descriptor` preserves values
/// positionally), so a param inserted mid-slot would silently shift every
/// later slot's saved values onto the wrong control.
pub const PARAM_LFO_PHASE_BASE: usize = PARAM_RESET_COUNTER + 1;

/// Keytrack source settings, `KEYTRACK_PARAM_STRIDE` cells per slot at
/// `PARAM_KEYTRACK_BASE + slot * KEYTRACK_PARAM_STRIDE`: the center note (MIDI
/// number, where the source sits at its midpoint), the range in semitones
/// either side of it that reaches full scale, and the response curve. Appended
/// after the LFO phase params for the same reason those sit after the slot
/// block: every existing node param index is saved-project contract.
pub const PARAM_KEYTRACK_BASE: usize = PARAM_LFO_PHASE_BASE + SLOT_COUNT;
pub const KEYTRACK_PARAM_STRIDE: usize = 3;
pub const PARAM_KEYTRACK_CENTER: usize = 0;
pub const PARAM_KEYTRACK_RANGE: usize = 1;
pub const PARAM_KEYTRACK_CURVE: usize = 2;

pub const KEYTRACK_CENTER_DEFAULT: f32 = 60.0;
pub const KEYTRACK_RANGE_MIN: f32 = 1.0;
pub const KEYTRACK_RANGE_MAX: f32 = 64.0;
pub const KEYTRACK_RANGE_DEFAULT: f32 = 24.0;
pub const KEYTRACK_CURVE_LINEAR: usize = 0;
pub const KEYTRACK_CURVE_LOG: usize = 1;
pub const KEYTRACK_CURVE_EXP: usize = 2;

/// Display tail (eseq-dtx.13). `voice_modulator_process` stores the block's
/// last output value per slot here so a UI-thread poller can read the live
/// modulation signal back off the audiograph watchlist and render effective
/// (post-modulation) parameter values. Four plain `f32` stores per block on
/// the audio thread — no allocation, no locking, no atomics needed because
/// the watchlist snapshot is taken between blocks, and a torn read would at
/// worst show one stale display value.
pub const STATE_DISPLAY_SLOT_VALUE: usize = PARAM_KEYTRACK_BASE + KEYTRACK_PARAM_STRIDE * SLOT_COUNT;

/// Display tail, second row: the slot's cycle position for the source editor's
/// waveform marker. LFO slots publish their effective phase (after the phase
/// offset param), rand and drift slots the 0..1 progress towards their next
/// random value, and every other source `-1.0` (no marker). Same contract as
/// `STATE_DISPLAY_SLOT_VALUE`: plain per-block stores, read back off the
/// watchlist between blocks.
pub const STATE_DISPLAY_SLOT_PHASE: usize = STATE_DISPLAY_SLOT_VALUE + SLOT_COUNT;

/// No marker: the slot's source has no cycle to place one on.
pub const DISPLAY_PHASE_NONE: f32 = -1.0;

/// The `@mod-mode additive` contract that `(mod name)` compiles to inside the
/// DGen engine (and that the hand-written Rust built-ins implement inline):
/// the base cell plus, when the destination's `__dgen_mod_active__` flag is
/// set, the sum of every depth lane scaled by its modulator slot's 0..1
/// output. Dual-maintained with the DGenLisp compiler's `mod` expansion; the
/// UI reuses it to draw the effective value without touching the engine.
pub fn additive_modulated_value(
    base: f32,
    active: bool,
    depths: &[f32; SLOT_COUNT],
    slot_values: &[f32; SLOT_COUNT],
) -> f32 {
    if !active {
        return base;
    }
    let mut value = base;
    for slot in 0..SLOT_COUNT {
        value += depths[slot] * slot_values[slot].clamp(0.0, 1.0);
    }
    value
}

pub const SHAPE_TRIANGLE: usize = 0;
pub const SHAPE_SINE: usize = 1;
pub const SHAPE_PULSE: usize = 2;
pub const SHAPE_SAW: usize = 3;

/// Drift picks a new random target every `1 / rate` seconds and glides to it
/// with a raised-cosine, so the output covers the full range at every rate
/// (the old one-pole design scaled its target by 0.08 and barely moved).
/// Envelope stage ceiling. Was 2 s attack / 4 s decay+release, which the
/// user hit constantly; exponential scaling keeps the low end fine-grained.
pub const ENV_TIME_MAX_MS: f32 = 20_000.0;
pub const DRIFT_RATE_MIN_HZ: f32 = 0.02;
pub const DRIFT_RATE_MAX_HZ: f32 = 8.0;

pub const SOURCE_OFF: usize = 0;
pub const SOURCE_LFO: usize = 1;
pub const SOURCE_ENV: usize = 2;
pub const SOURCE_RAND: usize = 3;
pub const SOURCE_DRIFT: usize = 4;
pub const SOURCE_EXT1: usize = 5;
pub const SOURCE_EXT2: usize = 6;
pub const SOURCE_EXT3: usize = 7;
pub const SOURCE_EXT4: usize = 8;
/// Follows the voice's note; see `keytrack_value`.
pub const SOURCE_KEYTRACK: usize = 9;

pub const ENV_STAGE_IDLE: f32 = 0.0;
pub const ENV_STAGE_ATTACK: f32 = 1.0;
pub const ENV_STAGE_DECAY: f32 = 2.0;
pub const ENV_STAGE_SUSTAIN: f32 = 3.0;
pub const ENV_STAGE_RELEASE: f32 = 4.0;

pub fn slot_state_idx(slot: usize, offset: usize) -> usize {
    IDX_SLOT_STATE_BASE + slot * SLOT_STATE_STRIDE + offset
}

pub fn slot_param_idx(slot: usize, offset: usize) -> usize {
    PARAM_SLOT_BASE + slot * PARAM_SLOT_STRIDE + offset
}

pub fn slot_source_param_idx(slot: usize) -> usize {
    slot_param_idx(slot, PARAM_SLOT_SOURCE)
}

pub fn slot_lfo_phase_param_idx(slot: usize) -> usize {
    PARAM_LFO_PHASE_BASE + slot
}

pub fn slot_keytrack_param_idx(slot: usize, offset: usize) -> usize {
    PARAM_KEYTRACK_BASE + slot * KEYTRACK_PARAM_STRIDE + offset
}

/// MIDI note number of a pitch in Hz (A4 = 440 Hz = 69), fractional. `None`
/// for a pitch that is not a positive finite frequency: an unconnected pitch
/// input reads as silence.
pub fn note_from_pitch_hz(pitch_hz: f32) -> Option<f32> {
    (pitch_hz.is_finite() && pitch_hz > 0.0).then(|| 69.0 + 12.0 * (pitch_hz / 440.0).log2())
}

/// Keytrack response before the unipolar fold: -1 at `range` semitones below
/// `center`, 0 at the center note, +1 at `range` above, clamped beyond. The
/// curve bends the path between: `log` moves fastest next to the center note
/// (most of the swing within the nearest keys), `exp` slowest (the swing
/// saved for the extremes).
pub fn keytrack_bipolar(note: f32, center: f32, range: f32, curve: usize) -> f32 {
    let x = ((note - center) / range.clamp(KEYTRACK_RANGE_MIN, KEYTRACK_RANGE_MAX)).clamp(-1.0, 1.0);
    match curve {
        KEYTRACK_CURVE_LOG => x.signum() * x.abs().sqrt(),
        KEYTRACK_CURVE_EXP => x * x.abs(),
        _ => x,
    }
}

/// The keytrack source's 0..1 output for a voice pitch: 0.5 at the center
/// note, like every other bipolar source on the unipolar slot bus. A pitch
/// that is not a note (see `note_from_pitch_hz`) reads as the center.
pub fn keytrack_value(pitch_hz: f32, center: f32, range: f32, curve: usize) -> f32 {
    match note_from_pitch_hz(pitch_hz) {
        Some(note) => bipolar_to_unipolar(keytrack_bipolar(note, center, range, curve)),
        None => 0.5,
    }
}

/// `keytrack_value` for `slot`'s settings.
///
/// # Safety
/// `s` must point at a kernel state of at least [`KERNEL_STATE_SIZE`] slots.
pub unsafe fn slot_keytrack_value(s: *const f32, slot: usize, pitch_hz: f32) -> f32 {
    unsafe {
        keytrack_value(
            pitch_hz,
            *s.add(slot_keytrack_param_idx(slot, PARAM_KEYTRACK_CENTER)),
            *s.add(slot_keytrack_param_idx(slot, PARAM_KEYTRACK_RANGE)),
            (*s.add(slot_keytrack_param_idx(slot, PARAM_KEYTRACK_CURVE))).round() as usize,
        )
    }
}

pub fn next_rand(state: &mut u32) -> f32 {
    *state = state.wrapping_mul(1664525).wrapping_add(1013904223);
    let v = ((*state >> 8) as f32) / ((u32::MAX >> 8) as f32);
    v * 2.0 - 1.0
}

/// Triangle whose peak sits at `peak` (0..1) of the cycle: 0.5 is symmetric,
/// lower values ramp up fast and fall slowly, higher values the reverse. The
/// same `lfo_pw` param drives it, so the pulse's width and the triangle's
/// skew share one control ("pw" / "peak" in the editor).
pub fn triangle(phase: f32, peak: f32) -> f32 {
    let peak = peak.clamp(0.05, 0.95);
    if phase < peak {
        -1.0 + 2.0 * phase / peak
    } else {
        1.0 - 2.0 * (phase - peak) / (1.0 - peak)
    }
}

pub fn shape_value(shape: usize, phase: f32, pulse_width: f32) -> f32 {
    match shape {
        SHAPE_SINE => (std::f32::consts::TAU * phase).sin(),
        SHAPE_PULSE => {
            if phase < pulse_width.clamp(0.05, 0.95) {
                1.0
            } else {
                -1.0
            }
        }
        SHAPE_SAW => phase * 2.0 - 1.0,
        _ => triangle(phase, pulse_width),
    }
}

/// Phase offset param (degrees) applied on top of the running LFO phase.
pub fn lfo_effective_phase(phase: f32, offset_degrees: f32) -> f32 {
    normalize_phase(phase + offset_degrees.clamp(0.0, 360.0) / 360.0)
}

/// Raised-cosine glide from `from` to `target` over `phase` in 0..1: smooth at
/// both ends, so consecutive targets join without a kink.
pub fn drift_value(from: f32, target: f32, phase: f32) -> f32 {
    let t = (1.0 - (std::f32::consts::PI * phase.clamp(0.0, 1.0)).cos()) * 0.5;
    (from + (target - from) * t).clamp(-1.0, 1.0)
}

pub fn bipolar_to_unipolar(value: f32) -> f32 {
    ((value.clamp(-1.0, 1.0) + 1.0) * 0.5).clamp(0.0, 1.0)
}

pub fn synced_rate_hz(div_idx: usize, bpm: f32) -> f32 {
    let beats = division_beats(div_idx);
    (bpm.max(20.0) / 60.0) / beats.max(0.0001)
}

pub fn normalize_phase(value: f32) -> f32 {
    if value.is_finite() {
        value - value.floor()
    } else {
        0.0
    }
}

pub fn transport_bar_phase_for_frame(base_phase: f32, phase_inc: f32, frame: usize) -> f32 {
    normalize_phase(base_phase + phase_inc * frame as f32)
}

/// Where one block reads its transport clock from: the per-frame input buses
/// when the node is input-clocked, else the block-start params extrapolated
/// by the event-slice offset.
pub struct BlockTransportClock {
    pub phase_in: *const f32,
    pub phase_inc_in: *const f32,
    pub param_phase: f32,
    pub param_phase_inc: f32,
    pub event_slice_start: usize,
}

/// Running bar counter behind `IDX_PREV_BAR_PHASE` / `IDX_BAR_COUNT`.
#[derive(Clone, Copy)]
pub struct BarTracker {
    pub prev_bar_phase: f32,
    pub bar_count: f32,
}

/// Cycle phase for a synced division. Divisions up to one bar derive it from
/// the bar phase alone; longer ones fold the running bar count in, so a
/// 4-bar LFO no longer restarts at every bar line.
pub fn synced_phase_from_bar_phase(div_idx: usize, bar_phase: f32, bar_count: f32) -> f32 {
    synced_phase_from_bar_phase_beats(
        division_beats(div_idx),
        bar_phase,
        bar_count,
    )
}

pub fn synced_phase_from_bar_phase_beats(beats: f32, bar_phase: f32, bar_count: f32) -> f32 {
    let cycle_bars = beats / 4.0;
    if cycle_bars <= 1.0 {
        return normalize_phase(normalize_phase(bar_phase) * 4.0 / beats.max(0.0001));
    }
    let bar_in_cycle = bar_count.max(0.0).rem_euclid(cycle_bars);
    normalize_phase((bar_in_cycle + normalize_phase(bar_phase)) / cycle_bars)
}

pub unsafe fn slot_source(s: *const f32, slot: usize) -> usize {
    let source = (*s.add(slot_source_param_idx(slot))).round() as usize;
    if source <= SOURCE_KEYTRACK {
        source
    } else {
        SOURCE_OFF
    }
}

/// Copy the block's last output frame into the display tail
/// (`STATE_DISPLAY_SLOT_VALUE`). Bounded, allocation-free, lock-free; see the
/// constant's docs.
pub unsafe fn publish_slot_display_values(s: *mut f32, out: *const *mut f32, nf: usize) {
    if out.is_null() || nf == 0 {
        return;
    }
    for slot in 0..NUM_OUTPUTS {
        let out_slot = *out.add(slot);
        let value = if out_slot.is_null() {
            0.0
        } else {
            *out_slot.add(nf - 1)
        };
        *s.add(STATE_DISPLAY_SLOT_VALUE + slot) = value;
        *s.add(STATE_DISPLAY_SLOT_PHASE + slot) = slot_display_phase(s, slot);
    }
}

/// Cycle position for the source editor's waveform marker; see
/// `STATE_DISPLAY_SLOT_PHASE`.
pub unsafe fn slot_display_phase(s: *const f32, slot: usize) -> f32 {
    match slot_source(s, slot) {
        SOURCE_LFO => lfo_effective_phase(
            *s.add(slot_state_idx(slot, IDX_LFO_PHASE)),
            *s.add(slot_lfo_phase_param_idx(slot)),
        ),
        SOURCE_RAND => (*s.add(slot_state_idx(slot, IDX_RAND_PHASE))).clamp(0.0, 1.0),
        SOURCE_DRIFT => (*s.add(slot_state_idx(slot, IDX_DRIFT_PHASE))).clamp(0.0, 1.0),
        _ => DISPLAY_PHASE_NONE,
    }
}

/// Frames per pre-pass chunk in `render_frames`; bounds its stack arrays.
pub const RENDER_CHUNK: usize = 128;

/// Per-frame facts shared by every slot of one chunk.
pub struct ChunkFrames {
    pub len: usize,
    /// `false` for a sampler voice still waiting for its first gate: every
    /// output is zero and no slot state advances.
    pub active: [bool; RENDER_CHUNK],
    pub note_on: [bool; RENDER_CHUNK],
    pub gate: [f32; RENDER_CHUNK],
    /// The block's voice pitch lane in Hz (null when the host has none),
    /// read by keytrack slots at `start + j` like an ext lane.
    pub pitch_in: *const f32,
    pub bar_phase: [f32; RENDER_CHUNK],
    pub clock_advancing: [bool; RENDER_CHUNK],
    pub bar_count: [f32; RENDER_CHUNK],
    /// Every frame active, none a note-on: lets steady envelopes fill.
    pub steady: bool,
    pub all_gate_high: bool,
}

/// Render every non-Off slot for the block. The gate/clock pre-pass runs once
/// per chunk, then each slot runs its own loop with its params hoisted and its
/// state in locals. Slots share no state, so this is equivalent to the
/// frame-major reference loop (pinned bit-for-bit by
/// `block_renderer_matches_per_sample_reference`).
#[allow(clippy::too_many_arguments)]
pub unsafe fn render_frames(
    s: *mut f32,
    out: *const *mut f32,
    ext_inputs: &[*mut f32; EXT_INPUT_COUNT],
    slot_sources: &[usize; SLOT_COUNT],
    gate_in: *const f32,
    trigger_in: *const f32,
    pitch_in: *const f32,
    clock: &BlockTransportClock,
    bars: &mut BarTracker,
    prev_gate: &mut f32,
    sampler_voice_started: &mut bool,
    is_sampler: bool,
    nf: usize,
    sample_rate: f32,
    bpm: f32,
) {
    let mut frames = ChunkFrames {
        len: 0,
        active: [false; RENDER_CHUNK],
        note_on: [false; RENDER_CHUNK],
        gate: [0.0; RENDER_CHUNK],
        pitch_in,
        bar_phase: [0.0; RENDER_CHUNK],
        clock_advancing: [false; RENDER_CHUNK],
        bar_count: [0.0; RENDER_CHUNK],
        steady: true,
        all_gate_high: true,
    };
    // Only a synced LFO reads the per-frame transport clock; the bar counter
    // itself still advances on every frame below.
    let needs_clock = slot_sources.iter().enumerate().any(|(slot, source)| {
        *source == SOURCE_LFO && *s.add(slot_param_idx(slot, PARAM_LFO_SYNC)) > 0.5
    });
    let mut start = 0;
    while start < nf {
        let len = (nf - start).min(RENDER_CHUNK);
        frames.len = len;
        frames.steady = true;
        frames.all_gate_high = true;
        for j in 0..len {
            let i = start + j;
            let gate = (*gate_in.add(i)).clamp(0.0, 1.0);
            let trigger = (*trigger_in.add(i)).max(0.0);
            // Bar wraps are counted before the not-yet-started skip below, so a
            // sampler voice waiting for its first gate stays on the bar grid.
            let (transport_bar_phase, transport_clock_advancing) = clock.frame(i);
            bars.note_frame(transport_bar_phase, transport_clock_advancing);
            if !*sampler_voice_started && gate <= 0.5 && trigger <= 0.5 {
                frames.active[j] = false;
                frames.steady = false;
                *prev_gate = gate;
                continue;
            }
            if is_sampler && (gate > 0.5 || trigger > 0.5) {
                *sampler_voice_started = true;
            }
            frames.active[j] = true;
            frames.note_on[j] = (gate > 0.5 && *prev_gate <= 0.5) || trigger > 0.5;
            frames.steady &= !frames.note_on[j];
            frames.all_gate_high &= gate > 0.5;
            frames.gate[j] = gate;
            if needs_clock {
                frames.bar_phase[j] = transport_bar_phase;
                frames.clock_advancing[j] = transport_clock_advancing;
                frames.bar_count[j] = bars.bar_count;
            }
            *prev_gate = gate;
        }
        for (slot, source) in slot_sources.iter().copied().enumerate() {
            if source == SOURCE_OFF {
                continue;
            }
            let out_slot = std::slice::from_raw_parts_mut((*out.add(slot)).add(start), len);
            render_slot_block(s, ext_inputs, slot, source, start, &frames, out_slot, sample_rate, bpm);
        }
        start += len;
    }
}

/// Reproduces the reference's per-sample `u32 -> f32` RNG state round trip:
/// the state lives in an `f32` slot, so every stored value is rounded.
pub struct SlotRng {
    pub stored: f32,
    pub seed: u32,
}

impl SlotRng {
    pub unsafe fn load(s: *const f32, slot: usize) -> Self {
        Self {
            stored: *s.add(slot_state_idx(slot, IDX_RNG)),
            seed: 0x1234_5678u32.wrapping_add(slot as u32),
        }
    }

    /// The state one sample sees on entry.
    pub fn current(&self) -> u32 {
        let state = self.stored as u32;
        if state == 0 {
            self.seed
        } else {
            state
        }
    }

    pub fn finish_sample(&mut self, state: u32) {
        self.stored = state as f32;
    }

    pub unsafe fn store(&self, s: *mut f32, slot: usize) {
        *s.add(slot_state_idx(slot, IDX_RNG)) = self.stored;
    }
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn render_slot_block(
    s: *mut f32,
    ext_inputs: &[*mut f32; EXT_INPUT_COUNT],
    slot: usize,
    source: usize,
    start: usize,
    frames: &ChunkFrames,
    out: &mut [f32],
    sample_rate: f32,
    bpm: f32,
) {
    let len = frames.len;
    if (SOURCE_EXT1..=SOURCE_EXT4).contains(&source) {
        let ptr = ext_inputs[source - SOURCE_EXT1];
        for j in 0..len {
            out[j] = if !frames.active[j] || ptr.is_null() {
                0.0
            } else {
                (*ptr.add(start + j)).clamp(0.0, 1.0)
            };
        }
        return;
    }
    if source == SOURCE_KEYTRACK {
        // A held note is one pitch for the whole chunk: convert only on change.
        let pitch_in = frames.pitch_in;
        let mut last_pitch = f32::NAN;
        let mut last_value = 0.5;
        for j in 0..len {
            if !frames.active[j] {
                out[j] = 0.0;
                continue;
            }
            let pitch = if pitch_in.is_null() { 0.0 } else { *pitch_in.add(start + j) };
            if pitch != last_pitch {
                last_pitch = pitch;
                last_value = slot_keytrack_value(s, slot, pitch);
            }
            out[j] = last_value;
        }
        return;
    }
    let param = |offset: usize| *s.add(slot_param_idx(slot, offset));
    let state = |offset: usize| s.add(slot_state_idx(slot, offset));
    let mut rng = SlotRng::load(s, slot);
    let mut rendered = false;

    match source {
        SOURCE_LFO => {
            let mut phase = *state(IDX_LFO_PHASE);
            let mut anchor = *state(IDX_LFO_SYNC_ANCHOR);
            let sync = param(PARAM_LFO_SYNC) > 0.5;
            let div = param(PARAM_LFO_DIV).round() as usize;
            let beats = division_beats(div);
            let retrigger = param(PARAM_LFO_RETRIGGER) > 0.5;
            let rate = if sync {
                synced_rate_hz(div, bpm)
            } else {
                param(PARAM_LFO_RATE_HZ).clamp(0.01, 20.0)
            };
            let increment = rate / sample_rate;
            let shape = param(PARAM_LFO_SHAPE).round() as usize;
            let pw = param(PARAM_LFO_PW).clamp(0.05, 0.95);
            let offset_degrees = *s.add(slot_lfo_phase_param_idx(slot));
            for j in 0..len {
                if !frames.active[j] {
                    out[j] = 0.0;
                    continue;
                }
                rendered = true;
                let note_on = frames.note_on[j];
                if sync && frames.clock_advancing[j] {
                    let bar_derived = synced_phase_from_bar_phase_beats(
                        beats,
                        frames.bar_phase[j],
                        frames.bar_count[j],
                    );
                    phase = if retrigger {
                        if note_on {
                            anchor = bar_derived;
                        }
                        normalize_phase(bar_derived - anchor)
                    } else {
                        bar_derived
                    };
                } else {
                    if note_on && retrigger {
                        phase = 0.0;
                    }
                    phase = normalize_phase(phase + increment);
                }
                let effective = lfo_effective_phase(phase, offset_degrees);
                out[j] = bipolar_to_unipolar(shape_value(shape, effective, pw)).clamp(0.0, 1.0);
            }
            *state(IDX_LFO_PHASE) = phase;
            *state(IDX_LFO_SYNC_ANCHOR) = anchor;
            let current = rng.current();
            rng.finish_sample(current);
        }
        SOURCE_ENV => {
            let mut env = *state(IDX_ENV);
            let mut stage = *state(IDX_ENV_STAGE);
            let attack = 1.0
                / (param(PARAM_ENV_ATTACK_MS).clamp(1.0, ENV_TIME_MAX_MS) * 0.001 * sample_rate);
            let decay = 1.0
                / (param(PARAM_ENV_DECAY_MS).clamp(5.0, ENV_TIME_MAX_MS) * 0.001 * sample_rate);
            let sustain = param(PARAM_ENV_SUSTAIN).clamp(0.0, 1.0);
            let release = 1.0
                / (param(PARAM_ENV_RELEASE_MS).clamp(5.0, ENV_TIME_MAX_MS) * 0.001 * sample_rate);
            // Held sustain and idle are fixed points of the per-frame stage
            // machine below; fill them instead of stepping every frame.
            let fixed = frames.steady
                && ((stage == ENV_STAGE_SUSTAIN && frames.all_gate_high) || stage == ENV_STAGE_IDLE);
            if fixed {
                if stage == ENV_STAGE_SUSTAIN {
                    env = sustain;
                }
                env = env.clamp(0.0, 1.0);
                out.fill(env);
                rendered = len > 0;
            }
            for j in 0..if fixed { 0 } else { len } {
                if !frames.active[j] {
                    out[j] = 0.0;
                    continue;
                }
                rendered = true;
                let gate = frames.gate[j];
                if frames.note_on[j] {
                    env = 0.0;
                    stage = ENV_STAGE_ATTACK;
                }
                if gate <= 0.5 && stage != ENV_STAGE_IDLE && stage != ENV_STAGE_RELEASE {
                    stage = ENV_STAGE_RELEASE;
                }
                if stage == ENV_STAGE_ATTACK {
                    env = (env + attack).min(1.0);
                    if env >= 0.999 {
                        env = 1.0;
                        stage = ENV_STAGE_DECAY;
                    }
                } else if stage == ENV_STAGE_DECAY {
                    env += (sustain - env) * decay;
                    if (env - sustain).abs() <= 0.001 {
                        env = sustain;
                        stage = if gate > 0.5 {
                            ENV_STAGE_SUSTAIN
                        } else {
                            ENV_STAGE_RELEASE
                        };
                    }
                } else if stage == ENV_STAGE_SUSTAIN {
                    env = sustain;
                    if gate <= 0.5 {
                        stage = ENV_STAGE_RELEASE;
                    }
                } else if stage == ENV_STAGE_RELEASE {
                    env += (0.0 - env) * release;
                    if env <= 0.0005 {
                        env = 0.0;
                        stage = ENV_STAGE_IDLE;
                    }
                }
                env = env.clamp(0.0, 1.0);
                out[j] = env;
            }
            *state(IDX_ENV) = env;
            *state(IDX_ENV_STAGE) = stage;
            let current = rng.current();
            rng.finish_sample(current);
        }
        SOURCE_RAND => {
            let mut phase = *state(IDX_RAND_PHASE);
            let mut hold = *state(IDX_RAND_HOLD);
            let mut smooth = *state(IDX_RAND_SMOOTH);
            let rate = if param(PARAM_RAND_SYNC) > 0.5 {
                synced_rate_hz(param(PARAM_RAND_DIV).round() as usize, bpm)
            } else {
                param(PARAM_RAND_RATE_HZ).clamp(0.01, 20.0)
            };
            let increment = rate / sample_rate;
            let slew = param(PARAM_RAND_SLEW).clamp(0.0, 0.999);
            for j in 0..len {
                if !frames.active[j] {
                    out[j] = 0.0;
                    continue;
                }
                rendered = true;
                let mut rng_state = rng.current();
                if frames.note_on[j] {
                    hold = next_rand(&mut rng_state);
                }
                let prev_phase = phase;
                phase = (phase + increment).fract();
                if phase < prev_phase {
                    hold = next_rand(&mut rng_state);
                }
                smooth += (hold - smooth) * (1.0 - slew);
                rng.finish_sample(rng_state);
                out[j] = bipolar_to_unipolar(smooth).clamp(0.0, 1.0);
            }
            *state(IDX_RAND_PHASE) = phase;
            *state(IDX_RAND_HOLD) = hold;
            *state(IDX_RAND_SMOOTH) = smooth;
        }
        SOURCE_DRIFT => {
            let mut from = *state(IDX_DRIFT);
            let mut target = *state(IDX_DRIFT_TARGET);
            let mut phase = *state(IDX_DRIFT_PHASE);
            let rate = if param(PARAM_DRIFT_SYNC) > 0.5 {
                synced_rate_hz(param(PARAM_DRIFT_DIV).round() as usize, bpm)
            } else {
                param(PARAM_DRIFT_RATE).clamp(DRIFT_RATE_MIN_HZ, DRIFT_RATE_MAX_HZ)
            };
            let increment = rate / sample_rate;
            for j in 0..len {
                if !frames.active[j] {
                    out[j] = 0.0;
                    continue;
                }
                rendered = true;
                let mut rng_state = rng.current();
                phase += increment;
                if phase >= 1.0 {
                    phase = normalize_phase(phase);
                    from = target;
                    target = next_rand(&mut rng_state);
                }
                rng.finish_sample(rng_state);
                out[j] = bipolar_to_unipolar(drift_value(from, target, phase)).clamp(0.0, 1.0);
            }
            *state(IDX_DRIFT) = from;
            *state(IDX_DRIFT_TARGET) = target;
            *state(IDX_DRIFT_PHASE) = phase;
        }
        _ => {
            for value in out.iter_mut() {
                *value = 0.0;
            }
            return;
        }
    }
    if rendered {
        rng.store(s, slot);
    }
}

impl BlockTransportClock {
    /// `(bar phase, clock advancing)` for frame `i` of the block.
    pub unsafe fn frame(&self, i: usize) -> (f32, bool) {
        let phase = if !self.phase_in.is_null() {
            normalize_phase(*self.phase_in.add(i))
        } else {
            transport_bar_phase_for_frame(
                self.param_phase,
                self.param_phase_inc,
                self.event_slice_start + i,
            )
        };
        let advancing = if !self.phase_inc_in.is_null() {
            *self.phase_inc_in.add(i) > 0.0
        } else {
            self.param_phase_inc > 0.0
        };
        (phase, advancing)
    }

}

impl BarTracker {
    pub unsafe fn load(s: *const f32) -> Self {
        Self {
            prev_bar_phase: *s.add(IDX_PREV_BAR_PHASE),
            bar_count: *s.add(IDX_BAR_COUNT),
        }
    }

    pub unsafe fn store(&self, s: *mut f32) {
        *s.add(IDX_PREV_BAR_PHASE) = self.prev_bar_phase;
        *s.add(IDX_BAR_COUNT) = self.bar_count;
    }

    /// A mod resync lands at a bar line, but the host clock's wrap and the
    /// scheduler's bar change are not sample-aligned: the reset frame may sit
    /// just before the wrap (phase near 1) or just after it (phase near 0).
    /// Latching the reset frame's phase stops the stale pre-reset phase from
    /// reading as a wrap, and a reset that arrives ahead of the wrap starts
    /// at -1 so the imminent wrap lands on bar 0 instead of bar 1.
    pub fn reset(&mut self, bar_phase: f32) {
        self.prev_bar_phase = bar_phase;
        self.bar_count = if bar_phase > 0.5 { -1.0 } else { 0.0 };
    }

    pub fn note_frame(&mut self, bar_phase: f32, clock_advancing: bool) {
        if clock_advancing && bar_phase < self.prev_bar_phase - 0.5 {
            self.bar_count += 1.0;
        }
        self.prev_bar_phase = bar_phase;
    }

    /// Count the bar wraps of `nf` frames of `clock` without rendering them
    /// (a block every slot sits out).
    ///
    /// # Safety
    /// `clock`'s lanes, when set, must hold `nf` frames.
    pub unsafe fn note_frames(&mut self, clock: &BlockTransportClock, nf: usize) {
        for i in 0..nf {
            let (phase, advancing) = unsafe { clock.frame(i) };
            self.note_frame(phase, advancing);
        }
    }
}


/// Restart every slot's cycle (a bar resync): phases, envelopes, random and
/// drift state back to their start. RNG seeds and params are kept.
pub unsafe fn reset_slot_cycles(s: *mut f32) {
    unsafe {
        for slot in 0..SLOT_COUNT {
            *s.add(slot_state_idx(slot, IDX_LFO_PHASE)) = 0.0;
            *s.add(slot_state_idx(slot, IDX_ENV)) = 0.0;
            *s.add(slot_state_idx(slot, IDX_RAND_PHASE)) = 0.0;
            *s.add(slot_state_idx(slot, IDX_DRIFT)) = 0.0;
            *s.add(slot_state_idx(slot, IDX_DRIFT_TARGET)) = 0.0;
            *s.add(slot_state_idx(slot, IDX_DRIFT_PHASE)) = 0.0;
            *s.add(slot_state_idx(slot, IDX_LFO_SYNC_ANCHOR)) = 0.0;
            *s.add(slot_state_idx(slot, IDX_RAND_HOLD)) = 0.0;
            *s.add(slot_state_idx(slot, IDX_RAND_SMOOTH)) = 0.0;
            *s.add(slot_state_idx(slot, IDX_ENV_STAGE)) = ENV_STAGE_IDLE;
        }
    }
}

// ── Source settings by name ─────────────────────────────────────────────

pub fn source_type_label(source: usize) -> &'static str {
    match source {
        SOURCE_LFO => "lfo",
        SOURCE_ENV => "env",
        SOURCE_RAND => "rand",
        SOURCE_DRIFT => "drift",
        SOURCE_EXT1 => "ext1",
        SOURCE_EXT2 => "ext2",
        SOURCE_EXT3 => "ext3",
        SOURCE_EXT4 => "ext4",
        SOURCE_KEYTRACK => "keytrack",
        _ => "off",
    }
}

pub fn source_type_name_from_param_name(name: &str) -> Option<&'static str> {
    let parts = parse_slot_param_name(name)?;
    match parts.1 {
        "source" => Some("source"),
        "lfo_rate" | "lfo_sync" | "lfo_div" | "lfo_shape" | "lfo_pw" | "lfo_retrigger"
        | "lfo_phase" => Some("lfo"),
        "env_attack" | "env_decay" | "env_sustain" | "env_release" => Some("env"),
        "rand_rate" | "rand_sync" | "rand_div" | "rand_slew" => Some("rand"),
        "drift_rate" | "drift_sync" | "drift_div" => Some("drift"),
        "key_center" | "key_range" | "key_curve" => Some("keytrack"),
        _ => None,
    }
}

pub fn source_param_display_name(name: &str) -> String {
    let Some((_, suffix)) = parse_slot_param_name(name) else {
        return name.to_string();
    };
    match suffix {
        "source" => "type",
        "lfo_rate" | "rand_rate" | "drift_rate" => "rate",
        "lfo_div" | "rand_div" | "drift_div" => "division",
        "lfo_sync" | "rand_sync" | "drift_sync" => "sync",
        "lfo_shape" => "shape",
        "lfo_pw" => "pulse width",
        "lfo_retrigger" => "retrigger",
        "lfo_phase" => "phase",
        "env_attack" => "attack",
        "env_decay" => "decay",
        "env_sustain" => "sustain",
        "env_release" => "release",
        "rand_slew" => "slew",
        "key_center" => "center",
        "key_range" => "range",
        "key_curve" => "curve",
        other => other,
    }
    .to_string()
}

pub fn slot_from_param_name(name: &str) -> Option<usize> {
    parse_slot_param_name(name).map(|(slot, _)| slot)
}

pub fn parse_slot_param_name(name: &str) -> Option<(usize, &str)> {
    let rest = name.strip_prefix("mod")?;
    let digit_end = rest
        .char_indices()
        .take_while(|(_, ch)| ch.is_ascii_digit())
        .map(|(idx, ch)| idx + ch.len_utf8())
        .last()?;
    let slot = rest[..digit_end].parse::<usize>().ok()?;
    if !(1..=SLOT_COUNT).contains(&slot) {
        return None;
    }
    let suffix = rest[digit_end..].strip_prefix('_')?;
    Some((slot, suffix))
}

/// Which modulation-source settings show, given the source settings as
/// `(index, name)` pairs (`modN_<setting>`) and their current values: each
/// slot's type, then the settings its selected type uses — `_rate` hidden
/// while synced, `_div` while free, the pulse width/peak only for the pulse
/// and triangle shapes. Off and ext slots show their type alone.
pub fn selected_source_settings(sources: &[(usize, &str)], mut value: impl FnMut(usize) -> f32) -> Vec<usize> {
    let mut out = Vec::new();
    for slot in 1..=SLOT_COUNT {
        let in_slot = |name: &str| slot_from_param_name(name) == Some(slot);
        let Some(&(type_idx, _)) = sources
            .iter()
            .find(|(_, name)| parse_slot_param_name(name) == Some((slot, "source")))
        else {
            continue;
        };
        out.push(type_idx);
        let source_name = source_type_label(value(type_idx).round() as usize);
        if source_name == "off" || source_name.starts_with("ext") {
            continue;
        }
        let sync = sources
            .iter()
            .find(|(_, name)| {
                in_slot(name) && name.ends_with("_sync") && source_type_name_from_param_name(name) == Some(source_name)
            })
            .is_some_and(|&(idx, _)| value(idx) > 0.5);
        // Pulse width doubles as the triangle's peak position.
        let pulse = sources
            .iter()
            .find(|(_, name)| in_slot(name) && name.ends_with("_shape"))
            .is_some_and(|&(idx, _)| {
                let shape = value(idx).round() as i32;
                shape == SHAPE_PULSE as i32 || shape == SHAPE_TRIANGLE as i32
            });
        for &(idx, name) in sources {
            if !in_slot(name) || source_type_name_from_param_name(name) != Some(source_name) {
                continue;
            }
            if (name.ends_with("_rate") && sync) || (name.ends_with("_div") && !sync) || (name.ends_with("_pw") && !pulse) {
                continue;
            }
            out.push(idx);
        }
    }
    out
}

// ── Effective values: what a modulated destination displays ─────────────

/// How a destination combines its modulation with the base value. The host
/// needs this to *display* the effective value (knob dots, curve visualizers);
/// the DSP has always known it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ModulationMode {
    /// `base + sum(depth * mod)`, in the destination's own units.
    #[default]
    Additive,
    /// `base * 2^(sum(depth * mod))` — depth in octaves, for frequency
    /// destinations where musical modulation has to be exponential (the
    /// built-in Filter's cutoff). Reading such a depth as if it were additive
    /// makes a ±4 look like ±4 Hz on a 20..20000 Hz control.
    Octaves,
}

impl ModulationMode {
    /// Map a DGenLisp manifest `@mod-mode`. Unknown modes fall back to
    /// additive, which is what every generated destination but one uses;
    /// `semitone` is additive too in practice — its one user
    /// (`oberheim-sem`'s `osc_a_semi`) is itself a semitone-valued param, so
    /// the modulation lands in the destination's own units.
    pub fn from_manifest_mode(mode: &str) -> Self {
        match mode.trim().to_ascii_lowercase().as_str() {
            "octave" | "octaves" => Self::Octaves,
            _ => Self::Additive,
        }
    }

    /// Apply the mode to one already-summed modulation amount.
    pub fn apply(self, base: f32, amount: f32) -> f32 {
        match self {
            Self::Additive => base + amount,
            Self::Octaves => base * 2.0_f32.powf(amount),
        }
    }
}

/// Whether a depth lane's depth turns its destination's
/// `__dgen_mod_active__` flag on.
pub fn depth_engages(depth: f32) -> bool {
    depth.abs() > f32::EPSILON
}

/// One destination's lane depths by slot and its combining mode, from its
/// `(slot, depth, mode)` lanes (1-based slot; lanes whose active flag is off
/// are the caller's to drop). Lanes with no slot or a zero or non-finite
/// depth contribute nothing; `None` when no lane is left, so the destination
/// shows its base. Every lane of one destination shares its mode (the DSP
/// reads a single `(mod <dest>)`); the last contributing lane's is returned.
pub fn lane_depths(
    lanes: impl IntoIterator<Item = (usize, f32, ModulationMode)>,
) -> Option<(ModulationMode, [f32; SLOT_COUNT])> {
    let mut depths = [0.0_f32; SLOT_COUNT];
    let mut mode = None;
    for (slot, depth, lane_mode) in lanes {
        if slot == 0 || slot > SLOT_COUNT || depth == 0.0 || !depth.is_finite() {
            continue;
        }
        depths[slot - 1] += depth;
        mode = Some(lane_mode);
    }
    mode.map(|mode| (mode, depths))
}

/// A param's range and taper, in stored units: what quantizing its
/// effective value needs.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ParamRange {
    pub min: f32,
    pub max: f32,
    /// Continuous (not enum or boolean).
    pub continuous: bool,
    /// Log-spaced steps (`ParamScaling::Exponential`).
    pub exponential: bool,
}

impl ParamRange {
    /// Value → 0..1 (linear, or log-space for an exponential range above 0).
    pub fn normalize(&self, value: f32) -> f32 {
        let range = self.max - self.min;
        if range <= 0.0 {
            return 0.0;
        }
        if !self.exponential || self.min <= 0.0 || self.max <= 0.0 {
            return ((value - self.min) / range).clamp(0.0, 1.0);
        }
        let log_min = self.min.ln();
        let log_range = self.max.ln() - log_min;
        if log_range <= 0.0 {
            return 0.0;
        }
        ((value.max(self.min).ln() - log_min) / log_range).clamp(0.0, 1.0)
    }

    /// 0..1 → a continuous value (the inverse of [`Self::normalize`]).
    pub fn denormalize_continuous(&self, normalized: f32) -> f32 {
        let normalized = normalized.clamp(0.0, 1.0);
        if !self.exponential || self.min <= 0.0 || self.max <= 0.0 {
            return self.min + normalized * (self.max - self.min);
        }
        let log_min = self.min.ln();
        (log_min + normalized * (self.max.ln() - log_min)).exp()
    }

    /// Quantize an effective value so audio-rate jitter below a pixel of
    /// travel does not dirty the widget every tick. Quantizing in the
    /// normalized space (log-spaced for exponential params like cutoff
    /// frequencies) keeps the churn threshold perceptually even across the
    /// whole range instead of stair-stepping the bottom of a decade.
    pub fn quantize_effective(&self, value: f32) -> f64 {
        const STEPS: f32 = 2048.0;
        let clamped = value.clamp(self.min, self.max);
        if !self.continuous {
            return clamped as f64;
        }
        self.denormalize_continuous((self.normalize(clamped) * STEPS).round() / STEPS) as f64
    }
}

/// A destination's displayed modulation, in stored units: the effective
/// value, its offset from the base, and its ratio to the base (1 unless
/// octave-modulated).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EffectiveValue {
    pub value: f64,
    pub offset: f64,
    pub scale: f64,
}

impl EffectiveValue {
    pub fn unmodulated(base: f32) -> Self {
        Self { value: base as f64, offset: 0.0, scale: 1.0 }
    }
}

/// Apply one destination's modulation the way its DSP does, for display.
///
/// `slot_values` are the modulator slots' unipolar outputs; `depths` (from
/// [`lane_depths`]) carry the sign and the scale.
pub fn effective_value(
    mode: ModulationMode,
    base: f32,
    depths: &[f32; SLOT_COUNT],
    slot_values: &[f32; SLOT_COUNT],
    range: &ParamRange,
) -> EffectiveValue {
    let amount: f32 = (0..SLOT_COUNT).map(|slot| depths[slot] * slot_values[slot].clamp(0.0, 1.0)).sum();
    let modulated = mode.apply(base, amount);
    let value = if modulated == base {
        // Modulators resting at zero settle back to the base value exactly,
        // not to base-rounded-to-the-quantization-grid: an assigned-but-idle
        // lane must leave a knob's dot hidden and a curve identical to the
        // unmodulated one.
        base as f64
    } else {
        // Quantization damps audio-rate jitter below a pixel of travel; the
        // DSP clips each control to its declared range before using it, so
        // the display sees the same bounds.
        range.quantize_effective(modulated)
    };
    // The offset is derived from the same sample, so an idle destination is
    // exactly 0.0 rather than a rounding residue. The exponential form is
    // derived from the *published* value rather than recomputed from
    // `2^amount`, so a knob drawing `base * scale` lands on exactly the same
    // number a curve visualizer binds.
    let scale = match mode {
        ModulationMode::Octaves if base != 0.0 => value / base as f64,
        _ => 1.0,
    };
    EffectiveValue { value, offset: value - base as f64, scale }
}

// ── Source selection ────────────────────────────────────────────────────

/// The source reading ext input `ext` (1-4).
pub fn ext_source(ext: usize) -> usize {
    SOURCE_EXT1 + ext.clamp(1, EXT_INPUT_COUNT) - 1
}

/// The source each slot renders this block: a slot the patch claimed with
/// `(ext N)` (`ext_claims[slot] = Some(N)`) is read by the DSP directly, not
/// through a depth lane: always ext N, always on. Otherwise its `modN_source`
/// setting, except that a slot no depth lane leases (`leased` bit per slot)
/// is off — unless it is an envelope, which follows the gate history so it
/// is in the right stage the moment a lease starts mid-note.
///
/// # Safety
/// `s` must point at a kernel state of at least [`KERNEL_STATE_SIZE`] slots.
pub unsafe fn effective_sources(
    s: *const f32,
    ext_claims: &[Option<usize>; SLOT_COUNT],
    leased: u8,
) -> [usize; SLOT_COUNT] {
    std::array::from_fn(|slot| match ext_claims[slot] {
        Some(ext) => ext_source(ext),
        None => match unsafe { slot_source(s, slot) } {
            source if leased & (1 << slot) == 0 && source != SOURCE_ENV => SOURCE_OFF,
            source => source,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const RANGE: ParamRange = ParamRange { min: 0.0, max: 2000.0, continuous: true, exponential: false };

    #[test]
    fn an_idle_lane_displays_the_base_exactly() {
        // 1234.567 is off the quantization grid: a resting modulator must not
        // round it into a nonzero offset (a stray knob dot).
        let (_, depths) = lane_depths([(1, 500.0, ModulationMode::Additive)]).expect("a lane");
        let idle = effective_value(ModulationMode::Additive, 1234.567, &depths, &[0.0; SLOT_COUNT], &RANGE);
        assert_eq!(idle, EffectiveValue { value: 1234.567f32 as f64, offset: 0.0, scale: 1.0 });
        let moved = effective_value(ModulationMode::Additive, 1234.567, &depths, &[0.5, 0.0, 0.0, 0.0], &RANGE);
        assert!((moved.value - 1484.567).abs() < 1.0 && moved.offset > 0.0);
    }

    #[test]
    fn lanes_without_slot_or_depth_leave_the_destination_unmodulated() {
        use ModulationMode::{Additive, Octaves};
        assert_eq!(lane_depths([(0, 1.0, Octaves), (1, 0.0, Octaves), (5, 1.0, Octaves), (2, f32::NAN, Octaves)]), None);
        // The mode is the last contributing lane's, not a dropped lane's.
        assert_eq!(
            lane_depths([(2, 0.25, Octaves), (2, 0.5, Octaves), (3, 0.0, Additive)]),
            Some((Octaves, [0.0, 0.75, 0.0, 0.0]))
        );
    }

    #[test]
    fn octave_lanes_scale_from_the_published_value() {
        let range = ParamRange { min: 20.0, max: 20_000.0, continuous: true, exponential: true };
        let shown = effective_value(ModulationMode::Octaves, 1000.0, &[1.0, 0.0, 0.0, 0.0], &[1.0, 0.0, 0.0, 0.0], &range);
        assert!((shown.value - 2000.0).abs() < 5.0);
        assert_eq!(shown.scale, shown.value / 1000.0);
    }

    #[test]
    fn sources_pin_ext_claims_to_their_ext_and_switch_off_unleased_slots() {
        let mut s = vec![0.0f32; KERNEL_STATE_SIZE];
        for (slot, source) in [SOURCE_LFO, SOURCE_ENV, SOURCE_RAND, SOURCE_DRIFT].into_iter().enumerate() {
            s[slot_source_param_idx(slot)] = source as f32;
        }
        // Slot 1 claimed by `(ext 3)`; only slot 3 leased.
        let sources = unsafe { effective_sources(s.as_ptr(), &[Some(3), None, None, None], 0b0100) };
        assert_eq!(sources, [SOURCE_EXT3, SOURCE_ENV, SOURCE_RAND, SOURCE_OFF]);
    }
}
