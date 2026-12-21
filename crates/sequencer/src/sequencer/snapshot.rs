use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::Arc;

use crate::effects::{EffectDescriptor, EffectSlotSnapshot};
use crate::graph::ProjectGraphOverrides;
use crate::macro_engine::MacroParamKey;
use crate::neural::ProjectNeuralNetwork;

use super::data::{
    BusId, CustomInstrumentRunMode, InstrumentType, ModConnection, StepParam, SwingResolution,
    Timebase, TrackParamsSnapshot, TrackSendBaseline, TrackSendRuntimeTarget, TrackSendSnapshot,
    BARS_PER_PATTERN, MAX_STEPS, MAX_TRACKS, NUM_PARAMS,
};
use super::state::{
    RackTrackSnapshot, SceneSlotStore, SequencerSlotSnapshot, SequencerState, TrackPatternData,
};

#[derive(Clone, Debug)]
pub struct SequencerTransportSnapshot {
    pub bpm: u32,
    pub playing: bool,
    pub current_pattern: usize,
    pub pattern_epoch: u64,
    pub topology_epoch: u64,
    pub num_tracks: usize,
    /// `TransportState::track_launch_generations` at capture.
    pub track_launch_generations: [u32; MAX_TRACKS],
}

#[derive(Clone, Debug)]
pub struct SequencerStepSnapshot {
    pub active: bool,
    pub neural_reset: bool,
    pub params: [f32; NUM_PARAMS],
    pub chord: Vec<f32>,
    pub chord_durations: Vec<f32>,
    pub chord_delays: Vec<f32>,
    pub timebase_override: Option<Timebase>,
    pub swing_override: Option<f32>,
    pub swing_resolution_override: Option<SwingResolution>,
    pub track_send_plocks: Vec<TrackSendSnapshot>,
}

impl SequencerStepSnapshot {
    pub(super) fn capture(state: &SequencerState, track: usize, step: usize) -> Self {
        Self::capture_with_sends(state, track, step,
            state.pattern.track_send_plocks[track].step_snapshot(step))
    }

    fn capture_with_sends(
        state: &SequencerState,
        track: usize,
        step: usize,
        track_send_plocks: Vec<TrackSendSnapshot>,
    ) -> Self {
        let mut params = [0.0f32; NUM_PARAMS];
        for param in StepParam::ALL {
            params[param.index()] = state.pattern.step_data[track].get(step, param);
        }
        let chord_count = state.pattern.chord_data[track].count(step);
        let mut chord = Vec::with_capacity(chord_count);
        let mut chord_durations = Vec::with_capacity(chord_count);
        let mut chord_delays = Vec::with_capacity(chord_count);
        for note_idx in 0..chord_count {
            chord.push(state.pattern.chord_data[track].get(step, note_idx));
            chord_durations.push(state.pattern.chord_data[track].get_duration(step, note_idx));
            chord_delays.push(state.pattern.chord_data[track].get_delay(step, note_idx));
        }
        Self {
            active: state.pattern.patterns[track].is_active(step),
            neural_reset: state.pattern.neural_reset_patterns[track].is_active(step),
            params,
            chord,
            chord_durations,
            chord_delays,
            timebase_override: state.pattern.timebase_plocks[track].get(step),
            swing_override: state.pattern.swing_plocks[track].get(step),
            swing_resolution_override: state.pattern.swing_resolution_plocks[track].get(step),
            track_send_plocks,
        }
    }
}

#[derive(Clone, Debug)]
pub struct SequencerTrackSnapshot {
    pub params: TrackParamsSnapshot,
    pub scene_silenced: bool,
    pub instrument_type: InstrumentType,
    pub instrument_run_mode: CustomInstrumentRunMode,
    pub instrument_base_note_offset: f32,
    pub engine_id: Option<usize>,
    pub rack_track: Option<RackTrackSnapshot>,
    pub process_chain: crate::process::TrackProcessChain,
    pub effect_descriptors: Vec<EffectDescriptor>,
    pub effect_slots: Vec<EffectSlotSnapshot>,
    pub midi_fx_slots: Vec<EffectSlotSnapshot>,
    pub sequencer_slots: Vec<SequencerSlotSnapshot>,
    pub instrument_descriptor: EffectDescriptor,
    pub instrument_slot: EffectSlotSnapshot,
    pub track_send_runtime_targets: Vec<TrackSendRuntimeTarget>,
    /// Live mixer baselines paired with the immutable runtime targets above.
    /// The cells outlive queued events and update without snapshot publication.
    pub track_send_live_baselines: Vec<(BusId, Arc<TrackSendBaseline>)>,
    /// This pattern's per-bar transpose (Cirklon P3 bar XPOSE), one semitone
    /// value per 16-step page. The scheduler folds `bar_transposes[step /
    /// STEPS_PER_PAGE]` into the resolved transpose before the process chain
    /// runs, so processes see (and can grab) the transposed note.
    pub bar_transposes: [f32; BARS_PER_PATTERN],
    pub steps: Vec<SequencerStepSnapshot>,
    /// The `(device_slot, param_idx)` params whose defaults the live macro
    /// layer (macros, scene push / scene morph) replaced at capture, -1 for
    /// the instrument slot. The scheduler reports their values on each ON
    /// trigger to the live p-lock stream (`transport.plock-events`).
    pub macro_override_params: Vec<(i32, u32)>,
}

