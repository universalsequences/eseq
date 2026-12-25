use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use crate::audio::MAX_VOICES;

pub const MAX_TRACKS: usize = 64;
pub const MAX_RACK_SLOTS: usize = 16;
/// A drum rack pad answers to one keyboard note, and a pad note is the same
/// TRANSPOSE the step sequencer and piano roll speak: 0 is C4, so notes below
/// middle C are negative (docs/drum-rack-v2-spec.md, "Core model"). The pad
/// map therefore runs from C1 — a drum rack's home octave — up to D#8, which
/// puts C4 in the middle of the pad space instead of at its floor and keeps
/// every pad inside real MIDI once the transpose is applied.
pub const DRUM_RACK_TOTAL_PAD_NOTES: usize = 88;
pub const DRUM_RACK_FIRST_PAD_NOTE: i32 = -36;
pub const DRUM_RACK_LAST_PAD_NOTE: i32 =
    DRUM_RACK_FIRST_PAD_NOTE + DRUM_RACK_TOTAL_PAD_NOTES as i32 - 1;
pub const MAX_INSTRUMENT_ENGINES: usize = MAX_TRACKS * (MAX_RACK_SLOTS + 1);
pub const MAX_SAMPLER_POOLS: usize = MAX_TRACKS * (MAX_RACK_SLOTS + 1);
pub const MAX_STEPS: usize = 256;
pub const STEPS_PER_PAGE: usize = 16;
pub const NUM_PARAMS: usize = 13;
pub const DEFAULT_BPM: u32 = 120;
pub const TRACK_PATTERN_WORDS: usize = MAX_STEPS / 64;
pub const MIX_BUS_ID: u64 = 0;
pub const DEFAULT_BUS_A_ID: u64 = 1;
pub const DEFAULT_BUS_B_ID: u64 = 2;

