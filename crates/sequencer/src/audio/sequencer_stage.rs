/*!
Zero-block-latency Pre-Dispatch Sequencer Stage (`docs/sequencer-devices-spec.md` §4).

Runs per track inside `render_audio_block` between event collection
(`drain_scheduled_events_for_callback` + live keyboard input) and
`dispatch_block_events_until` / `render_chunk`.

Because incoming step/kind/keyboard events (with exact `frame_offset`s) and the
block's bar-phase `clock` are already known before `dispatch_block_events_until`,
compiled DGenLisp sequencer chains execute directly on block `N`:
- 0-block latency for single devices, chained `[SEQ 1] -> [SEQ 2]` devices, and
  continuous `@role mod` outputs (via `instruments::seq_mod_lanes`).
- Sample-exact step p-lock sub-slicing at each step's `frame_offset`.
- Unclamped native units: raw semitones (`f32`) for `@role note` (`Add`/`Replace`,
  flowing through track FTS / microtonal `TrackTuning`) and raw steps (`f32`) for
  `@role duration`.
- Live keyboard audition while transport is stopped (wakes with live pitch/gate/
  trigger and a local BPM clock ramp; stops cleanly when all keys release).
*/

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use arrayvec::ArrayVec;
use crossbeam_queue::ArrayQueue;

use crate::effects::gatepitch as gp;
use crate::instruments::mod_trigger_lanes::LaneBlock;
use crate::instruments::seq_mod_lanes;
use crate::lisp_host::{invoke_dgen_process, DGenManifest};
use eseq_dgen_abi::DGenProcessFn;
use crate::scheduled_event::{
    resolved_chord_transpose, ScheduledChordData, ScheduledInstrumentTensorParams,
    ScheduledRackSlotParams,
};
use crate::sequencer::{
    KeyboardTrigger, NoteCombineMode, RackMacroTarget, SequencerChainMode, SequencerOutputTarget,
    SequencerPitchQuantize, SequencerResetMode, SequencerSlotSnapshot, SequencerSnapshot,
    EXT_MOD_INPUT_COUNT, MAX_TRACKS, RACK_MACRO_COUNT,
};

use super::*;

pub const MAX_SEQ_FRAMES: usize = 1024;
pub const MAX_SEQ_INPUTS: usize = 16;
pub const MAX_SEQ_OUTPUTS: usize = 16;
pub const MAX_SEQ_SLOTS_PER_TRACK: usize = 8;
pub const MAX_SEQ_ROUTES: usize = 16;
pub const MAX_SEQ_PARAMS: usize = 64;
const MAX_TRACK_EVENTS_PER_BLOCK: usize = 128;

const RISE_THRESHOLD: f32 = 0.5;
const REARM_THRESHOLD: f32 = 0.25;
const MIN_DURATION_STEPS: f32 = 0.0625;
const MAX_DURATION_STEPS: f32 = 64.0;
const DEFAULT_PITCH_HZ: f32 = 261.62558; // C4

const HANDOFF_CAPACITY: usize = 128;
const RETIRE_CAPACITY: usize = 128;
const VISUAL_EVENT_QUEUE_CAPACITY: usize = 512;

/// Lock-free audio-to-UI telemetry record for one note/trigger emitted by a
/// Sequencer Device slot. Consumed by `LiveAudioAnalyzer` to drive live
/// scrolling `seq-note-roll` displays with zero reactive overhead.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SequencerVisualEvent {
    pub slot_id: u64,
    /// Effective MIDI note (fractional allowed for microtonal tunings; C4 = 60.0).
    pub midi_note: f32,
    /// Normalized velocity in `[0.0, 1.0]`.
    pub velocity: f32,
    /// Note duration in seconds for rendering note bar lengths.
    pub duration_secs: f32,
    /// Monotonic audio-thread sample position when this trigger fired.
    pub sample_pos: u64,
    /// Audio sample rate (Hz) at the time of emission.
    pub sample_rate: u32,
}

static VISUAL_EVENT_QUEUE: OnceLock<ArrayQueue<SequencerVisualEvent>> = OnceLock::new();
static VISUAL_SAMPLE_CLOCK: AtomicU64 = AtomicU64::new(0);
static VISUAL_SAMPLE_RATE: AtomicU64 = AtomicU64::new(48_000);

fn visual_event_queue() -> &'static ArrayQueue<SequencerVisualEvent> {
    VISUAL_EVENT_QUEUE.get_or_init(|| ArrayQueue::new(VISUAL_EVENT_QUEUE_CAPACITY))
}

/// RT-safe non-blocking push from the audio callback.
#[inline]
fn push_sequencer_visual_event(event: SequencerVisualEvent) {
    let q = visual_event_queue();
    if q.push(event).is_err() {
        let _ = q.pop();
        let _ = q.push(event);
    }
}

/// Drain all queued sequencer note events on the UI thread.
pub fn drain_sequencer_visual_events(out: &mut Vec<SequencerVisualEvent>) {
    let q = visual_event_queue();
    while let Some(ev) = q.pop() {
        out.push(ev);
    }
}

/// Current audio-thread sample clock and sample rate for aligning note ages.
pub fn sequencer_visual_clock() -> (u64, u32) {
    (
        VISUAL_SAMPLE_CLOCK.load(Ordering::Relaxed),
        VISUAL_SAMPLE_RATE.load(Ordering::Relaxed).max(1) as u32,
    )
}

/// Which host signal feeds a compiled sequencer input channel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SeqInputBinding {
    Gate,
    Pitch,
    Velocity,
    Trigger,
    Clock,
    ClockInc,
    /// External track modulator input `0..4` (`ext1..4`).
    ExtMod(u8),
}

/// Audio-thread runtime state for one compiled DGenLisp sequencer slot.
///
/// Built on the control thread and handed across [`SequencerRuntimeHandoff`]
/// (zero allocations and zero drops on the audio callback thread).
pub struct CompiledSequencerSlotRuntime {
    pub slot_id: u64,
    pub process_fn: DGenProcessFn,
    pub n_inputs: usize,
    pub n_outputs: usize,
    pub input_bindings: Vec<(usize, SeqInputBinding)>,
    /// Visible descriptor `param_idx` -> `(cell_id, cell_span)` in DGen memory.
    /// Matches `EffectDescriptor::from_lisp_manifest_with_asset_base`, which
    /// skips `hidden` manifest entries (such as `@mod true` depth/active cells).
    pub param_cells: Vec<(usize, usize)>,
    /// All manifest param defaults `(cell_id, cell_span, default)` including
    /// hidden cells, used by [`Self::reset_dsp_state`].
    pub all_param_defaults: Vec<(usize, usize, f32)>,
    pub tensor_init_data: Vec<(usize, Vec<f32>)>,
    pub memory: Vec<f32>,
    /// Persistent Schmitt state per output route (`true` while above rise threshold).
    high: [bool; MAX_SEQ_ROUTES],
    /// Whether this slot currently holds a `@role gate` note open.
    gate_open: [bool; MAX_SEQ_ROUTES],
    /// Last live-default value applied per param, so live knob turns take
    /// effect immediately while step p-locks hold across blocks until the next step.
    last_live_defaults: [f32; MAX_SEQ_PARAMS],
    defaults_initialized: bool,
}

// `DGenProcessFn` is a plain `unsafe extern "C" fn` pointer; `memory` is uniquely owned.
unsafe impl Send for CompiledSequencerSlotRuntime {}