#[derive(Clone, Debug)]
pub struct SequencerSnapshot {
    pub transport: SequencerTransportSnapshot,
    pub tracks: Vec<Arc<SequencerTrackSnapshot>>,
    pub mod_connections: Vec<ModConnection>,
    pub neural_networks: Vec<ProjectNeuralNetwork>,
    pub graph_overrides: Vec<ProjectGraphOverrides>,
    /// Drum-rack member lists at capture time, for resolving rack-owned graph
    /// sequencers' member-relative routes (`crate::graph::resolve_rack_member_routes`).
    pub rack_memberships: Vec<crate::graph::RackMembership>,
    /// Drum-rack pad variants resolved against this snapshot's instruments
    /// (docs/rack-pad-variants-spec.md §3.3); read by the audio thread when a
    /// hit names a variant.
    pub pad_variants: Arc<crate::sequencer::pad_variants::PadVariantOverlays>,
    /// The kits (rack group ids) the scene this snapshot plays switches off
    /// (docs/rig-spec.md §6): their member tracks are `scene_silenced` and
    /// their rack-owned graphs and generators do not run. Set by
    /// [`Self::apply_scene_parking`] (`sequencer/state/parking.rs`).
    pub parked_racks: Vec<u64>,
    /// The project-owned instances the scene this snapshot plays switches
    /// off (docs/rig-spec.md §10): their graphs and generators do not run and
    /// the process slots they own are disabled. Set by
    /// [`Self::apply_scene_parking`] (`sequencer/state/parking.rs`);
    /// sorted, so a gate is a binary search.
    pub parked_instances: Vec<u64>,
    /// Pre-resolved rack groove per track, indexed like `tracks` (entries
    /// past its end, and `None`, mean no groove: today's timing bit for bit).
    /// Built when rack config or membership changes, so the hot path never
    /// looks a groove up by pad note (docs/rack-groove-spec.md).
    pub track_grooves: Arc<Vec<Option<crate::groove::TrackGrooveSnapshot>>>,
    /// The groove table of EVERY scene, by scene position: a rack plays the
    /// groove of the clip each scene points at (its own, else the rack's).
    /// Like `scene_slot_table`, a chunk scheduled from a prebuilt snapshot
    /// reads its scene's entry here (`with_live_rack_config`), so a clip
    /// launch switches grooves on the same boundary sample as its patterns.
    /// Empty when no clip has its own groove: every scene plays
    /// `track_grooves`.
    pub scene_track_grooves: Arc<Vec<Arc<Vec<Option<crate::groove::TrackGrooveSnapshot>>>>>,
    pub scene_slots: SceneSlotStore,
    /// Live scene-slot overrides for EVERY scene, indexed by scene position.
    ///
    /// `scene_slots` above is only the capturing scene's store. A chunk that
    /// schedules from a prebuilt snapshot — a song row, or a quantized launch
    /// awaiting its mirror — froze its slots at preflight, so a slot written
    /// while that song plays would never reach the tick. Readers resolve
    /// through this table (see `scene_slots_for_chunk`) so the frozen copy is
    /// never the value a generator observes. Shared by `Arc` so the
    /// copy-on-write single-track publish carries it forward untouched.
    ///
    /// Each entry is itself shared: the scheduler selects one per chunk
    /// boundary, and a refcount bump keeps that off the audio thread's
    /// allocation path.
    pub scene_slot_table: Arc<Vec<Arc<SceneSlotStore>>>,
    pub process_trace: bool,
    /// Instrument descriptors by engine id, for naming rack-slot instrument
    /// params at landing (see [`Self::rack_slot_instrument_descriptor`]).
    pub engine_instrument_descriptors: Arc<Vec<EffectDescriptor>>,
    /// The live macro layer (scene pushes, macros) folded into `tracks`, on
    /// the LIVE session snapshot only (empty on prebuilt ones). Prebuilt
    /// song-row snapshots are frozen at preflight, so the scheduler folds
    /// this table into them per chunk ([`Self::with_macro_overrides`]):
    /// without it a push reverts at every row boundary and note-on.
    pub macro_overrides: Arc<HashMap<MacroParamKey, f32>>,
    /// The recorded pushes about to play (live snapshot only), folded into
    /// prebuilt chunks at each chunk's beat (`ScenePushSchedule::fold_at`).
    pub scene_push_schedule: Option<Arc<crate::sequencer::ScenePushSchedule>>,
}

impl SequencerSnapshot {
    /// This (prebuilt) snapshot with the live macro layer `overrides`
    /// folded into the tracks it names, as the live snapshot folds it: the
    /// overridden params' defaults are what every note-on stamps. Tracks
    /// no override names stay shared.
    pub fn with_macro_overrides(&self, overrides: &HashMap<MacroParamKey, f32>) -> Self {
        let mut patched = self.clone();
        patched.apply_macro_overrides(overrides);
        patched
    }

    /// [`Self::with_macro_overrides`] in place.
    pub fn apply_macro_overrides(&mut self, overrides: &HashMap<MacroParamKey, f32>) {
        let touched = self.macro_override_tracks(overrides);
        for (track_idx, track) in self.tracks.iter_mut().enumerate() {
            if touched[track_idx] {
                apply_track_macro_overrides(track_idx, Arc::make_mut(track), overrides);
            }
        }
    }

    /// Whether folding `overrides` changes any track.
    pub fn macro_overrides_touch_tracks(&self, overrides: &HashMap<MacroParamKey, f32>) -> bool {
        !overrides.is_empty() && self.macro_override_tracks(overrides).contains(&true)
    }