pub fn rack_slot_pool_index(track_idx: usize, slot_idx: usize) -> Option<usize> {
    if track_idx >= MAX_TRACKS || slot_idx >= MAX_RACK_SLOTS {
        return None;
    }
    Some(MAX_TRACKS + track_idx * MAX_RACK_SLOTS + slot_idx)
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct BusId(pub u64);

impl BusId {
    pub const MIX: Self = Self(MIX_BUS_ID);
    pub const DEFAULT_A: Self = Self(DEFAULT_BUS_A_ID);
    pub const DEFAULT_B: Self = Self(DEFAULT_BUS_B_ID);
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum TrackOutput {
    Mix,
    Bus(BusId),
    None,
}

impl Default for TrackOutput {
    fn default() -> Self {
        Self::Mix
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct TrackSendSnapshot {
    pub destination: BusId,
    pub amount: f32,
}

/// Lock-free authority for one track-to-bus send's live mixer baseline.
///
/// Scheduler events retain this cell rather than copying the baseline out of
/// an immutable pattern snapshot. The control thread can therefore move a
/// send while lookahead events are already queued, and those events resolve
/// the current value when the audio callback dispatches them. `TrackParams`
/// retains every cell it creates for its lifetime, so dropping a queued event
/// can never free the cell on the realtime thread.
#[derive(Debug)]
pub struct TrackSendBaseline {
    amount_bits: AtomicU32,
}

impl TrackSendBaseline {
    fn new(amount: f32) -> Self {
        Self {
            amount_bits: AtomicU32::new(amount.clamp(0.0, 1.0).to_bits()),
        }
    }

    pub fn load(&self) -> f32 {
        f32::from_bits(self.amount_bits.load(Ordering::Acquire))
    }

    fn store(&self, amount: f32) {
        self.amount_bits
            .store(amount.clamp(0.0, 1.0).to_bits(), Ordering::Release);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TrackSendRuntimeTarget {
    pub destination: BusId,
    pub left_id: u64,
    pub right_id: u64,
}

/// Pattern-owned per-step overrides for dynamic bus-send destinations.
///
/// Bus IDs are project-stable, while graph node IDs are transient and live in
/// `TrackSendRuntimeTarget`. Keeping the authoring data keyed by `BusId`
/// preserves locks across graph rebuilds and project save/load.
pub struct TrackSendPLockData {
    steps: Mutex<Vec<Vec<TrackSendSnapshot>>>,
}

impl TrackSendPLockData {
    pub fn new() -> Self {
        Self {
            steps: Mutex::new(vec![Vec::new(); MAX_STEPS]),
        }
    }

    pub fn get(&self, step: usize, destination: BusId) -> Option<f32> {
        self.steps
            .lock()
            .unwrap()
            .get(step)?
            .iter()
            .find(|send| send.destination == destination)
            .map(|send| send.amount)
    }

    pub fn set(&self, step: usize, destination: BusId, amount: f32) {
        if step >= MAX_STEPS {
            return;
        }
        let mut steps = self.steps.lock().unwrap();
        let row = &mut steps[step];
        if let Some(send) = row.iter_mut().find(|send| send.destination == destination) {
            send.amount = amount.clamp(0.0, 1.0);
        } else {
            row.push(TrackSendSnapshot {
                destination,
                amount: amount.clamp(0.0, 1.0),
            });
        }
    }

    pub fn clear(&self, step: usize, destination: BusId) {
        if let Some(row) = self.steps.lock().unwrap().get_mut(step) {
            row.retain(|send| send.destination != destination);
        }
    }

    pub fn clear_step(&self, step: usize) {
        if let Some(row) = self.steps.lock().unwrap().get_mut(step) {
            row.clear();
        }
    }

    /// Whether any of the first `num_steps` steps locks the send to
    /// `destination`.
    pub fn has_lock_for(&self, destination: BusId, num_steps: usize) -> bool {
        self.steps
            .lock()
            .unwrap()
            .iter()
            .take(num_steps)
            .any(|row| row.iter().any(|send| send.destination == destination))
    }

    /// The destinations some of the first `num_steps` steps locks a send
    /// to.
    pub fn locked_destinations(&self, num_steps: usize) -> std::collections::HashSet<BusId> {
        let steps = self.steps.lock().unwrap();
        let rows = steps.iter().take(num_steps);
        rows.flat_map(|row| row.iter().map(|send| send.destination))
            .collect()
    }

    pub fn snapshot(&self) -> Vec<Vec<TrackSendSnapshot>> {
        self.steps.lock().unwrap().clone()
    }

    pub fn step_snapshot(&self, step: usize) -> Vec<TrackSendSnapshot> {
        self.steps.lock().unwrap().get(step).cloned().unwrap_or_default()
    }

    pub fn restore(&self, snapshot: &[Vec<TrackSendSnapshot>]) {
        let mut steps = self.steps.lock().unwrap();
        for (step, row) in steps.iter_mut().enumerate() {
            *row = snapshot.get(step).cloned().unwrap_or_default();
            for send in row {
                send.amount = send.amount.clamp(0.0, 1.0);
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum InstrumentType {
    /// Editable track with no device, voice pool, or instrument engine.
    Empty,
    Sampler,
    Custom,
    Modulator,
    Rack,
    /// Plays recorded/imported audio regions from the arrangement
    /// (docs/audio-tracks-spec.md): no device, voice pool, or patterns.
    Audio,
}

impl InstrumentType {
    pub const COUNT: usize = 6;
    pub const ALL: [Self; Self::COUNT] =
        [Self::Sampler, Self::Custom, Self::Modulator, Self::Rack, Self::Empty, Self::Audio];
    pub const ADD_TRACK_TYPES: [Self; 4] = [Self::Empty, Self::Sampler, Self::Custom, Self::Modulator];

    pub fn label(&self) -> &'static str {
        match self {
            InstrumentType::Empty => "Empty",
            InstrumentType::Sampler => "Sampler",
            InstrumentType::Custom => "Custom",
            InstrumentType::Modulator => "Modulator",
            InstrumentType::Rack => "Rack",
            InstrumentType::Audio => "Audio",
        }
    }

    pub fn runtime_flag(self) -> u32 {
        match self {
            InstrumentType::Empty => 4,
            InstrumentType::Sampler => 0,
            InstrumentType::Custom => 1,
            InstrumentType::Modulator => 2,
            InstrumentType::Rack => 3,
            InstrumentType::Audio => 5,
        }
    }

    pub fn from_runtime_flag(flag: u32) -> Self {
        match flag {
            1 => InstrumentType::Custom,
            2 => InstrumentType::Modulator,
            3 => InstrumentType::Rack,
            4 => InstrumentType::Empty,
            5 => InstrumentType::Audio,
            _ => InstrumentType::Sampler,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CustomInstrumentRunMode {
    #[default]
    Instrument,
    FreePatch,
}

impl CustomInstrumentRunMode {
    pub const COUNT: usize = 2;

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Instrument => "instrument",
            Self::FreePatch => "free_patch",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "instrument" => Some(Self::Instrument),
            "free_patch" => Some(Self::FreePatch),
            _ => None,
        }
    }

    pub fn runtime_flag(self) -> u32 {
        match self {
            Self::Instrument => 0,
            Self::FreePatch => 1,
        }
    }

    pub fn from_runtime_flag(flag: u32) -> Self {
        match flag {
            1 => Self::FreePatch,
            _ => Self::Instrument,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum ModDestination {
    Track(usize),
    Bus(BusId),
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct ModConnection {
    pub source_track: usize,
    /// Which of the source's mod outputs (0 for the first, and for every
    /// single-output track).
    pub source_output: usize,
    pub destination: ModDestination,
    pub dest_input: usize,
}

pub const EXT_MOD_INPUT_COUNT: usize = 4;
/// A track strip has `MOD_PORT_COUNT` mod ports: its outputs first, then the
/// inputs that fit. A patch declaring several `@modulator` outputs trades
/// inputs for them, keeping at least one input.
pub const MOD_PORT_COUNT: usize = EXT_MOD_INPUT_COUNT + 1;
pub const MAX_TRACK_MOD_OUTPUTS: usize = MOD_PORT_COUNT - 1;

/// Mod inputs a track shows beside `outputs` mod outputs (a track with no
/// output still shows all four).
pub fn visible_mod_inputs(outputs: usize) -> usize {
    EXT_MOD_INPUT_COUNT.min(MOD_PORT_COUNT - outputs.clamp(1, MAX_TRACK_MOD_OUTPUTS))
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Timebase {
    Whole = 0,
    Half = 1,
    Quarter = 2,
    Eighth = 3,
    Sixteenth = 4,
    ThirtySecond = 5,
    SixtyFourth = 6,
    HalfTriplet = 7,
    QuarterTriplet = 8,
    EighthTriplet = 9,
    SixteenthTriplet = 10,
    ThirtySecondTriplet = 11,
    SixtyFourthTriplet = 12,
    Polyrhythm = 13,
}

impl Timebase {
    pub const COUNT: usize = 14;

    pub const ALL: [Timebase; Self::COUNT] = [
        Timebase::Whole,
        Timebase::Half,
        Timebase::Quarter,
        Timebase::Eighth,
        Timebase::Sixteenth,
        Timebase::ThirtySecond,
        Timebase::SixtyFourth,
        Timebase::HalfTriplet,
        Timebase::QuarterTriplet,
        Timebase::EighthTriplet,
        Timebase::SixteenthTriplet,
        Timebase::ThirtySecondTriplet,
        Timebase::SixtyFourthTriplet,
        Timebase::Polyrhythm,
    ];

    pub const LABELS: [&'static str; Self::COUNT] = [
        "1", "2", "4", "8", "16", "32", "64", "2T", "4T", "8T", "16T", "32T", "64T", "Prh",
    ];

    pub fn from_index(i: u32) -> Self {
        Self::ALL
            .get(i as usize)
            .copied()
            .unwrap_or(Timebase::Sixteenth)
    }

    /// The timebase labelled `label` ([`Self::LABELS`], any case).
    pub fn from_label(label: &str) -> Option<Self> {
        Self::LABELS
            .iter()
            .position(|known| known.eq_ignore_ascii_case(label))
            .map(|i| Self::ALL[i])
    }

    pub fn label(&self) -> &'static str {
        match self {
            Timebase::Whole => "1",
            Timebase::Half => "2",
            Timebase::Quarter => "4",
            Timebase::Eighth => "8",
            Timebase::Sixteenth => "16",
            Timebase::ThirtySecond => "32",
            Timebase::SixtyFourth => "64",
            Timebase::HalfTriplet => "2T",
            Timebase::QuarterTriplet => "4T",
            Timebase::EighthTriplet => "8T",
            Timebase::SixteenthTriplet => "16T",
            Timebase::ThirtySecondTriplet => "32T",
            Timebase::SixtyFourthTriplet => "64T",
            Timebase::Polyrhythm => "Prh",
        }
    }

    /// One cycle of a `num_steps`-step pattern on this timebase, in beats.
    pub fn cycle_beats(&self, num_steps: usize) -> f64 {
        self.step_beats(num_steps) * num_steps as f64
    }

    pub fn step_beats(&self, num_steps: usize) -> f64 {
        match self {
            Timebase::Whole => 4.0,
            Timebase::Half => 2.0,
            Timebase::Quarter => 1.0,
            Timebase::Eighth => 0.5,
            Timebase::Sixteenth => 0.25,
            Timebase::ThirtySecond => 0.125,
            Timebase::SixtyFourth => 0.0625,
            Timebase::HalfTriplet => 4.0 / 3.0,
            Timebase::QuarterTriplet => 2.0 / 3.0,
            Timebase::EighthTriplet => 1.0 / 3.0,
            Timebase::SixteenthTriplet => 1.0 / 6.0,
            Timebase::ThirtySecondTriplet => 1.0 / 12.0,
            Timebase::SixtyFourthTriplet => 1.0 / 24.0,
            Timebase::Polyrhythm => 4.0 / num_steps.max(1) as f64,
        }
    }

    pub fn samples_per_step(&self, sample_rate: f64, bpm: f64, num_steps: usize) -> f64 {
        let samples_per_quarter = sample_rate * 60.0 / bpm;
        samples_per_quarter * self.step_beats(num_steps)
    }

    /// Roll-rate vocabulary for the 1–8 rate keys (docs/rolling-core-spec.md 3):
    /// 1/4, 1/4t, 1/8, 1/8t, 1/16, 1/16t, 1/32, 1/32t.
    pub const ROLL_RATES: [Timebase; 8] = [
        Timebase::Quarter,
        Timebase::QuarterTriplet,
        Timebase::Eighth,
        Timebase::EighthTriplet,
        Timebase::Sixteenth,
        Timebase::SixteenthTriplet,
        Timebase::ThirtySecond,
        Timebase::ThirtySecondTriplet,
    ];

    pub fn roll_rate_from_key(c: char) -> Option<Timebase> {
        c.to_digit(10)
            .and_then(|digit| digit.checked_sub(1))
            .and_then(|index| Self::ROLL_RATES.get(index as usize).copied())
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum SwingResolution {
    Sixteenth = 0,
    Eighth = 1,
    Quarter = 2,
    Half = 3,
}

impl SwingResolution {
    pub const COUNT: usize = 4;
    pub const ALL: [Self; Self::COUNT] = [Self::Sixteenth, Self::Eighth, Self::Quarter, Self::Half];
    pub const LABELS: [&'static str; Self::COUNT] = ["1/16", "1/8", "1/4", "1/2"];

    pub fn from_index(i: u32) -> Self {
        Self::ALL
            .get(i as usize)
            .copied()
            .unwrap_or(Self::Sixteenth)
    }

    pub fn label(&self) -> &'static str {
        Self::LABELS[*self as usize]
    }

    pub fn step_beats(&self) -> f64 {
        match self {
            Self::Sixteenth => 0.25,
            Self::Eighth => 0.5,
            Self::Quarter => 1.0,
            Self::Half => 2.0,
        }
    }

    pub fn next(self) -> Self {
        Self::from_index((self as u32 + 1) % Self::COUNT as u32)
    }

    pub fn prev(self) -> Self {
        let idx = self as u32;
        if idx == 0 {
            Self::from_index(Self::COUNT as u32 - 1)
        } else {
            Self::from_index(idx - 1)
        }
    }
}

pub const SYNC_RESOLUTIONS: [(f64, &str); 8] = [
    (0.0, "Off"),
    (0.25, "1/16"),
    (0.5, "1/8"),
    (1.0, "1/4"),
    (2.0, "1/2 bar"),
    (4.0, "1 bar"),
    (8.0, "2 bars"),
    (16.0, "4 bars"),
];
pub const SYNC_COUNT: usize = SYNC_RESOLUTIONS.len();

pub fn sync_beats(val: f32) -> f64 {
    let idx = val.round() as usize;
    if idx > 0 && idx < SYNC_COUNT {
        SYNC_RESOLUTIONS[idx].0
    } else {
        0.0
    }
}

pub fn ceil_to_grid(value: f64, grid: f64) -> f64 {
    let rem = value % grid;
    if rem > 1e-9 {
        value + (grid - rem)
    } else {
        value
    }
}

/// A pattern's real beat↔step geometry: the same per-step boundaries the
/// scheduler clock plays (per-step timebase plocks, sync-plock grid waits,
/// and the step-0-sync cycle padding), exposed as a continuous bijection
/// between fractional step positions `[0, num_steps)` and cycle beats
/// `[0, cycle_beats)`.
///
/// This is the `steps()` mapping of takes spec 7.1 — "the track's live
/// beat→step mapping, the same mapping the free-running clock uses" — used
/// for offset stamping so that anchored song playback reproduces free-run
/// phase exactly, including on patterns with timebase/sync plocks. It must
/// stay in lockstep with `scheduler::clock::precompute_boundaries` and the
/// runtime's `offset_beats` resolution: positions inside a sync wait (or the
/// end-of-cycle sync padding) map linearly across the whole inter-boundary
/// span, matching the runtime's span interpolation.
#[derive(Clone, Debug)]
pub struct PatternStepGeometry {
    num_steps: usize,
    /// The loop's first step (clip-edit-target §5.2): the steps before it
    /// take no time.
    loop_start: usize,
    /// The step after the loop's last one.
    loop_end: usize,
    /// `num_steps + 1` entries; `boundaries[s]` is where step `s` fires,
    /// `boundaries[num_steps]` the unpadded pattern end.
    boundaries: Vec<f64>,
    /// Pattern end padded to step 0's sync grid — the wrap modulus the
    /// scheduler clock uses.
    cycle_beats: f64,
}

impl PatternStepGeometry {
    const EPS: f64 = 1e-9;

    /// Build from per-step data: `step_info(s)` returns the step's timebase
    /// override and raw Sync param value.
    pub fn new(
        num_steps: usize,
        base_timebase: Timebase,
        step_info: impl FnMut(usize) -> (Option<Timebase>, f32),
    ) -> Self {
        Self::with_loop_window(num_steps, 0, 0, base_timebase, step_info)
    }

    /// As [`Self::new`] for a pattern looping `[loop_start, loop_end)` of
    /// its `num_steps` (clip-edit-target §5.2; `loop_end` 0 = the pattern's
    /// end): the steps outside the loop take no time, so positions before it
    /// collapse onto its start and positions after it onto its end.
    pub fn with_loop_window(
        num_steps: usize,
        loop_start: usize,
        loop_end: usize,
        base_timebase: Timebase,
        mut step_info: impl FnMut(usize) -> (Option<Timebase>, f32),
    ) -> Self {
        let ns = num_steps.max(1);
        let (loop_start, loop_end) = effective_loop_window(loop_start, loop_end, ns);
        let loop_len = loop_end - loop_start;
        let mut boundaries = vec![0.0_f64; ns + 1];
        let mut accum = 0.0_f64;
        let mut sync0 = 0.0_f64;
        for s in 0..loop_end {
            if s < loop_start {
                continue;
            }
            let (tb_override, sync_val) = step_info(s);
            let tb = tb_override.unwrap_or(base_timebase);
            let sync_b = sync_beats(sync_val);
            if s == loop_start {
                sync0 = sync_b;
            }
            if sync_b > Self::EPS {
                accum = ceil_to_grid(accum, sync_b);
            }
            boundaries[s] = accum;
            accum += tb.step_beats(loop_len);
        }
        let cycle_beats = if sync0 > Self::EPS {
            ceil_to_grid(accum, sync0).max(Self::EPS)
        } else {
            accum.max(Self::EPS)
        };
        // The steps after the loop sit at the (padded) cycle end, so the
        // loop's last step spans its padding and nothing maps past it.
        boundaries[ns] = accum;
        for boundary in &mut boundaries[loop_end..ns] {
            *boundary = cycle_beats;
        }
        Self {
            num_steps: ns,
            loop_start,
            loop_end,
            boundaries,
            cycle_beats,
        }
    }

    pub fn num_steps(&self) -> usize {
        self.num_steps
    }

    pub fn loop_start(&self) -> usize {
        self.loop_start
    }

    /// Steps in one loop pass.
    pub fn loop_len(&self) -> usize {
        self.loop_end - self.loop_start
    }

    pub fn cycle_beats(&self) -> f64 {
        self.cycle_beats
    }

    /// The beat span step `s`'s fractional index range `[s, s+1)` covers:
    /// up to the next step's boundary (including any sync wait), or to the
    /// padded cycle end for the last step.
    fn span(&self, s: usize) -> f64 {
        let end = if s + 1 < self.num_steps {
            self.boundaries[s + 1]
        } else {
            self.cycle_beats
        };
        (end - self.boundaries[s]).max(Self::EPS)
    }

    /// Cycle-beat position of a fractional step offset (wraps modulo the
    /// pattern length). Mirrors the runtime's `offset_beats` resolution.
    pub fn beats_at_steps(&self, offset_steps: f64) -> f64 {
        if self.num_steps == 0 {
            return 0.0;
        }
        let steps = offset_steps.rem_euclid(self.num_steps as f64);
        let step = (steps.floor() as usize).min(self.num_steps - 1);
        let frac = steps - step as f64;
        self.boundaries[step] + frac * self.span(step)
    }

    /// Fractional step position at a beat position (wraps modulo the padded
    /// cycle). Inverse of `beats_at_steps`.
    pub fn steps_at_beats(&self, beats: f64) -> f64 {
        let pos = beats.rem_euclid(self.cycle_beats);
        let idx = self.boundaries[..self.num_steps].partition_point(|b| *b <= pos);
        let step = idx.saturating_sub(1);
        let frac = ((pos - self.boundaries[step]) / self.span(step)).clamp(0.0, 1.0);
        (step as f64 + frac).min(self.num_steps as f64)
    }

    /// Advance a step offset by `delta_beats` of playback, wrapping at the
    /// cycle. The raw advance, no boundary collapse.
    pub fn advance(&self, offset_steps: f64, delta_beats: f64) -> f64 {
        self.steps_at_beats(self.beats_at_steps(offset_steps) + delta_beats)
    }

    /// `advance` with the stamping rule's boundary-epsilon collapse to 0, so
    /// an offset landing on a pattern boundary stamps an implicit zero.
    pub fn advanced_offset(&self, offset_steps: f64, delta_beats: f64) -> f64 {
        let advanced = self.advance(offset_steps, delta_beats);
        let ns = self.num_steps as f64;
        if advanced < 1e-9 || advanced > ns - 1e-9 {
            0.0
        } else {
            advanced
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum StepParam {
    Duration = 0,
    Velocity = 1,
    Speed = 2,
    AuxA = 3,
    AuxB = 4,
    Transpose = 5,
    Pan = 6,
    Chop = 7,
    Sync = 8,
    Delay = 9,
    /// Machinedrum RTRG: number of *repeats* after the initial hit.
    /// `RETRIG_INFINITE` (127) rolls until the next trig on the track.
    Retrig = 10,
    /// Machinedrum RTIM, stored musically: retrigs per beat. Continuous and
    /// log-sliderd so the top of the range sweeps into audio-rate pitch.
    RetrigRate = 11,
    /// Which pad variant of a drum-rack member the step plays
    /// (docs/rack-pad-variants-spec.md): 0 = the member's plain pad, 1.. =
    /// the variant pad with that id. A missing id plays the plain pad.
    Variant = 12,
}

/// Highest variant id a step can name (`StepParam::Variant`'s range).
pub const MAX_PAD_VARIANT: u32 = 255;

/// `Retrig` value that means "repeat until the next trig on this track".
pub const RETRIG_INFINITE: f32 = 127.0;

/// Above this rate the repeats are heard as pitch rather than rhythm, so the
/// number picker switches from unit steps to semitone-geometric steps.
pub const RETRIG_RATE_PITCH_THRESHOLD: f32 = 32.0;

/// One equal-tempered semitone, the geometric step used above the threshold.
pub const RETRIG_RATE_SEMITONE: f32 = 1.059_463_1;

/// Fraction of the lane slider's throw given to the rhythmic range
/// `1..RETRIG_RATE_PITCH_THRESHOLD`; the pitched range gets the remainder.
pub const RETRIG_RATE_SPLIT_POSITION: f32 = 0.7;

impl StepParam {
    pub const ALL: [StepParam; NUM_PARAMS] = [
        StepParam::Duration,
        StepParam::Velocity,
        StepParam::Speed,
        StepParam::AuxA,
        StepParam::AuxB,
        StepParam::Transpose,
        StepParam::Pan,
        StepParam::Chop,
        StepParam::Sync,
        StepParam::Delay,
        StepParam::Retrig,
        StepParam::RetrigRate,
        StepParam::Variant,
    ];

    pub const VISIBLE: [StepParam; 9] = [
        StepParam::Duration,
        StepParam::Velocity,
        StepParam::Delay,
        StepParam::AuxA,
        StepParam::Transpose,
        StepParam::Pan,
        StepParam::Sync,
        StepParam::Retrig,
        StepParam::RetrigRate,
    ];

    pub fn default_value(self) -> f32 {
        match self {
            StepParam::Duration => 1.0,
            StepParam::Velocity => 1.0,
            StepParam::Speed => 1.0,
            StepParam::AuxA => 0.0,
            StepParam::AuxB => 0.0,
            StepParam::Transpose => 0.0,
            StepParam::Pan => 0.0,
            StepParam::Chop => 1.0,
            StepParam::Sync => 0.0,
            StepParam::Delay => 0.0,
            StepParam::Retrig => 0.0,
            StepParam::RetrigRate => 4.0,
            StepParam::Variant => 0.0,
        }
    }

    pub fn min(self) -> f32 {
        match self {
            StepParam::Duration => 0.0,
            StepParam::Velocity => 0.0,
            StepParam::Speed => 0.5,
            StepParam::AuxA => 0.0,
            StepParam::AuxB => 0.0,
            StepParam::Transpose => -48.0,
            StepParam::Pan => -1.0,
            StepParam::Chop => 1.0,
            StepParam::Sync => 0.0,
            StepParam::Delay => 0.0,
            StepParam::Retrig => 0.0,
            StepParam::RetrigRate => 1.0,
            StepParam::Variant => 0.0,
        }
    }

    pub fn max(self) -> f32 {
        match self {
            StepParam::Duration => 32.0,
            StepParam::Velocity => 1.0,
            StepParam::Speed => 2.0,
            StepParam::AuxA => 16.0,
            StepParam::AuxB => 1.0,
            StepParam::Transpose => 48.0,
            StepParam::Pan => 1.0,
            StepParam::Chop => 8.0,
            StepParam::Sync => (SYNC_COUNT - 1) as f32,
            StepParam::Delay => 1.0,
            StepParam::Retrig => RETRIG_INFINITE,
            StepParam::RetrigRate => 1024.0,
            StepParam::Variant => MAX_PAD_VARIANT as f32,
        }
    }

    pub fn increment(self) -> f32 {
        match self {
            StepParam::Duration => 0.05,
            StepParam::Velocity => 0.05,
            StepParam::Speed => 0.05,
            StepParam::AuxA => 1.0,
            StepParam::AuxB => 0.05,
            StepParam::Transpose => 1.0,
            StepParam::Pan => 0.05,
            StepParam::Chop => 1.0,
            StepParam::Sync => 1.0,
            StepParam::Delay => 0.05,
            StepParam::Retrig => 1.0,
            // Below the pitch threshold the picker walks whole retrigs/beat;
            // above it `increment_at` takes over with semitone steps.
            StepParam::RetrigRate => 1.0,
            StepParam::Variant => 1.0,
        }
    }

    /// The increment to use when nudging away from `value`. Only `RetrigRate`
    /// differs from the flat [`Self::increment`]: above
    /// [`RETRIG_RATE_PITCH_THRESHOLD`] it steps geometrically by one semitone
    /// so a drag sweeps pitch evenly instead of crawling.
    pub fn increment_at(self, value: f32) -> f32 {
        match self {
            StepParam::RetrigRate if value >= RETRIG_RATE_PITCH_THRESHOLD => {
                (value * (RETRIG_RATE_SEMITONE - 1.0)).max(1.0)
            }
            _ => self.increment(),
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            StepParam::Duration => "Duration",
            StepParam::Velocity => "Velocity",
            StepParam::Speed => "Speed",
            StepParam::AuxA => "Aux A",
            StepParam::AuxB => "Aux B",
            StepParam::Transpose => "Transpose",
            StepParam::Pan => "Pan",
            StepParam::Chop => "Chop",
            StepParam::Sync => "Sync",
            StepParam::Delay => "Delay",
            StepParam::Retrig => "Retrig",
            StepParam::RetrigRate => "Rate",
            StepParam::Variant => "Variant",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            StepParam::Duration => "dur",
            StepParam::Velocity => "vel",
            StepParam::Speed => "spd",
            StepParam::AuxA => "axA",
            StepParam::AuxB => "axB",
            StepParam::Transpose => "trn",
            StepParam::Pan => "pan",
            StepParam::Chop => "chp",
            StepParam::Sync => "syn",
            StepParam::Delay => "dly",
            StepParam::Retrig => "rtrg",
            StepParam::RetrigRate => "rate",
            StepParam::Variant => "var",
        }
    }

    pub fn normalize(self, val: f32) -> f32 {
        match self {
            StepParam::Duration => {
                let val = val.clamp(self.slider_min(), self.slider_max());
                return if val <= 2.0 {
                    val / 4.0
                } else {
                    0.5 + 0.5 * ((val - 2.0) / 30.0).powf(0.25)
                };
            }
            StepParam::Retrig => {
                // Cube curve (same as the picker's `:taper "cube"`): half the
                // lane covers 0..16 repeats, the top still reaches 127 = inf.
                // Dual-maintained with `retrig-slider-position` in
                // content/ui/step-grid-interactions.lisp.
                let val = val.clamp(self.slider_min(), self.slider_max());
                return (val / self.slider_max()).cbrt().clamp(0.0, 1.0);
            }
            StepParam::RetrigRate => {
                // Two-segment log curve: the rhythmic range 1..32 takes the
                // bottom `RETRIG_RATE_SPLIT_POSITION` of the throw so rolls
                // are easy to dial in; the pitched range 32..1024 takes the
                // rest. Dual-maintained with `retrig-rate-slider-position`
                // in content/ui/step-grid-interactions.lisp.
                let val = val.clamp(self.slider_min(), self.slider_max());
                let split = RETRIG_RATE_PITCH_THRESHOLD;
                let split_pos = RETRIG_RATE_SPLIT_POSITION;
                return if val <= split {
                    split_pos * (val.ln() / split.ln())
                } else {
                    split_pos
                        + (1.0 - split_pos)
                            * ((val / split).ln() / (self.slider_max() / split).ln())
                }
                .clamp(0.0, 1.0);
            }
            _ => {}
        }
        let min = self.slider_min();
        let max = self.slider_max();
        if (max - min).abs() < f32::EPSILON {
            return 0.0;
        }
        ((val - min) / (max - min)).clamp(0.0, 1.0)
    }

    pub fn denormalize_slider(self, normalized: f32) -> f32 {
        let normalized = normalized.clamp(0.0, 1.0);
        match self {
            StepParam::Duration => {
                return if normalized <= 0.5 {
                    normalized * 4.0
                } else {
                    2.0 + 30.0 * ((normalized - 0.5) * 2.0).powf(4.0)
                };
            }
            StepParam::Retrig => {
                return (self.slider_max() * normalized * normalized * normalized)
                    .clamp(self.slider_min(), self.slider_max());
            }
            StepParam::RetrigRate => {
                let split = RETRIG_RATE_PITCH_THRESHOLD;
                let split_pos = RETRIG_RATE_SPLIT_POSITION;
                return if normalized <= split_pos {
                    split.powf(normalized / split_pos)
                } else {
                    split
                        * (self.slider_max() / split)
                            .powf((normalized - split_pos) / (1.0 - split_pos))
                }
                .clamp(self.slider_min(), self.slider_max());
            }
            _ => {}
        }
        self.slider_min() + normalized * (self.slider_max() - self.slider_min())
    }

    pub fn slider_min(self) -> f32 {
        self.min()
    }

    pub fn slider_max(self) -> f32 {
        match self {
            StepParam::Duration => 32.0,
            _ => self.max(),
        }
    }

    pub fn format_value(self, val: f32) -> String {
        match self {
            StepParam::Transpose => format!("{:+.0}", val),
            StepParam::Pan => format!("{:+.2}", val),
            StepParam::Chop => format!("{:.0}", val),
            StepParam::Sync => {
                let idx = val.round() as usize;
                if idx < SYNC_COUNT {
                    SYNC_RESOLUTIONS[idx].1.to_string()
                } else {
                    "Off".to_string()
                }
            }
            StepParam::Delay => format!("{:.2}", val),
            StepParam::Retrig => {
                if val >= RETRIG_INFINITE {
                    "inf".to_string()
                } else {
                    format!("{:.0}", val)
                }
            }
            StepParam::RetrigRate => format_retrig_rate(val),
            StepParam::Variant => {
                let id = val.round().max(0.0) as u32;
                if id == 0 {
                    "plain".to_string()
                } else {
                    format!("v{id}")
                }
            }
            _ => format!("{:.2}", val),
        }
    }

    pub fn index(self) -> usize {
        self as usize
    }

    pub fn next(self) -> StepParam {
        let idx = (self.index() + 1) % NUM_PARAMS;
        StepParam::ALL[idx]
    }

    pub fn prev(self) -> StepParam {
        let idx = if self.index() == 0 {
            NUM_PARAMS - 1
        } else {
            self.index() - 1
        };
        StepParam::ALL[idx]
    }

    pub fn hotkey(self) -> char {
        match self {
            StepParam::Duration => 'd',
            StepParam::Velocity => 'v',
            StepParam::Speed => 's',
            StepParam::AuxA => 'a',
            StepParam::AuxB => 'b',
            StepParam::Transpose => 't',
            StepParam::Pan => 'p',
            StepParam::Chop => 'c',
            StepParam::Sync => 'y',
            StepParam::Delay => 'l',
            StepParam::Retrig => 'r',
            StepParam::RetrigRate => 'e',
            StepParam::Variant => 'i',
        }
    }

    pub fn from_hotkey(c: char) -> Option<StepParam> {
        match c {
            'd' => Some(StepParam::Duration),
            'v' => Some(StepParam::Velocity),
            's' => Some(StepParam::Speed),
            'l' => Some(StepParam::Delay),
            'a' => Some(StepParam::AuxA),
            't' => Some(StepParam::Transpose),
            'p' => Some(StepParam::Pan),
            'y' => Some(StepParam::Sync),
            'r' => Some(StepParam::Retrig),
            'e' => Some(StepParam::RetrigRate),
            'i' => Some(StepParam::Variant),
            _ => None,
        }
    }

    pub fn tab_parts(self) -> (&'static str, &'static str, &'static str) {
        match self {
            StepParam::Duration => ("", "d", "ur"),
            StepParam::Velocity => ("", "v", "el"),
            StepParam::Speed => ("", "s", "pd"),
            StepParam::AuxA => ("", "a", "xA"),
            StepParam::AuxB => ("ax", "B", ""),
            StepParam::Transpose => ("", "t", "rn"),
            StepParam::Pan => ("", "p", "an"),
            StepParam::Chop => ("", "c", "hp"),
            StepParam::Sync => ("s", "y", "n"),
            StepParam::Delay => ("d", "l", "y"),
            StepParam::Retrig => ("", "r", "trg"),
            StepParam::RetrigRate => ("ra", "t", "e"),
            StepParam::Variant => ("var", "i", "ant"),
        }
    }
}

/// Retrig interval in Hz for a rate in retrigs/beat at `bpm`.
pub fn retrig_rate_hz(rate: f32, bpm: f32) -> f32 {
    rate * bpm / 60.0
}

/// Musical detents on the rhythmic half of the `RetrigRate` range. Rates that
/// land on one of these render with the familiar note name appended.
const RETRIG_RATE_DETENTS: [(f32, &str); 6] = [
    (2.0, "8th"),
    (3.0, "8T"),
    (4.0, "16th"),
    (6.0, "16T"),
    (8.0, "32nd"),
    (12.0, "32T"),
];

/// Render a `RetrigRate` without a tempo in hand: retrigs per beat, with the
/// note name at exact rhythmic detents. Callers that know the BPM and want the
/// pitched reading above [`RETRIG_RATE_PITCH_THRESHOLD`] use
/// [`retrig_rate_hz`] instead.
pub fn format_retrig_rate(rate: f32) -> String {
    for (detent, name) in RETRIG_RATE_DETENTS {
        if (rate - detent).abs() < 1e-3 {
            return format!("{detent:.0}/b {name}");
        }
    }
    if rate < 10.0 {
        format!("{rate:.1}/b")
    } else {
        format!("{rate:.0}/b")
    }
}

pub struct StepData {
    data: [AtomicU32; MAX_STEPS * NUM_PARAMS],
}

impl StepData {
    pub fn new() -> Self {
        let data: [AtomicU32; MAX_STEPS * NUM_PARAMS] = std::array::from_fn(|i| {
            let param_idx = i % NUM_PARAMS;
            let param = StepParam::ALL[param_idx];
            AtomicU32::new(param.default_value().to_bits())
        });
        Self { data }
    }

    pub fn get(&self, step: usize, param: StepParam) -> f32 {
        assert!(step < MAX_STEPS);
        let idx = step * NUM_PARAMS + param.index();
        f32::from_bits(self.data[idx].load(Ordering::Relaxed))
    }

    pub fn set(&self, step: usize, param: StepParam, val: f32) {
        assert!(step < MAX_STEPS);
        let clamped = val.clamp(param.min(), param.max());
        let idx = step * NUM_PARAMS + param.index();
        self.data[idx].store(clamped.to_bits(), Ordering::Relaxed);
    }

    /// Bulk read of every step's params in one flat pass (avoids the
    /// per-element call overhead of `get` in hot snapshot paths).
    pub fn load_rows(&self) -> Vec<[f32; NUM_PARAMS]> {
        let mut rows = Vec::with_capacity(MAX_STEPS);
        for step in 0..MAX_STEPS {
            let base = step * NUM_PARAMS;
            let mut params = [0.0f32; NUM_PARAMS];
            for (offset, slot) in params.iter_mut().enumerate() {
                *slot = f32::from_bits(self.data[base + offset].load(Ordering::Relaxed));
            }
            rows.push(params);
        }
        rows
    }

    /// Bulk write of step params with the same clamping as `set`. Missing
    /// rows are filled with parameter defaults.
    pub fn store_rows_clamped(&self, rows: &[[f32; NUM_PARAMS]]) {
        for step in 0..MAX_STEPS {
            let base = step * NUM_PARAMS;
            match rows.get(step) {
                Some(params) => {
                    for (offset, param) in StepParam::ALL.iter().enumerate() {
                        let clamped = params[offset].clamp(param.min(), param.max());
                        self.data[base + offset].store(clamped.to_bits(), Ordering::Relaxed);
                    }
                }
                None => {
                    for (offset, param) in StepParam::ALL.iter().enumerate() {
                        self.data[base + offset]
                            .store(param.default_value().to_bits(), Ordering::Relaxed);
                    }
                }
            }
        }
    }
}

pub struct TrackPattern {
    bits: [AtomicU64; TRACK_PATTERN_WORDS],
}

impl TrackPattern {
    pub fn new() -> Self {
        Self {
            bits: std::array::from_fn(|_| AtomicU64::new(0)),
        }
    }

    pub fn toggle_step(&self, step: usize) {
        assert!(step < MAX_STEPS);
        let word = step / 64;
        let bit = step % 64;
        self.bits[word].fetch_xor(1u64 << bit, Ordering::Relaxed);
    }

    pub fn is_active(&self, step: usize) -> bool {
        assert!(step < MAX_STEPS);
        let word = step / 64;
        let bit = step % 64;
        (self.bits[word].load(Ordering::Relaxed) >> bit) & 1 == 1
    }

    pub fn load_bits(&self) -> [u64; TRACK_PATTERN_WORDS] {
        std::array::from_fn(|idx| self.bits[idx].load(Ordering::Relaxed))
    }

    pub fn store_bits(&self, bits: [u64; TRACK_PATTERN_WORDS]) {
        for (idx, word) in bits.into_iter().enumerate() {
            self.bits[idx].store(word, Ordering::Relaxed);
        }
    }

    pub fn clear_step(&self, step: usize) {
        assert!(step < MAX_STEPS);
        let word = step / 64;
        let bit = step % 64;
        self.bits[word].fetch_and(!(1u64 << bit), Ordering::Relaxed);
    }

    pub fn set_step_active(&self, step: usize, active: bool) {
        assert!(step < MAX_STEPS);
        let word = step / 64;
        let bit = step % 64;
        if active {
            self.bits[word].fetch_or(1u64 << bit, Ordering::Relaxed);
        } else {
            self.bits[word].fetch_and(!(1u64 << bit), Ordering::Relaxed);
        }
    }
}

/// Whether overlapping mono notes restart the instrument's envelopes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
#[repr(u32)]
pub enum MonoTrigger {
    #[default]
    Retrig = 0,
    Legato = 1,
}

impl MonoTrigger {
    pub fn from_index(index: u32) -> Self {
        match index {
            1 => Self::Legato,
            _ => Self::Retrig,
        }
    }
}

/// Which pitches retain voices when more keys are held than can sound.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
#[repr(u32)]
pub enum VoicePriority {
    #[default]
    Last = 0,
    High = 1,
    Low = 2,
}

impl VoicePriority {
    pub fn from_index(index: u32) -> Self {
        match index { 1 => Self::High, 2 => Self::Low, _ => Self::Last }
    }

    pub fn prefers(self, candidate: f32, current: f32) -> bool {
        match self { Self::Last => true, Self::High => candidate >= current, Self::Low => candidate <= current }
    }
}

/// What one of a track's ext mod inputs does besides modulating
/// (docs/mod-input-roles-spec.md). Every role still feeds the voice
/// modulators; the others additionally sequence the track.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
#[repr(u32)]
pub enum ModInputRole {
    #[default]
    Modulator = 0,
    /// A rising edge fires a note.
    Trigger = 1,
    /// Sampled at each trigger: the note's velocity.
    Velocity = 2,
    /// Sampled at each trigger: the note's length.
    Duration = 3,
    /// Sampled at each trigger: the note's transpose.
    Note = 4,
}

impl ModInputRole {
    pub const ALL: [Self; 5] =
        [Self::Modulator, Self::Trigger, Self::Velocity, Self::Duration, Self::Note];

    pub fn from_index(index: u32) -> Self {
        Self::ALL.get(index as usize).copied().unwrap_or_default()
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Modulator => "modulator",
            Self::Trigger => "trigger",
            Self::Velocity => "velocity",
            Self::Duration => "duration",
            Self::Note => "note",
        }
    }
}

/// Whether a track with a `trigger` mod input still sounds its own steps, or
/// only uses them to set what the cable triggers play.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
#[repr(u32)]
pub enum ModSteps {
    #[default]
    Play = 0,
    Latch = 1,
}

impl ModSteps {
    pub fn from_index(index: u32) -> Self {
        match index {
            1 => Self::Latch,
            _ => Self::Play,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Play => "play",
            Self::Latch => "latch",
        }
    }
}

/// A track's mod input roles plus its steps mode. Packs into one `u32`
/// (4 bits per role, then the steps bit) so the audio thread reads it with
/// a single atomic load.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct ModInputRoles {
    pub roles: [ModInputRole; EXT_MOD_INPUT_COUNT],
    pub steps: ModSteps,
}

impl ModInputRoles {
    const STEPS_SHIFT: u32 = 4 * EXT_MOD_INPUT_COUNT as u32;

    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    pub fn pack(self) -> u32 {
        let roles = self
            .roles
            .iter()
            .enumerate()
            .fold(0u32, |bits, (input, role)| bits | ((*role as u32) << (4 * input)));
        roles | ((self.steps as u32) << Self::STEPS_SHIFT)
    }

    pub fn unpack(bits: u32) -> Self {
        Self {
            roles: std::array::from_fn(|input| ModInputRole::from_index((bits >> (4 * input)) & 0xF)),
            steps: ModSteps::from_index((bits >> Self::STEPS_SHIFT) & 1),
        }
    }

    /// Whether any input fires notes: only then do the other roles, the
    /// steps mode and the latch mean anything.
    pub fn has_trigger(&self) -> bool {
        self.roles.contains(&ModInputRole::Trigger)
    }

    /// The first input carrying `role`, if any.
    pub fn input_for(&self, role: ModInputRole) -> Option<usize> {
        self.roles.iter().position(|candidate| *candidate == role)
    }
}

/// Longest sampler/track amp attack, in ms. Shared by the sampler descriptor,
/// `seq-set-track-param :attack`, and `TrackParams::set_attack_ms`.
pub const TRACK_ATTACK_MAX_MS: f32 = 5000.0;

pub struct TrackParams {
    pub gate: AtomicBool,
    pub attack_ms: AtomicU32,
    pub release_ms: AtomicU32,
    pub swing: AtomicU32,
    pub swing_resolution: AtomicU32,
    /// The pattern's loop END (its extent in steps): playback wraps here.
    pub num_steps: AtomicU32,
    /// The pattern's loop START (docs/clip-edit-target-spec.md §5.2): the
    /// loop plays steps `[loop_start, num_steps)`; the steps before it keep
    /// their content and take no time. 0 — every pattern until a loop
    /// Position is set — is the whole pattern.
    pub loop_start: AtomicU32,
    /// The pattern's loop END: the loop plays `[loop_start, loop_end)`.
    /// 0 follows the pattern's length (`num_steps`); a stored end past the
    /// length plays to the length. The loop is separate from the length: the
    /// length is what the pattern holds (steps past it are hidden), the loop
    /// is what plays of it.
    pub loop_end: AtomicU32,
    pub volume: AtomicU32,
    pub pan: AtomicU32,
    /// The pan automation holds the track at; NaN while none does.
    pub automated_pan: AtomicU32,
    pub mute: AtomicBool,
    pub solo: AtomicBool,
    pub send: AtomicU32,
    pub output: Mutex<TrackOutput>,
    pub sends: Mutex<Vec<TrackSendSnapshot>>,
    /// Grow-only ownership for live send baseline cells. Entries remain here
    /// after a send is removed so queued events never perform the last `Arc`
    /// drop on the audio thread; re-adding the destination reuses its cell.
    send_baselines: Mutex<HashMap<BusId, Arc<TrackSendBaseline>>>,
    pub polyphonic: AtomicBool,
    pub max_polyphony: AtomicU32,
    pub timebase: AtomicU32,
    pub accumulator_idx: AtomicU32,
    pub script_accumulator_name: Mutex<Option<String>>,
    pub midi_fx_chain: Mutex<Vec<String>>,
    pub midi_fx_position: AtomicU32,
    pub accum_limit: AtomicU32,
    pub accum_mode: AtomicU32,
    pub fts_scale: AtomicU32,
    /// Microtonal edits on top of `fts_scale`. UI-thread only: the audio
    /// thread reads the copy in the published snapshot.
    pub tuning: Mutex<crate::scale::TrackTuning>,
    pub mono_trigger: AtomicU32,
    pub voice_priority: AtomicU32,
    pub mute_group: AtomicU32,
    pub global_transpose: AtomicBool,
    /// `ModInputRoles::pack` bits (docs/mod-input-roles-spec.md).
    pub mod_roles: AtomicU32,
}

impl TrackParams {
    pub fn new() -> Self {
        Self {
            gate: AtomicBool::new(true),
            attack_ms: AtomicU32::new(0.0_f32.to_bits()),
            release_ms: AtomicU32::new(0.0_f32.to_bits()),
            swing: AtomicU32::new(50.0_f32.to_bits()),
            swing_resolution: AtomicU32::new(SwingResolution::Sixteenth as u32),
            num_steps: AtomicU32::new(STEPS_PER_PAGE as u32),
            loop_start: AtomicU32::new(0),
            loop_end: AtomicU32::new(0),
            volume: AtomicU32::new(crate::mixer_volume::default_fader().to_bits()),
            pan: AtomicU32::new(0.0_f32.to_bits()),
            automated_pan: AtomicU32::new(f32::NAN.to_bits()),
            mute: AtomicBool::new(false),
            solo: AtomicBool::new(false),
            send: AtomicU32::new(0.0_f32.to_bits()),
            output: Mutex::new(TrackOutput::Mix),
            sends: Mutex::new(Vec::new()),
            send_baselines: Mutex::new(HashMap::new()),
            polyphonic: AtomicBool::new(true),
            max_polyphony: AtomicU32::new(6),
            timebase: AtomicU32::new(Timebase::Sixteenth as u32),
            accumulator_idx: AtomicU32::new(0),
            script_accumulator_name: Mutex::new(None),
            midi_fx_chain: Mutex::new(Vec::new()),
            midi_fx_position: AtomicU32::new(MidiFxPosition::PostAccumulator as u32),
            accum_limit: AtomicU32::new(48.0_f32.to_bits()),
            accum_mode: AtomicU32::new(0),
            fts_scale: AtomicU32::new(0),
            tuning: Mutex::new(crate::scale::TrackTuning::DEFAULT),
            mono_trigger: AtomicU32::new(MonoTrigger::Retrig as u32),
            voice_priority: AtomicU32::new(VoicePriority::Last as u32),
            mute_group: AtomicU32::new(0),
            global_transpose: AtomicBool::new(true),
            mod_roles: AtomicU32::new(0),
        }
    }

    pub fn get_attack_ms(&self) -> f32 {
        f32::from_bits(self.attack_ms.load(Ordering::Relaxed))
    }
    pub fn set_attack_ms(&self, val: f32) {
        self.attack_ms
            .store(val.clamp(0.0, TRACK_ATTACK_MAX_MS).to_bits(), Ordering::Relaxed);
    }
    pub fn get_release_ms(&self) -> f32 {
        f32::from_bits(self.release_ms.load(Ordering::Relaxed))
    }
    pub fn set_release_ms(&self, val: f32) {
        self.release_ms
            .store(val.clamp(0.0, 2000.0).to_bits(), Ordering::Relaxed);
    }
    pub fn get_swing(&self) -> f32 {
        f32::from_bits(self.swing.load(Ordering::Relaxed))
    }
    pub fn set_swing(&self, val: f32) {
        self.swing
            .store(val.clamp(50.0, 75.0).to_bits(), Ordering::Relaxed);
    }
    pub fn get_swing_resolution(&self) -> SwingResolution {
        SwingResolution::from_index(self.swing_resolution.load(Ordering::Relaxed))
    }
    pub fn set_swing_resolution(&self, resolution: SwingResolution) {
        self.swing_resolution
            .store(resolution as u32, Ordering::Relaxed);
    }
    pub fn next_swing_resolution(&self) {
        self.set_swing_resolution(self.get_swing_resolution().next());
    }
    pub fn prev_swing_resolution(&self) {
        self.set_swing_resolution(self.get_swing_resolution().prev());
    }
    pub fn is_gate_on(&self) -> bool {
        self.gate.load(Ordering::Relaxed)
    }
    pub fn toggle_gate(&self) {
        self.gate.fetch_xor(true, Ordering::Relaxed);
    }
    pub fn get_num_steps(&self) -> usize {
        self.num_steps.load(Ordering::Relaxed) as usize
    }
    pub fn set_num_steps(&self, val: usize) {
        self.num_steps
            .store(val.clamp(1, MAX_STEPS) as u32, Ordering::Relaxed);
    }
    pub fn get_loop_start(&self) -> usize {
        self.loop_start.load(Ordering::Relaxed) as usize
    }
    pub fn set_loop_start(&self, val: usize) {
        self.loop_start
            .store(val.min(MAX_STEPS - 1) as u32, Ordering::Relaxed);
    }
    pub fn get_loop_end(&self) -> usize {
        self.loop_end.load(Ordering::Relaxed) as usize
    }
    pub fn set_loop_end(&self, val: usize) {
        self.loop_end.store(val.min(MAX_STEPS) as u32, Ordering::Relaxed);
    }
    pub fn get_volume(&self) -> f32 {
        f32::from_bits(self.volume.load(Ordering::Relaxed))
    }
    pub fn set_volume(&self, val: f32) {
        self.volume
            .store(val.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
    }
    pub fn get_pan(&self) -> f32 {
        f32::from_bits(self.pan.load(Ordering::Relaxed))
    }
    pub fn set_pan(&self, val: f32) {
        self.pan
            .store(val.clamp(-1.0, 1.0).to_bits(), Ordering::Relaxed);
    }
    /// Where the track plays: its automation's pan, else its own.
    pub fn heard_pan(&self) -> f32 {
        let automated = f32::from_bits(self.automated_pan.load(Ordering::Relaxed));
        if automated.is_nan() { self.get_pan() } else { automated }
    }
    pub fn set_automated_pan(&self, val: Option<f32>) {
        self.automated_pan.store(val.unwrap_or(f32::NAN).to_bits(), Ordering::Relaxed);
    }
    pub fn is_muted(&self) -> bool {
        self.mute.load(Ordering::Relaxed)
    }
    pub fn set_mute(&self, val: bool) {
        self.mute.store(val, Ordering::Relaxed);
    }
    pub fn toggle_mute(&self) -> bool {
        self.mute.fetch_xor(true, Ordering::Relaxed) ^ true
    }
    pub fn is_solo(&self) -> bool {
        self.solo.load(Ordering::Relaxed)
    }
    pub fn set_solo(&self, val: bool) {
        self.solo.store(val, Ordering::Relaxed);
    }
    pub fn toggle_solo(&self) -> bool {
        self.solo.fetch_xor(true, Ordering::Relaxed) ^ true
    }
    pub fn get_send(&self) -> f32 {
        f32::from_bits(self.send.load(Ordering::Relaxed))
    }
    pub fn set_send(&self, val: f32) {
        self.send
            .store(val.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
    }
    pub fn output(&self) -> TrackOutput {
        self.output.lock().unwrap().clone()
    }
    pub fn set_output(&self, output: TrackOutput) {
        *self.output.lock().unwrap() = output;
    }
    pub fn sends(&self) -> Vec<TrackSendSnapshot> {
        self.sends.lock().unwrap().clone()
    }
    /// The send level to `destination`, without cloning the send list.
    pub fn send_amount(&self, destination: BusId) -> Option<f32> {
        self.sends
            .lock()
            .unwrap()
            .iter()
            .find(|send| send.destination == destination)
            .map(|send| send.amount)
    }
    pub fn set_sends(&self, sends: Vec<TrackSendSnapshot>) {
        let sends = sends
            .into_iter()
            .map(|mut send| {
                send.amount = send.amount.clamp(0.0, 1.0);
                send
            })
            .collect::<Vec<_>>();
        {
            let mut baselines = self.send_baselines.lock().unwrap();
            // Queued events and prepared song routes retain these cells even
            // when the new scene omits a send. Absence means silence, not the
            // last level written by an earlier scene.
            for (destination, baseline) in baselines.iter() {
                if !sends.iter().any(|send| send.destination == *destination) {
                    baseline.store(0.0);
                }
            }
            for send in &sends {
                baselines
                    .entry(send.destination)
                    .or_insert_with(|| Arc::new(TrackSendBaseline::new(send.amount)))
                    .store(send.amount);
            }
        }
        *self.sends.lock().unwrap() = sends;
    }

    pub fn send_baseline(&self, destination: BusId) -> Option<Arc<TrackSendBaseline>> {
        self.send_baselines
            .lock()
            .unwrap()
            .get(&destination)
            .cloned()
    }
    pub fn is_polyphonic(&self) -> bool {
        self.polyphonic.load(Ordering::Relaxed)
    }
    pub fn toggle_polyphonic(&self) {
        self.polyphonic.fetch_xor(true, Ordering::Relaxed);
    }
    pub fn get_max_polyphony(&self) -> usize {
        self.max_polyphony.load(Ordering::Relaxed) as usize
    }
    pub fn set_max_polyphony(&self, val: usize) {
        self.max_polyphony
            .store(val.clamp(1, MAX_VOICES) as u32, Ordering::Relaxed);
    }
    pub fn get_timebase(&self) -> Timebase {
        Timebase::from_index(self.timebase.load(Ordering::Relaxed))
    }
    pub fn set_timebase(&self, tb: Timebase) {
        self.timebase.store(tb as u32, Ordering::Relaxed);
    }
    pub fn next_timebase(&self) {
        let cur = self.timebase.load(Ordering::Relaxed);
        let next = (cur + 1) % Timebase::COUNT as u32;
        self.timebase.store(next, Ordering::Relaxed);
    }
    pub fn prev_timebase(&self) {
        let cur = self.timebase.load(Ordering::Relaxed);
        let next = if cur == 0 {
            Timebase::COUNT as u32 - 1
        } else {
            cur - 1
        };
        self.timebase.store(next, Ordering::Relaxed);
    }
    pub fn get_accumulator_idx(&self) -> usize {
        self.accumulator_idx.load(Ordering::Relaxed) as usize
    }
    pub fn set_accumulator_idx(&self, idx: usize) {
        self.accumulator_idx.store(idx as u32, Ordering::Relaxed);
    }
    pub fn script_accumulator_name(&self) -> Option<String> {
        self.script_accumulator_name.lock().unwrap().clone()
    }
    pub fn set_script_accumulator_name(&self, name: Option<String>) {
        *self.script_accumulator_name.lock().unwrap() = name;
    }
    pub fn midi_fx_chain(&self) -> Vec<String> {
        self.midi_fx_chain.lock().unwrap().clone()
    }
    pub fn set_midi_fx_chain(&self, chain: Vec<String>) {
        *self.midi_fx_chain.lock().unwrap() = chain;
    }
    pub fn get_midi_fx_position(&self) -> MidiFxPosition {
        MidiFxPosition::from_index(self.midi_fx_position.load(Ordering::Relaxed))
    }
    pub fn set_midi_fx_position(&self, position: MidiFxPosition) {
        self.midi_fx_position
            .store(position as u32, Ordering::Relaxed);
    }
    pub fn get_accum_limit(&self) -> f32 {
        f32::from_bits(self.accum_limit.load(Ordering::Relaxed))
    }
    pub fn set_accum_limit(&self, val: f32) {
        self.accum_limit
            .store(val.clamp(0.0, 127.0).to_bits(), Ordering::Relaxed);
    }
    pub fn get_accum_mode(&self) -> u32 {
        self.accum_mode.load(Ordering::Relaxed)
    }
    pub fn set_accum_mode(&self, mode: u32) {
        self.accum_mode.store(mode, Ordering::Relaxed);
    }
    pub fn get_voice_priority(&self) -> VoicePriority {
        VoicePriority::from_index(self.voice_priority.load(Ordering::Relaxed))
    }
    pub fn set_voice_priority(&self, priority: VoicePriority) {
        self.voice_priority.store(priority as u32, Ordering::Relaxed);
    }
    pub fn get_mono_trigger(&self) -> MonoTrigger {
        MonoTrigger::from_index(self.mono_trigger.load(Ordering::Relaxed))
    }
    pub fn set_mono_trigger(&self, mode: MonoTrigger) {
        self.mono_trigger.store(mode as u32, Ordering::Relaxed);
    }

    pub fn get_fts_scale(&self) -> usize {
        self.fts_scale.load(Ordering::Relaxed) as usize
    }
    pub fn set_fts_scale(&self, idx: usize) {
        self.fts_scale.store(idx as u32, Ordering::Relaxed);
    }
    pub fn tuning(&self) -> crate::scale::TrackTuning {
        self.tuning.lock().unwrap().clone()
    }
    pub fn set_tuning(&self, tuning: crate::scale::TrackTuning) {
        *self.tuning.lock().unwrap() = tuning;
    }
    pub fn get_mute_group(&self) -> u8 {
        self.mute_group.load(Ordering::Relaxed).min(8) as u8
    }
    pub fn set_mute_group(&self, group: u8) {
        self.mute_group
            .store(group.min(8) as u32, Ordering::Relaxed);
    }
    pub fn uses_global_transpose(&self) -> bool {
        self.global_transpose.load(Ordering::Relaxed)
    }
    pub fn set_global_transpose(&self, enabled: bool) {
        self.global_transpose.store(enabled, Ordering::Relaxed);
    }
    pub fn mod_roles(&self) -> ModInputRoles {
        ModInputRoles::unpack(self.mod_roles.load(Ordering::Relaxed))
    }
    pub fn set_mod_roles(&self, roles: ModInputRoles) {
        self.mod_roles.store(roles.pack(), Ordering::Relaxed);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MidiFxPosition {
    PreAccumulator = 0,
    PostAccumulator = 1,
}

impl MidiFxPosition {
    pub fn from_index(idx: u32) -> Self {
        match idx {
            0 => Self::PreAccumulator,
            _ => Self::PostAccumulator,
        }
    }
}

#[derive(Clone, Debug)]
pub struct TrackParamsSnapshot {
    pub gate: bool,
    pub attack_ms: f32,
    pub release_ms: f32,
    pub swing: f32,
    pub swing_resolution: SwingResolution,
    /// The pattern's length; see [`TrackParams::num_steps`].
    pub num_steps: usize,
    /// Loop start; see [`TrackParams::loop_start`].
    pub loop_start: usize,
    /// Loop end, 0 = the length; see [`TrackParams::loop_end`].
    pub loop_end: usize,
    pub volume: f32,
    pub pan: f32,
    pub mute: bool,
    pub send: f32,
    pub output: TrackOutput,
    pub sends: Vec<TrackSendSnapshot>,
    pub polyphonic: bool,
    pub max_polyphony: usize,
    pub timebase: Timebase,
    pub accumulator_idx: usize,
    pub script_accumulator_name: Option<String>,
    pub midi_fx_chain: Vec<String>,
    pub midi_fx_position: MidiFxPosition,
    pub accum_limit: f32,
    pub accum_mode: u32,
    pub fts_scale: usize,
    pub tuning: crate::scale::TrackTuning,
    pub mono_trigger: MonoTrigger,
    pub voice_priority: VoicePriority,
    pub mute_group: u8,
    pub global_transpose: bool,
    pub mod_roles: ModInputRoles,
}

/// The loop `[start, end)` a pattern of length `num_steps` plays: `loop_end`
/// 0 or past the length plays to the length, and a start that leaves no step
/// to play falls back to 0 (a `length!` override or a shrink below it).
pub fn effective_loop_window(loop_start: usize, loop_end: usize, num_steps: usize) -> (usize, usize) {
    let num_steps = num_steps.max(1);
    let end = if loop_end == 0 || loop_end > num_steps { num_steps } else { loop_end };
    let start = if loop_start < end { loop_start } else { 0 };
    (start, end)
}

impl TrackParamsSnapshot {
    /// The loop `[start, end)` this pattern plays.
    pub fn loop_window(&self) -> (usize, usize) {
        effective_loop_window(self.loop_start, self.loop_end, self.num_steps)
    }

    /// Steps in one loop pass.
    pub fn loop_len(&self) -> usize {
        let (start, end) = self.loop_window();
        end.saturating_sub(start).max(1)
    }

    /// Take the step-grid fields (`num_steps`, `timebase`, `swing`,
    /// `swing_resolution`) from `other`, keeping every sound/mixer field.
    /// They belong to the sequence, so a sound written through a different
    /// pattern (a bound take, the track's active sound) must not move them.
    pub fn keep_step_grid_of(&mut self, other: &TrackParamsSnapshot) {
        self.num_steps = other.num_steps;
        self.loop_start = other.loop_start;
        self.loop_end = other.loop_end;
        self.timebase = other.timebase.clone();
        self.swing = other.swing;
        self.swing_resolution = other.swing_resolution;
    }
}

impl Default for TrackParamsSnapshot {
    fn default() -> Self {
        Self {
            gate: true,
            attack_ms: 0.0,
            release_ms: 0.0,
            swing: 50.0,
            swing_resolution: SwingResolution::Sixteenth,
            num_steps: STEPS_PER_PAGE,
            loop_start: 0,
            loop_end: 0,
            volume: crate::mixer_volume::default_fader(),
            pan: 0.0,
            mute: false,
            send: 0.0,
            output: TrackOutput::Mix,
            sends: Vec::new(),
            polyphonic: false,
            max_polyphony: 6,
            timebase: Timebase::Sixteenth,
            accumulator_idx: 0,
            script_accumulator_name: None,
            midi_fx_chain: Vec::new(),
            midi_fx_position: MidiFxPosition::PostAccumulator,
            accum_limit: 48.0,
            accum_mode: 0,
            fts_scale: 0,
            tuning: crate::scale::TrackTuning::DEFAULT,
            mono_trigger: MonoTrigger::Retrig,
            voice_priority: VoicePriority::Last,
            mute_group: 0,
            global_transpose: true,
            mod_roles: ModInputRoles::default(),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct TrackSoundState {
    pub engine_id: Option<usize>,
    pub loaded_preset: Option<String>,
    pub dirty: bool,
}

/// A chord note's identity: stable while the note exists, carried through
/// its edits, moves, history and pattern copies (never written to a project:
/// a load allocates fresh ones). `0` is no id. Allocated process-wide by
/// [`new_note_id`], so ids never collide across tracks or sources.
pub type NoteId = u32;

static NEXT_NOTE_ID: AtomicU32 = AtomicU32::new(1);

/// A fresh note id (never `0`, never handed out before).
pub fn new_note_id() -> NoteId {
    loop {
        let id = NEXT_NOTE_ID.fetch_add(1, Ordering::Relaxed);
        if id != 0 {
            return id;
        }
    }
}

/// `id`, or a fresh one for `0`.
pub fn note_id_or_new(id: NoteId) -> NoteId {
    if id == 0 {
        new_note_id()
    } else {
        id
    }
}

pub struct ChordData {
    transposes: [AtomicU32; MAX_STEPS * MAX_VOICES],
    durations: [AtomicU32; MAX_STEPS * MAX_VOICES],
    delays: [AtomicU32; MAX_STEPS * MAX_VOICES],
    /// Each note's [`NoteId`] (the scheduler never reads it).
    ids: [AtomicU32; MAX_STEPS * MAX_VOICES],
    counts: [AtomicU32; MAX_STEPS],
}

impl ChordData {
    pub fn new() -> Self {
        Self {
            transposes: std::array::from_fn(|_| AtomicU32::new(0.0_f32.to_bits())),
            durations: std::array::from_fn(|_| AtomicU32::new(0.0_f32.to_bits())),
            delays: std::array::from_fn(|_| AtomicU32::new(0.0_f32.to_bits())),
            ids: std::array::from_fn(|_| AtomicU32::new(0)),
            counts: std::array::from_fn(|_| AtomicU32::new(0)),
        }
    }

    /// Note `n` of `step`'s [`NoteId`].
    pub fn get_id(&self, step: usize, n: usize) -> NoteId {
        self.ids[step * MAX_VOICES + n].load(Ordering::Relaxed)
    }

    pub fn count(&self, step: usize) -> usize {
        self.counts[step].load(Ordering::Relaxed) as usize
    }
    pub fn get(&self, step: usize, n: usize) -> f32 {
        f32::from_bits(self.transposes[step * MAX_VOICES + n].load(Ordering::Relaxed))
    }
    pub fn get_duration(&self, step: usize, n: usize) -> f32 {
        f32::from_bits(self.durations[step * MAX_VOICES + n].load(Ordering::Relaxed))
    }
    pub fn get_delay(&self, step: usize, n: usize) -> f32 {
        f32::from_bits(self.delays[step * MAX_VOICES + n].load(Ordering::Relaxed))
            .clamp(StepParam::Delay.min(), StepParam::Delay.max())
    }
    pub fn set_duration(&self, step: usize, n: usize, duration: f32) {
        if n < self.count(step).min(MAX_VOICES) {
            self.durations[step * MAX_VOICES + n]
                .store(duration.max(0.0).to_bits(), Ordering::Relaxed);
        }
    }
    pub fn set_delay(&self, step: usize, n: usize, delay: f32) {
        if n < self.count(step).min(MAX_VOICES) {
            self.delays[step * MAX_VOICES + n].store(
                delay
                    .clamp(StepParam::Delay.min(), StepParam::Delay.max())
                    .to_bits(),
                Ordering::Relaxed,
            );
        }
    }

    pub fn add_note(&self, step: usize, transpose: f32) -> bool {
        self.add_note_with_timing(step, transpose, 0.0, 0.0)
    }

    pub fn add_note_with_duration(&self, step: usize, transpose: f32, duration: f32) -> bool {
        self.add_note_with_timing(step, transpose, duration, 0.0)
    }

    /// A new note (a fresh id).
    pub fn add_note_with_timing(
        &self,
        step: usize,
        transpose: f32,
        duration: f32,
        delay: f32,
    ) -> bool {
        self.add_note_with_id(step, transpose, duration, delay, 0)
    }

    /// A note with its id `id` (`0`: a fresh one), as an edit, a move or a
    /// restore puts a note back.
    pub fn add_note_with_id(
        &self,
        step: usize,
        transpose: f32,
        duration: f32,
        delay: f32,
        id: NoteId,
    ) -> bool {
        let c = self.counts[step].load(Ordering::Relaxed) as usize;
        if c >= MAX_VOICES {
            return false;
        }
        self.transposes[step * MAX_VOICES + c].store(transpose.to_bits(), Ordering::Relaxed);
        self.durations[step * MAX_VOICES + c].store(duration.max(0.0).to_bits(), Ordering::Relaxed);
        self.delays[step * MAX_VOICES + c].store(
            delay
                .clamp(StepParam::Delay.min(), StepParam::Delay.max())
                .to_bits(),
            Ordering::Relaxed,
        );
        self.ids[step * MAX_VOICES + c].store(note_id_or_new(id), Ordering::Relaxed);
        self.counts[step].store((c + 1) as u32, Ordering::Relaxed);
        true
    }

    pub fn clear_step(&self, step: usize) {
        self.counts[step].store(0, Ordering::Relaxed);
    }

    /// Toggle a note: remove if present, add if absent. Returns true if added.
    pub fn toggle_note(&self, step: usize, transpose: f32) -> bool {
        let c = self.counts[step].load(Ordering::Relaxed) as usize;
        let bits = transpose.to_bits();
        for i in 0..c {
            if self.transposes[step * MAX_VOICES + i].load(Ordering::Relaxed) == bits {
                for j in i..(c - 1) {
                    let next = self.transposes[step * MAX_VOICES + j + 1].load(Ordering::Relaxed);
                    self.transposes[step * MAX_VOICES + j].store(next, Ordering::Relaxed);
                    let next_duration =
                        self.durations[step * MAX_VOICES + j + 1].load(Ordering::Relaxed);
                    self.durations[step * MAX_VOICES + j].store(next_duration, Ordering::Relaxed);
                    let next_delay = self.delays[step * MAX_VOICES + j + 1].load(Ordering::Relaxed);
                    self.delays[step * MAX_VOICES + j].store(next_delay, Ordering::Relaxed);
                    let next_id = self.ids[step * MAX_VOICES + j + 1].load(Ordering::Relaxed);
                    self.ids[step * MAX_VOICES + j].store(next_id, Ordering::Relaxed);
                }
                self.counts[step].store((c - 1) as u32, Ordering::Relaxed);
                return false;
            }
        }
        self.add_note(step, transpose)
    }

    pub fn copy_step(&self, src: usize, dst: usize) {
        let c = self.counts[src].load(Ordering::Relaxed);
        self.counts[dst].store(c, Ordering::Relaxed);
        for n in 0..(c as usize).min(MAX_VOICES) {
            let val = self.transposes[src * MAX_VOICES + n].load(Ordering::Relaxed);
            self.transposes[dst * MAX_VOICES + n].store(val, Ordering::Relaxed);
            let duration = self.durations[src * MAX_VOICES + n].load(Ordering::Relaxed);
            self.durations[dst * MAX_VOICES + n].store(duration, Ordering::Relaxed);
            let delay = self.delays[src * MAX_VOICES + n].load(Ordering::Relaxed);
            self.delays[dst * MAX_VOICES + n].store(delay, Ordering::Relaxed);
            // A copy is another note.
            self.ids[dst * MAX_VOICES + n].store(new_note_id(), Ordering::Relaxed);
        }
    }
}

#[derive(Clone, Debug)]
pub struct ChordSnapshot(Arc<ChordSnapshotData>);

impl std::ops::Deref for ChordSnapshot {
    type Target = ChordSnapshotData;
    fn deref(&self) -> &Self::Target { &self.0 }
}

impl std::ops::DerefMut for ChordSnapshot {
    fn deref_mut(&mut self) -> &mut Self::Target { Arc::make_mut(&mut self.0) }
}

/// Captured note lanes are shared by stored patterns, launch composition and
/// history. Editing a lane detaches the complete set, preserving note identity
/// and timing together in every previously captured pattern.
#[derive(Clone, Debug)]
pub struct ChordSnapshotData {
    pub steps: Vec<Vec<f32>>,
    pub durations: Vec<Vec<f32>>,
    pub delays: Vec<Vec<f32>>,
    /// Each note's [`NoteId`], beside `steps`; a missing or `0` entry is a
    /// note with no id yet (a reader treats it so; [`Self::restore`] gives
    /// it a fresh one). Not serialized.
    pub ids: Vec<Vec<NoteId>>,
}

impl ChordSnapshot {
    pub fn from_lanes(
        steps: Vec<Vec<f32>>,
        durations: Vec<Vec<f32>>,
        delays: Vec<Vec<f32>>,
        ids: Vec<Vec<NoteId>>,
    ) -> Self {
        Self(Arc::new(ChordSnapshotData { steps, durations, delays, ids }))
    }

    pub fn capture(cd: &ChordData) -> Self {
        let mut steps = Vec::with_capacity(MAX_STEPS);
        let mut durations = Vec::with_capacity(MAX_STEPS);
        let mut delays = Vec::with_capacity(MAX_STEPS);
        let mut ids = Vec::with_capacity(MAX_STEPS);
        for s in 0..MAX_STEPS {
            let c = cd.count(s);
            let mut notes = Vec::with_capacity(c);
            let mut note_durations = Vec::with_capacity(c);
            let mut note_delays = Vec::with_capacity(c);
            let mut note_ids = Vec::with_capacity(c);
            for n in 0..c {
                notes.push(cd.get(s, n));
                note_durations.push(cd.get_duration(s, n));
                note_delays.push(cd.get_delay(s, n));
                note_ids.push(cd.get_id(s, n));
            }
            steps.push(notes);
            durations.push(note_durations);
            delays.push(note_delays);
            ids.push(note_ids);
        }
        Self::from_lanes(steps, durations, delays, ids)
    }

    /// Step `step`'s note ids, beside its notes (`0`: none).
    pub fn step_ids(&self, step: usize) -> Vec<NoteId> {
        let count = self.steps.get(step).map_or(0, Vec::len);
        (0..count).map(|n| self.id(step, n)).collect()
    }

    /// Add a new note (a fresh id) to step `step`, keeping the id lane
    /// beside the notes.
    pub fn push_note(&mut self, step: usize, transpose: f32, duration: f32, delay: f32) {
        let mut ids = self.step_ids(step);
        self.steps[step].push(transpose);
        self.durations[step].push(duration);
        self.delays[step].push(delay);
        ids.push(new_note_id());
        self.set_step_ids(step, ids);
    }

    /// Set step `step`'s note ids (the lane grows to hold it).
    pub fn set_step_ids(&mut self, step: usize, ids: Vec<NoteId>) {
        if self.ids.len() <= step {
            self.ids.resize_with(step + 1, Vec::new);
        }
        self.ids[step] = ids;
    }

    /// Note `n` of `step`'s id (`0`: none). A step whose id lane is not
    /// beside its notes (a writer that pushed or cleared the notes alone)
    /// has none: an id is never read off another note.
    pub fn id(&self, step: usize, n: usize) -> NoteId {
        let notes = self.steps.get(step).map_or(0, Vec::len);
        (self.ids.get(step))
            .filter(|ids| ids.len() == notes)
            .and_then(|ids| ids.get(n))
            .copied()
            .unwrap_or(0)
    }

    /// Give every note a fresh id: a snapshot built from serialized notes
    /// (a project load) or copied to stand beside its original.
    pub fn with_fresh_ids(mut self) -> Self {
        self.ids = (self.steps.iter())
            .map(|notes| notes.iter().map(|_| new_note_id()).collect())
            .collect();
        self
    }

    pub fn restore(&self, cd: &ChordData) {
        for s in 0..MAX_STEPS {
            let notes = &self.steps[s];
            cd.counts[s].store(notes.len() as u32, Ordering::Relaxed);
            for (n, &t) in notes.iter().enumerate() {
                if n < MAX_VOICES {
                    cd.transposes[s * MAX_VOICES + n].store(t.to_bits(), Ordering::Relaxed);
                    let duration = self
                        .durations
                        .get(s)
                        .and_then(|durations| durations.get(n))
                        .copied()
                        .unwrap_or(0.0);
                    cd.durations[s * MAX_VOICES + n]
                        .store(duration.max(0.0).to_bits(), Ordering::Relaxed);
                    let delay = self
                        .delays
                        .get(s)
                        .and_then(|delays| delays.get(n))
                        .copied()
                        .unwrap_or(0.0)
                        .clamp(StepParam::Delay.min(), StepParam::Delay.max());
                    cd.delays[s * MAX_VOICES + n].store(delay.to_bits(), Ordering::Relaxed);
                    cd.ids[s * MAX_VOICES + n]
                        .store(note_id_or_new(self.id(s, n)), Ordering::Relaxed);
                }
            }
        }
    }

    pub fn new_default() -> Self {
        static EMPTY: std::sync::OnceLock<ChordSnapshot> = std::sync::OnceLock::new();
        EMPTY.get_or_init(|| Self::from_lanes(
            vec![Vec::new(); MAX_STEPS],
            vec![Vec::new(); MAX_STEPS],
            vec![Vec::new(); MAX_STEPS],
            vec![Vec::new(); MAX_STEPS],
        )).clone()
    }
}

/// A physical or named owner of a momentary sequence roll. Independent
/// sources may overlap; only the last release ends the roll.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SequenceRollSource {
    Named(String),
    MidiNote { port: usize, channel: u8, note: u8 },
}

/// Ownership and commands share a lock so source transitions reach the
/// scheduler in order. This state is never accessed by the audio callback.
#[derive(Default)]
pub(crate) struct RollInputState {
    pub held: Vec<SequenceRollSource>,
    pub commands: Vec<RollCommand>,
}

/// Control-thread → scheduler roll commands (docs/rolling-core-spec.md 3).
/// The `TransportState` roll atomics answer "what is the state right now";
/// this channel answers "when did it change" so the scheduler can act on
/// note-offs and rate switches in order.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum RollCommand {
    /// `variant`: the drum-rack pad variant a pad key rolls
    /// (docs/rack-pad-variants-spec.md); `None` for a chromatic key, whose
    /// recorded steps keep their variant.
    NoteOn {
        track: usize,
        transpose: f32,
        variant: Option<u32>,
    },
    NoteOff {
        track: usize,
        transpose: f32,
        variant: Option<u32>,
    },
    SetRate {
        rate: Timebase,
    },
    SequenceRoll {
        on: bool,
    },
    /// Roll mode toggled off, transport stop, panic: clear all held rolls.
    ClearAll,
}

/// Scheduler → control-thread feedback for one audible rolled hit
/// (docs/rolling-core-spec.md 6). The scheduler knows the exact beat of every
/// hit it emits — no wall-clock latency compensation is involved — and derives
/// the track-local step/delay from the same boundary geometry that scheduled
/// it, so the recording is the roll, exactly as heard (F5).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RollHitRecorded {
    pub track: usize,
    /// Track-local step index the hit landed on.
    pub step: usize,
    /// Sub-step delay in step units (0..1): roll grids finer than the track
    /// timebase, and triplet offsets, land here instead of being rounded.
    pub delay: f32,
    /// The rolled key's pass-through pitch, or the latched print transpose
    /// while step-param printing is armed (recorded, not played).
    pub transpose: f32,
    pub velocity: f32,
    /// Note length in track-step units (one roll-grid note, converted), or
    /// the latched print Duration while step-param printing is armed.
    pub duration_steps: f32,
    /// Absolute transport beat of the hit — the take-recording path positions
    /// clip-relative notes from this directly.
    pub beat: f64,
    /// The pad variant the rolled pad key played, written into the step
    /// (`None`: a chromatic key, the step's variant is left alone).
    pub variant: Option<u32>,
}

/// Audio-callback → control-thread feedback for one live keyboard/pad note-on
/// (bead eseq-2awi): the render-timeline beat of the block that actually
/// sounded the trigger. Live recording repositions the pressed note from this
/// instead of the wall-clock press estimate — the same record-as-heard
/// principle as [`RollHitRecorded`], with no input-delivery latency, no
/// device-latency guess, and no PDC term involved: the recorded step replays
/// on the identical render timeline the live hit sounded on.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LiveTriggerStamp {
    pub track: usize,
    /// The transpose the UI sent in the [`KeyboardTrigger`], bit-exact — the
    /// consumer matches held-note targets on `(track, transpose)` bits.
    pub transpose: f32,
    /// Absolute transport beat of the block start the note-on sounds in.
    pub beat: f64,
}

const LIVE_TRIGGER_STAMP_CAPACITY: usize = 256;

/// Fixed-capacity single-producer/single-consumer ring for
/// [`LiveTriggerStamp`]s. The producer is the audio callback (push must stay
/// realtime-safe: no locks, no allocation, drop-on-full), the consumer is the
/// UI thread's per-frame drain plus the note-release handler — both on the
/// one control thread.
pub struct LiveTriggerStampRing {
    tracks: [AtomicU32; LIVE_TRIGGER_STAMP_CAPACITY],
    transpose_bits: [AtomicU32; LIVE_TRIGGER_STAMP_CAPACITY],
    beat_bits: [AtomicU64; LIVE_TRIGGER_STAMP_CAPACITY],
    /// Consumer cursor; only `drain` advances it.
    head: AtomicUsize,
    /// Producer cursor; only `push` advances it.
    tail: AtomicUsize,
}

impl Default for LiveTriggerStampRing {
    fn default() -> Self {
        Self {
            tracks: std::array::from_fn(|_| AtomicU32::new(0)),
            transpose_bits: std::array::from_fn(|_| AtomicU32::new(0)),
            beat_bits: std::array::from_fn(|_| AtomicU64::new(0)),
            head: AtomicUsize::new(0),
            tail: AtomicUsize::new(0),
        }
    }
}

impl LiveTriggerStampRing {
    /// Realtime-safe producer side; a full ring drops the stamp (the consumer
    /// falls back to its wall-clock press position).
    pub fn push(&self, track: usize, transpose: f32, beat: f64) {
        let head = self.head.load(Ordering::Acquire);
        let tail = self.tail.load(Ordering::Relaxed);
        if tail.wrapping_sub(head) >= LIVE_TRIGGER_STAMP_CAPACITY {
            return;
        }
        let slot = tail % LIVE_TRIGGER_STAMP_CAPACITY;
        self.tracks[slot].store(track as u32, Ordering::Relaxed);
        self.transpose_bits[slot].store(transpose.to_bits(), Ordering::Relaxed);
        self.beat_bits[slot].store(beat.to_bits(), Ordering::Relaxed);
        self.tail.store(tail.wrapping_add(1), Ordering::Release);
    }

    pub fn drain(&self, mut consume: impl FnMut(LiveTriggerStamp)) {
        let tail = self.tail.load(Ordering::Acquire);
        let mut head = self.head.load(Ordering::Relaxed);
        while head != tail {
            let slot = head % LIVE_TRIGGER_STAMP_CAPACITY;
            consume(LiveTriggerStamp {
                track: self.tracks[slot].load(Ordering::Relaxed) as usize,
                transpose: f32::from_bits(self.transpose_bits[slot].load(Ordering::Relaxed)),
                beat: f64::from_bits(self.beat_bits[slot].load(Ordering::Relaxed)),
            });
            head = head.wrapping_add(1);
        }
        self.head.store(head, Ordering::Release);
    }
}

/// What is holding a live note down. Dedup and release lookups key on this,
/// so a hardware C4 and the `a` key never collide (bead eseq-egs6).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LiveNoteSource {
    /// Computer-keyboard musical typing, by lowercase character.
    Key(char),
    /// Hardware MIDI input: one physical key, so the same note number on a
    /// second port or channel is a distinct hold with its own release.
    Midi { port: usize, channel: u8, note: u8 },
    /// The momentary sequence-roll hold marker (no note of its own).
    SequenceRoll,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct LiveNoteOrigin {
    pub source: LiveNoteSource,
    pub generation: u64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct KeyboardTrigger {
    /// Zero denotes an untracked trigger; physical live presses use a unique id.
    pub generation: u64,
    pub source: Option<LiveNoteSource>,
    pub track: usize,
    pub transpose: f32,
    pub velocity: f32,
    pub note_off: bool,
    /// Drum-rack pad variant the hit plays (docs/rack-pad-variants-spec.md
    /// §4.2); 0 for a plain pad and every non-rack note.
    pub variant: u32,
}

impl KeyboardTrigger {
    pub fn origin(self) -> Option<LiveNoteOrigin> {
        self.source.map(|source| LiveNoteOrigin { source, generation: self.generation })
    }
}

/// Ordered live performance messages. Notes and controllers share one queue
/// so a pressure change before a note-on is visible to that new voice.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LiveInputEvent {
    Note(KeyboardTrigger),
    /// MIDI-FX-routed input still owns expression even before a voice is emitted.
    SourceNote(KeyboardTrigger),
    Pressure {
        port: usize,
        channel: u8,
        note: Option<u8>,
        value: f32,
    },
    PitchBend { port: usize, channel: u8, value: f32 },
    ModWheel { port: usize, channel: u8, value: f32 },
    Slide { port: usize, channel: u8, value: f32 },
    ResetControllers {
        port: usize,
        channel: u8,
    },
}

pub struct Trigger {
    pub track: usize,
    pub step: usize,
    pub offset: usize,
    pub cycle_start_beats: f64,
}

/// Bars a pattern can carry: one per 16-step page (`STEPS_PER_PAGE`).
pub const BARS_PER_PATTERN: usize = MAX_STEPS / STEPS_PER_PAGE;

/// Cirklon P3 bar XPOSE range (manual 3-14 "Bar Values"): five octaves
/// either way.
pub const BAR_TRANSPOSE_LIMIT: f32 = 60.0;

/// The bar (16-step page) a step belongs to.
pub fn bar_of_step(step: usize) -> usize {
    (step / STEPS_PER_PAGE).min(BARS_PER_PATTERN - 1)
}

/// Per-bar transpose of one track's pattern (Cirklon P3 "XPOSE" bar value):
/// one semitone offset per 16-step page, applied to every note the bar
/// plays, on top of the step's own transpose and before the process chain
/// runs. Scene transpose stacks on top of it. Stored as f32 bits so the
/// audio thread reads it without a lock, exactly like the p-lock lanes.
pub struct BarTransposeData {
    values: [AtomicU32; BARS_PER_PATTERN],
}

impl BarTransposeData {
    pub fn new() -> Self {
        Self {
            values: std::array::from_fn(|_| AtomicU32::new(0.0_f32.to_bits())),
        }
    }

    pub fn get(&self, bar: usize) -> f32 {
        self.values
            .get(bar)
            .map(|cell| f32::from_bits(cell.load(Ordering::Relaxed)))
            .unwrap_or(0.0)
    }

    /// The transpose that applies to `step`, i.e. to its bar.
    pub fn get_for_step(&self, step: usize) -> f32 {
        self.get(bar_of_step(step))
    }

    pub fn set(&self, bar: usize, semitones: f32) {
        if let Some(cell) = self.values.get(bar) {
            let value = if semitones.is_finite() { semitones } else { 0.0 };
            cell.store(
                value
                    .clamp(-BAR_TRANSPOSE_LIMIT, BAR_TRANSPOSE_LIMIT)
                    .to_bits(),
                Ordering::Relaxed,
            );
        }
    }

    pub fn clear(&self, bar: usize) {
        self.set(bar, 0.0);
    }

    /// True when no bar carries a transpose — the state a fresh pattern is
    /// in, so UI and serialization can skip it.
    pub fn is_default(&self) -> bool {
        self.values
            .iter()
            .all(|cell| f32::from_bits(cell.load(Ordering::Relaxed)) == 0.0)
    }

    pub fn snapshot(&self) -> [f32; BARS_PER_PATTERN] {
        std::array::from_fn(|bar| self.get(bar))
    }

    pub fn restore(&self, snap: &[f32; BARS_PER_PATTERN]) {
        for (bar, value) in snap.iter().enumerate() {
            self.set(bar, *value);
        }
    }
}

impl Default for BarTransposeData {
    fn default() -> Self {
        Self::new()
    }
}

pub struct TimebasePLockData {
    overrides: [AtomicU32; MAX_STEPS],
}

impl TimebasePLockData {
    pub fn new() -> Self {
        Self {
            overrides: std::array::from_fn(|_| AtomicU32::new(u32::MAX)),
        }
    }

    pub fn get(&self, step: usize) -> Option<Timebase> {
        let v = self.overrides[step].load(Ordering::Relaxed);
        if v == u32::MAX {
            None
        } else {
            Some(Timebase::from_index(v))
        }
    }

    pub fn set(&self, step: usize, tb: Timebase) {
        self.overrides[step].store(tb as u32, Ordering::Relaxed);
    }
    pub fn clear(&self, step: usize) {
        self.overrides[step].store(u32::MAX, Ordering::Relaxed);
    }
    pub fn has_plock(&self, step: usize) -> bool {
        self.overrides[step].load(Ordering::Relaxed) != u32::MAX
    }
    pub fn resolve(&self, step: usize, default: Timebase) -> Timebase {
        self.get(step).unwrap_or(default)
    }

    pub fn snapshot(&self) -> [Option<u32>; MAX_STEPS] {
        std::array::from_fn(|i| {
            let v = self.overrides[i].load(Ordering::Relaxed);
            if v == u32::MAX {
                None
            } else {
                Some(v)
            }
        })
    }

    pub fn restore(&self, snap: &[Option<u32>; MAX_STEPS]) {
        for (i, v) in snap.iter().enumerate() {
            self.overrides[i].store(v.unwrap_or(u32::MAX), Ordering::Relaxed);
        }
    }
}

pub struct SwingPLockData {
    overrides: [AtomicU32; MAX_STEPS],
}

impl SwingPLockData {
    pub fn new() -> Self {
        Self {
            overrides: std::array::from_fn(|_| AtomicU32::new(u32::MAX)),
        }
    }

    pub fn get(&self, step: usize) -> Option<f32> {
        let v = self.overrides[step].load(Ordering::Relaxed);
        if v == u32::MAX {
            None
        } else {
            Some(f32::from_bits(v))
        }
    }

    pub fn set(&self, step: usize, swing: f32) {
        self.overrides[step].store(swing.clamp(50.0, 75.0).to_bits(), Ordering::Relaxed);
    }

    pub fn clear(&self, step: usize) {
        self.overrides[step].store(u32::MAX, Ordering::Relaxed);
    }

    pub fn has_plock(&self, step: usize) -> bool {
        self.overrides[step].load(Ordering::Relaxed) != u32::MAX
    }

    pub fn resolve(&self, step: usize, default: f32) -> f32 {
        self.get(step).unwrap_or(default)
    }

    pub fn snapshot(&self) -> [Option<u32>; MAX_STEPS] {
        std::array::from_fn(|i| {
            let v = self.overrides[i].load(Ordering::Relaxed);
            if v == u32::MAX {
                None
            } else {
                Some(v)
            }
        })
    }

    pub fn restore(&self, snap: &[Option<u32>; MAX_STEPS]) {
        for (i, v) in snap.iter().enumerate() {
            self.overrides[i].store(v.unwrap_or(u32::MAX), Ordering::Relaxed);
        }
    }
}

pub struct SwingResolutionPLockData {
    overrides: [AtomicU32; MAX_STEPS],
}

impl SwingResolutionPLockData {
    pub fn new() -> Self {
        Self {
            overrides: std::array::from_fn(|_| AtomicU32::new(u32::MAX)),
        }
    }

    pub fn get(&self, step: usize) -> Option<SwingResolution> {
        let v = self.overrides[step].load(Ordering::Relaxed);
        if v == u32::MAX {
            None
        } else {
            Some(SwingResolution::from_index(v))
        }
    }

    pub fn set(&self, step: usize, resolution: SwingResolution) {
        self.overrides[step].store(resolution as u32, Ordering::Relaxed);
    }

    pub fn clear(&self, step: usize) {
        self.overrides[step].store(u32::MAX, Ordering::Relaxed);
    }

    pub fn has_plock(&self, step: usize) -> bool {
        self.overrides[step].load(Ordering::Relaxed) != u32::MAX
    }

    pub fn resolve(&self, step: usize, default: SwingResolution) -> SwingResolution {
        self.get(step).unwrap_or(default)
    }

    pub fn snapshot(&self) -> [Option<u32>; MAX_STEPS] {
        std::array::from_fn(|i| {
            let v = self.overrides[i].load(Ordering::Relaxed);
            if v == u32::MAX {
                None
            } else {
                Some(v)
            }
        })
    }

    pub fn restore(&self, snap: &[Option<u32>; MAX_STEPS]) {
        for (i, v) in snap.iter().enumerate() {
            self.overrides[i].store(v.unwrap_or(u32::MAX), Ordering::Relaxed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        retrig_rate_hz, LiveTriggerStampRing, PatternStepGeometry, StepData, StepParam, Timebase,
        RETRIG_INFINITE, RETRIG_RATE_SEMITONE,
    };

    fn assert_close(actual: f32, expected: f32) {
        assert!(
            (actual - expected).abs() < 0.0001,
            "expected {expected}, got {actual}"
        );
    }

    #[test]
    fn live_trigger_stamp_ring_drains_in_push_order() {
        let ring = LiveTriggerStampRing::default();
        ring.push(2, 12.0, 4.25);
        ring.push(0, -3.0, 4.5);
        let mut drained = Vec::new();
        ring.drain(|stamp| drained.push(stamp));
        assert_eq!(drained.len(), 2);
        assert_eq!(
            (drained[0].track, drained[0].transpose, drained[0].beat),
            (2, 12.0, 4.25)
        );
        assert_eq!(
            (drained[1].track, drained[1].transpose, drained[1].beat),
            (0, -3.0, 4.5)
        );
        drained.clear();
        ring.drain(|stamp| drained.push(stamp));
        assert!(drained.is_empty());
    }

    #[test]
    fn live_trigger_stamp_ring_drops_when_full_and_recovers_after_drain() {
        let ring = LiveTriggerStampRing::default();
        for i in 0..300 {
            ring.push(i, 0.0, i as f64);
        }
        let mut drained = Vec::new();
        ring.drain(|stamp| drained.push(stamp));
        // Capacity is 256; the overflow was dropped, the survivors kept order.
        assert_eq!(drained.len(), 256);
        assert_eq!(drained[0].track, 0);
        assert_eq!(drained[255].track, 255);
        ring.push(7, 1.0, 99.0);
        drained.clear();
        ring.drain(|stamp| drained.push(stamp));
        assert_eq!(drained.len(), 1);
        assert_eq!((drained[0].track, drained[0].beat), (7, 99.0));
    }

    #[test]
    fn duration_slider_uses_first_half_for_short_values() {
        assert_close(StepParam::Duration.normalize(0.0), 0.0);
        assert_close(StepParam::Duration.normalize(1.0), 0.25);
        assert_close(StepParam::Duration.normalize(2.0), 0.5);
        assert_close(StepParam::Duration.denormalize_slider(0.0), 0.0);
        assert_close(StepParam::Duration.denormalize_slider(0.25), 1.0);
        assert_close(StepParam::Duration.denormalize_slider(0.5), 2.0);
    }

    #[test]
    fn duration_slider_extends_second_half_to_thirty_two_steps() {
        assert_close(StepParam::Duration.normalize(32.0), 1.0);
        assert_close(StepParam::Duration.denormalize_slider(1.0), 32.0);
        assert_close(StepParam::Duration.denormalize_slider(0.75), 3.875);
    }

    fn assert_close64(actual: f64, expected: f64) {
        assert!(
            (actual - expected).abs() < 1e-9,
            "expected {expected}, got {actual}"
        );
    }

    fn plain_geometry() -> PatternStepGeometry {
        PatternStepGeometry::new(16, Timebase::Sixteenth, |_| (None, 0.0))
    }

    /// Step 0 plocked to an eighth (0.5 beats) and sync-plocked to the
    /// 1-beat grid (padding the cycle from 4.75 to 5.0); step 5 carries the
    /// same sync plock, creating a mid-pattern grid wait from 1.5 to 2.0.
    fn plocked_geometry() -> PatternStepGeometry {
        PatternStepGeometry::new(16, Timebase::Sixteenth, |step| match step {
            0 => (Some(Timebase::Eighth), 3.0),
            5 => (None, 3.0),
            _ => (None, 0.0),
        })
    }

    #[test]
    fn plain_pattern_geometry_matches_uniform_mapping() {
        let geometry = plain_geometry();
        assert_close64(geometry.cycle_beats(), 4.0);
        assert_close64(
            geometry.steps_at_beats(5.3),
            (5.3_f64 * 4.0).rem_euclid(16.0),
        );
        assert_close64(geometry.beats_at_steps(6.5), 6.5 / 4.0);
        assert_close64(geometry.advanced_offset(4.0, 1.25), 9.0);
        assert_close64(geometry.advanced_offset(4.0, 3.0), 0.0);
    }

    #[test]
    fn plocked_pattern_geometry_uses_real_boundaries() {
        let geometry = plocked_geometry();
        // Boundaries: step 0 lasts 0.5, steps 1-4 at 0.25 reach 1.5, step 5
        // sync-waits to 2.0, steps 5-15 end at 4.75, cycle pads to 5.0.
        assert_close64(geometry.cycle_beats(), 5.0);
        assert_close64(geometry.beats_at_steps(5.0), 2.0);
        assert_close64(geometry.beats_at_steps(1.0), 0.5);
        // A free-run launch at beat 5.3 is 0.3 beats into the second cycle —
        // 60% through the half-beat step 0, NOT the uniform 5.2 steps.
        assert_close64(geometry.steps_at_beats(5.3), 0.6);
        // Positions inside the sync wait (1.5..2.0) interpolate across step
        // 4's whole span and round-trip exactly.
        let mid_wait = geometry.steps_at_beats(1.75);
        assert_close64(geometry.beats_at_steps(mid_wait), 1.75);
        // The end-of-cycle sync padding (4.75..5.0) is representable too.
        let in_padding = geometry.steps_at_beats(4.9);
        assert_close64(geometry.beats_at_steps(in_padding), 4.9);
    }

    #[test]
    fn geometry_stamp_round_trips_free_run_phase() {
        let geometry = plocked_geometry();
        for beat in [0.0, 0.3, 1.6, 4.99, 5.3, 12.75, 47.1] {
            let stamped = geometry.steps_at_beats(beat);
            assert_close64(
                geometry.beats_at_steps(stamped),
                beat.rem_euclid(geometry.cycle_beats()),
            );
        }
    }

    /// The `RetrigRate` slider curve is dual-maintained with
    /// `retrig-rate-slider-position` / `-value` in
    /// content/ui/step-grid-interactions.lisp: two log segments split at 32.
    #[test]
    fn retrig_rate_slider_curve_is_log_over_the_whole_range() {
        let param = StepParam::RetrigRate;
        assert_eq!(param.normalize(1.0), 0.0, "the bottom of the range is 0");
        assert_eq!(param.normalize(1024.0), 1.0, "the top of the range is 1");
        // The rhythm/pitch split (32) sits at the split position, and each
        // segment is log: 4/beat is exactly a third of the way up the rhythm
        // segment (log 4 / log 32 = 0.4), i.e. 0.28 of the whole throw.
        assert!((param.normalize(32.0) - super::RETRIG_RATE_SPLIT_POSITION).abs() < 1e-5);
        assert!((param.normalize(4.0) - 0.28).abs() < 1e-5);
        assert!((param.normalize(181.02) - 0.85).abs() < 1e-3);
        for rate in [1.0f32, 4.0, 6.0, 32.0, 220.0, 1024.0] {
            let round_tripped = param.denormalize_slider(param.normalize(rate));
            assert!(
                (round_tripped - rate).abs() < rate * 1e-3,
                "rate {rate} round-tripped to {round_tripped}"
            );
        }
        // Out-of-range input clamps rather than producing NaN/inf.
        assert_eq!(param.normalize(0.0), 0.0);
        assert_eq!(param.denormalize_slider(-1.0), 1.0);
        assert_eq!(param.denormalize_slider(2.0), 1024.0);
    }

    /// Dual-maintained with `retrig-slider-position` / `-value` in
    /// content/ui/step-grid-interactions.lisp: cube over 0..127.
    #[test]
    fn retrig_count_slider_curve_is_cubic() {
        let param = StepParam::Retrig;
        assert_eq!(param.normalize(0.0), 0.0);
        assert_eq!(param.normalize(127.0), 1.0);
        assert!((param.denormalize_slider(0.5) - 15.875).abs() < 1e-4);
        for count in [0.0f32, 1.0, 4.0, 16.0, 64.0, 127.0] {
            let round_tripped = param.denormalize_slider(param.normalize(count));
            assert!(
                (round_tripped - count).abs() < 1e-3,
                "{count} -> {round_tripped}"
            );
        }
    }

    #[test]
    fn retrig_params_report_machinedrum_ranges_and_displays() {
        assert_eq!(StepParam::Retrig.default_value(), 0.0);
        assert_eq!(StepParam::Retrig.min(), 0.0);
        assert_eq!(StepParam::Retrig.max(), RETRIG_INFINITE);
        assert_eq!(StepParam::Retrig.format_value(RETRIG_INFINITE), "inf");
        assert_eq!(StepParam::Retrig.format_value(3.0), "3");

        assert_eq!(StepParam::RetrigRate.default_value(), 4.0, "16ths");
        assert_eq!(StepParam::RetrigRate.format_value(4.0), "4/b 16th");
        assert_eq!(StepParam::RetrigRate.format_value(6.0), "6/b 16T");
        assert_eq!(StepParam::RetrigRate.format_value(220.0), "220/b");

        // 120 BPM, rate 220 = 440 Hz (the spec's worked example).
        assert!((retrig_rate_hz(220.0, 120.0) - 440.0).abs() < 1e-3);

        // Below the pitch threshold the picker walks whole retrigs/beat;
        // above it, one semitone at a time.
        assert_eq!(StepParam::RetrigRate.increment_at(8.0), 1.0);
        let semitone_step = StepParam::RetrigRate.increment_at(220.0);
        assert!((220.0 + semitone_step - 220.0 * RETRIG_RATE_SEMITONE).abs() < 1e-2);
    }

    /// Both new params are storable and appended at the end of the row, so
    /// existing positional storage is untouched.
    #[test]
    fn retrig_params_store_and_clamp_through_step_data() {
        let data = StepData::new();
        assert_eq!(StepParam::Retrig.index(), 10);
        assert_eq!(StepParam::RetrigRate.index(), 11);
        assert_eq!(data.get(0, StepParam::Retrig), 0.0);
        assert_eq!(data.get(0, StepParam::RetrigRate), 4.0);

        data.set(0, StepParam::Retrig, 500.0);
        assert_eq!(data.get(0, StepParam::Retrig), RETRIG_INFINITE);
        data.set(0, StepParam::RetrigRate, 0.0);
        assert_eq!(data.get(0, StepParam::RetrigRate), 1.0);
    }
}