impl CompiledSequencerSlotRuntime {
    /// Build a runtime instance from a compiled [`DGenManifest`] and `process_fn`.
    pub fn from_manifest(
        slot_id: u64,
        manifest: &DGenManifest,
        process_fn: DGenProcessFn,
    ) -> Self {
        let mut input_bindings = Vec::new();
        for input in &manifest.inputs {
            if let Some(sig) = manifest.host_signal_output_for_input(input) {
                let binding = match sig {
                    gp::OUTPUT_GATE => Some(SeqInputBinding::Gate),
                    gp::OUTPUT_PITCH => Some(SeqInputBinding::Pitch),
                    gp::OUTPUT_VELOCITY => Some(SeqInputBinding::Velocity),
                    gp::OUTPUT_TRIGGER => Some(SeqInputBinding::Trigger),
                    gp::OUTPUT_CLOCK_PHASE => Some(SeqInputBinding::Clock),
                    gp::OUTPUT_CLOCK_INC => Some(SeqInputBinding::ClockInc),
                    _ => None,
                };
                if let Some(binding) = binding {
                    input_bindings.push((input.channel, binding));
                }
            }
        }
        for m in &manifest.modulators {
            if m.slot >= 1 && m.slot <= EXT_MOD_INPUT_COUNT {
                input_bindings.push((m.input_channel, SeqInputBinding::ExtMod((m.slot - 1) as u8)));
            }
        }

        let param_cells: Vec<(usize, usize)> = manifest
            .params
            .iter()
            .filter(|p| !p.hidden)
            .map(|p| (p.cell_id, p.cell_span.max(1)))
            .collect();
        let all_param_defaults: Vec<(usize, usize, f32)> = manifest
            .params
            .iter()
            .map(|p| (p.cell_id, p.cell_span.max(1), p.default))
            .collect();
        let tensor_init_data: Vec<(usize, Vec<f32>)> = manifest
            .tensor_init_data
            .iter()
            .map(|t| (t.offset, t.data.clone()))
            .collect();

        let mem_len = manifest
            .total_memory_slots
            .max(
                all_param_defaults
                    .iter()
                    .map(|&(cell_id, span, _)| cell_id.saturating_add(span))
                    .max()
                    .unwrap_or(1),
            )
            .max(1);

        let mut runtime = Self {
            slot_id,
            process_fn,
            n_inputs: manifest.n_inputs.min(MAX_SEQ_INPUTS),
            n_outputs: manifest.n_outputs.min(MAX_SEQ_OUTPUTS),
            input_bindings,
            param_cells,
            all_param_defaults,
            tensor_init_data,
            memory: vec![0.0; mem_len],
            high: [false; MAX_SEQ_ROUTES],
            gate_open: [false; MAX_SEQ_ROUTES],
            last_live_defaults: [f32::NAN; MAX_SEQ_PARAMS],
            defaults_initialized: false,
        };
        runtime.reset_dsp_state();
        runtime
    }

    /// Zero DSP delay/history memory and restore tensor initializers and param defaults.
    pub fn reset_dsp_state(&mut self) {
        self.memory.fill(0.0);
        for (offset, data) in &self.tensor_init_data {
            let end = offset.saturating_add(data.len()).min(self.memory.len());
            if *offset < end {
                self.memory[*offset..end].copy_from_slice(&data[..(end - *offset)]);
            }
        }
        for &(cell_id, span, default) in &self.all_param_defaults {
            let end = cell_id.saturating_add(span).min(self.memory.len());
            for slot in cell_id..end {
                self.memory[slot] = default;
            }
        }
        self.high = [false; MAX_SEQ_ROUTES];
        self.gate_open = [false; MAX_SEQ_ROUTES];
        self.defaults_initialized = false;
    }

    #[inline]
    fn write_param(&mut self, param_idx: usize, value: f32) {
        if !value.is_finite() {
            return;
        }
        if let Some(&(cell_id, span)) = self.param_cells.get(param_idx) {
            let end = cell_id.saturating_add(span).min(self.memory.len());
            for slot in cell_id..end {
                self.memory[slot] = value;
            }
        }
    }
}

/// One update pushed from the control thread to the audio callback.
pub struct SequencerRuntimeUpdate {
    pub track: usize,
    pub slots: Vec<CompiledSequencerSlotRuntime>,
}

/// Lock-free control → audio handoff and audio → control retirement ring for
/// compiled sequencer slot runtimes (mirroring `SchedulerSnapshotHandoff`).
pub struct SequencerRuntimeHandoff {
    published: ArrayQueue<SequencerRuntimeUpdate>,
    retired: ArrayQueue<Vec<CompiledSequencerSlotRuntime>>,
    retired_inline: AtomicU64,
}

impl Default for SequencerRuntimeHandoff {
    fn default() -> Self {
        Self::new()
    }
}

impl SequencerRuntimeHandoff {
    pub fn new() -> Self {
        Self {
            published: ArrayQueue::new(HANDOFF_CAPACITY),
            retired: ArrayQueue::new(RETIRE_CAPACITY),
            retired_inline: AtomicU64::new(0),
        }
    }

    /// Control thread: publish the compiled runtime chain for `track` and drain
    /// any retired runtimes so they are freed off the audio thread.
    pub fn publish_track(&self, track: usize, slots: Vec<CompiledSequencerSlotRuntime>) {
        self.reclaim_retired();
        let mut msg = SequencerRuntimeUpdate { track, slots };
        while let Err(rejected) = self.published.push(msg) {
            // Queue full: drop oldest pending update on the control thread.
            let _ = self.published.pop();
            msg = rejected;
        }
    }

    /// Control thread: free any runtimes retired by the audio thread.
    pub fn reclaim_retired(&self) {
        while let Some(old) = self.retired.pop() {
            drop(old);
        }
    }

    /// Audio thread: pop one pending update without locking.
    pub fn try_pop(&self) -> Option<SequencerRuntimeUpdate> {
        self.published.pop()
    }

    /// Audio thread: hand replaced runtimes back for off-thread drop.
    pub fn retire(&self, old: Vec<CompiledSequencerSlotRuntime>) {
        if old.is_empty() {
            return;
        }
        if let Err(overflow) = self.retired.push(old) {
            self.retired_inline.fetch_add(1, Ordering::Relaxed);
            drop(overflow);
        }
    }
}

/// One trigger emitted by the pre-dispatch sequencer stage in block `N`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct SeqTriggerEvent {
    pub(super) track_idx: usize,
    pub(super) velocity: Option<f32>,
    /// Unclamped duration in raw steps (clamped `0.0625..=64.0`).
    pub(super) duration_steps: Option<f32>,
    /// Unclamped pitch in raw semitones + combine mode (`Add`, `Replace`, `ChordTone`).
    pub(super) note_semitones: Option<(f32, NoteCombineMode)>,
    /// Pitch quantization mode of the slot that emitted this trigger (`Semitone` or `Raw`).
    pub(super) quantize: SequencerPitchQuantize,
    /// True when opened by a `@role gate` rising edge (falling edge emits `SeqGateOff`).
    pub(super) gate_controlled: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct LiveSequencerLatch {
    transpose: f32,
    velocity: f32,
}

#[derive(Clone, Copy, Debug)]
enum LiveKeyEvent {
    NoteOn { transpose: f32, velocity: f32 },
    NoteOff { transpose: f32 },
}

#[derive(Clone, Copy, Debug)]
enum StreamEventKind {
    /// Incoming scheduled step/network trigger (index into `staged_scheduled`).
    IncomingScheduled {
        staged_idx: usize,
        step: Option<usize>,
        pitch_hz: f32,
        velocity: f32,
        gate_samples: f32,
    },
    IncomingLiveOn {
        transpose: f32,
        pitch_hz: f32,
        velocity: f32,
    },
    IncomingLiveOff,
    EmittedTrigger(SeqTriggerEvent),
    EmittedGateOff,
}

#[derive(Clone, Copy, Debug)]
struct StreamEvent {
    frame_offset: u32,
    kind: StreamEventKind,
}

struct TrackSequencerState {
    runtimes: Vec<CompiledSequencerSlotRuntime>,
    /// Most recent scheduled event latched on this track.
    scheduled_latch: Option<Arc<ScheduledEvent>>,
    /// Most recent live keyboard note latched on this track (fallback when released).
    live_latch: Option<LiveSequencerLatch>,
    /// Currently held live keyboard notes (polyphonic, up to `MAX_VOICES`).
    /// While non-empty, live keys take priority over `scheduled_latch`!
    live_held_notes: ArrayVec<LiveSequencerLatch, MAX_VOICES>,
    /// Local bar phase `0..1` advanced at current BPM during stopped live audition.
    live_audition_bar_phase: f64,
    /// Last transport bar phase seen on this track (for `ResetMode::Bar`).
    last_bar_phase: f64,
    has_bar_phase: bool,
    /// Accumulated bars elapsed inside the current pattern loop (for `ResetMode::Loop`).
    pattern_phase_bars: f64,
    /// Held incoming input state across block boundaries (for `in 1..3`).
    held_gate: f32,
    held_pitch_hz: f32,
    held_velocity: f32,
    /// Remaining samples of an incoming step's gate (`> 0` holds `in 1` high).
    incoming_gate_remaining: f32,
    /// Live keyboard events queued in this callback before `run_sequencer_stage`.
    pending_live: ArrayVec<LiveKeyEvent, 16>,
    /// Whether any `@role gate` voice is open from the sequencer stage.
    any_gate_open: bool,
}