    /// Per track, whether `overrides` holds a key
    /// [`apply_track_macro_overrides`] applies to it.
    fn macro_override_tracks(&self, overrides: &HashMap<MacroParamKey, f32>) -> Vec<bool> {
        let mut touched = vec![false; self.tracks.len()];
        for key in overrides.keys() {
            let track = match key {
                MacroParamKey::Node { track, .. }
                | MacroParamKey::Instrument { track, .. }
                | MacroParamKey::Effect { track, .. }
                | MacroParamKey::RackMacro { track, .. }
                | MacroParamKey::BusSend { track, .. } => *track,
                _ => continue,
            };
            if let Some(slot) = touched.get_mut(track) {
                *slot = true;
            }
        }
        touched
    }

    /// The rack groove `track` plays through, if any.
    #[inline]
    pub fn track_groove(&self, track: usize) -> Option<&crate::groove::TrackGrooveSnapshot> {
        self.track_grooves.get(track).and_then(Option::as_ref)
    }

    /// How far ahead of the audio the scheduler must discover trigs so rack
    /// grooves can play them early (rack groove spec §Early hits), in beats.
    /// Zero when no groove moves anything early.
    pub fn groove_early_lead_beats(&self) -> f64 {
        self.groove_tables()
            .map(|table| crate::groove::max_early_lead_beats(table))
            .fold(0.0, f64::max)
    }

    /// The current table and every scene's: the leads must cover a chunk
    /// that crosses into another scene's (more pushed) groove.
    fn groove_tables(
        &self,
    ) -> impl Iterator<Item = &Arc<Vec<Option<crate::groove::TrackGrooveSnapshot>>>> {
        std::iter::once(&self.track_grooves).chain(
            self.scene_track_grooves
                .iter()
                .filter(|table| !Arc::ptr_eq(table, &self.track_grooves)),
        )
    }

    /// The groove table for a chunk of scene `scene` (its
    /// `transport.current_pattern`): that scene's, else the current one.
    pub fn scene_groove_table(
        &self,
        scene: usize,
    ) -> &Arc<Vec<Option<crate::groove::TrackGrooveSnapshot>>> {
        self.scene_track_grooves.get(scene).unwrap_or(&self.track_grooves)
    }

    /// How far after its straight boundary a rack groove can move a trig, in
    /// beats: how far back a mid-play resync looks for late hits it would
    /// otherwise lose (rack groove spec §Early hits). Zero when no groove
    /// moves anything late.
    pub fn groove_late_lead_beats(&self) -> f64 {
        self.groove_tables()
            .map(|table| crate::groove::max_late_lead_beats(table))
            .fold(0.0, f64::max)
    }

    /// Resolve the published rack pad variants against this snapshot's
    /// instruments (docs/rack-pad-variants-spec.md §3.3).
    pub(super) fn resolve_pad_variants(&mut self, state: &SequencerState) {
        let published = state.rack_pad_variants();
        self.pad_variants = if published.is_empty() {
            Arc::new(Default::default())
        } else {
            Arc::new(crate::sequencer::pad_variants::resolve_overlays(self, &published))
        };
    }