impl Default for TrackSequencerState {
    fn default() -> Self {
        Self {
            runtimes: Vec::new(),
            scheduled_latch: None,
            live_latch: None,
            live_held_notes: ArrayVec::new(),
            live_audition_bar_phase: 0.0,
            last_bar_phase: 0.0,
            has_bar_phase: false,
            pattern_phase_bars: 0.0,
            held_gate: 0.0,
            held_pitch_hz: DEFAULT_PITCH_HZ,
            held_velocity: 1.0,
            incoming_gate_remaining: 0.0,
            pending_live: ArrayVec::new(),
            any_gate_open: false,
        }
    }
}

impl TrackSequencerState {
    fn reset_for_transport(&mut self, slots: &[SequencerSlotSnapshot]) {
        self.scheduled_latch = None;
        self.held_gate = 0.0;
        self.incoming_gate_remaining = 0.0;
        self.any_gate_open = false;
        self.last_bar_phase = 0.0;
        self.has_bar_phase = false;
        self.pattern_phase_bars = 0.0;
        for runtime in &mut self.runtimes {
            let reset_mode = slots
                .iter()
                .find(|s| s.id == runtime.slot_id)
                .map_or(SequencerResetMode::Play, |s| s.reset_mode);
            if reset_mode != SequencerResetMode::Free {
                runtime.reset_dsp_state();
            }
        }
    }

    fn reset_all(&mut self) {
        self.scheduled_latch = None;
        self.held_gate = 0.0;
        self.incoming_gate_remaining = 0.0;
        self.any_gate_open = false;
        self.last_bar_phase = 0.0;
        self.has_bar_phase = false;
        self.pattern_phase_bars = 0.0;
        for runtime in &mut self.runtimes {
            runtime.reset_dsp_state();
        }
        self.live_latch = None;
        self.live_held_notes.clear();
        self.live_audition_bar_phase = 0.0;
        self.held_pitch_hz = DEFAULT_PITCH_HZ;
        self.held_velocity = 1.0;
        self.pending_live.clear();
    }
}

/// Pre-allocated audio-thread runtime for the Pre-Dispatch Sequencer Stage.
pub(super) struct SequencerStageRuntime {
    tracks: [TrackSequencerState; MAX_TRACKS],
    /// Shared per-block DSP scratch buffers (reused across tracks, zero alloc).
    in_bufs: [[f32; MAX_SEQ_FRAMES]; MAX_SEQ_INPUTS],
    out_bufs: [[f32; MAX_SEQ_FRAMES]; MAX_SEQ_OUTPUTS],
    mod_accum: [[f32; MAX_SEQ_FRAMES]; EXT_MOD_INPUT_COUNT],
    mod_written: [bool; EXT_MOD_INPUT_COUNT],
    /// Temporary event staging buffers reused each block (zero audio-thread alloc).
    staged_scheduled: Vec<Option<CallbackScheduledEvent>>,
    retained_block_events: Vec<BlockEvent>,
    stream_a: ArrayVec<StreamEvent, MAX_TRACK_EVENTS_PER_BLOCK>,
    stream_b: ArrayVec<StreamEvent, MAX_TRACK_EVENTS_PER_BLOCK>,
}

impl Default for SequencerStageRuntime {
    fn default() -> Self {
        Self {
            tracks: std::array::from_fn(|_| TrackSequencerState::default()),
            in_bufs: [[0.0; MAX_SEQ_FRAMES]; MAX_SEQ_INPUTS],
            out_bufs: [[0.0; MAX_SEQ_FRAMES]; MAX_SEQ_OUTPUTS],
            mod_accum: [[0.0; MAX_SEQ_FRAMES]; EXT_MOD_INPUT_COUNT],
            mod_written: [false; EXT_MOD_INPUT_COUNT],
            staged_scheduled: Vec::with_capacity(MAX_TRACK_EVENTS_PER_BLOCK),
            retained_block_events: Vec::with_capacity(256),
            stream_a: ArrayVec::new(),
            stream_b: ArrayVec::new(),
        }
    }
}

impl SequencerStageRuntime {
    /// Reset latches & DSP state on transport start/stop or pattern change,
    /// honoring each sequencer slot's `reset_mode` (`Free` preserves DSP state).
    pub(super) fn reset_for_transport(&mut self, snapshot: &SequencerSnapshot) {
        for (idx, track) in self.tracks.iter_mut().enumerate() {
            let slots = snapshot
                .tracks
                .get(idx)
                .map_or(&[][..], |t| t.sequencer_slots.as_slice());
            track.reset_for_transport(slots);
        }
    }

    /// Track delete / compacting topology reset.
    pub(super) fn reset_topology(&mut self, handoff: &SequencerRuntimeHandoff) {
        for (idx, track) in self.tracks.iter_mut().enumerate() {
            let old = std::mem::take(&mut track.runtimes);
            handoff.retire(old);
            track.reset_all();
            seq_mod_lanes::clear_track(idx);
        }
    }

    /// Drain pending runtime updates from the control thread without locking.
    pub(super) fn drain_handoff(&mut self, handoff: &SequencerRuntimeHandoff) {
        while let Some(mut update) = handoff.try_pop() {
            if update.track >= MAX_TRACKS {
                handoff.retire(update.slots);
                continue;
            }
            let track_state = &mut self.tracks[update.track];
            // Preserve live DSP memory & Schmitt state for slots whose `slot_id`
            // did not change (e.g. when a sibling slot was added or reordered).
            let mut old_slots = std::mem::take(&mut track_state.runtimes);
            for incoming in &mut update.slots {
                if let Some(pos) = old_slots.iter().position(|old| old.slot_id == incoming.slot_id) {
                    let prev = old_slots.swap_remove(pos);
                    if prev.memory.len() == incoming.memory.len() {
                        incoming.memory = prev.memory;
                        incoming.high = prev.high;
                        incoming.gate_open = prev.gate_open;
                        incoming.last_live_defaults = prev.last_live_defaults;
                        incoming.defaults_initialized = prev.defaults_initialized;
                    }
                }
            }
            track_state.runtimes = update.slots;
            handoff.retire(old_slots);
        }
    }

    /// Returns `true` if `track` currently has at least one active (non-bypassed)
    /// sequencer slot with a loaded runtime.
    pub(super) fn track_has_active_sequencer(
        &self,
        track: usize,
        snapshot: &SequencerSnapshot,
    ) -> bool {
        if track >= MAX_TRACKS {
            return false;
        }
        let Some(track_snap) = snapshot.tracks.get(track) else {
            return false;
        };
        if track_snap.sequencer_slots.is_empty() || self.tracks[track].runtimes.is_empty() {
            return false;
        }
        track_snap.sequencer_slots.iter().any(|slot| slot.is_active())
    }

    /// Returns `true` if `track`'s active sequencer chain consumes incoming live
    /// notes (i.e. has at least one active `Transform` slot), so `callback.rs`
    /// should route the live keyboard note through the sequencer stage instead
    /// of firing the instrument directly.
    pub(super) fn track_intercepts_live_keyboard(
        &self,
        track: usize,
        snapshot: &SequencerSnapshot,
    ) -> bool {
        if !self.track_has_active_sequencer(track, snapshot) {
            return false;
        }
        snapshot.tracks[track]
            .sequencer_slots
            .iter()
            .any(|slot| slot.is_active() && slot.mode == SequencerChainMode::Transform)
    }

    /// Record a live keyboard note-on or note-off for `track` so it excites
    /// the sequencer chain in block `N` (even while transport is stopped).
    /// Supports polyphonic held chords that take priority over pattern latches.
    pub(super) fn record_live_keyboard_note(&mut self, kt: &KeyboardTrigger) {
        if kt.track >= MAX_TRACKS {
            return;
        }
        let state = &mut self.tracks[kt.track];
        if kt.note_off {
            if let Some(pos) = state
                .live_held_notes
                .iter()
                .position(|n| (n.transpose - kt.transpose).abs() < 0.01)
            {
                state.live_held_notes.remove(pos);
            } else {
                state.live_held_notes.pop();
            }
            let _ = state.pending_live.try_push(LiveKeyEvent::NoteOff {
                transpose: kt.transpose,
            });
        } else {
            if state.live_held_notes.is_empty() {
                state.live_audition_bar_phase = 0.0;
            }
            let entry = LiveSequencerLatch {
                transpose: kt.transpose,
                velocity: kt.velocity.clamp(0.0, 1.0),
            };
            if let Some(existing) = state
                .live_held_notes
                .iter_mut()
                .find(|n| (n.transpose - kt.transpose).abs() < 0.01)
            {
                *existing = entry;
            } else {
                if state.live_held_notes.is_full() {
                    state.live_held_notes.remove(0);
                }
                let _ = state.live_held_notes.try_push(entry);
            }
            state.live_latch = Some(entry);
            let _ = state.pending_live.try_push(LiveKeyEvent::NoteOn {
                transpose: kt.transpose,
                velocity: kt.velocity,
            });
        }
    }
}

/// Evaluate any Rack Macros targeting `RackMacroTarget::SequencerParam` on `track`.
fn rack_macro_override_for_sequencer_param(
    snapshot: &SequencerSnapshot,
    track: usize,
    seq_slot: usize,
    param_idx: usize,
    step: Option<usize>,
) -> Option<f32> {
    let rack = snapshot.tracks.get(track)?.rack_track.as_ref()?;
    let mut resolved = None;
    for rack_macro in &rack.macros {
        let normalized = match step {
            Some(step) => rack
                .runtime_macro_value_at(rack_macro.id, step)
                .unwrap_or_else(|| rack_macro.value_at(step)),
            None => rack
                .runtime_macro_default(rack_macro.id)
                .unwrap_or(rack_macro.value),
        }
        .clamp(0.0, 1.0);
        for mapping in &rack_macro.mappings {
            let RackMacroTarget::SequencerParam {
                seq_slot: target_slot,
                param_index: target_param,
                ..
            } = mapping.target
            else {
                continue;
            };
            if target_slot == seq_slot && target_param == param_idx {
                let curved = rack_macro_curve_value(mapping.curve, normalized);
                resolved = Some(mapping.range_min + (mapping.range_max - mapping.range_min) * curved);
            }
        }
    }
    resolved
}

fn apply_slot_params_for_step(
    runtime: &mut CompiledSequencerSlotRuntime,
    slot_snap: &SequencerSlotSnapshot,
    snapshot: &SequencerSnapshot,
    track: usize,
    seq_slot: usize,
    step: Option<usize>,
    force_all: bool,
) {
    let param_count = slot_snap.params.num_params as usize;
    for param_idx in 0..param_count.min(MAX_SEQ_PARAMS) {
        let live_default = slot_snap.param_default(param_idx);
        let default_changed = !runtime.defaults_initialized
            || runtime.last_live_defaults[param_idx].to_bits() != live_default.to_bits();
        runtime.last_live_defaults[param_idx] = live_default;

        let value = if let Some(step) = step {
            // Explicit step p-lock wins over Rack Macro and default; unlocked
            // params revert to Rack Macro or live default on the step boundary.
            slot_snap
                .params
                .plocks
                .cell(step, param_idx)
                .copied()
                .or_else(|| {
                    rack_macro_override_for_sequencer_param(
                        snapshot,
                        track,
                        seq_slot,
                        param_idx,
                        Some(step),
                    )
                })
                .unwrap_or(live_default)
        } else if force_all || default_changed {
            rack_macro_override_for_sequencer_param(snapshot, track, seq_slot, param_idx, None)
                .unwrap_or(live_default)
        } else if let Some(macro_val) =
            rack_macro_override_for_sequencer_param(snapshot, track, seq_slot, param_idx, None)
        {
            macro_val
        } else {
            continue;
        };

        let clamped = slot_snap
            .descriptor
            .params
            .get(param_idx)
            .map_or(value, |p| p.clamp(value));
        runtime.write_param(param_idx, clamped);
    }
    runtime.defaults_initialized = true;
}

/// Extract pitch (Hz), velocity, gate length (samples), and step index from a
/// scheduled trigger event so the sequencer DSP sees sample-accurate inputs.
fn extract_scheduled_excitation(
    scheduled: &CallbackScheduledEvent,
    base_note_offset: f32,
) -> Option<(Option<usize>, f32, f32, f32)> {
    match &scheduled.event.kind {
        ScheduledEventKind::ResolvedTrigger {
            step,
            samples_per_step,
            resolved,
            ..
        } => {
            let pitch_hz = custom_pitch_hz(resolved.transpose, base_note_offset);
            let gate_samples = (resolved.duration * *samples_per_step).max(1.0);
            Some((Some(*step), pitch_hz, resolved.velocity.clamp(0.0, 1.0), gate_samples))
        }
        ScheduledEventKind::NetworkTrigger {
            seed,
            samples_per_step,
            resolved,
            ..
        } => {
            let pitch_hz = custom_pitch_hz(resolved.transpose, base_note_offset);
            let gate_samples = (resolved.duration * *samples_per_step).max(1.0);
            Some((
                seed.map(|(_, step)| step),
                pitch_hz,
                resolved.velocity.clamp(0.0, 1.0),
                gate_samples,
            ))
        }
        _ => None,
    }
}