    /// The instrument descriptor a rack slot plays: the builtin sampler's, or
    /// its engine's from the registry table. `None` for an empty slot or an
    /// engine the table does not know yet.
    pub fn rack_slot_instrument_descriptor<'a>(
        &'a self,
        slot: &crate::sequencer::RackSlotSnapshot,
    ) -> Option<&'a EffectDescriptor> {
        static SAMPLER: std::sync::OnceLock<EffectDescriptor> = std::sync::OnceLock::new();
        match slot.instrument_type {
            InstrumentType::Sampler => Some(SAMPLER.get_or_init(EffectDescriptor::builtin_sampler)),
            InstrumentType::Custom | InstrumentType::Modulator => self
                .engine_instrument_descriptors
                .get(slot.track_sound_state.engine_id?),
            InstrumentType::Empty | InstrumentType::Audio | InstrumentType::Rack => None,
        }
    }

    pub fn empty() -> Self {
        Self {
            transport: SequencerTransportSnapshot {
                bpm: 0,
                playing: false,
                current_pattern: 0,
                pattern_epoch: 0,
                topology_epoch: 0,
                num_tracks: 0,
                track_launch_generations: [0; MAX_TRACKS],
            },
            tracks: Vec::new(),
            mod_connections: Vec::new(),
            neural_networks: Vec::new(),
            graph_overrides: Vec::new(),
            rack_memberships: Vec::new(),
            pad_variants: Arc::new(Default::default()),
            parked_racks: Vec::new(),
            parked_instances: Vec::new(),
            track_grooves: Arc::new(Vec::new()),
            scene_track_grooves: Arc::new(Vec::new()),
            scene_slots: SceneSlotStore::default(),
            scene_slot_table: Arc::new(Vec::new()),
            process_trace: false,
            engine_instrument_descriptors: Arc::new(Vec::new()),
            macro_overrides: Arc::new(HashMap::new()),
            scene_push_schedule: None,
        }
    }

    pub fn capture(state: &SequencerState) -> Self {
        let num_tracks = state.active_track_count();
        let current_pattern = state.current_scene_index();
        let transport = SequencerTransportSnapshot {
            bpm: state.transport.bpm.load(Ordering::Relaxed),
            playing: state.transport.playing.load(Ordering::Relaxed),
            current_pattern,
            pattern_epoch: state.transport.pattern_epoch.load(Ordering::Relaxed),
            topology_epoch: state.transport.topology_epoch.load(Ordering::Relaxed),
            num_tracks,
            track_launch_generations: state.track_launch_generations(),
        };
        let mut tracks = Vec::with_capacity(num_tracks);
        // Fetched before the process-chains lock: scene launches lock scenes
        // before restoring per-track chains, so keep the opposite nesting out
        // of this path.
        // The playing scene owns which rack slots play (docs/rig-spec.md
        // §3.2); the live mirror keeps the patterns' stored flags. Read with
        // the process chain, under one scenes lock, before the rack lock.
        let (project_process_chain, slot_enables, parking) = state.capture_scene_track_inputs();
        let live_rack_tracks = state.pattern.rack_tracks.lock().unwrap();
        let live_process_chains = state.pattern.process_chains.lock().unwrap();
        let live_project_lane_overrides =
            state.pattern.project_process_lane_overrides.lock().unwrap();
        let (effect_descriptors_by_track, instrument_descriptors) =
            state.scratch_runtime_descriptors();

        for track_idx in 0..num_tracks {
            tracks.push(capture_live_track(
                state,
                track_idx,
                &project_process_chain,
                resolved_live_rack(
                    &live_rack_tracks,
                    track_idx,
                    slot_enables.get(track_idx).and_then(Option::as_ref),
                ),
                live_process_chains.get(track_idx),
                live_project_lane_overrides.get(track_idx),
                effect_descriptors_by_track.get(track_idx).cloned(),
                instrument_descriptors.get(track_idx).cloned(),
            ));
        }

        let macro_overrides = state.live_macro_overrides();
        apply_macro_overrides(&mut tracks, &macro_overrides);
        let tracks = tracks.into_iter().map(Arc::new).collect();
        let (mod_connections, neural_networks, graph_overrides) = state.current_scene_metadata();
        let scene_slots = state.current_scene_slots();
        let scene_slot_table = Arc::new(state.scene_slot_table());

        let mut snapshot = Self {
            transport,
            tracks,
            mod_connections,
            neural_networks,
            graph_overrides,
            rack_memberships: state.rack_memberships(),
            pad_variants: Arc::new(Default::default()),
            parked_racks: Vec::new(),
            parked_instances: Vec::new(),
            track_grooves: state.track_grooves(),
            scene_track_grooves: Arc::new(state.scene_track_grooves()),
            scene_slots,
            scene_slot_table,
            process_trace: state.process_trace_enabled(),
            engine_instrument_descriptors: state.engine_instrument_descriptors(),
            macro_overrides,
            scene_push_schedule: state.scene_push_schedule(),
        };
        // The playing scene's switched-off kits and project-owned
        // instances (docs/rig-spec.md §6, §10).
        snapshot.resolve_pad_variants(state);
        snapshot.apply_scene_parking(parking);
        snapshot
    }

    /// Capture one complete live track for copy-on-write scheduler publication.
    /// This includes device p-lock storage and process/rack state, not only the
    /// edited step payloads.
    pub(super) fn capture_live_track(
        state: &SequencerState,
        track: usize,
    ) -> Option<SequencerTrackSnapshot> {
        if track >= state.active_track_count() {
            return None;
        }
        let project_process_chain = state.project_process_chain();
        let slot_enable = state.current_scene_slot_enable(track);
        let live_rack_tracks = state.pattern.rack_tracks.lock().unwrap();
        let live_process_chains = state.pattern.process_chains.lock().unwrap();
        let live_project_lane_overrides =
            state.pattern.project_process_lane_overrides.lock().unwrap();
        let (effect_descriptors_by_track, instrument_descriptors) =
            state.scratch_runtime_descriptors();
        let mut snapshot = capture_live_track(
            state,
            track,
            &project_process_chain,
            resolved_live_rack(&live_rack_tracks, track, slot_enable.as_ref()),
            live_process_chains.get(track),
            live_project_lane_overrides.get(track),
            effect_descriptors_by_track.get(track).cloned(),
            instrument_descriptors.get(track).cloned(),
        );
        apply_track_macro_overrides(track, &mut snapshot, &state.live_macro_overrides());
        Some(snapshot)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn capture_from_track_pattern_data(
        state: &SequencerState,
        tracks: &[TrackPatternData],
        mod_connections: Vec<ModConnection>,
        neural_networks: Vec<ProjectNeuralNetwork>,
        graph_overrides: Vec<ProjectGraphOverrides>,
        scene_slots: SceneSlotStore,
        project_process_chain: crate::process::TrackProcessChain,
        // The kits and project-owned instances the scene this snapshot
        // plays switches off (docs/rig-spec.md §6, §10): required, so no
        // builder can forget them.
        parking: crate::sequencer::SceneParking,
    ) -> Self {
        Self::capture_from_track_pattern_data_with_overrides(
            state,
            tracks,
            mod_connections,
            neural_networks,
            graph_overrides,
            scene_slots,
            project_process_chain,
            parking,
            &state.live_macro_overrides(),
        )
    }

    /// [`Self::capture_from_track_pattern_data`] folding `macro_overrides`
    /// instead of the live table. Song rows pass none: they are frozen at
    /// preflight, and the scheduler folds the live table in per chunk
    /// ([`Self::with_macro_overrides`]), so a push live at Play is not baked
    /// into the song.
    #[allow(clippy::too_many_arguments)]
    pub fn capture_from_track_pattern_data_with_overrides(
        state: &SequencerState,
        tracks: &[TrackPatternData],
        mod_connections: Vec<ModConnection>,
        neural_networks: Vec<ProjectNeuralNetwork>,
        graph_overrides: Vec<ProjectGraphOverrides>,
        scene_slots: SceneSlotStore,
        project_process_chain: crate::process::TrackProcessChain,
        parking: crate::sequencer::SceneParking,
        macro_overrides: &HashMap<MacroParamKey, f32>,
    ) -> Self {
        let num_tracks = tracks.len();
        let transport = SequencerTransportSnapshot {
            bpm: state.transport.bpm.load(Ordering::Relaxed),
            playing: state.transport.playing.load(Ordering::Relaxed),
            current_pattern: state.current_scene_index(),
            pattern_epoch: state.transport.pattern_epoch.load(Ordering::Relaxed),
            topology_epoch: state.transport.topology_epoch.load(Ordering::Relaxed),
            num_tracks,
            track_launch_generations: state.track_launch_generations(),
        };
        let (effect_descriptors_by_track, instrument_descriptors) =
            state.scratch_runtime_descriptors();
        let mut tracks: Vec<SequencerTrackSnapshot> = tracks
            .iter()
            .enumerate()
            .map(|(track_idx, data)| {
                let effect_descriptors = effect_descriptors_by_track
                    .get(track_idx)
                    .cloned()
                    .unwrap_or_else(EffectDescriptor::default_full_chain);
                let instrument_descriptor = instrument_descriptors
                    .get(track_idx)
                    .cloned()
                    .unwrap_or_else(EffectDescriptor::builtin_sampler);
                track_snapshot_from_pattern_data(
                    data,
                    false,
                    effect_descriptors,
                    instrument_descriptor,
                    &project_process_chain,
                )
            })
            .collect();

        let send_targets = state.pattern.track_send_runtime_targets.lock().unwrap();
        for (track_idx, track) in tracks.iter_mut().enumerate() {
            track.track_send_runtime_targets = send_targets
                .get(track_idx)
                .cloned()
                .unwrap_or_default();
            track.track_send_live_baselines = track.track_send_runtime_targets
                .iter()
                .filter_map(|target| {
                    state.pattern.track_params[track_idx]
                        .send_baseline(target.destination)
                        .map(|baseline| (target.destination, baseline))
                })
                .collect();
            // Preflight can prepare many different take chunks for one
            // track. Preparing a later chunk must not overwrite the earlier
            // chunk's macro locks via the live pattern's shared atomics.
            if let Some(rack) = track.rack_track.as_mut() {
                rack.attach_frozen_macro_values(state.rack_macro_runtime_values(), track_idx);
            }
        }

        apply_macro_overrides(&mut tracks, macro_overrides);
        let tracks = tracks.into_iter().map(Arc::new).collect();

        let mut snapshot = Self {
            transport,
            tracks,
            mod_connections,
            neural_networks,
            graph_overrides,
            rack_memberships: state.rack_memberships(),
            pad_variants: Arc::new(Default::default()),
            parked_racks: Vec::new(),
            parked_instances: Vec::new(),
            track_grooves: state.track_grooves(),
            scene_track_grooves: Arc::new(state.scene_track_grooves()),
            scene_slots,
            // Prebuilt row snapshots are frozen at preflight; the table is
            // rebuilt from live state on every full publish, so readers take
            // their slots from there rather than from this stale copy.
            scene_slot_table: Arc::new(state.scene_slot_table()),
            process_trace: state.process_trace_enabled(),
            engine_instrument_descriptors: state.engine_instrument_descriptors(),
            macro_overrides: Arc::new(HashMap::new()),
            scene_push_schedule: None,
        };
        snapshot.resolve_pad_variants(state);
        snapshot.apply_scene_parking(parking);
        snapshot
    }
}