/// Main per-block entry point: runs every track's pre-instrument sequencer chain
/// before `dispatch_block_events_until` and `render_chunk`.
pub(super) fn run_sequencer_stage(
    data: &mut AudioCallbackData,
    num_tracks: usize,
    nframes: usize,
    transport_playing: bool,
    host_transport_clock: HostTransportClock,
) {
    let nframes = nframes.min(MAX_SEQ_FRAMES);
    if nframes == 0 {
        return;
    }

    // Drain any newly compiled sequencer runtimes pushed from the control thread.
    data.sequencer_stage
        .drain_handoff(data.state.sequencer_runtime_handoff());

    let snapshot = Arc::clone(&data.scheduler_snapshot);
    let sample_rate = data.sample_rate;
    let block_sample_start = VISUAL_SAMPLE_CLOCK.fetch_add(nframes as u64, Ordering::Relaxed);
    VISUAL_SAMPLE_RATE.store(sample_rate.round().max(1.0) as u64, Ordering::Relaxed);
    let bpm = snapshot.transport.bpm.max(1) as f64;
    let live_bar_inc = (bpm / (sample_rate * 240.0)).max(0.0);

    for track in 0..num_tracks.min(MAX_TRACKS) {
        seq_mod_lanes::clear_track(track);

        let Some(track_snap) = snapshot.tracks.get(track) else {
            continue;
        };
        let has_active = track_snap.sequencer_slots.iter().any(|s| s.is_active())
            && !data.sequencer_stage.tracks[track].runtimes.is_empty();

        if !has_active {
            // Drain any pending live events if the sequencer was removed mid-hold.
            data.sequencer_stage.tracks[track].pending_live.clear();
            continue;
        }

        // Arm `mod_trigger_lanes` for this track so cross-track `ext1..4` mixer
        // cables publish into `LaneBlock` for the sequencer's `in 6..9`.
        crate::instruments::mod_trigger_lanes::begin_block(track, true);

        let live_events_present = !data.sequencer_stage.tracks[track].pending_live.is_empty();
        let live_held = !data.sequencer_stage.tracks[track].live_held_notes.is_empty();
        let active = transport_playing || live_held || live_events_present;

        if !active {
            // Transport stopped & no live audition keys held: remain idle/silent.
            if data.sequencer_stage.tracks[track].any_gate_open {
                data.sequencer_stage.tracks[track].any_gate_open = false;
                let seq = data.event_seq;
                data.event_seq = data.event_seq.wrapping_add(1);
                try_push_block_event(data, 0, seq, BlockEventKind::SeqGateOff { track_idx: track });
            }
            continue;
        }

        // Compute block-N clock anchor & per-sample increment, plus bar/loop
        // wrap flags for deterministic per-slot `SequencerResetMode`.
        let (bar_phase_start, bar_phase_inc, bar_wrapped, loop_wrapped) = if transport_playing {
            let phase = host_transport_clock.bar_phase as f64;
            let inc = host_transport_clock.bar_phase_increment as f64;
            let ts = &mut data.sequencer_stage.tracks[track];
            let bar_wrapped = ts.has_bar_phase && phase < ts.last_bar_phase - 0.5;
            ts.last_bar_phase = phase;
            ts.has_bar_phase = true;

            let num_steps = track_snap.params.num_steps.max(1);
            let pattern_bars =
                (track_snap.params.timebase.step_beats(num_steps) * num_steps as f64) / 4.0;
            let mut loop_wrapped = false;
            if pattern_bars > 1e-6 {
                ts.pattern_phase_bars += inc * nframes as f64;
                if ts.pattern_phase_bars + 1e-6 >= pattern_bars {
                    ts.pattern_phase_bars %= pattern_bars;
                    loop_wrapped = true;
                }
            }
            (phase, inc, bar_wrapped, loop_wrapped)
        } else {
            let ts = &mut data.sequencer_stage.tracks[track];
            let phase = ts.live_audition_bar_phase;
            ts.live_audition_bar_phase = (phase + live_bar_inc * nframes as f64).rem_euclid(1.0);
            (phase, live_bar_inc, false, false)
        };

        // 1. Extract incoming block events for `track` into `stream_a`.
        let base_note_offset = track_snap.instrument_base_note_offset;
        data.sequencer_stage.staged_scheduled.clear();
        data.sequencer_stage.stream_a.clear();

        // Drain live keyboard events recorded in this callback (at frame 0).
        let pending_live = std::mem::take(&mut data.sequencer_stage.tracks[track].pending_live);
        for live in pending_live {
            match live {
                LiveKeyEvent::NoteOn {
                    transpose,
                    velocity,
                } => {
                    let _ = data.sequencer_stage.stream_a.try_push(StreamEvent {
                        frame_offset: 0,
                        kind: StreamEventKind::IncomingLiveOn {
                            transpose,
                            pitch_hz: custom_pitch_hz(transpose, base_note_offset),
                            velocity: velocity.clamp(0.0, 1.0),
                        },
                    });
                }
                LiveKeyEvent::NoteOff { .. } => {
                    let _ = data.sequencer_stage.stream_a.try_push(StreamEvent {
                        frame_offset: 0,
                        kind: StreamEventKind::IncomingLiveOff,
                    });
                }
            }
        }

        // Pull this track's non-audition scheduled trigger events out of `data.block_events`
        // using pre-allocated `retained_block_events` (zero audio-thread allocations).
        data.sequencer_stage.retained_block_events.clear();
        for event in data.block_events.drain(..) {
            let matches_track = match &event.kind {
                BlockEventKind::Scheduled(scheduled)
                    if scheduled.event.audition_generation == 0 =>
                {
                    scheduled_trigger_track(scheduled) == Some(track)
                }
                _ => false,
            };
            if matches_track {
                if let BlockEventKind::Scheduled(scheduled) = event.kind {
                    if let Some((step, pitch_hz, velocity, gate_samples)) =
                        extract_scheduled_excitation(&scheduled, base_note_offset)
                    {
                        let staged_idx = data.sequencer_stage.staged_scheduled.len();
                        data.sequencer_stage.staged_scheduled.push(Some(scheduled));
                        let _ = data.sequencer_stage.stream_a.try_push(StreamEvent {
                            frame_offset: event.frame_offset.min((nframes - 1) as u32),
                            kind: StreamEventKind::IncomingScheduled {
                                staged_idx,
                                step,
                                pitch_hz,
                                velocity,
                                gate_samples,
                            },
                        });
                    } else {
                        data.sequencer_stage.retained_block_events.push(BlockEvent {
                            frame_offset: event.frame_offset,
                            seq: event.seq,
                            kind: BlockEventKind::Scheduled(scheduled),
                        });
                    }
                }
            } else {
                data.sequencer_stage.retained_block_events.push(event);
            }
        }
        std::mem::swap(
            &mut data.block_events,
            &mut data.sequencer_stage.retained_block_events,
        );

        data.sequencer_stage
            .stream_a
            .sort_unstable_by_key(|ev| ev.frame_offset);

        // Reset continuous mod accumulators for this track's chain.
        data.sequencer_stage.mod_written = [false; EXT_MOD_INPUT_COUNT];
        for lane in 0..EXT_MOD_INPUT_COUNT {
            data.sequencer_stage.mod_accum[lane][..nframes].fill(0.0);
        }

        // 2. Run each sequencer slot in chain order (`stream_a` -> `stream_b` -> swap).
        let slot_count = track_snap
            .sequencer_slots
            .len()
            .min(MAX_SEQ_SLOTS_PER_TRACK);
        for slot_idx in 0..slot_count {
            let slot_snap = &track_snap.sequencer_slots[slot_idx];
            if !slot_snap.is_active() {
                continue;
            }
            let Some(runtime_pos) = data.sequencer_stage.tracks[track]
                .runtimes
                .iter()
                .position(|r| r.slot_id == slot_snap.id)
            else {
                continue;
            };

            let stage = &mut *data.sequencer_stage;
            let track_state = &mut stage.tracks[track];
            let runtime = &mut track_state.runtimes[runtime_pos];

            let mut force_params_after_reset = false;
            if (bar_wrapped && slot_snap.reset_mode == SequencerResetMode::Bar)
                || (loop_wrapped && slot_snap.reset_mode == SequencerResetMode::Loop)
            {
                runtime.reset_dsp_state();
                force_params_after_reset = true;
            }

            let n_inputs = runtime.n_inputs.min(MAX_SEQ_INPUTS);
            let n_outputs = runtime.n_outputs.min(MAX_SEQ_OUTPUTS);
            for ch in 0..n_inputs {
                stage.in_bufs[ch][..nframes].fill(0.0);
            }
            for ch in 0..n_outputs {
                stage.out_bufs[ch][..nframes].fill(0.0);
            }

            // Build sample-accurate host inputs for this slot from `stage.stream_a`.
            // Synthesize canonical 6 host signal lanes first (`gate`, `pitch`,
            // `velocity`, `trigger`, `clock`, `clock_inc`) and external `ext1..4`.
            let mut gate_lane = [0.0f32; MAX_SEQ_FRAMES];
            let mut pitch_lane = [0.0f32; MAX_SEQ_FRAMES];
            let mut vel_lane = [0.0f32; MAX_SEQ_FRAMES];
            let mut trig_lane = [0.0f32; MAX_SEQ_FRAMES];

            let mut cur_gate = track_state.held_gate;
            let mut cur_pitch = track_state.held_pitch_hz;
            let mut cur_vel = track_state.held_velocity;
            let mut gate_rem = track_state.incoming_gate_remaining;

            let mut ev_cursor = 0usize;
            for frame in 0..nframes {
                let mut trig_pulse = 0.0f32;
                while ev_cursor < stage.stream_a.len()
                    && stage.stream_a[ev_cursor].frame_offset as usize == frame
                {
                    match stage.stream_a[ev_cursor].kind {
                        StreamEventKind::IncomingScheduled {
                            staged_idx,
                            pitch_hz,
                            velocity,
                            gate_samples,
                            ..
                        } => {
                            // Update the track's latch whenever a scheduled step excites the chain.
                            if let Some(scheduled) =
                                stage.staged_scheduled.get(staged_idx).and_then(Option::as_ref)
                            {
                                track_state.scheduled_latch = Some(Arc::clone(&scheduled.event));
                            }
                            // While live keyboard keys are actively held, keep DSP pitch/gate
                            // locked to the player's live notes instead of the background pattern.
                            if track_state.live_held_notes.is_empty() {
                                cur_pitch = pitch_hz;
                                cur_vel = velocity;
                                cur_gate = 1.0;
                                gate_rem = gate_samples;
                                trig_pulse = 1.0;
                            }
                        }
                        StreamEventKind::IncomingLiveOn {
                            transpose,
                            pitch_hz,
                            velocity,
                        } => {
                            track_state.live_latch = Some(LiveSequencerLatch {
                                transpose,
                                velocity,
                            });
                            cur_pitch = pitch_hz;
                            cur_vel = velocity;
                            cur_gate = 1.0;
                            gate_rem = f32::INFINITY;
                            trig_pulse = 1.0;
                        }
                        StreamEventKind::IncomingLiveOff => {
                            if track_state.live_held_notes.is_empty() {
                                cur_gate = 0.0;
                                gate_rem = 0.0;
                            } else if let Some(top) = track_state.live_held_notes.last() {
                                cur_pitch = custom_pitch_hz(top.transpose, base_note_offset);
                                cur_vel = top.velocity;
                            }
                        }
                        StreamEventKind::EmittedTrigger(emitted) => {
                            if let Some(vel) = emitted.velocity {
                                cur_vel = vel.clamp(0.0, 1.0);
                            }
                            if let Some((st, _)) = emitted.note_semitones {
                                cur_pitch = custom_pitch_hz(st, base_note_offset);
                            }
                            cur_gate = 1.0;
                            gate_rem = emitted
                                .duration_steps
                                .map(|steps| {
                                    let sps = track_snap.params.timebase.samples_per_step(
                                        sample_rate,
                                        bpm,
                                        track_snap.params.num_steps,
                                    ) as f32;
                                    (steps * sps).max(1.0)
                                })
                                .unwrap_or(if emitted.gate_controlled {
                                    f32::INFINITY
                                } else {
                                    (sample_rate * 0.05) as f32
                                });
                            trig_pulse = 1.0;
                        }
                        StreamEventKind::EmittedGateOff => {
                            cur_gate = 0.0;
                            gate_rem = 0.0;
                        }
                    }
                    ev_cursor += 1;
                }
                gate_lane[frame] = cur_gate;
                pitch_lane[frame] = cur_pitch;
                vel_lane[frame] = cur_vel;
                trig_lane[frame] = trig_pulse;

                if gate_rem.is_finite() && gate_rem > 0.0 {
                    gate_rem -= 1.0;
                    if gate_rem <= 0.0 {
                        cur_gate = 0.0;
                        gate_rem = 0.0;
                    }
                }
            }

            if slot_idx == 0 {
                track_state.held_gate = cur_gate;
                track_state.held_pitch_hz = cur_pitch;
                track_state.held_velocity = cur_vel;
                track_state.incoming_gate_remaining = gate_rem;
            }

            // Copy bound host signals & external mod lanes into `stage.in_bufs`.
            for &(ch, binding) in &runtime.input_bindings {
                if ch >= n_inputs {
                    continue;
                }
                match binding {
                    SeqInputBinding::Gate => stage.in_bufs[ch][..nframes].copy_from_slice(&gate_lane[..nframes]),
                    SeqInputBinding::Pitch => stage.in_bufs[ch][..nframes].copy_from_slice(&pitch_lane[..nframes]),
                    SeqInputBinding::Velocity => stage.in_bufs[ch][..nframes].copy_from_slice(&vel_lane[..nframes]),
                    SeqInputBinding::Trigger => stage.in_bufs[ch][..nframes].copy_from_slice(&trig_lane[..nframes]),
                    SeqInputBinding::Clock => {
                        for frame in 0..nframes {
                            stage.in_bufs[ch][frame] =
                                ((bar_phase_start + frame as f64 * bar_phase_inc).rem_euclid(1.0))
                                    as f32;
                        }
                    }
                    SeqInputBinding::ClockInc => {
                        stage.in_bufs[ch][..nframes].fill(bar_phase_inc as f32);
                    }
                    SeqInputBinding::ExtMod(ext_lane) => {
                        if let Some(block) = LaneBlock::read(track, ext_lane as usize) {
                            for frame in 0..nframes {
                                stage.in_bufs[ch][frame] = block.value(frame);
                            }
                        }
                    }
                }
            }

            // Collect sample-exact step boundaries for p-lock sub-slicing.
            let mut boundaries: ArrayVec<(usize, Option<usize>), 32> = ArrayVec::new();
            for ev in &stage.stream_a {
                if let StreamEventKind::IncomingScheduled { step: Some(step), .. } = ev.kind {
                    let f = (ev.frame_offset as usize).min(nframes - 1);
                    if let Some(last) = boundaries.last_mut() {
                        if last.0 == f {
                            last.1 = Some(step);
                            continue;
                        }
                    }
                    let _ = boundaries.try_push((f, Some(step)));
                }
            }

            // Ensure frame 0 has an initial slice (applying live defaults/macros if no step at 0).
            if boundaries.first().is_none_or(|(f, _)| *f != 0) {
                let mut with_zero: ArrayVec<(usize, Option<usize>), 32> = ArrayVec::new();
                let _ = with_zero.try_push((0, None));
                for b in boundaries {
                    let _ = with_zero.try_push(b);
                }
                boundaries = with_zero;
            }

            // Execute compiled DSP over each contiguous sub-slice `[start, end)`.
            for slice_idx in 0..boundaries.len() {
                let (start, step_at_start) = boundaries[slice_idx];
                let end = boundaries
                    .get(slice_idx + 1)
                    .map_or(nframes, |(next_f, _)| *next_f);
                if start >= end {
                    continue;
                }
                apply_slot_params_for_step(
                    runtime,
                    slot_snap,
                    &snapshot,
                    track,
                    slot_idx,
                    step_at_start,
                    force_params_after_reset && slice_idx == 0,
                );

                let slice_len = (end - start) as u32;
                let mut in_ptrs = [std::ptr::null::<f32>(); MAX_SEQ_INPUTS];
                let mut out_ptrs = [std::ptr::null_mut::<f32>(); MAX_SEQ_OUTPUTS];
                for ch in 0..n_inputs {
                    in_ptrs[ch] = unsafe { stage.in_bufs[ch].as_ptr().add(start) };
                }
                for ch in 0..n_outputs {
                    out_ptrs[ch] = unsafe { stage.out_bufs[ch].as_mut_ptr().add(start) };
                }
                unsafe {
                    invoke_dgen_process(
                        runtime.process_fn,
                        in_ptrs.as_ptr(),
                        out_ptrs.as_ptr(),
                        slice_len,
                        runtime.memory.as_mut_ptr(),
                        sample_rate as f32,
                    );
                }
            }

            // Extract emitted events and continuous modulation from `stage.out_bufs`.
            stage.stream_b.clear();

            // Resolve value-role channels once for this slot.
            let mut vel_ch: Option<usize> = None;
            let mut dur_ch: Option<usize> = None;
            let mut note_route: Option<(usize, NoteCombineMode)> = None;
            for route in &slot_snap.output_routes {
                if route.channel >= n_outputs {
                    continue;
                }
                match route.target {
                    SequencerOutputTarget::Velocity => vel_ch = Some(route.channel),
                    SequencerOutputTarget::Duration => dur_ch = Some(route.channel),
                    SequencerOutputTarget::Note { mode } => {
                        note_route = Some((route.channel, mode))
                    }
                    SequencerOutputTarget::ModLane { lane } => {
                        let lane_idx = lane as usize;
                        if lane_idx < EXT_MOD_INPUT_COUNT {
                            stage.mod_written[lane_idx] = true;
                            for frame in 0..nframes {
                                let v = stage.out_bufs[route.channel][frame];
                                if v.is_finite() {
                                    stage.mod_accum[lane_idx][frame] += v;
                                }
                            }
                        }
                    }
                    SequencerOutputTarget::Off
                    | SequencerOutputTarget::Trigger
                    | SequencerOutputTarget::Gate
                    | SequencerOutputTarget::RackMacro { .. } => {}
                }
            }

            // Detect triggers & gates if slot mode emits triggers (`Transform` or `Layer`)
            // and the track is actively playing or live keys are held.
            let emit_triggers = matches!(
                slot_snap.mode,
                SequencerChainMode::Transform | SequencerChainMode::Layer
            ) && (transport_playing || !track_state.live_held_notes.is_empty());

            for (route_idx, route) in slot_snap
                .output_routes
                .iter()
                .enumerate()
                .take(MAX_SEQ_ROUTES)
            {
                if route.channel >= n_outputs {
                    continue;
                }
                let is_gate = matches!(route.target, SequencerOutputTarget::Gate);
                let is_trig = matches!(route.target, SequencerOutputTarget::Trigger);
                if !is_gate && !is_trig {
                    continue;
                }

                let mut high = runtime.high[route_idx];
                let mut gate_open = runtime.gate_open[route_idx];
                for frame in 0..nframes {
                    let v = stage.out_bufs[route.channel][frame];
                    if high {
                        if v < REARM_THRESHOLD {
                            high = false;
                            if is_gate && gate_open {
                                gate_open = false;
                                track_state.any_gate_open = false;
                                if emit_triggers {
                                    let _ = stage.stream_b.try_push(StreamEvent {
                                        frame_offset: frame as u32,
                                        kind: StreamEventKind::EmittedGateOff,
                                    });
                                }
                            }
                        }
                        continue;
                    }
                    if v < RISE_THRESHOLD {
                        continue;
                    }
                    high = true;
                    if !emit_triggers {
                        continue;
                    }
                    let velocity = vel_ch.map(|ch| {
                        let s = stage.out_bufs[ch][frame];
                        if s.is_finite() { s.clamp(0.0, 1.0) } else { 1.0 }
                    });
                    let duration_steps = if is_gate {
                        None
                    } else {
                        dur_ch.map(|ch| {
                            let s = stage.out_bufs[ch][frame];
                            if s.is_finite() {
                                s.clamp(MIN_DURATION_STEPS, MAX_DURATION_STEPS)
                            } else {
                                1.0
                            }
                        })
                    };
                    let note_semitones = note_route.map(|(ch, mode)| {
                        let s = stage.out_bufs[ch][frame];
                        let st = if s.is_finite() { s.clamp(-96.0, 96.0) } else { 0.0 };
                        (st, mode)
                    });
                    if is_gate {
                        gate_open = true;
                        track_state.any_gate_open = true;
                    }
                    let base_midi =
                        69.0 + 12.0 * (pitch_lane[frame].max(1.0) / 440.0).log2();
                    let midi_note = resolve_visual_midi_note(
                        base_midi,
                        note_semitones,
                        slot_snap.quantize,
                        &track_state.live_held_notes,
                        track_state.scheduled_latch.as_deref(),
                        track_snap.params.fts_scale,
                        &track_snap.params.tuning,
                    );
                    let sps = track_snap.params.timebase.samples_per_step(
                        sample_rate,
                        bpm,
                        track_snap.params.num_steps,
                    ) as f32;
                    let duration_secs = duration_steps
                        .map(|steps| (steps * sps / sample_rate.max(1.0) as f32).clamp(0.03, 4.0))
                        .unwrap_or(0.18);
                    push_sequencer_visual_event(SequencerVisualEvent {
                        slot_id: slot_snap.id,
                        midi_note: midi_note.clamp(0.0, 127.0),
                        velocity: velocity.unwrap_or(0.85),
                        duration_secs,
                        sample_pos: block_sample_start.saturating_add(frame as u64),
                        sample_rate: sample_rate.round().max(1.0) as u32,
                    });
                    let _ = stage.stream_b.try_push(StreamEvent {
                        frame_offset: frame as u32,
                        kind: StreamEventKind::EmittedTrigger(SeqTriggerEvent {
                            track_idx: track,
                            velocity,
                            duration_steps,
                            note_semitones,
                            quantize: slot_snap.quantize,
                            gate_controlled: is_gate,
                        }),
                    });
                }
                runtime.high[route_idx] = high;
                runtime.gate_open[route_idx] = gate_open;
            }

            // Combine incoming `stream_a` with emitted `stream_b` according to `slot_snap.mode`.
            match slot_snap.mode {
                SequencerChainMode::Transform => {
                    stage.stream_b.sort_unstable_by_key(|ev| ev.frame_offset);
                    std::mem::swap(&mut stage.stream_a, &mut stage.stream_b);
                }
                SequencerChainMode::Layer => {
                    for ev in stage.stream_b.drain(..) {
                        let _ = stage.stream_a.try_push(ev);
                    }
                    stage.stream_a.sort_unstable_by_key(|ev| ev.frame_offset);
                }
                SequencerChainMode::ModOnly | SequencerChainMode::Bypass => {
                    // Incoming stream passes through untouched.
                }
            }
        }

        // 3. Publish continuous `@role mod` buffers into `seq_mod_lanes` BEFORE `render_chunk`.
        for lane in 0..EXT_MOD_INPUT_COUNT {
            if data.sequencer_stage.mod_written[lane] {
                seq_mod_lanes::publish(
                    track,
                    lane,
                    &data.sequencer_stage.mod_accum[lane][..nframes],
                );
            }
        }

        // 4. Push final outgoing `stream_a` events into `data.block_events` for block `N`.
        let final_events: ArrayVec<StreamEvent, MAX_TRACK_EVENTS_PER_BLOCK> =
            data.sequencer_stage.stream_a.drain(..).collect();
        for ev in final_events {
            let seq = data.event_seq;
            data.event_seq = data.event_seq.wrapping_add(1);
            match ev.kind {
                StreamEventKind::IncomingScheduled { staged_idx, .. } => {
                    if let Some(scheduled) = data
                        .sequencer_stage
                        .staged_scheduled
                        .get_mut(staged_idx)
                        .and_then(Option::take)
                    {
                        try_push_block_event(
                            data,
                            ev.frame_offset,
                            seq,
                            BlockEventKind::Scheduled(scheduled),
                        );
                    }
                }
                StreamEventKind::EmittedTrigger(trigger) => {
                    try_push_block_event(
                        data,
                        ev.frame_offset,
                        seq,
                        BlockEventKind::SeqTrigger(trigger),
                    );
                }
                StreamEventKind::EmittedGateOff => {
                    try_push_block_event(
                        data,
                        ev.frame_offset,
                        seq,
                        BlockEventKind::SeqGateOff { track_idx: track },
                    );
                }
                StreamEventKind::IncomingLiveOn { .. } | StreamEventKind::IncomingLiveOff => {
                    // Live notes in `Layer`/`ModOnly` were already dispatched by `callback.rs`;
                    // in `Transform` mode they were consumed to excite the sequencer.
                }
            }
        }
        data.sequencer_stage.staged_scheduled.clear();
    }
}

/// Collect sorted, deduplicated chord transposes (semitones from C4) from a
/// `ScheduledChordData` + `resolved_transpose`.
fn collect_sorted_chord_tones(
    chord: &ScheduledChordData,
    resolved_transpose: f32,
) -> ArrayVec<f32, MAX_VOICES> {
    let mut tones: ArrayVec<f32, MAX_VOICES> = ArrayVec::new();
    let count = chord.count.min(MAX_VOICES);
    if count < 2 {
        return tones;
    }
    for i in 0..count {
        let t = resolved_chord_transpose(chord.notes[i], chord.step_transpose, resolved_transpose);
        let _ = tones.try_push(t);
    }
    tones.sort_unstable_by(|a, b| a.total_cmp(b));
    let mut unique: ArrayVec<f32, MAX_VOICES> = ArrayVec::new();
    for t in tones {
        if unique.last().is_none_or(|prev| (t - *prev).abs() > 0.01) {
            let _ = unique.try_push(t);
        }
    }
    unique
}

/// Index into sorted chord tones (wrapping across octaves), clamped to C1..C7 (`-36..+36` st).
fn pick_chord_tone_transpose(tones: &[f32], index: i32) -> f32 {
    let n = tones.len() as i32;
    let idx = index.rem_euclid(n) as usize;
    let oct = index.div_euclid(n);
    (tones[idx] + (oct * 12) as f32).clamp(-36.0, 36.0)
}