/// Live rack `track` with its slots' `enabled` resolved through the playing
/// scene's `slot_enable` entry for it.
fn resolved_live_rack(
    live_rack_tracks: &[Option<RackTrackSnapshot>],
    track: usize,
    slot_enable: Option<&super::state::SlotEnable>,
) -> Option<RackTrackSnapshot> {
    let mut rack = live_rack_tracks.get(track).cloned().flatten()?;
    super::state::resolve_rack_slot_enable(&mut rack, slot_enable);
    Some(rack)
}

fn capture_live_track(
    state: &SequencerState,
    track: usize,
    project_process_chain: &crate::process::TrackProcessChain,
    mut rack_track: Option<RackTrackSnapshot>,
    live_process_chain: Option<&crate::process::TrackProcessChain>,
    live_project_lane_overrides: Option<&crate::process::ProjectLaneOverrides>,
    effect_descriptors: Option<Vec<EffectDescriptor>>,
    instrument_descriptor: Option<EffectDescriptor>,
) -> SequencerTrackSnapshot {
    let tp = &state.pattern.track_params[track];
    let params = TrackParamsSnapshot {
        gate: tp.is_gate_on(),
        attack_ms: tp.get_attack_ms(),
        release_ms: tp.get_release_ms(),
        swing: tp.get_swing(),
        swing_resolution: tp.get_swing_resolution(),
        num_steps: tp.get_num_steps(),
        loop_start: tp.get_loop_start(),
        loop_end: tp.get_loop_end(),
        volume: tp.get_volume(),
        pan: tp.get_pan(),
        mute: tp.is_muted(),
        send: tp.get_send(),
        output: tp.output(),
        sends: tp.sends(),
        polyphonic: tp.is_polyphonic(),
        max_polyphony: tp.get_max_polyphony(),
        timebase: tp.get_timebase(),
        accumulator_idx: tp.get_accumulator_idx(),
        script_accumulator_name: tp.script_accumulator_name(),
        midi_fx_chain: tp.midi_fx_chain(),
        midi_fx_position: tp.get_midi_fx_position(),
        accum_limit: tp.get_accum_limit(),
        accum_mode: tp.get_accum_mode(),
        fts_scale: tp.get_fts_scale(),
        tuning: tp.tuning(),
        mono_trigger: tp.get_mono_trigger(),
        voice_priority: tp.get_voice_priority(),
        mute_group: tp.get_mute_group(),
        global_transpose: tp.uses_global_transpose(),
        mod_roles: tp.mod_roles(),
    };
    let instrument_type = InstrumentType::from_runtime_flag(
        state.runtime.instrument_type_flags[track].load(Ordering::Relaxed),
    );
    let instrument_base_note_offset = f32::from_bits(
        state.pattern.instrument_base_note_offsets[track].load(Ordering::Relaxed),
    );
    let instrument_run_mode = CustomInstrumentRunMode::from_runtime_flag(
        state.runtime.instrument_run_mode_flags[track].load(Ordering::Relaxed),
    );
    let engine_id = match state.runtime.track_engine_ids[track].load(Ordering::Relaxed) {
        u32::MAX => None,
        id => Some(id as usize),
    };
    let effect_slots = state.pattern.effect_chains[track]
        .iter()
        .map(EffectSlotSnapshot::capture)
        .collect::<Vec<_>>();
    let effect_descriptors =
        effect_descriptors.unwrap_or_else(EffectDescriptor::default_full_chain);
    let midi_fx_slots = state.pattern.midi_fx_slots[track]
        .iter()
        .map(EffectSlotSnapshot::capture)
        .collect();
    let sequencer_slots = state
        .pattern
        .sequencer_slots
        .lock()
        .unwrap()
        .get(track)
        .cloned()
        .unwrap_or_default();
    let instrument_descriptor =
        instrument_descriptor.unwrap_or_else(EffectDescriptor::builtin_sampler);
    let mut instrument_slot = EffectSlotSnapshot::capture(&state.pattern.instrument_slots[track]);
    // `EffectSlotState` carries no voice-control roles; derive them from the
    // descriptor so an instrument's Mono voice mode reaches allocation.
    instrument_slot.instrument_voice_controls =
        crate::effects::instrument_voice::InstrumentVoiceControls::from_descriptor(
            &instrument_descriptor,
        );
    let bar_transposes = state.pattern.bar_transposes[track].snapshot();
    let steps = state.pattern.track_send_plocks[track].snapshot().into_iter().enumerate()
        .map(|(step, sends)| SequencerStepSnapshot::capture_with_sends(state, track, step, sends))
        .collect();
    let process_chain = compose_track_process_chain(
        project_process_chain,
        live_process_chain,
        &instrument_descriptor,
        &instrument_slot,
        &effect_descriptors,
        &effect_slots,
        live_project_lane_overrides,
    );
    state.sync_rack_macro_runtime_track(track, rack_track.as_ref());
    if let Some(rack) = rack_track.as_mut() {
        rack.attach_runtime_macro_values(state.rack_macro_runtime_values(), track);
    }
    let track_send_runtime_targets = state
        .pattern
        .track_send_runtime_targets
        .lock()
        .unwrap()
        .get(track)
        .cloned()
        .unwrap_or_default();
    let track_send_live_baselines = track_send_runtime_targets
        .iter()
        .filter_map(|target| {
            tp.send_baseline(target.destination)
                .map(|baseline| (target.destination, baseline))
        })
        .collect();
    SequencerTrackSnapshot {
        params,
        scene_silenced: state.is_scene_silenced(track),
        instrument_type,
        instrument_run_mode,
        instrument_base_note_offset,
        engine_id,
        rack_track,
        process_chain,
        effect_descriptors,
        effect_slots,
        midi_fx_slots,
        sequencer_slots,
        instrument_descriptor,
        instrument_slot,
        track_send_runtime_targets,
        track_send_live_baselines,
        bar_transposes,
        steps,
        macro_override_params: Vec::new(),
    }
}

/// Folds the live macro layer into snapshot-local defaults. This keeps the
/// scheduler's existing precedence model intact: an explicit p-lock still
/// replaces the effective default, while process `Add` writes build on it.
fn apply_macro_overrides(
    tracks: &mut [SequencerTrackSnapshot],
    overrides: &HashMap<MacroParamKey, f32>,
) {
    for (track_idx, track) in tracks.iter_mut().enumerate() {
        apply_track_macro_overrides(track_idx, track, overrides);
    }
}

fn apply_track_macro_overrides(
    track_idx: usize,
    track: &mut SequencerTrackSnapshot,
    overrides: &HashMap<MacroParamKey, f32>,
) {
    if let Some(rack) = track.rack_track.as_mut() {
        for rack_macro in &mut rack.macros {
            if let Some(value) = overrides.get(&MacroParamKey::for_rack_macro(
                track_idx,
                rack_macro.id.index() as u8,
            )) {
                rack_macro.value = value.clamp(0.0, 1.0);
            }
        }
    }
    let applied = &mut track.macro_override_params;
    applied.clear();
    if overrides.is_empty() {
        return;
    }
    apply_slot_macro_overrides_with(
        &mut track.instrument_slot,
        overrides,
        |param_idx, param_id| MacroParamKey::for_instrument(track_idx, param_idx, param_id),
        |param_idx| applied.push((-1, param_idx as u32)),
    );
    for (slot_idx, slot) in track.effect_slots.iter_mut().enumerate() {
        apply_slot_macro_overrides_with(
            slot,
            overrides,
            |param_idx, param_id| MacroParamKey::for_effect(track_idx, slot_idx, param_idx, param_id),
            |param_idx| applied.push((slot_idx as i32, param_idx as u32)),
        );
    }
}