/// Resolve the MIDI pitch published to the live `:sequencer-notes` telemetry feed,
/// matching [`apply_seq_overrides`] for `Semitone`/`Raw`, `ChordTone`, and FTS.
fn resolve_visual_midi_note(
    base_midi: f32,
    note_semitones: Option<(f32, NoteCombineMode)>,
    quantize: SequencerPitchQuantize,
    live_held_notes: &[LiveSequencerLatch],
    scheduled_latch: Option<&ScheduledEvent>,
    fts_scale: usize,
    tuning: &crate::scale::TrackTuning,
) -> f32 {
    let Some((semitones, mode)) = note_semitones else {
        return base_midi;
    };
    let effective = match quantize {
        SequencerPitchQuantize::Semitone => semitones.round(),
        SequencerPitchQuantize::Raw => semitones,
    };
    match mode {
        NoteCombineMode::ChordTone => {
            let mut tones: ArrayVec<f32, MAX_VOICES> = ArrayVec::new();
            if live_held_notes.len() >= 2 {
                for n in live_held_notes {
                    let _ = tones.try_push(n.transpose);
                }
                tones.sort_unstable_by(|a, b| a.total_cmp(b));
            } else if live_held_notes.is_empty() {
                if let Some(
                    ScheduledEventKind::ResolvedTrigger {
                        resolved, chord, ..
                    }
                    | ScheduledEventKind::NetworkTrigger {
                        resolved, chord, ..
                    },
                ) = scheduled_latch.map(|e| &e.kind)
                {
                    tones = collect_sorted_chord_tones(chord, resolved.transpose);
                }
            }
            if tones.len() >= 2 {
                return 60.0 + pick_chord_tone_transpose(&tones, semitones.round() as i32);
            }
            let raw_t = ((base_midi - 60.0) + effective).clamp(-36.0, 36.0);
            if fts_scale != crate::scale::SCALE_OFF {
                60.0 + crate::scale::quantize(raw_t, fts_scale, tuning)
            } else {
                60.0 + raw_t
            }
        }
        NoteCombineMode::Add => {
            let raw_t = (base_midi - 60.0) + effective;
            if fts_scale != crate::scale::SCALE_OFF {
                60.0 + crate::scale::quantize(raw_t, fts_scale, tuning)
            } else {
                60.0 + raw_t
            }
        }
        NoteCombineMode::Replace => {
            if fts_scale != crate::scale::SCALE_OFF {
                60.0 + crate::scale::quantize(effective, fts_scale, tuning)
            } else {
                60.0 + effective
            }
        }
    }
}