pub(in crate::sequencer) fn apply_slot_macro_overrides(
    slot: &mut EffectSlotSnapshot,
    overrides: &HashMap<MacroParamKey, f32>,
    key_for_param: impl Fn(usize, Option<crate::neural::ParamNodeId>) -> MacroParamKey,
) {
    apply_slot_macro_overrides_with(slot, overrides, key_for_param, |_| {});
}

/// [`apply_slot_macro_overrides`], reporting each overridden param index.
fn apply_slot_macro_overrides_with(
    slot: &mut EffectSlotSnapshot,
    overrides: &HashMap<MacroParamKey, f32>,
    key_for_param: impl Fn(usize, Option<crate::neural::ParamNodeId>) -> MacroParamKey,
    mut applied: impl FnMut(usize),
) {
    let param_count = (slot.num_params as usize).min(slot.defaults.len());
    for param_idx in 0..param_count {
        // A slot with no layout of its own (a stale or legacy pool copy whose
        // `param_node_indices` is missing or short) has no node param id.
        // `key_for_param` then falls back to the positional
        // `Instrument`/`Effect` key — which is exactly the key the macro
        // producer emits for such a slot, since `ParamNodeId::from_slot_param`
        // also yields `None` there. Skipping the param instead would drop the
        // override entirely: the knob moves and nothing changes. There is
        // deliberately still no positional *node index* fallback; that is what
        // wrote knob-scale values into unrelated device state.
        let param_id = slot.node_param_idx(param_idx).and_then(|raw_idx| {
            crate::neural::ParamNodeId::from_slot_param(
                slot.node_id,
                slot.modulator_node_id,
                raw_idx,
            )
        });
        if let Some(value) = overrides.get(&key_for_param(param_idx, param_id)) {
            slot.defaults[param_idx] = *value;
            applied(param_idx);
        }
    }
}

fn track_snapshot_from_pattern_data(
    data: &TrackPatternData,
    scene_silenced: bool,
    effect_descriptors: Vec<EffectDescriptor>,
    instrument_descriptor: EffectDescriptor,
    project_process_chain: &crate::process::TrackProcessChain,
) -> SequencerTrackSnapshot {
    let engine_id = data.track_sound_state.engine_id;
    let mut instrument_slot = data.instrument_slot.clone();
    instrument_slot.instrument_voice_controls =
        crate::effects::instrument_voice::InstrumentVoiceControls::from_descriptor(
            &instrument_descriptor,
        );
    let track_chain =
        data.refreshed_process_chain(Some(&instrument_descriptor), &effect_descriptors);
    let process_chain = compose_track_process_chain(
        project_process_chain,
        Some(&track_chain),
        &instrument_descriptor,
        &instrument_slot,
        &effect_descriptors,
        &data.effect_slots,
        Some(&data.project_process_lane_overrides),
    );
    let steps = (0..MAX_STEPS)
        .map(|step_idx| {
            let params = data
                .step_data
                .get(step_idx)
                .copied()
                .unwrap_or([0.0; NUM_PARAMS]);
            SequencerStepSnapshot {
                active: track_pattern_bit(data.track_bits, step_idx),
                neural_reset: track_pattern_bit(data.neural_reset_bits, step_idx),
                params,
                chord: data
                    .chord_snapshot
                    .steps
                    .get(step_idx)
                    .cloned()
                    .unwrap_or_default(),
                chord_durations: data
                    .chord_snapshot
                    .durations
                    .get(step_idx)
                    .cloned()
                    .unwrap_or_default(),
                chord_delays: data
                    .chord_snapshot
                    .delays
                    .get(step_idx)
                    .cloned()
                    .unwrap_or_default(),
                timebase_override: data.timebase_plock_snapshot[step_idx].map(Timebase::from_index),
                swing_override: data.swing_plock_snapshot[step_idx].map(f32::from_bits),
                swing_resolution_override: data.swing_resolution_plock_snapshot[step_idx]
                    .map(SwingResolution::from_index),
                track_send_plocks: data.track_send_plock_snapshot
                    .get(step_idx)
                    .cloned()
                    .unwrap_or_default(),
            }
        })
        .collect();

    SequencerTrackSnapshot {
        params: data.track_params.clone(),
        scene_silenced,
        instrument_type: data.instrument_type,
        instrument_run_mode: data.instrument_run_mode,
        instrument_base_note_offset: data.instrument_base_note_offset,
        engine_id,
        rack_track: data.rack_track.clone(),
        process_chain,
        effect_descriptors,
        effect_slots: data.effect_slots.clone(),
        midi_fx_slots: data.midi_fx_slots.clone(),
        sequencer_slots: data.sequencer_slots.clone(),
        instrument_slot,
        instrument_descriptor,
        track_send_runtime_targets: Vec::new(),
        track_send_live_baselines: Vec::new(),
        bar_transposes: data.bar_transpose_snapshot,
        steps,
        macro_override_params: Vec::new(),
    }
}