fn apply_seq_overrides(
    snapshot: &SequencerSnapshot,
    event: SeqTriggerEvent,
    mut resolved: crate::accumulator::ResolvedStep,
    mut chord: ScheduledChordData,
) -> (crate::accumulator::ResolvedStep, ScheduledChordData) {
    if let Some(velocity) = event.velocity {
        resolved.velocity = velocity.clamp(0.0, 1.0);
    }
    if let Some(steps) = event.duration_steps {
        let clamped = steps.clamp(MIN_DURATION_STEPS, MAX_DURATION_STEPS);
        resolved.duration = clamped;
        for duration in &mut chord.durations[..chord.count.min(MAX_VOICES)] {
            if *duration > 0.0 {
                *duration = clamped;
            }
        }
    }
    if let Some((semitones, mode)) = event.note_semitones {
        let effective = match event.quantize {
            SequencerPitchQuantize::Semitone => semitones.round(),
            SequencerPitchQuantize::Raw => semitones,
        };
        match mode {
            NoteCombineMode::ChordTone => {
                let tones = collect_sorted_chord_tones(&chord, resolved.transpose);
                if tones.len() >= 2 {
                    resolved.transpose =
                        pick_chord_tone_transpose(&tones, semitones.round() as i32);
                    chord.count = 0;
                    // Exact chord tone already chosen — preserve it even for borrowed chords.
                    return (resolved, chord);
                }
                resolved.transpose = (resolved.transpose + effective).clamp(-36.0, 36.0);
                chord.count = 0;
                return crate::scheduler::fit_mod_trigger_to_scale(
                    snapshot,
                    event.track_idx,
                    resolved,
                    chord,
                );
            }
            NoteCombineMode::Add => {
                resolved.transpose += effective;
                return crate::scheduler::fit_mod_trigger_to_scale(
                    snapshot,
                    event.track_idx,
                    resolved,
                    chord,
                );
            }
            NoteCombineMode::Replace => {
                resolved.transpose = effective;
                chord.count = 0;
                return crate::scheduler::fit_mod_trigger_to_scale(
                    snapshot,
                    event.track_idx,
                    resolved,
                    chord,
                );
            }
        }
    }
    (resolved, chord)
}

/// Build a polyphonic `(ResolvedStep, ScheduledChordData)` from currently held
/// live keyboard notes, matching piano-roll chord representation.
fn apply_live_held_notes_to_defaults(
    held: &[LiveSequencerLatch],
    resolved: &mut crate::accumulator::ResolvedStep,
    chord: &mut ScheduledChordData,
) {
    if held.is_empty() {
        return;
    }
    let mut sorted: ArrayVec<LiveSequencerLatch, MAX_VOICES> = ArrayVec::new();
    for &entry in held.iter().take(MAX_VOICES) {
        let _ = sorted.try_push(entry);
    }
    sorted.sort_unstable_by(|a, b| a.transpose.total_cmp(&b.transpose));
    let latest_vel = held.last().map_or(1.0, |n| n.velocity.clamp(0.0, 1.0));
    resolved.transpose = sorted[0].transpose;
    resolved.velocity = latest_vel;
    if sorted.len() > 1 {
        chord.count = sorted.len();
        chord.step_transpose = sorted[0].transpose;
        for (i, entry) in sorted.iter().enumerate() {
            chord.notes[i] = entry.transpose;
            chord.durations[i] = resolved.duration;
            chord.delays[i] = 0.0;
        }
    } else {
        chord.count = 0;
    }
}

/// Dispatch one sequencer-emitted trigger at `frame_offset` in block `N`.
pub(super) fn dispatch_seq_trigger(
    data: &mut AudioCallbackData,
    frame_offset: u32,
    event: SeqTriggerEvent,
) {
    let track = event.track_idx;
    if track >= data.state.active_track_count() || track >= MAX_TRACKS {
        return;
    }
    let snapshot = Arc::clone(&data.scheduler_snapshot);
    let live_held = data.sequencer_stage.tracks[track].live_held_notes.clone();
    let latch = data.sequencer_stage.tracks[track].scheduled_latch.clone();
    let live_latch = data.sequencer_stage.tracks[track].live_latch;

    // Live keyboard notes/chords currently held ALWAYS take priority over
    // a background pattern latch so live playing & recording hear what you press.
    if !live_held.is_empty() {
        let Some(mut defaults) = crate::scheduler::default_mod_trigger(&snapshot, track) else {
            return;
        };
        apply_live_held_notes_to_defaults(&live_held, &mut defaults.resolved, &mut defaults.chord);
        let params = &snapshot.tracks[track].params;
        let samples_per_step = params.timebase.samples_per_step(
            data.sample_rate,
            snapshot.transport.bpm.max(1) as f64,
            params.num_steps,
        ) as f32;
        let (resolved, chord) =
            apply_seq_overrides(&snapshot, event, defaults.resolved, defaults.chord);
        dispatch_scheduled_network_step(
            data,
            frame_offset,
            track,
            None,
            samples_per_step,
            resolved,
            chord,
            &[],
            &defaults.instrument_params,
            &ScheduledInstrumentTensorParams::new(),
            defaults.sampler_params,
            defaults.voice_policy,
            defaults.instrument_fingerprint,
            [None; RACK_MACRO_COUNT],
            &ScheduledRackSlotParams::new(),
        );
        return;
    }

    match latch.as_deref().map(|latched| &latched.kind) {
        Some(ScheduledEventKind::ResolvedTrigger {
            step,
            samples_per_step,
            resolved,
            chord,
            effect_params,
            instrument_params,
            instrument_tensor_params,
            sampler_params,
            voice_policy,
            instrument_fingerprint,
            rack_macro_values,
            rack_slot_params,
            ..
        }) => {
            let (resolved, chord) = apply_seq_overrides(&snapshot, event, *resolved, *chord);
            dispatch_scheduled_step(
                data,
                frame_offset,
                track,
                *step,
                *samples_per_step,
                resolved,
                chord,
                effect_params,
                instrument_params,
                instrument_tensor_params,
                *sampler_params,
                *voice_policy,
                *instrument_fingerprint,
                *rack_macro_values,
                rack_slot_params,
            );
        }
        Some(ScheduledEventKind::NetworkTrigger {
            seed,
            samples_per_step,
            resolved,
            chord,
            effect_params,
            instrument_params,
            instrument_tensor_params,
            sampler_params,
            voice_policy,
            instrument_fingerprint,
            rack_macro_values,
            rack_slot_params,
            ..
        }) => {
            let (resolved, chord) = apply_seq_overrides(&snapshot, event, *resolved, *chord);
            dispatch_scheduled_network_step(
                data,
                frame_offset,
                track,
                seed.map(|(_, step)| step),
                *samples_per_step,
                resolved,
                chord,
                effect_params,
                instrument_params,
                instrument_tensor_params,
                *sampler_params,
                *voice_policy,
                *instrument_fingerprint,
                *rack_macro_values,
                rack_slot_params,
            );
        }
        _ => {
            let Some(mut defaults) = crate::scheduler::default_mod_trigger(&snapshot, track) else {
                return;
            };
            if let Some(live) = live_latch {
                defaults.resolved.transpose = live.transpose;
                defaults.resolved.velocity = live.velocity.clamp(0.0, 1.0);
            }
            let params = &snapshot.tracks[track].params;
            let samples_per_step = params.timebase.samples_per_step(
                data.sample_rate,
                snapshot.transport.bpm.max(1) as f64,
                params.num_steps,
            ) as f32;
            let (resolved, chord) =
                apply_seq_overrides(&snapshot, event, defaults.resolved, defaults.chord);
            dispatch_scheduled_network_step(
                data,
                frame_offset,
                track,
                None,
                samples_per_step,
                resolved,
                chord,
                &[],
                &defaults.instrument_params,
                &ScheduledInstrumentTensorParams::new(),
                defaults.sampler_params,
                defaults.voice_policy,
                defaults.instrument_fingerprint,
                [None; RACK_MACRO_COUNT],
                &ScheduledRackSlotParams::new(),
            );
        }
    }
}

/// Dispatch one `@role gate` falling edge at `frame_offset` in block `N`.
pub(super) fn dispatch_seq_gate_off(
    data: &mut AudioCallbackData,
    block_start_sample: u64,
    frame_offset: u32,
    track_idx: usize,
) {
    let release_sample = block_start_sample.saturating_add(frame_offset as u64);
    release_track_active_voices(data, track_idx, release_sample, frame_offset);
}

#[cfg(test)]
#[path = "sequencer_stage_tests.rs"]
mod tests;