/// Compose a track's effective process chain: project-layer slots (refreshed
/// against *this* track's descriptors so manual device bindings resolve
/// per-track) run ahead of the track's own slots. Composition happens here —
/// at snapshot capture against live state — so new tracks inherit the project
/// layer automatically and nothing is ever stamped into per-track storage.
fn compose_track_process_chain(
    project_process_chain: &crate::process::TrackProcessChain,
    track_chain: Option<&crate::process::TrackProcessChain>,
    instrument_descriptor: &EffectDescriptor,
    instrument_slot: &EffectSlotSnapshot,
    effect_descriptors: &[EffectDescriptor],
    effect_slots: &[EffectSlotSnapshot],
    overrides: Option<&crate::process::ProjectLaneOverrides>,
) -> crate::process::TrackProcessChain {
    let track_chain = track_chain.cloned().unwrap_or_default();
    if project_process_chain.slots.is_empty() {
        return track_chain;
    }
    let mut project_chain = project_process_chain.clone();
    crate::process::refresh_track_process_chain_binding_param_ids(
        &mut project_chain,
        Some(instrument_descriptor),
        Some(instrument_slot),
        effect_descriptors,
        effect_slots,
    );
    if let Some(overrides) = overrides {
        crate::process::apply_project_lane_overrides(&mut project_chain, overrides);
    }
    crate::process::compose_effective_process_chain(&project_chain, &track_chain)
}

fn track_pattern_bit(bits: [u64; super::data::TRACK_PATTERN_WORDS], step: usize) -> bool {
    let word = step / 64;
    let bit = step % 64;
    bits.get(word)
        .is_some_and(|word_bits| (word_bits & (1u64 << bit)) != 0)
}

#[cfg(test)]
mod capture_tests {
    use super::*;

    #[test]
    fn track_and_step_capture_keep_send_rows_independent() {
        let state = SequencerState::new(1, vec![]);
        let sends = &state.pattern.track_send_plocks[0];
        sends.set(0, BusId(3), 0.25);
        sends.set(MAX_STEPS - 1, BusId(7), 0.75);
        let snapshot = SequencerSnapshot::capture(&state);
        assert_eq!(snapshot.tracks[0].steps.len(), MAX_STEPS);
        for step in 0..MAX_STEPS {
            assert_eq!(snapshot.tracks[0].steps[step].track_send_plocks,
                SequencerStepSnapshot::capture(&state, 0, step).track_send_plocks);
        }
        sends.clear_step(0);
        sends.set(MAX_STEPS - 1, BusId(7), 0.5);
        assert_eq!(snapshot.tracks[0].steps[0].track_send_plocks[0].amount, 0.25);
        assert_eq!(snapshot.tracks[0].steps[MAX_STEPS - 1].track_send_plocks[0].amount, 0.75);
        assert!(SequencerStepSnapshot::capture(&state, 0, 0).track_send_plocks.is_empty());
    }
}

#[cfg(test)]
mod instrument_voice_capture_tests {
    use super::*;
    use crate::effects::{EffectSlotSnapshot, ParamUiMetadata};
    use crate::scheduled_event::ScheduledVoicePolicy;
    use crate::sequencer::MonoTrigger;

    fn voice_descriptor() -> EffectDescriptor {
        let mut desc = EffectDescriptor::builtin_sampler();
        for (idx, role) in ["voice-mode"].into_iter().enumerate() {
            desc.params[idx].ui_metadata = Some(ParamUiMetadata {
                group: None,
                env: None,
                role: Some(role.to_string()),
                tags: Vec::new(),
                asset_options: None,
                display_name: None,
            });
        }
        desc
    }

    fn assert_mono_legato(track: &SequencerTrackSnapshot) {
        assert!(track.params.polyphonic, "track params stay poly; Mono mode overrides them");
        let policy = ScheduledVoicePolicy::from_track(track);
        assert!(!policy.polyphonic);
        assert_eq!(policy.max_polyphony, 1);
        // Legato is the track's Trigger setting, never the instrument's.
        assert_eq!(policy.mono_trigger, MonoTrigger::Legato);
    }

    #[test]
    fn unison_leaves_the_note_limit_and_trigger_to_the_track() {
        let state = SequencerState::new(1, vec![vec![]]);
        state.pattern.track_params[0].set_max_polyphony(6);
        let desc = voice_descriptor();
        let mut slot = EffectSlotSnapshot::new_default(&desc, 1);
        slot.defaults[0] = 3.0; // Unison
        slot.restore(&state.pattern.instrument_slots[0]);
        let live = capture_live_track(
            &state,
            0,
            &crate::process::TrackProcessChain::default(),
            None,
            None,
            None,
            None,
            Some(desc),
        );
        let policy = ScheduledVoicePolicy::from_track(&live);
        assert_eq!(policy.polyphonic, live.params.polyphonic);
        assert_eq!(policy.max_polyphony, 6);
        assert_eq!(policy.mono_trigger, live.params.mono_trigger);
    }

    #[test]
    fn live_and_pattern_captures_carry_instrument_voice_controls() {
        let state = SequencerState::new(1, vec![vec![]]);
        state.pattern.track_params[0].set_max_polyphony(6);
        state.pattern.track_params[0].set_mono_trigger(MonoTrigger::Legato);
        let desc = voice_descriptor();
        let mut slot = EffectSlotSnapshot::new_default(&desc, 1);
        slot.defaults[0] = 1.0; // Mono
        slot.restore(&state.pattern.instrument_slots[0]);

        let live = capture_live_track(
            &state,
            0,
            &crate::process::TrackProcessChain::default(),
            None,
            None,
            None,
            None,
            Some(desc.clone()),
        );
        assert_mono_legato(&live);

        let mut data = super::super::state::PatternSnapshot::capture(
            &state,
            1,
            &[0],
            &[48_000],
            &["t".to_string()],
            &[InstrumentType::Custom],
        )
        .track_pattern_data(0)
        .unwrap();
        data.instrument_slot.instrument_voice_controls = None;
        let switched = track_snapshot_from_pattern_data(
            &data,
            false,
            EffectDescriptor::default_full_chain(),
            desc,
            &crate::process::TrackProcessChain::default(),
        );
        assert_mono_legato(&switched);
    }
}
