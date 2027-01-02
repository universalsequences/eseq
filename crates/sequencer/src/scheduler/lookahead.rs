/*!
Scheduler lookahead state and the deterministic production scheduling pass.
*/

#[allow(unused_imports)]
use super::*;

pub(super) struct SchedulerLookaheadState {
    pub(super) clock: SnapshotSequencerClock,
    pub(super) accumulator_states: [AccumulatorRuntimeState; MAX_TRACKS],
    pub(super) pending_accum_reset: [bool; MAX_TRACKS],
    pub(super) midi_fx_quantizer_state: MidiFxQuantizerState,
    pub(super) neural_runtime: NeuralRuntime,
    pub(super) generator_runtime: crate::generator::GeneratorRuntime,
    pub(super) process_runtime: crate::process::ProcessRuntime,
    /// Last process payload epoch copied to SequencerState for UI polling.
    /// This keeps the scheduler → UI mirror off unchanged lookahead chunks.
    pub(super) published_process_channel_epoch: Option<u32>,
    pub(super) resolved_read_pattern_epoch: Option<u64>,
    pub(super) graph_manifests: Vec<crate::graph::GraphManifest>,
    pub(super) graph_runtimes: Vec<crate::graph::GraphRuntime>,
    /// The graph overrides `graph_runtimes` were last reconciled against:
    /// the live snapshot's (worker) or an arranged row's / launched scene's
    /// (adopted here at the boundary, ahead of the control-side mirror).
    pub(super) graph_overrides_applied: Option<Vec<crate::graph::ProjectGraphOverrides>>,
    pub(super) debug_graph_drive_chunks: u32,
    pub(super) debug_accum_invocations: u64,
    pub(super) quantized_launches: crate::quantized_launch::PendingQuantizedLaunches,
    /// Scheduler-owned song playback cursor (docs/song-mode-spec.md 10.2).
    /// While `Some`, the lookahead pass clamps every chunk to the next song
    /// row boundary and schedules from the row's prebuilt snapshot.
    pub(super) song: Option<crate::sequencer::SongPlaybackRuntime>,
    /// Track-roll held notes (docs/rolling-core-spec.md 3), fed by the
    /// `RollCommand` channel drained in the worker loop.
    pub(super) roll: RollState,
    /// Generators whose `:tick` failed (eseq-85a.5). The first failure is
    /// reported through `SequencerState::report_generator_tick_error`; a
    /// parked generator is skipped instead of re-erroring every boundary.
    /// Cleared when the worker re-syncs generator definitions, so an edited
    /// body gets a fresh attempt.
    pub(super) parked_generators: std::collections::HashSet<u64>,
    /// Rack owner of each rack-owned generator (a kind instance on a rack,
    /// docs/jaki-kind-spec.md §4): its emissions' `:track` is a member index.
    /// Re-filled by the worker whenever it re-registers published sequencers.
    pub(super) generator_owner_racks: std::collections::HashMap<u64, u64>,
    /// Generators published with `:before-steps`: ticked ahead of each
    /// chunk's step sequencer (`seq-emit :lock` holds on a boundary).
    pub(super) generator_before_steps: std::collections::HashSet<u64>,
    /// `:before-steps` generators already told a graph gate overrides it;
    /// cleared with `parked_generators` when definitions re-sync.
    pub(super) gate_conflicts_reported: std::collections::HashSet<u64>,
    /// Generators already told one of their clip slices names a track or
    /// clip that cannot play it (docs/audio-slice-events-spec.md §2): the
    /// slice is dropped, the generator runs on. Cleared with
    /// `parked_generators`.
    pub(super) slice_errors_reported: std::collections::HashSet<u64>,
    /// Last line emitted by the ESEQ_DEBUG_SCENE_SLOTS trace, so the seam
    /// reports changes rather than one line per chunk boundary.
    pub(super) last_scene_slot_debug: Option<(usize, usize, usize, String)>,
    /// Graph emissions enqueued ahead of the audio, kept (pre-groove) until
    /// they can no longer sound, so a mid-play resync that clears the queue
    /// can replay them: graph runtimes are not rewound, and already ran their
    /// boundaries up to the old frontier (eseq-groove.8).
    pub(super) graph_replay: Vec<RetainedGraphEmission>,
    /// The last prebuilt chunk snapshot patched with the live rack config
    /// ([`with_live_rack_config`]), so a song row that plays for many
    /// chunks after a groove or member edit is cloned once, not per chunk.
    pub(super) live_rack_config_chunk: Option<LiveRackConfigChunk>,
    /// Recent per-track audible hits (from steps, neural graphs, and generators),
    /// published to generator ticks via `(gen-track-events track)`.
    pub(super) recent_track_events: Vec<Vec<crate::lisp_host::GeneratorTrackEvent>>,
    /// The last prebuilt chunk snapshot with the live macro layer folded in
    /// ([`with_live_macro_overrides`]), so a held scene push costs one clone
    /// per change, not one per chunk.
    pub(super) live_macro_override_chunk: Option<LiveMacroOverrideChunk>,
    /// The manual-override latch mask and launch generations the latched
    /// lanes last scheduled from during song playback, to spot a lane whose
    /// source changed (a latched launch, or a latch just taken) at a chunk
    /// start.
    pub(super) latched_sources: LatchedSources,
}

/// See [`SchedulerLookaheadState::latched_sources`].
#[derive(Clone, Copy)]
pub(super) struct LatchedSources {
    /// The manual-override latch mask.
    mask: u64,
    /// `SequencerTransportSnapshot::track_launch_generations` last seen.
    generations: [u32; MAX_TRACKS],
}

impl Default for LatchedSources {
    fn default() -> Self {
        Self { mask: 0, generations: [0; MAX_TRACKS] }
    }
}

/// A prebuilt chunk snapshot (`source`) re-pointed at the live rack config
/// (groove table `grooves`, plus the live member lists): `patched`.
pub(super) struct LiveRackConfigChunk {
    source: Arc<SequencerSnapshot>,
    grooves: Arc<Vec<Option<crate::groove::TrackGrooveSnapshot>>>,
    patched: Arc<SequencerSnapshot>,
}

/// `prebuilt` (a song row's snapshot, a quantized launch's, or a merge of
/// either) with the LIVE rack config published with `base`: the rack groove
/// table of ITS scene, and the rack member lists.
///
/// Both are project-level rack config, not frozen scene content, but every
/// prebuilt snapshot copied them at preflight — and Play always preflights
/// (the song runtime, plus the auto-latched launch merged over its rows).
/// Scheduling from the frozen copy made a groove pick, an amount drag or Off
/// inaudible until the next Play, and a rack-owned generator (a jaki
/// instance, whose routes are member indices) could not reach a pad added
/// mid-play: its member resolved to nothing.
/// The groove table comes from `base.scene_track_grooves` for the prebuilt
/// chunk's scene (`transport.current_pattern`), so a clip launch plays the
/// new clip's groove from exactly the boundary its patterns start on. The
/// live table is also what the early/late leads, the resync recovery and the
/// record unwind read, so every groove reader agrees. Config that has not
/// changed since preflight is the same `Arc` / an equal short list, so this
/// is free until an edit.
pub(super) fn with_live_rack_config(
    cache: &mut Option<LiveRackConfigChunk>,
    mut prebuilt: Arc<SequencerSnapshot>,
    base: &SequencerSnapshot,
) -> Arc<SequencerSnapshot> {
    let live = base.scene_groove_table(prebuilt.transport.current_pattern);
    if Arc::ptr_eq(&prebuilt.track_grooves, live)
        && prebuilt.rack_memberships == base.rack_memberships
    {
        return prebuilt;
    }
    // A merge built for this chunk alone: patch it in place.
    if let Some(unique) = Arc::get_mut(&mut prebuilt) {
        unique.track_grooves = Arc::clone(live);
        unique.rack_memberships.clone_from(&base.rack_memberships);
        return prebuilt;
    }
    if let Some(cached) = cache.as_ref() {
        if Arc::ptr_eq(&cached.source, &prebuilt)
            && Arc::ptr_eq(&cached.grooves, live)
            && cached.patched.rack_memberships == base.rack_memberships
        {
            return Arc::clone(&cached.patched);
        }
    }
    let mut patched = (*prebuilt).clone();
    patched.track_grooves = Arc::clone(live);
    patched.rack_memberships.clone_from(&base.rack_memberships);
    let patched = Arc::new(patched);
    *cache = Some(LiveRackConfigChunk {
        source: prebuilt,
        grooves: Arc::clone(live),
        patched: Arc::clone(&patched),
    });
    patched
}

/// A prebuilt chunk snapshot (`source`) with the macro table `table` (the
/// live layer and the scheduled push, folded) applied: `patched`. Keyed on
/// the folded table rather than its inputs, so the replay republishing the
/// live table with the values the schedule already sets is free.
pub(super) struct LiveMacroOverrideChunk {
    source: Arc<SequencerSnapshot>,
    table: HashMap<crate::macro_engine::MacroParamKey, f32>,
    patched: Arc<SequencerSnapshot>,
}

/// `prebuilt` (a song row's snapshot, a quantized launch's) with the live
/// macro layer published on `base` folded in, as of song beat `beat` (this
/// chunk's start). Prebuilt snapshots are frozen when they are built — a
/// song row at Play — so without this a scene push and any macro moved
/// since reverted at every row boundary and every note-on, which stamps the
/// device defaults from the snapshot it is scheduled from. Recorded pushes
/// come from `base.scene_push_schedule` at `beat` rather than from the live
/// table, which the replay drives at the rendered position, a lookahead
/// behind this chunk. Folding is idempotent (an override is an absolute
/// value), so a launch snapshot that already carries the live table is
/// unharmed.
pub(super) fn with_live_macro_overrides(
    cache: &mut Option<LiveMacroOverrideChunk>,
    mut prebuilt: Arc<SequencerSnapshot>,
    base: &SequencerSnapshot,
    beat: f64,
    scene_latched: bool,
) -> Arc<SequencerSnapshot> {
    let table = match base.scene_push_schedule.as_deref().filter(|_| !scene_latched) {
        Some(schedule) => std::borrow::Cow::Owned(schedule.fold_at(&base.macro_overrides, beat)),
        None => std::borrow::Cow::Borrowed(base.macro_overrides.as_ref()),
    };
    if !prebuilt.macro_overrides_touch_tracks(&table) {
        return prebuilt;
    }
    // A merge built for this chunk alone: patch it in place.
    if let Some(unique) = Arc::get_mut(&mut prebuilt) {
        unique.apply_macro_overrides(&table);
        return prebuilt;
    }
    if let Some(cached) = cache.as_ref() {
        if Arc::ptr_eq(&cached.source, &prebuilt) && cached.table == *table {
            return Arc::clone(&cached.patched);
        }
    }
    let patched = Arc::new(prebuilt.with_macro_overrides(&table));
    *cache = Some(LiveMacroOverrideChunk {
        source: prebuilt,
        table: table.into_owned(),
        patched: Arc::clone(&patched),
    });
    patched
}

/// One enqueued graph emission, as the graph produced it (before the rack
/// groove), for a resync replay (`replay_retained_graph_emissions`).
#[derive(Clone, Debug)]
pub(super) struct RetainedGraphEmission {
    /// `SnapshotSequencerClock::seek_generation` when it was emitted.
    generation: u64,
    graph_id: u64,
    /// The node's route when it fired: a replay re-resolves a routed fire
    /// through the node's CURRENT route, so a track move or delete that
    /// remapped the graph also moves (or drops) its replayed fires.
    route: Option<usize>,
    /// The sample the emission was enqueued at (after the groove).
    enqueued_sample: u64,
    emission: crate::graph::GraphEmission,
}

impl SchedulerLookaheadState {
    pub(super) fn new(sample_rate: u32) -> Self {
        Self {
            clock: SnapshotSequencerClock::new(sample_rate),
            accumulator_states: [AccumulatorRuntimeState::default(); MAX_TRACKS],
            pending_accum_reset: [false; MAX_TRACKS],
            midi_fx_quantizer_state: MidiFxQuantizerState::default(),
            neural_runtime: NeuralRuntime::default(),
            generator_runtime: crate::generator::GeneratorRuntime::default(),
            process_runtime: crate::process::ProcessRuntime::default(),
            published_process_channel_epoch: None,
            resolved_read_pattern_epoch: None,
            graph_manifests: Vec::new(),
            graph_runtimes: Vec::new(),
            graph_overrides_applied: None,
            debug_graph_drive_chunks: 0,
            debug_accum_invocations: 0,
            quantized_launches: crate::quantized_launch::PendingQuantizedLaunches::default(),
            song: None,
            roll: RollState::new(),
            parked_generators: std::collections::HashSet::new(),
            slice_errors_reported: std::collections::HashSet::new(),
            generator_owner_racks: std::collections::HashMap::new(),
            generator_before_steps: std::collections::HashSet::new(),
            gate_conflicts_reported: std::collections::HashSet::new(),
            last_scene_slot_debug: None,
            graph_replay: Vec::new(),
            live_rack_config_chunk: None,
            recent_track_events: Vec::new(),
            live_macro_override_chunk: None,
            latched_sources: LatchedSources::default(),
        }
    }
}

/// Point every graph at the overrides of the snapshot a chunk boundary
/// switches to (an arranged row or a launched scene) from that boundary on.
/// The live snapshot only catches up once the control thread mirrors the
/// audible switch, which leaves the graph running the previous scene's
/// config for the first steps of the new one.
fn adopt_graph_overrides(
    manifests: &mut Vec<crate::graph::GraphManifest>,
    runtimes: &mut Vec<crate::graph::GraphRuntime>,
    applied: &mut Option<Vec<crate::graph::ProjectGraphOverrides>>,
    overrides: &[crate::graph::ProjectGraphOverrides],
    rack_memberships: &[crate::graph::RackMembership],
    total_beats: f64,
) {
    if applied.as_deref() == Some(overrides) {
        return;
    }
    reconcile_graph_runtimes(
        std::mem::take(manifests),
        overrides,
        rack_memberships,
        runtimes,
        manifests,
        total_beats,
    );
    *applied = Some(overrides.to_vec());
}

/// Flag accumulator resets for exactly the tracks whose resolved SOURCE
/// changed across a song row boundary. Tracks playing the same source
/// through the boundary keep their accumulator state, so a row split made to
/// edit one track's clip is audibly transparent to every other track.
/// Source identity is take-aware (takes spec 7.3): a take lane's identity is
/// its `TakeId`, so the synthetic rows a chunk boundary introduces are NOT a
/// source change — no reset, a take is one continuous clip. Existing pending
/// flags are preserved (marking is additive).
pub(super) fn mark_song_row_accum_resets(
    prev: &crate::sequencer::RuntimeSongRow,
    next: &crate::sequencer::RuntimeSongRow,
    resets: &mut [bool; MAX_TRACKS],
) {
    for (track, reset) in resets.iter_mut().enumerate() {
        if prev.resolved_sources.get(track) != next.resolved_sources.get(track) {
            *reset = true;
        }
    }
}

/// The scene-slot overrides a chunk's generators must observe.
///
/// `chunk` is whichever snapshot governs this chunk: the live base snapshot,
/// a song row's, or a quantized launch's. The latter two are PREBUILT — their
/// `scene_slots` froze at preflight, so a slot written while the song plays
/// would never reach a shipped tick (a row preflighted before the first write
/// carries an empty store, and the fallback to the declaration default makes
/// the override look silently inert).
///
/// The chunk still decides WHICH scene is playing; only the values come from
/// the live table published with `base_snapshot`. For the base snapshot this
/// is an identity — its table entry for its own scene is `scene_slots` — so
/// one rule covers all three sources. The frozen copy is the fallback for a
/// scene index the live table no longer has (a scene deleted mid-song).
pub(super) fn scene_slot_debug_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("ESEQ_DEBUG_SCENE_SLOTS").is_some())
}

pub(super) fn scene_slots_for_chunk(
    base_snapshot: &SequencerSnapshot,
    chunk: &SequencerSnapshot,
) -> Arc<crate::sequencer::SceneSlotStore> {
    base_snapshot
        .scene_slot_table
        .get(chunk.transport.current_pattern)
        .cloned()
        .unwrap_or_else(|| Arc::new(chunk.scene_slots.clone()))
}

pub(crate) fn build_scheduler_scratch_runtime(
    state: Arc<SequencerState>,
    user_source: &str,
    debug_accum: bool,
) -> (Option<lisp_host::ScratchControlRuntime>, Vec<String>) {
    let mut errors = Vec::new();
    let midi_fx_source = lisp_host::load_midi_fx_library_source();
    let process_source = lisp_host::load_process_library_source();
    if midi_fx_source.trim().is_empty()
        && process_source.trim().is_empty()
        && user_source.trim().is_empty()
    {
        return (None, errors);
    }

    let mut runtime = lisp_host::scheduler_scratch_runtime_with_fallbacks(state, 0, 0);
    let mut keep_runtime = false;
    if !midi_fx_source.trim().is_empty() {
        match runtime.eval(&midi_fx_source) {
            Ok(_) => {
                keep_runtime = true;
                if debug_accum || debug_routing_enabled() {
                    eprintln!(
                        "[scheduler-runtime] builtin midi-fx eval ok midi_fx={:?}",
                        runtime.midi_fx_names()
                    );
                }
            }
            Err(err) => {
                errors.push(format!("builtin MIDI FX: {err}"));
                if debug_accum || debug_routing_enabled() {
                    let status = runtime.take_status_message();
                    eprintln!(
                        "[scheduler-runtime] builtin midi-fx eval err={} status={:?}",
                        err, status
                    );
                }
            }
        }
    }

    if !process_source.trim().is_empty() {
        match runtime.eval(&process_source) {
            Ok(_) => {
                keep_runtime = true;
                if debug_accum || debug_routing_enabled() {
                    let names = runtime
                        .process_authoring_snapshot()
                        .defs
                        .iter()
                        .map(|def| def.name.clone())
                        .collect::<Vec<_>>();
                    eprintln!("[scheduler-runtime] builtin process eval ok processes={names:?}");
                }
            }
            Err(err) => {
                errors.push(format!("builtin processes: {err}"));
                if debug_accum || debug_routing_enabled() {
                    let status = runtime.take_status_message();
                    eprintln!(
                        "[scheduler-runtime] builtin process eval err={} status={:?}",
                        err, status
                    );
                }
            }
        }
    }

    // A view-only kind module (alez/mixer) imports the factory UI, which
    // needs editor natives this runtime lacks; its import failing would
    // fail the whole scratch, and an offline render with it. It gives the
    // scheduler nothing, so leave it to the UI runtime.
    // A kind whose module needs the editor but which plays (alez/spores'
    // Hit generator) registers from its `def-kind` form's playing slots
    // alone: the live UI already holds the full definition; a headless
    // render has only this.
    for module in lisp_host::headless_kind_modules(user_source) {
        if let Some(stub) = lisp_host::headless_kind_source(&module) {
            if let Err(err) = runtime.eval(&stub) {
                errors.push(format!("kind module {module}: {err}"));
            }
        }
    }
    let user_source = &lisp_host::without_imports(user_source, lisp_host::scheduler_may_skip_import);
    if !user_source.trim().is_empty() {
        match runtime.eval_source_at_path(crate::paths::project_scratch_source_path(), user_source)
        {
            Ok(_) => {
                keep_runtime = true;
                if debug_accum {
                    let status = runtime.take_status_message();
                    eprintln!(
                        "[accum] scratch eval ok names={:?} midi_fx={:?} status={:?}",
                        runtime.accumulator_names(),
                        runtime.midi_fx_names(),
                        status
                    );
                }
            }
            Err(err) => {
                errors.push(format!("project scratch: {err}"));
                if debug_accum || debug_routing_enabled() {
                    let status = runtime.take_status_message();
                    eprintln!(
                        "[accum] scratch eval err={} status={:?}; keeping runtime with midi_fx={:?}",
                        err,
                        status,
                        runtime.midi_fx_names()
                    );
                }
            }
        }
    }

    (keep_runtime.then_some(runtime), errors)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct SchedulerLookaheadResult {
    pub(super) scheduled_until_sample: u64,
}

/// Live step-param printing (bead eseq-jc9): chord-backed steps own their
/// sounding durations per note (`chord.durations[idx] > 0.0` beats
/// `resolved.duration` at fire time), and the write-behind stamp moves them
/// by the base-param delta (`set_step_param_no_publish`). The audible
/// substitution has to carry the same per-note delta onto the scheduled
/// chord, or a duration print on a chord-backed step is only heard one loop
/// later.
fn shift_chord_durations_for_print(chord: &mut ScheduledChordData, delta: Option<f32>) {
    let Some(delta) = delta else {
        return;
    };
    for idx in 0..chord.count {
        if chord.durations[idx] > 0.0 {
            chord.durations[idx] = (chord.durations[idx] + delta)
                .clamp(StepParam::Duration.min(), StepParam::Duration.max());
        }
    }
}

/// Forget retained graph emissions that can no longer sound (or belong to
/// an older seek generation): only those still ahead of `rendered` can need
/// a resync replay.
fn retain_live_graph_emissions(
    graph_replay: &mut Vec<RetainedGraphEmission>,
    clock: &SnapshotSequencerClock,
    base_snapshot: &SequencerSnapshot,
    samples_per_quarter: f64,
    rendered: u64,
) {
    let late_reach = (base_snapshot.groove_late_lead_beats() * samples_per_quarter).ceil();
    let late_reach = if late_reach.is_finite() && late_reach > 0.0 {
        late_reach as u64
    } else {
        0
    };
    let generation = clock.seek_generation;
    graph_replay.retain(|retained| {
        retained.generation == generation
            && retained
                .enqueued_sample
                .max(retained.emission.sample_time.saturating_add(late_reach))
                >= rendered
    });
}

pub(super) fn schedule_playing_lookahead<const QUEUE_CAP: usize>(
    scheduler: &mut SchedulerLookaheadState,
    state: &Arc<SequencerState>,
    base_snapshot: &SequencerSnapshot,
    queue: &ScheduledEventQueue<QUEUE_CAP>,
    scratch_runtime: &mut Option<lisp_host::ScratchControlRuntime>,
    live_midi_fx_tracks: &[LiveMidiFxTrackState; MAX_TRACKS],
    pattern_epoch: u64,
    rendered: u64,
    lookahead_target_samples: u64,
    sample_rate: u32,
    scheduler_block_size: usize,
    samples_per_quarter: f64,
    mut scheduled_until_sample: u64,
    debug_accum: bool,
    debug_graph: bool,
) -> SchedulerLookaheadResult {
    let clock = &mut scheduler.clock;
    let accumulator_states = &mut scheduler.accumulator_states;
    let pending_accum_reset = &mut scheduler.pending_accum_reset;
    let midi_fx_quantizer_state = &mut scheduler.midi_fx_quantizer_state;
    let neural_runtime = &mut scheduler.neural_runtime;
    let generator_runtime = &mut scheduler.generator_runtime;
    let process_runtime = &mut scheduler.process_runtime;
    let published_process_channel_epoch = &mut scheduler.published_process_channel_epoch;
    let graph_manifests = &mut scheduler.graph_manifests;
    let graph_runtimes = &mut scheduler.graph_runtimes;
    let graph_overrides_applied = &mut scheduler.graph_overrides_applied;
    let session_launches = &mut scheduler.quantized_launches;
    let mut debug_graph_drive_chunks = scheduler.debug_graph_drive_chunks;
    let mut debug_accum_invocations = scheduler.debug_accum_invocations;
    let song_playback = &mut scheduler.song;
    let parked_generators = &mut scheduler.parked_generators;
    let slice_errors_reported = &mut scheduler.slice_errors_reported;
    let generator_owner_racks = &scheduler.generator_owner_racks;
    let generator_before_steps = &scheduler.generator_before_steps;
    let gate_conflicts_reported = &mut scheduler.gate_conflicts_reported;
    let graph_replay = &mut scheduler.graph_replay;
    let recent_track_events = &mut scheduler.recent_track_events;
    let latched_sources = &mut scheduler.latched_sources;
    let mut track_event_record_cursor = 0_usize;
    // Read once per call: nothing scans p-locks while nothing observes them.
    let record_plocks = state.plock_output_observed();
    let mut track_output_events = Vec::new();
    // How many of `track_output_events` the process reads have seen; see
    // `feed_track_output_reads`.
    let mut track_output_read_cursor = 0_usize;

    // Rack groove early hits (docs/rack-groove-spec.md §Early hits): a
    // negative offset sounds a trig up to `E` beats BEFORE its straight
    // boundary, so every source must be discovered at least `E` ahead of the
    // audio block it lands in. Extending the horizon by `E` does that for all
    // of them at once: the step clock's search window, every self-clocked
    // runtime (graphs run their boundaries sooner, in the same order) and the
    // process/neural/generator layers. The frontier itself is the dedupe:
    // the next call starts where this one stopped, so no boundary is handled
    // twice. Each site floors an early trig at `rendered`, so even the first
    // chunk after a seek never enqueues at a sample the audio has passed.
    // A mid-play resync (queue cleared, clock rewound to `rendered`) breaks
    // the frontier dedupe for early hits that already SOUNDED before
    // `rendered`: the clock finds their boundaries again, so the floor drops
    // them instead of clamping them (`GrooveFloor::replayed_until`).
    // `E` is zero unless a groove can move a trig early, which keeps
    // late-only and ungrooved scheduling bit-identical.
    let early_lead_samples = {
        let lead = (base_snapshot.groove_early_lead_beats() * samples_per_quarter).ceil();
        if lead.is_finite() && lead > 0.0 {
            lead as u64
        } else {
            0
        }
    };
    let horizon = rendered
        .saturating_add(lookahead_target_samples)
        .saturating_add(early_lead_samples);
    // The worker polls every ~1 ms against a render head that moves one
    // audio block at a time, so most calls find the frontier already at the
    // horizon. Those only keep the render-head bookkeeping every call does;
    // the per-call setup below (process aliases, resolved-read bases, the
    // chunk loop) waits for a call that schedules.
    if scheduled_until_sample >= horizon && !clock.graph_replay_pending() {
        clock.forget_sounded_step_hits(rendered);
        retain_live_graph_emissions(graph_replay, clock, base_snapshot, samples_per_quarter, rendered);
        state.set_track_output_current_beat(clock.total_beats);
        return SchedulerLookaheadResult {
            scheduled_until_sample,
        };
    }

    process_runtime.sync_step_process_aliases(
        base_snapshot
            .tracks
            .iter()
            .enumerate()
            .map(|(track, snapshot)| (track, &snapshot.process_chain)),
    );

    let resolved_read_bases = vec![
        std::array::from_fn(|index| StepParam::ALL[index].default_value());
        base_snapshot.tracks.len()
    ];
    if scheduler.resolved_read_pattern_epoch != Some(pattern_epoch) {
        process_runtime.reset_resolved_track_history(&resolved_read_bases);
        for graph in graph_runtimes.iter_mut() {
            graph.clear_deltas();
        }
        scheduler.resolved_read_pattern_epoch = Some(pattern_epoch);
    } else {
        process_runtime.ensure_resolved_track_bases(&resolved_read_bases);
    }

    // Built on first use: only active step trigs read them, and building
    // clones every registered midi-fx's params.
    let midi_fx_descriptor_source = scratch_runtime
        .as_ref()
        .map(|runtime| runtime.midi_fx_descriptor_source());
    let midi_fx_descriptors_cell = std::cell::OnceCell::new();
    let midi_fx_descriptors_for_scheduling = || -> &Vec<EffectDescriptor> {
        midi_fx_descriptors_cell.get_or_init(|| {
            midi_fx_descriptor_source
                .as_ref()
                .map(|source| source.descriptors())
                .unwrap_or_default()
        })
    };

    let groove_floor = clock.groove_floor(rendered);
    process_runtime.lock_holds.release_through(rendered);
    state.prune_live_lock_holds_through(rendered);
    clock.forget_sounded_step_hits(rendered);
    // Graph emissions a mid-play resync cleared from the queue: the graph
    // runtimes already consumed those boundaries, so re-enqueue what they
    // emitted instead (eseq-groove.8). Then forget what can no longer sound.
    if let Some(generation) = clock.take_graph_replay_generation() {
        // A kit switched off since (docs/rig-spec.md §6) replays nothing.
        // Graph runtimes and manifests are parallel; an entry's graph is
        // found by id once, its owner read from the manifest at that index.
        if !base_snapshot.parked_racks.is_empty() {
            graph_replay.retain(|entry| {
                let owner = graph_runtimes
                    .iter()
                    .position(|graph| graph.id == entry.graph_id)
                    .and_then(|index| graph_manifests.get(index))
                    .and_then(|manifest| manifest.owner_rack);
                !owner.is_some_and(|group_id| base_snapshot.rack_parked(group_id))
            });
        }
        // Nor does a project-owned instance switched off since (§10).
        if !base_snapshot.parked_instances.is_empty() {
            graph_replay.retain(|entry| !base_snapshot.instance_parked(entry.graph_id));
        }
        replay_retained_graph_emissions(
            graph_replay,
            generation,
            clock,
            state,
            graph_runtimes,
            queue,
            base_snapshot,
            &mut track_output_events,
            scratch_runtime,
            midi_fx_quantizer_state,
            process_runtime,
            pattern_epoch,
            rendered,
            scheduled_until_sample,
            samples_per_quarter,
            debug_accum,
        );
    }
    retain_live_graph_emissions(graph_replay, clock, base_snapshot, samples_per_quarter, rendered);
    while scheduled_until_sample < horizon {
        let max_chunk_frames = (horizon - scheduled_until_sample)
            .min(scheduler_block_size as u64) as usize;
        // Song playback: clamp this chunk to the next row boundary and
        // schedule it from the current row's prebuilt snapshot. A boundary
        // inside a block therefore splits scheduling exactly at its sample:
        // events strictly before it come from the old row, events at/after
        // from the new row (docs/song-mode-spec.md 10.2). The snapshot switch
        // is an `Arc` handoff prepared at preflight — no mutexes, no pattern
        // cloning, no asset loading on this path (spec 9).
        let mut chunk_frames = max_chunk_frames;
        let mut song_row_snapshot: Option<Arc<SequencerSnapshot>> = None;
        // What a session launch switched at this chunk's start.
        let mut session_installed = crate::quantized_launch::SessionLaunchInstall::None;
        // The performer's scene, while a scene latch holds it over the song.
        let mut latched_scene = None;
        if song_playback.is_none() {
            // A song that just stopped must not leave stale per-lane phase
            // anchors behind: session playback free-runs (anchor 0/0).
            clock.clear_track_anchors();
            // Session-mode quantized launches: clamp the chunk to the next
            // pending boundary and switch the chunk snapshot exactly at the
            // boundary sample — the song-row chunk split (docs/song-mode-spec
            // 10.2) applied to manual launches. No queue clear, no epoch
            // bump, no clock seek: the boundary step's triggers come from
            // the launched snapshot at the exact boundary sample.
            let (frames, install) = session_launches.next_session_chunk(
                clock.total_beats,
                samples_per_quarter,
                max_chunk_frames,
            );
            chunk_frames = frames;
            match &install {
                crate::quantized_launch::SessionLaunchInstall::None => {}
                crate::quantized_launch::SessionLaunchInstall::AllTracks => {
                    // Scene launches restart accumulator evolution on every
                    // track, matching the control-side launch path.
                    *pending_accum_reset = [true; MAX_TRACKS];
                    // The launched patterns' authored lengths govern.
                    clock.clear_pattern_lengths();
                    for graph in graph_runtimes.iter_mut() {
                        graph.clear_deltas();
                    }
                }
                crate::quantized_launch::SessionLaunchInstall::Tracks(tracks) => {
                    for &track in tracks {
                        if track < MAX_TRACKS {
                            pending_accum_reset[track] = true;
                            clock.clear_pattern_length(track);
                        }
                    }
                }
            }
            session_installed = install;
        }
        // While a boundary launch awaits its control-side mirror, chunks
        // schedule from its snapshot override (full scene) or a base+mask
        // merge (track launches).
        let session_launch_snapshot: Option<Arc<SequencerSnapshot>> = if song_playback.is_none() {
            session_launches.session_snapshot(base_snapshot)
        } else {
            None
        };
        if song_playback.is_none() {
            // Graphs follow whatever this chunk schedules from: a launch
            // awaiting its mirror, else the live scene, re-checked every chunk
            // so a cancelled launch hands the graph straight back. A launch
            // whose mirror is acked but missing from this pass's base snapshot
            // holds the graph where it is.
            let target = session_launch_snapshot
                .as_deref()
                .or((!session_launches.base_predates_mirror(base_snapshot)).then_some(base_snapshot));
            if let Some(target) = target {
                adopt_graph_overrides(
                    graph_manifests,
                    graph_runtimes,
                    graph_overrides_applied,
                    &target.graph_overrides,
                    &base_snapshot.rack_memberships,
                    clock.total_beats,
                );
            }
        }
        if let Some(song) = song_playback.as_mut() {
            let prev_row = song.current_row();
            // A launch waiting for this beat takes its lanes from the song
            // at the exact sample, as in session playback: applied after the
            // boundary instead, it would lose the pattern's first step.
            let (frames, install) = session_launches.next_session_chunk(
                clock.total_beats,
                samples_per_quarter,
                max_chunk_frames,
            );
            let claim = session_launches.installed_claim();
            // The session as the performer has it: the live snapshot plus
            // the launches the control thread has yet to mirror.
            let launched_snapshot = session_launches.session_snapshot(base_snapshot);
            let live_snapshot: &SequencerSnapshot =
                launched_snapshot.as_deref().unwrap_or(base_snapshot);
            let scene_latch = state.song_scene_latch() || claim.scene;
            match song.next_chunk(
                scheduled_until_sample,
                clock.total_beats,
                frames,
                state.song_playback(),
            ) {
                crate::sequencer::SongChunkPlan::Ended => break,
                crate::sequencer::SongChunkPlan::Schedule {
                    frames,
                    row,
                    row_changed,
                    wrapped,
                } => {
                    chunk_frames = frames;
                    song_row_snapshot = Some(song.row_snapshot(row));
                    // Graphs follow the governing row, unless a scene latch
                    // (a manual scene launch, or Play's auto-latch on an
                    // empty arrangement) handed scene-level authority to the
                    // session. Re-checked every chunk, so a latch taken or
                    // released mid-song moves the graph with it.
                    let target = if scene_latch {
                        &live_snapshot.graph_overrides
                    } else {
                        &song_row_snapshot
                            .as_deref()
                            .expect("row snapshot set above")
                            .graph_overrides
                    };
                    adopt_graph_overrides(
                        graph_manifests,
                        graph_runtimes,
                        graph_overrides_applied,
                        target,
                        &base_snapshot.rack_memberships,
                        clock.total_beats,
                    );
                    if row_changed {
                        for graph in graph_runtimes.iter_mut() {
                            graph.clear_deltas();
                        }
                        if wrapped {
                            // A loop wrap rewinds the clock and every
                            // self-clocked runtime below; accumulators restart
                            // with them on every track.
                            *pending_accum_reset = [true; MAX_TRACKS];
                        } else {
                            // Diff-aware row transition: a row split made to
                            // edit one track's clip must not restart the
                            // accumulator evolution of tracks whose resolved
                            // pattern is unchanged across the boundary.
                            let (previous, current) =
                                song.transition_rows(prev_row, row);
                            mark_song_row_accum_resets(
                                previous,
                                current,
                                pending_accum_reset,
                            );
                        }
                    }
                    if wrapped {
                        // Loop wrap: song beat zero again. Rewind the clock
                        // and every self-clocked runtime so row zero replays
                        // from its start without stale state; the wrap chunk
                        // begins exactly at the end-beat sample, so the edge
                        // trigger fires exactly once.
                        let wrap_beats = clock.total_beats;
                        session_launches.rebase_after_wrap(wrap_beats);
                        clock.reset();
                        midi_fx_quantizer_state.reset();
                        neural_runtime.reset_state(0.0);
                        generator_runtime.reset_for_wrap(wrap_beats, samples_per_quarter);
                        process_runtime.lock_holds.end_at(scheduled_until_sample);
                        state.truncate_live_lock_holds_at(scheduled_until_sample);
                        // Hand the reads the previous run's tail first, so
                        // the reset drops it instead of the next chunk's
                        // feed replaying it into the new run.
                        feed_track_output_reads(
                            process_runtime,
                            &track_output_events,
                            &mut track_output_read_cursor,
                        );
                        process_runtime.reset_transport(0.0);
                        for graph in graph_runtimes.iter_mut() {
                            graph.reset_transport(0.0);
                        }
                    }
                    // Anchored per-lane phase (takes spec 7.3): every chunk
                    // schedules with the governing row's clip anchors, so
                    // each track's step position is projected from its own
                    // clip (`start_beat` + offset) instead of the shared
                    // free-running clock. Latched tracks anchor at song beat
                    // zero (`-clock_beat_offset`) so they follow `song_beat`
                    // seamlessly across loop wraps. Installed after any wrap
                    // reset so the anchors survive it.
                    let latch = state.song_manual_latch_mask() | state.latchable_lanes(claim.tracks);
                    let (anchor_beat, lane_offsets) = song.row_clock_anchor(row);
                    let song_zero_anchor = song.song_zero_clock_anchor();
                    clock.set_song_row_anchors_with_latch(
                        anchor_beat,
                        lane_offsets,
                        latch,
                        song_zero_anchor,
                    );
                    if row_changed && !wrapped {
                        let (previous, current) = song.transition_rows(prev_row, row);
                        for track in 0..current.scheduler_snapshot.tracks.len().min(MAX_TRACKS).min(64) {
                            if latch >> track & 1 == 0
                                && previous.resolved_sources.get(track) != current.resolved_sources.get(track)
                            {
                                clock.adopt_track_source(track, &current.scheduler_snapshot);
                            }
                        }
                    }
                    // Manual-override latch (takes spec 10): latched tracks
                    // suspend the song's launch authority — they schedule
                    // from the LIVE session snapshot, anchored to song beat 0,
                    // and row boundaries neither swap their content nor reset
                    // their accumulators.
                    let row_track_count = song_row_snapshot
                        .as_deref()
                        .map(|snapshot| snapshot.tracks.len())
                        .expect("row snapshot set above");
                    let live_track_count = live_snapshot.tracks.len().min(MAX_TRACKS);
                    if latch != 0 || live_track_count > row_track_count {
                        let mut merged =
                            (*song_row_snapshot.take().expect("row snapshot set above")).clone();
                        let track_count = merged
                            .tracks
                            .len()
                            .min(live_snapshot.tracks.len())
                            .min(64);
                        for track in 0..track_count {
                            if latch >> track & 1 == 1 {
                                merged.tracks[track] =
                                    Arc::clone(&live_snapshot.tracks[track]);
                                if !wrapped {
                                    pending_accum_reset[track] = false;
                                }
                            }
                        }
                        // Tracks created after the song preflight are unknown
                        // to every prebuilt row snapshot, and the clock only
                        // steps `0..num_tracks` of the chunk snapshot — without
                        // this they neither trigger nor publish a playhead
                        // until the next Play. They are latched at creation
                        // (`latch_new_track_if_session_held`), so
                        // schedule them from the live session lanes,
                        // anchored to song beat 0 like any latched lane.
                        for track in merged.tracks.len()..live_track_count {
                            merged.tracks.push(Arc::clone(&live_snapshot.tracks[track]));
                            clock.set_track_anchor(track, song_zero_anchor);
                            if !wrapped {
                                pending_accum_reset[track] = false;
                            }
                        }
                        merged.transport.num_tracks =
                            merged.transport.num_tracks.max(merged.tracks.len());
                        song_row_snapshot = Some(Arc::new(merged));
                    }
                    // A latched launch is mirrored without an epoch bump (it
                    // must not drop the hits already handed to the audio), so
                    // its lanes switch here, at the frontier, and often
                    // mid-step. Like a row adopting a new source, the step in
                    // progress already played as the old source: a launched
                    // pattern of another length must not fire it again.
                    // A lane switched when it was just latched or a latched
                    // launch counted it (the generation travels in the
                    // snapshot that carries the switch); a row change or a
                    // relaunch of other lanes leaves it alone.
                    let generations = base_snapshot.transport.track_launch_generations;
                    if latch != 0 {
                        let LatchedSources { mask: last_latch, generations: last } =
                            *latched_sources;
                        let snapshot = song_row_snapshot.as_deref().expect("row snapshot set above");
                        for track in 0..snapshot.tracks.len().min(MAX_TRACKS).min(64) {
                            if latch >> track & 1 == 1
                                && (last_latch >> track & 1 == 0
                                    || generations[track] != last[track])
                            {
                                clock.adopt_track_source(track, snapshot);
                            }
                        }
                    }
                    *latched_sources = LatchedSources { mask: latch, generations };
                    // A launch restarts its tracks' accumulators, as in
                    // session playback; the lanes are re-adopted below.
                    match &install {
                        crate::quantized_launch::SessionLaunchInstall::None => {}
                        crate::quantized_launch::SessionLaunchInstall::AllTracks => {
                            *pending_accum_reset = [true; MAX_TRACKS];
                            for graph in graph_runtimes.iter_mut() {
                                graph.clear_deltas();
                            }
                        }
                        crate::quantized_launch::SessionLaunchInstall::Tracks(tracks) => {
                            for &track in tracks.iter().filter(|track| **track < MAX_TRACKS) {
                                pending_accum_reset[track] = true;
                            }
                        }
                    }
                    session_installed = install;
                    if scene_latch {
                        latched_scene = Some(live_snapshot.transport.current_pattern);
                    }
                }
            }
        }
        // Scene-latched manual launch (takes spec 10): the scene latch
        // suspends the song's SCENE-LEVEL authority, so scene-keyed reads —
        // the defscene slot store this chunk's shipped ticks resolve against
        // via `scene_slots_for_chunk` — must follow the SESSION's current
        // scene, not the governing row's. Without this, a performer's
        // launched scene keeps playing the row's slot values (and live slot
        // writes look inert) until the transport stops.
        if let Some(scene) = latched_scene {
            if let Some(row) = song_row_snapshot.as_deref() {
                if row.transport.current_pattern != scene {
                    let mut adjusted = row.clone();
                    adjusted.transport.current_pattern = scene;
                    song_row_snapshot = Some(Arc::new(adjusted));
                }
            }
        }
        // Pushes and automation are in song beats; the clock is not (it
        // starts at zero on Play and rewinds at every loop wrap).
        let song_beat = song_playback
            .as_ref()
            .map_or(clock.total_beats, |song| song.song_beat_at(clock.total_beats));
        let scene_latched = state.song_scene_latch() || latched_scene.is_some();
        // Prebuilt snapshots play with the live rack grooves and members
        // (see `with_live_rack_config`).
        let prebuilt_snapshot = song_row_snapshot
            .or(session_launch_snapshot)
            .map(|prebuilt| {
                let prebuilt = with_live_rack_config(
                    &mut scheduler.live_rack_config_chunk,
                    prebuilt,
                    base_snapshot,
                );
                with_live_macro_overrides(
                    &mut scheduler.live_macro_override_chunk,
                    prebuilt,
                    base_snapshot,
                    // A chunk cut at an edge may start a hair before it.
                    song_beat + super::clock::PATTERN_LENGTH_EPS_BEATS,
                    scene_latched,
                )
            });
        let snapshot: &SequencerSnapshot = prebuilt_snapshot.as_deref().unwrap_or(base_snapshot);
        // A launch that lands mid-step (an unquantized live launch at the
        // frontier) must not fire the step in progress again: the old scene
        // already played it, and a launched pattern of another length maps
        // this position to a different step index. An onset on this very
        // sample still fires from the launched snapshot, like a song row
        // adopting a new source.
        let count = snapshot.tracks.len().min(MAX_TRACKS);
        match &session_installed {
            crate::quantized_launch::SessionLaunchInstall::None => {}
            crate::quantized_launch::SessionLaunchInstall::AllTracks => {
                for track in 0..count {
                    clock.adopt_track_source(track, snapshot);
                }
            }
            crate::quantized_launch::SessionLaunchInstall::Tracks(tracks) => {
                for &track in tracks.iter().filter(|track| **track < count) {
                    clock.adopt_track_source(track, snapshot);
                }
            }
        }
        // Process-driven pattern length (`length!`): a change due at this
        // chunk's start lands before the clock steps, no chunk straddles the
        // next pending boundary, and the chunk snapshot carries each track's
        // effective `num_steps` so every reader below agrees.
        clock.apply_due_pattern_lengths(snapshot);
        for track in 0..snapshot.tracks.len().min(MAX_TRACKS) {
            let marker = clock.pattern_length_marker(track).unwrap_or(0) as u32;
            state.transport.track_process_lengths[track].store(marker, Ordering::Relaxed);
        }
        if let Some(at_beats) = clock.next_pattern_length_boundary(snapshot.tracks.len()) {
            // The tolerance keeps float noise in `remaining * spq` from
            // ceiling one frame past the boundary: that frame would fire the
            // boundary step under the old length.
            let remaining_beats = at_beats - clock.total_beats - super::clock::PATTERN_LENGTH_EPS_BEATS;
            if remaining_beats > 0.0 {
                let remaining_frames =
                    (remaining_beats * samples_per_quarter).ceil().max(1.0) as usize;
                chunk_frames = chunk_frames.min(remaining_frames);
            }
        }
        // The chunk's devices hold one value per param, taken at its start:
        // end it where a push or automation starts, ends or jumps, so a note
        // on that beat plays the new value rather than the one before it.
        if let Some(edge) = base_snapshot
            .scene_push_schedule
            .as_deref()
            .filter(|_| prebuilt_snapshot.is_some() && !scene_latched)
            .and_then(|schedule| {
                schedule.next_edge_after(song_beat + super::clock::PATTERN_LENGTH_EPS_BEATS)
            })
        {
            let remaining = edge - song_beat - super::clock::PATTERN_LENGTH_EPS_BEATS;
            let frames = (remaining * samples_per_quarter).ceil().max(1.0);
            chunk_frames = chunk_frames.min(frames as usize);
        }
        let length_snapshot = clock.patch_pattern_lengths(snapshot);
        let snapshot: &SequencerSnapshot = length_snapshot.as_deref().unwrap_or(snapshot);
        let chunk_slots = scene_slots_for_chunk(base_snapshot, snapshot);
        process_runtime.set_scene_transpose(&chunk_slots);
        if let Some(scratch) = scratch_runtime.as_ref() {
            // ESEQ_DEBUG_SCENE_SLOTS: one line per change at the seam where a
            // chunk selects the scene its shipped ticks read.
            if scene_slot_debug_enabled() {
                let fingerprint = (
                    snapshot.transport.current_pattern,
                    base_snapshot.transport.current_pattern,
                    base_snapshot.scene_slot_table.len(),
                    format!("{:?}", chunk_slots.values()),
                );
                if scheduler.last_scene_slot_debug.as_ref() != Some(&fingerprint) {
                    eprintln!(
                        "[scene-slots] chunk_scene={} base_scene={} table_len={} values={}",
                        fingerprint.0, fingerprint.1, fingerprint.2, fingerprint.3
                    );
                    scheduler.last_scene_slot_debug = Some(fingerprint);
                }
            }
            scratch.set_scene_slot_snapshot(chunk_slots);
        }
        // Generators fed by a track's steps (`:trigger`): which project track
        // opens which generator's gate this chunk, read against the documents
        // just installed. A rack-owned generator names a member of its rack.
        let mut failed_triggers = Vec::new();
        let generator_trigger_tracks: Vec<(u64, usize)> = match scratch_runtime.as_mut() {
            Some(scratch) => scratch
                .generator_trigger_tracks(&mut failed_triggers)
                .into_iter()
                .filter_map(|(id, track)| match generator_owner_racks.get(&id) {
                    Some(group_id) => crate::graph::rack_members(&snapshot.rack_memberships, *group_id)
                        .and_then(|members| members.get(track).copied())
                        .map(|track| (id, track)),
                    None => Some((id, track)),
                })
                .collect(),
            None => Vec::new(),
        };
        for (id, name, error) in failed_triggers {
            state.report_generator_tick_error(id, name, error);
        }
        // A process roll (`roll!`) releases on its deadline beat exactly:
        // never let a chunk straddle it, so the next chunk starts on the
        // release beat and reads the pattern normally from there.
        if let Some(roll) = scheduler.roll.process_roll {
            let remaining_beats = roll.until_beats - clock.total_beats;
            if remaining_beats > 0.0 {
                let remaining_frames =
                    (remaining_beats * samples_per_quarter).ceil().max(1.0) as usize;
                chunk_frames = chunk_frames.min(remaining_frames);
            }
        }
        let chunk_start_beats = clock.total_beats;
        // Control-thread channel writes land on the chunk boundary, in order,
        // with a defined beat (docs/jaki-live-channel-widgets-spec.md 7). This
        // has to precede the `chan-get` snapshot published below so a tick in
        // this chunk observes the write.
        let mut channel_write_invocations = Vec::new();
        for (name, literal) in state.take_process_channel_writes() {
            channel_write_invocations.extend(process_runtime.send_channel_at(
                &name,
                literal.to_value(),
                chunk_start_beats,
                scheduled_until_sample,
            ));
        }
        // A process roll (`roll!`) releases itself once the frontier reaches
        // its deadline and owns the remap grid while it runs; otherwise the
        // grid is the transport rate, read fresh every chunk (F2).
        scheduler.roll.release_process_roll_if_due(chunk_start_beats, state);
        let roll_grid = scheduler.roll.active_grid_beats(state);
        let mut triggers = clock.process_chunk_with_roll(
            chunk_frames,
            snapshot,
            state,
            Some(&mut scheduler.roll.window_start),
            roll_grid,
        );
        order_triggers_by_listening(&mut triggers, snapshot);
        scheduler.roll.publish_windows(state, roll_grid);
        let chunk_end_beats = clock.total_beats;
        // The combo lane is in song beats, like pushes and automation: what
        // it recorded plays here, and the generator stages below read the
        // same offset to record, or give way to it
        // (docs/combo-recording-spec.md).
        let song_beat_offset = song_playback
            .as_ref()
            .map(|song| song.song_beat_at(chunk_start_beats) - chunk_start_beats);
        if let Some(offset) = song_beat_offset {
            run_combo_lane_stage(
                state,
                queue,
                pattern_epoch,
                (chunk_start_beats + offset, chunk_end_beats + offset),
                scheduled_until_sample,
                samples_per_quarter,
                samples_per_quarter * f64::from(snapshot.transport.bpm) / 60.0,
            );
        }
        let mut neural_events = Vec::new();
        let mut neural_cursor_beats = chunk_start_beats;
        let mut neural_cursor_sample = scheduled_until_sample;
        let mut chunk_enqueued = true;
        let mut neural_reset_groups: Vec<(usize, f64)> = Vec::new();
        // The key each track's pattern implies, computed once per chunk per
        // track that steps, for `:key :pattern` reads.
        let mut key_masks: Vec<Option<u16>> = vec![None; snapshot.tracks.len()];
        for trigger in &triggers {
            if trigger.recovered_lag.is_some() {
                // A late groove hit recovered after a resync: its boundary
                // was recorded (and any neural reset applied) before it.
                continue;
            }
            let source = &snapshot.tracks[trigger.track];
            let step = &source.steps[trigger.step];
            let key_mask = *key_masks[trigger.track].get_or_insert_with(|| {
                crate::runtime::harmony::pattern_pitch_class_mask(
                    &source.steps,
                    source.params.num_steps,
                )
            });
            // Pattern data rides along so a `:pattern` read from any track's
            // process later in this chunk sees the step the source is on,
            // same tick (the grab lane's Cirklon semantics).
            process_runtime.record_track_step_boundary_with_pattern(
                trigger.track,
                trigger.absolute_beats,
                Some(crate::process::ProcessStepPattern::from_step_snapshot(
                    step,
                    source.bar_transposes[crate::sequencer::bar_of_step(trigger.step)],
                    key_mask,
                )),
            );
            if !step.active || !step.neural_reset {
                continue;
            }
            let is_new_group = neural_reset_groups.last().map_or(true, |(offset, beats)| {
                *offset != trigger.offset || (*beats - trigger.absolute_beats).abs() > 1e-9
            });
            if is_new_group {
                neural_reset_groups.push((trigger.offset, trigger.absolute_beats));
            }
        }
        let mut neural_reset_group_idx = 0;
        // `roll!` requests from this chunk's process runs, applied after the
        // trigger loop: the remap only touches later chunks, and the roll
        // state is borrowed by the clock pass above.
        let mut pending_process_rolls: Vec<super::roll::PendingProcessRoll> = Vec::new();
        // `length!` requests (track, steps, firing beat), stamped with the
        // track's next cycle boundary once the trigger loop is done.
        let mut pending_pattern_lengths: Vec<(usize, usize, f64)> = Vec::new();
        // Generators a graph node gates run in a second pass after the
        // graph stage, so a fire reaches the generator's tick on the same
        // boundary (docs/jaki-trig-modes-spec.md §4.1). So do generators
        // whose `:trigger` track a graph plays on (bar `:before-steps`
        // ones): that fire opens their gate too. The rest stay in the first
        // pass, ahead of the processes that read their hits; within a pass,
        // generator hits reach a trigger track's gate on their own boundary
        // (`run_generator_stage`).
        let live_graphs = || graph_runtimes.iter().filter(|graph| !graph.is_empty());
        let graph_gated: std::collections::HashSet<u64> =
            live_graphs().flat_map(|graph| graph.gate_targets()).collect();
        let gated_generators: std::collections::HashSet<u64> = graph_gated
            .iter()
            .copied()
            .chain(
                generator_trigger_tracks
                    .iter()
                    .filter(|&&(id, track)| {
                        !generator_before_steps.contains(&id)
                            && live_graphs().any(|graph| graph.routes_to_track(track))
                    })
                    .map(|&(id, _)| id),
            )
            .collect();
        // A graph gate wins over `:before-steps`: say so once, before the
        // generator's first `:lock` parks it.
        for &id in generator_before_steps.intersection(&graph_gated) {
            if gate_conflicts_reported.insert(id) {
                let name = scratch_runtime
                    .as_ref()
                    .and_then(|runtime| {
                        runtime.sequencer_defs().into_iter().find(|def| def.id == id)
                    })
                    .map(|def| def.name)
                    .unwrap_or_else(|| format!("generator {id}"));
                state.report_generator_tick_error(
                    id,
                    name,
                    ":before-steps is ignored while a graph gates this generator: it ticks after the graph, so seq-emit :lock is refused".to_string(),
                );
            }
        }
        let log_graph_drive_chunk = debug_graph && debug_graph_drive_chunks < 60;
        // The graph stage: native gather/scatter over this chunk for the
        // graphs whose `:before-steps` equals `$before_steps`. It runs twice,
        // ahead of the step sequencer for `:before-steps` graphs (so a
        // `(emit :lock true …)` hold they start on a boundary covers the steps
        // on it; they see this chunk's step seeds one boundary late) and after
        // the step, neural and generator stages for the rest. A local macro
        // rather than a function: the stage reads and writes most of this
        // loop's state.
        macro_rules! drive_graph_stage {
            ($before_steps:expr) => {
            for graph_index in 0..graph_runtimes.len() {
                if graph_runtimes[graph_index].is_empty() {
                    continue;
                }
                if graph_manifests
                    .get(graph_index)
                    .is_some_and(|manifest| manifest.before_steps)
                    != $before_steps
                {
                    continue;
                }
                // A switched-off kit's rack-owned graphs do not run in this
                // chunk's scene (docs/rig-spec.md §6): no fires, no state
                // advance; they resume where they stood when the kit is on.
                if graph_manifests
                    .get(graph_index)
                    .and_then(|manifest| manifest.owner_rack)
                    .is_some_and(|group_id| snapshot.rack_parked(group_id))
                {
                    continue;
                }
                // Nor do the graphs of project-owned instances this scene
                // switches off (docs/rig-spec.md §10).
                if graph_manifests
                    .get(graph_index)
                    .is_some_and(|manifest| snapshot.instance_parked(manifest.id))
                {
                    continue;
                }
                // Graphs earlier in the order, and everything the trigger loop
                // enqueued, are what this graph's `:output` reads can see.
                feed_track_output_reads(
                    process_runtime,
                    &track_output_events,
                    &mut track_output_read_cursor,
                );
                let mut graph_emissions = Vec::new();
                let mut graph_eval_count = 0_usize;
                if scratch_runtime.is_some() {
                    let manifest = &graph_manifests[graph_index];
                    // Resolved (override-or-manifest) cap, carried on the runtime.
                    let max_poly = graph_runtimes[graph_index].max_poly();
                    // The driver pairs the node-rule predicate with the emit-time
                    // process-patch hook (scheduler/node_process.rs).
                    let mut driver = super::node_process::SchedulerGraphDriver {
                        scratch_runtime,
                        process_runtime,
                        snapshot,
                        manifest,
                        debug_graph,
                        debug_accum,
                        eval_count: 0,
                        last_delay_offset_steps: 0.0,
                        pending_resets: Vec::new(),
                    };
                    graph_runtimes[graph_index].process_block_with_driver(
                        chunk_start_beats,
                        chunk_end_beats,
                        scheduled_until_sample,
                        samples_per_quarter,
                        max_poly,
                        &mut driver,
                        &mut graph_emissions,
                    );
                    graph_eval_count += driver.eval_count;
                } else if debug_routing_enabled() {
                    eprintln!(
                        "[routing] skip graph-block reason=no-scratch-runtime graph_index={} chunk=({:.6}..{:.6})",
                        graph_index, chunk_start_beats, chunk_end_beats
                    );
                }
                if log_graph_drive_chunk {
                    eprintln!(
                        "[graph-drive]   runtime[{graph_index}] evals={} emissions={} node0_pending={}",
                        graph_eval_count,
                        graph_emissions.len(),
                        graph_runtimes[graph_index]
                            .pending_count_for_node(0)
                            .unwrap_or(0)
                    );
                }
                // Graph lock emissions (`(emit :lock true :params ...)`) stamp
                // sustaining voices/FX immediately AND hold their params for any
                // other source's hits landing in `[sample, sample + dur)`. They do
                // not play notes, gate generators, or seed other graphs.
                let mut graph_lock_emissions = Vec::new();
                graph_emissions.retain(|emission| {
                    if emission.lock {
                        graph_lock_emissions.push(emission.clone());
                        false
                    } else {
                        true
                    }
                });
                for emission in graph_lock_emissions {
                    let mut by_track: Vec<(usize, Vec<(crate::process::ParamRef, f32)>)> = Vec::new();
                    let mut push_param = |track: usize, param: crate::process::ParamRef, val: f32| {
                        if track >= snapshot.tracks.len() {
                            return;
                        }
                        if let Some((_, list)) = by_track.iter_mut().find(|(t, _)| *t == track) {
                            list.push((param, val));
                        } else {
                            by_track.push((track, vec![(param, val)]));
                        }
                    };
                    if let Some(track) = emission.event.track {
                        for (param, val) in emission.event.named_params {
                            push_param(track, param, val);
                        }
                    }
                    for (track, param, val) in emission.lock_targets {
                        push_param(track, param, val);
                    }
                    let dur_samples =
                        (emission.event.resolved.duration.max(0.0) as f64 * samples_per_quarter)
                            .round() as u64;
                    let owner_id = u64::MAX ^ graph_runtimes[graph_index].id;
                    let release_sample = emission.sample_time.saturating_add(dur_samples);
                    for (track, params) in by_track {
                        if params.is_empty() {
                            continue;
                        }
                        if !enqueue_named_param_stamp(
                            queue,
                            snapshot,
                            pattern_epoch,
                            emission.sample_time,
                            track,
                            &params,
                            Some((state, owner_id, release_sample)),
                        ) {
                            chunk_enqueued = false;
                            break;
                        }
                        if dur_samples > 0 {
                            process_runtime.lock_holds.engage(
                                track,
                                crate::generator::LockHoldEmission {
                                    generator_id: owner_id,
                                    engage_sample: emission.sample_time,
                                    release_sample,
                                    hold: crate::generator::EmittedLockHold {
                                        track: Some(track),
                                        offset_beats: 0.0,
                                        duration_beats: emission.event.resolved.duration,
                                        params,
                                        sustain_only: false,
                                    },
                                },
                            );
                        }
                    }
                    if !chunk_enqueued {
                        break;
                    }
                }
                if !chunk_enqueued {
                    break;
                }
                // A node routed to a generator gates (or restarts) it instead of
                // sounding a note: its fire becomes a gate trigger for the generator's
                // second pass below, and is neither enqueued nor retained for
                // replay (docs/jaki-trig-modes-spec.md §4, §6). Split before the
                // accent merge, which would fold two gate targets' coincident
                // same-note fires (both track `None`) into one.
                graph_emissions.retain(|emission| {
                    let Some(target) =
                        graph_runtimes[graph_index].node_gate_target(emission.node_index)
                    else {
                        return true;
                    };
                    generator_runtime.push_gate_trigger(
                        target.id,
                        crate::generator::GateTrigger {
                            kind: if target.restart {
                                crate::generator::GateTriggerKind::Restart
                            } else {
                                crate::generator::GateTriggerKind::Play
                            },
                            beat: emission.grid_beats,
                            duration_beats: emission.event.resolved.duration as f64,
                            note: emission.event.resolved.transpose as f32,
                            velocity: emission.event.resolved.velocity as f32,
                        },
                    );
                    false
                });
                // Velocity-merge coincident hits only when they are the same note.
                // Different notes at the same sample/track are polyphony.
                let mut cross_graph_seeds: Vec<(usize, f64, f32, f32, f32)> = Vec::new();
                for mut emission in merge_graph_emission_accents(graph_emissions) {
                    let straight_emission = emission.clone();
                    let graph_source = EmittedNetworkEventSource::Graph {
                        graph_index,
                        node_index: emission.node_index,
                    };
                    // The step the fire lands on, at its straight beat, supplies
                    // its device p-locks.
                    let landing = graph_source.resolve_track(emission.event.track).and_then(|track| {
                        StepLanding::resolve(
                            &*clock,
                            state,
                            snapshot,
                            track,
                            emission.grid_beats,
                            samples_per_quarter,
                        )
                    });
                    // Like a step there, the fire opens the gate of generators
                    // whose `:trigger` is its track (they tick in the second pass)
                    // and seeds any OTHER graph sequencer listening via `:seed-from`.
                    if let Some(track) = graph_source.resolve_track(emission.event.track) {
                        cross_graph_seeds.push((
                            track,
                            emission.grid_beats,
                            emission.event.resolved.transpose,
                            emission.event.resolved.velocity,
                            emission.event.resolved.duration,
                        ));
                        seed_generator_gates_from_hit(
                            generator_runtime,
                            &generator_trigger_tracks,
                            track,
                            crate::generator::GateTrigger {
                                kind: crate::generator::GateTriggerKind::Play,
                                beat: emission.grid_beats,
                                duration_beats: emission.event.resolved.duration as f64,
                                note: emission.event.resolved.transpose as f32,
                                velocity: emission.event.resolved.velocity as f32,
                            },
                            None,
                        );
                    }
                    // A fire aimed at a rack member plays through the rack's
                    // groove, keyed on its straight (quantized) beat (rack
                    // groove spec §Sites 2). No groove: unchanged.
                    // `None`: an early hit that already sounded before a
                    // mid-play resync.
                    let Some(sample_time) = grooved_emission_sample_time(
                        snapshot,
                        emission.event.track,
                        emission.sample_time,
                        emission.grid_beats,
                        samples_per_quarter,
                        groove_floor,
                    ) else {
                        continue;
                    };
                    emission.sample_time = sample_time;
                    emission.event.resolved.velocity = grooved_velocity(
                        snapshot,
                        emission.event.track,
                        emission.event.resolved.velocity,
                        emission.grid_beats,
                    );
                    let event_beats = sample_time_to_beats(
                        chunk_start_beats,
                        scheduled_until_sample,
                        emission.sample_time,
                        samples_per_quarter,
                    ) as f32;
                    if debug_routing_enabled() {
                        eprintln!(
                            "[routing] graph-emission graph={} node={} track={:?} sample={} beats={:.6} chain={:?} transpose={} vel={}",
                            graph_index,
                            emission.node_index,
                            emission.event.track,
                            emission.sample_time,
                            event_beats,
                            emission
                                .event
                                .track
                                .and_then(|track| snapshot.tracks.get(track))
                                .map(|track| track.params.midi_fx_chain.as_slice())
                                .unwrap_or(&[]),
                            emission.event.resolved.transpose,
                            emission.event.resolved.velocity
                        );
                    }
                    if !enqueue_emitted_network_event_with_midi_fx(
                        queue,
                        snapshot,
                        &mut track_output_events,
                        scratch_runtime,
                        process_runtime,
                        Some(&mut *midi_fx_quantizer_state),
                        pattern_epoch,
                        emission.sample_time,
                        samples_per_quarter as f32,
                        event_beats,
                        graph_source,
                        emission.event,
                        landing,
                        Some(LockQuery {
                            straight_sample: straight_emission.sample_time,
                            own_generator: None,
                        }),
                        debug_accum,
                    ) {
                        chunk_enqueued = false;
                        break;
                    }
                    graph_replay.push(RetainedGraphEmission {
                        generation: clock.seek_generation,
                        graph_id: graph_runtimes[graph_index].id,
                        route: graph_runtimes[graph_index].node_route(straight_emission.node_index),
                        enqueued_sample: emission.sample_time,
                        emission: straight_emission,
                    });
                }
                for (track, beat, note, vel, dur) in cross_graph_seeds {
                    seed_graph_runtimes_from_hit(
                        graph_runtimes,
                        Some(graph_index),
                        track,
                        beat,
                        note,
                        vel,
                        dur,
                    );
                }
                if !chunk_enqueued {
                    break;
                }
            }
            };
        }
        // `:before-steps` generators tick ahead of the step sequencer, so a
        // `seq-emit :lock` hold they start on a boundary covers the steps on
        // it. They see none of this chunk's step output.
        if !generator_before_steps.is_empty()
            && !run_generator_stage(
                generator_runtime,
                scratch_runtime,
                process_runtime,
                graph_runtimes,
                recent_track_events,
                parked_generators,
                slice_errors_reported,
                song_beat_offset,
                generator_owner_racks,
                clock,
                state,
                snapshot,
                queue,
                &mut track_output_events,
                midi_fx_quantizer_state,
                pattern_epoch,
                chunk_start_beats,
                chunk_end_beats,
                scheduled_until_sample,
                samples_per_quarter,
                groove_floor,
                debug_accum,
                true,
                &generator_trigger_tracks,
                |id| generator_before_steps.contains(&id) && !gated_generators.contains(&id),
            )
        {
            break;
        }
        // `:before-steps` graphs run here too, after the generators whose
        // holds their own fires should see.
        drive_graph_stage!(true);
        if !chunk_enqueued {
            break;
        }
        for trigger in triggers {
            if trigger.recovered_lag.is_some() {
                // A grooved step whose straight boundary a mid-play resync
                // already passed (eseq-groove.8): it is scheduled again only
                // when it had not sounded yet, i.e. a LATE hit the cleared
                // queue still held (scheduled at or after `rendered` under
                // the groove it was scheduled with, which a groove change
                // since may differ from), and the current groove still puts
                // it there. Anything else about the step (off-step p-locks,
                // early or straight hits) happened before the resync, so it
                // is skipped before any side effect.
                let straight = trigger.straight_sample(scheduled_until_sample);
                let still_due = snapshot.tracks[trigger.track].steps[trigger.step].active
                    && clock.step_hit_was_queued(trigger.track, trigger.step, straight, rendered)
                    && step_trigger_sample_time(
                        snapshot,
                        &trigger,
                        straight,
                        sample_rate,
                        samples_per_quarter,
                        groove_floor,
                    )
                    .is_some_and(|sample| sample >= rendered);
                if !still_due {
                    continue;
                }
            }
            let trigger_sample_time = scheduled_until_sample + trigger.offset as u64;
            feed_track_output_reads(
                process_runtime,
                &track_output_events,
                &mut track_output_read_cursor,
            );
            let conductor_invocations =
                process_runtime.take_conductor_invocations_before(trigger.absolute_beats);
            if !invoke_conductor_invocations(
                scratch_runtime,
                process_runtime,
                graph_runtimes,
                conductor_invocations,
                debug_accum,
            ) || !enqueue_due_process_emissions(
                queue,
                snapshot,
                &mut track_output_events,
                scratch_runtime,
                midi_fx_quantizer_state,
                process_runtime,
                pattern_epoch,
                chunk_start_beats,
                scheduled_until_sample,
                trigger.absolute_beats,
                samples_per_quarter,
                groove_floor,
                Some(&|track, beats| {
                    StepLanding::resolve(&*clock, state, snapshot, track, beats, samples_per_quarter)
                }),
                debug_accum,
            ) {
                chunk_enqueued = false;
                break;
            }
            process_neural_boundaries_until(
                neural_runtime,
                &mut neural_cursor_beats,
                &mut neural_cursor_sample,
                trigger.absolute_beats,
                trigger_sample_time,
                samples_per_quarter,
                &mut neural_events,
            );
            if let Some((reset_offset, reset_beats)) =
                neural_reset_groups.get(neural_reset_group_idx).copied()
            {
                if reset_offset == trigger.offset
                    && (reset_beats - trigger.absolute_beats).abs() <= 1e-9
                {
                    neural_runtime.reset_state(reset_beats);
                    neural_cursor_beats = reset_beats;
                    neural_cursor_sample = trigger_sample_time;
                    neural_reset_group_idx += 1;
                }
            }
            if !snapshot.tracks[trigger.track].steps[trigger.step].active {
                // Off-step boundary: p-locks on an inactive step apply to the
                // whole track at that boundary — instrument p-locks to every
                // active voice, effect p-locks to the per-track chain — and
                // then hold (voice/node params are sticky) until the next
                // p-lock or the next ON trigger's full param stamp. The live
                // device-print latch substitutes here too, so a held printing
                // knob is heard on sparse patterns, not just on triggers.
                let sample_time = scheduled_until_sample + trigger.offset as u64;
                if record_plocks {
                    record_trigger_plocks(
                        state,
                        &snapshot.tracks[trigger.track],
                        trigger.track,
                        trigger.step,
                        trigger.absolute_beats,
                        false,
                    );
                }
                let print_overrides =
                    state.device_print_override.values_for_track(trigger.track);
                let mut off_step_effect_params =
                    resolve_track_send_params(snapshot, trigger.track, trigger.step);
                off_step_effect_params.extend(resolve_effect_plocks(
                    snapshot,
                    trigger.track,
                    trigger.step,
                    print_overrides.as_ref(),
                ));
                if !off_step_effect_params.is_empty() {
                    chunk_enqueued &= queue.push(ScheduledEvent {
                        audition_generation: 0,
                        pattern_epoch,
                        sample_time,
                        kind: ScheduledEventKind::EffectParams {
                            track: trigger.track,
                            effect_params: off_step_effect_params,
                        },
                    }).is_ok();
                }
                chunk_enqueued &= enqueue_instrument_param_change(
                    queue,
                    pattern_epoch,
                    sample_time,
                    trigger.track,
                    resolve_instrument_plocks(
                        snapshot,
                        trigger.track,
                        trigger.step,
                        print_overrides.as_ref(),
                    ),
                );
                // Instrument Rack tracks keep their p-locks inside the rack
                // (macros, slot params, slot devices), which the two
                // track-level resolvers above never see. One event per
                // locked (or currently printing) off step lets the audio
                // side apply them to the rack's sounding voices.
                if rack_off_step_has_params(state, snapshot, trigger.track, trigger.step) {
                    chunk_enqueued &= queue
                        .push(ScheduledEvent {
                            audition_generation: 0,
                            pattern_epoch,
                            sample_time,
                            kind: ScheduledEventKind::RackParams {
                                track: trigger.track,
                                step: trigger.step,
                            },
                        })
                        .is_ok();
                }
                if !chunk_enqueued {
                    break;
                }
                continue;
            }
            if track_has_live_midi_fx_notes(
                live_midi_fx_tracks,
                snapshot,
                midi_fx_descriptors_for_scheduling(),
                trigger.track,
            ) {
                continue;
            }
            let track = &snapshot.tracks[trigger.track];
            if trigger.step == 0 && pending_accum_reset[trigger.track] {
                pending_accum_reset[trigger.track] = false;
                if let Some(def) = ACCUMULATOR_REGISTRY.get(track.params.accumulator_idx) {
                    accumulator_states[trigger.track] = AccumulatorRuntimeState {
                        value: def.reset_value,
                        reversed: false,
                    };
                } else {
                    accumulator_states[trigger.track] = AccumulatorRuntimeState::default();
                }
            }
            let step_snapshot = &track.steps[trigger.step];
            let step_boundary_sample_time = trigger.straight_sample(scheduled_until_sample);
            // Step Delay, then the feel: the member's rack groove replaces
            // track/step swing when it has one (rack groove spec §Sites 1).
            let Some(sample_time) = step_trigger_sample_time(
                snapshot,
                &trigger,
                step_boundary_sample_time,
                sample_rate,
                samples_per_quarter,
                groove_floor,
            ) else {
                // An early groove hit that already sounded before a mid-play
                // resync: the whole step was handled then (rack groove spec
                // §Early hits), so it is not handled again.
                continue;
            };
            if record_plocks {
                record_trigger_plocks(
                    state,
                    track,
                    trigger.track,
                    trigger.step,
                    trigger.absolute_beats,
                    true,
                );
            }
            clock.record_queued_step_hit(
                trigger.track,
                trigger.step,
                step_boundary_sample_time,
                sample_time,
            );

            let mut resolved = ResolvedStep {
                duration: step_snapshot.params[StepParam::Duration.index()],
                velocity: step_snapshot.params[StepParam::Velocity.index()],
                speed: step_snapshot.params[StepParam::Speed.index()],
                aux_a: step_snapshot.params[StepParam::AuxA.index()],
                aux_b: step_snapshot.params[StepParam::AuxB.index()],
                transpose: step_snapshot.params[StepParam::Transpose.index()],
                pan: step_snapshot.params[StepParam::Pan.index()],
                chop: step_snapshot.params[StepParam::Chop.index()],
                retrig: step_snapshot.params[StepParam::Retrig.index()],
                retrig_rate: step_snapshot.params[StepParam::RetrigRate.index()],
                variant: step_snapshot.params[StepParam::Variant.index()],
            };
            let bar_transpose =
                track.bar_transposes[crate::sequencer::bar_of_step(trigger.step)];
            // Live step-param printing (bead eseq-jc9): while the *step*
            // panel's print latch is armed for this track, the latched values
            // are what must be HEARD now — the pattern write lands behind the
            // playhead (each step is stamped after it was already scheduled),
            // so without this substitution a printed value would only become
            // audible one loop later. Substituting here mirrors exactly what
            // the stamped step_data plays back on the next pass. Chord-backed
            // steps own their sounding durations per note (they beat
            // `resolved.duration` at fire time), and the stamp moves them by
            // the base-param delta (`set_step_param_no_publish`) — so the
            // audible substitution carries the same delta onto the scheduled
            // chord below. Transpose needs no chord handling: playback
            // already applies `resolved.transpose - step_transpose` as a
            // delta per chord note (`resolved_chord_transpose`).
            let mut print_chord_duration_delta: Option<f32> = None;
            {
                let overrides = state
                    .step_print_override
                    .values_for_track(trigger.track);
                // Log exactly what this step plays with: the control thread
                // prints these values (not the picker's later position), so
                // the recorded pass reproduces what was heard.
                state
                    .step_print_override
                    .record_heard(trigger.track, trigger.step, overrides);
                if let Some(value) = overrides.get(StepParam::Velocity) {
                    resolved.velocity = value;
                }
                if let Some(value) = overrides.get(StepParam::Duration) {
                    print_chord_duration_delta = Some(value - resolved.duration);
                    resolved.duration = value;
                }
                if let Some(value) = overrides.get(StepParam::Transpose) {
                    resolved.transpose = value;
                }
                // Retrig/Rate are the roll knobs: without the pre-echo a drag
                // is inaudible until the loop wraps, which defeats the whole
                // performance gesture (docs/step-retrig-spec.md).
                if let Some(value) = overrides.get(StepParam::Retrig) {
                    resolved.retrig = value;
                }
                if let Some(value) = overrides.get(StepParam::RetrigRate) {
                    resolved.retrig_rate = value;
                }
                // Pan is printable too; without the substitution the latched
                // knob is only heard once the loop wraps.
                if let Some(value) = overrides.get(StepParam::Pan) {
                    resolved.pan = value;
                }
            }
            // Bar transpose (Cirklon P3 bar XPOSE, eseq-m14x): one value per
            // 16-step page, applied to every note the bar plays. Folded in
            // BEFORE the process chain runs, so `(current-note)` and every
            // process read already carry it and a note grab's replace
            // formula keeps it. It lands AFTER the print-override
            // substitution above because that substitution stands in for the
            // step_data write behind the playhead — which the next pass
            // plays back with the bar transpose on top, exactly like this.
            // Chord steps move with it for free: playback applies
            // `resolved.transpose - step_transpose` as a delta per chord
            // note. Scene transpose is applied later and stacks on top.
            resolved.transpose += bar_transpose;
            let mut process_overlay = ProcessTargetOverlay::default();
            let mut process_base_alive = true;
            let step_beats = trigger.samples_per_step / samples_per_quarter as f32;
            let process_chain = &track.process_chain;
            let mut process_inlet_writes =
                process_runtime.take_step_process_inlet_writes(trigger.track, process_chain);
            let mut deferred_process_inlet_writes = Vec::new();
            for (slot_index, slot) in process_chain.slots.iter().enumerate() {
                if !slot.enabled {
                    continue;
                }
                let slot_inlet_writes =
                    process_inlet_writes.remove(&slot_index).unwrap_or_default();
                let writes = process_runtime.step_process_writes_with_inlet_writes(
                    slot,
                    trigger.step,
                    trigger.cycle,
                    track.params.num_steps,
                    Some(&slot_inlet_writes),
                );
                {
                    let mut inlet_context = ProcessInletWriteContext {
                        chain: process_chain,
                        current_slot_index: Some(slot_index),
                        current_fire_writes: &mut process_inlet_writes,
                        deferred_writes: &mut deferred_process_inlet_writes,
                    };
                    apply_process_target_writes(
                        snapshot,
                        midi_fx_descriptors_for_scheduling(),
                        trigger.track,
                        trigger.step,
                        &mut resolved,
                        &mut process_overlay,
                        Some(slot),
                        &writes,
                        Some(&mut inlet_context),
                    );
                }
                let event = process_step_event_value(
                    trigger.track,
                    trigger.step,
                    trigger.cycle,
                    trigger.absolute_beats,
                    sample_time,
                    resolved,
                    step_beats,
                );
                if let Some(invocation) = process_runtime.step_process_invocation_with_inlet_writes(
                    slot,
                    crate::process::ProcessStepRunContext {
                        track: trigger.track,
                        step: trigger.step,
                        cycle: trigger.cycle,
                        beat: trigger.absolute_beats,
                        sample_time,
                        step_beats,
                        resolved,
                        note: crate::process::step_authored_note(
                            &step_snapshot.chord,
                            &step_snapshot.params,
                        ),
                        event,
                        fire_seed: None,
                        after_reset: false,
                        delay_offset_steps: 0.0,
                    },
                    Some(&slot_inlet_writes),
                ) {
                    if !invoke_process_cascade(
                        scratch_runtime,
                        process_runtime,
                        invocation,
                        debug_accum,
                        |scratch, process_runtime, runtime_id, commands| {
                            super::roll::collect_process_roll_requests(
                                commands,
                                trigger.absolute_beats,
                                step_beats,
                                resolved.duration,
                                &mut pending_process_rolls,
                            );
                            collect_pattern_length_requests(
                                commands,
                                trigger.track,
                                trigger.absolute_beats,
                                &mut pending_pattern_lengths,
                            );
                            let mut inlet_context = ProcessInletWriteContext {
                                chain: process_chain,
                                current_slot_index: Some(slot_index),
                                current_fire_writes: &mut process_inlet_writes,
                                deferred_writes: &mut deferred_process_inlet_writes,
                            };
                            apply_step_process_commands(
                                scratch,
                                process_runtime,
                                runtime_id,
                                snapshot,
                                midi_fx_descriptors_for_scheduling(),
                                trigger.track,
                                trigger.step,
                                trigger.absolute_beats,
                                trigger.samples_per_step,
                                Some(slot),
                                &mut resolved,
                                &mut process_overlay,
                                &mut process_base_alive,
                                commands,
                                Some(&mut inlet_context),
                                debug_accum,
                            );
                            apply_graph_process_commands(graph_runtimes, commands);
                        },
                    ) {
                        chunk_enqueued = false;
                        break;
                    }
                }
            }
            if !chunk_enqueued {
                break;
            }
            for deferred in deferred_process_inlet_writes.drain(..) {
                process_runtime.defer_step_process_inlet_write(
                    deferred.track,
                    deferred.instance_id,
                    deferred.inlet,
                    deferred.write,
                );
            }
            if !process_overlay.instrument_effective.is_empty() {
                state.publish_process_effective_params(
                    trigger.track,
                    &process_overlay.instrument_effective,
                );
            }
            if !process_overlay.send_effective.is_empty() {
                state.publish_process_effective_sends(
                    trigger.track,
                    &process_overlay.send_effective,
                );
            }
            let track_fire_event = process_step_event_value(
                trigger.track,
                trigger.step,
                trigger.cycle,
                trigger.absolute_beats,
                sample_time,
                resolved,
                step_beats,
            );
            let track_fire_step_context = crate::process::ProcessStepEventContext {
                track: trigger.track,
                step: trigger.step,
                cycle: trigger.cycle,
                beat: trigger.absolute_beats,
                sample_time,
                step_beats,
                resolved,
                note: crate::process::step_authored_note(
                    &step_snapshot.chord,
                    &step_snapshot.params,
                ),
                written_inlets: Vec::new(),
                after_reset: false,
                delay_offset_steps: 0.0,
            };
            for invocation in process_runtime.track_fires_at(
                trigger.track,
                track_fire_event.clone(),
                trigger.absolute_beats,
                sample_time,
                track_fire_step_context.clone(),
            ) {
                if !invoke_process_cascade(
                    scratch_runtime,
                    process_runtime,
                    invocation,
                    debug_accum,
                    |scratch, process_runtime, runtime_id, commands| {
                        super::roll::collect_process_roll_requests(
                            commands,
                            trigger.absolute_beats,
                            step_beats,
                            resolved.duration,
                            &mut pending_process_rolls,
                        );
                        collect_pattern_length_requests(
                            commands,
                            trigger.track,
                            trigger.absolute_beats,
                            &mut pending_pattern_lengths,
                        );
                        apply_step_process_commands(
                            scratch,
                            process_runtime,
                            runtime_id,
                            snapshot,
                            midi_fx_descriptors_for_scheduling(),
                            trigger.track,
                            trigger.step,
                            trigger.absolute_beats,
                            trigger.samples_per_step,
                            None,
                            &mut resolved,
                            &mut process_overlay,
                            &mut process_base_alive,
                            commands,
                            None,
                            debug_accum,
                        );
                        apply_graph_process_commands(graph_runtimes, commands);
                    },
                ) {
                    chunk_enqueued = false;
                    break;
                }
            }
            if !chunk_enqueued
                || !enqueue_due_process_emissions(
                    queue,
                    snapshot,
                    &mut track_output_events,
                    scratch_runtime,
                    midi_fx_quantizer_state,
                    process_runtime,
                    pattern_epoch,
                    chunk_start_beats,
                    scheduled_until_sample,
                    trigger.absolute_beats,
                    samples_per_quarter,
                    groove_floor,
                    Some(&|track, beats| {
                        StepLanding::resolve(&*clock, state, snapshot, track, beats, samples_per_quarter)
                    }),
                    debug_accum,
                )
            {
                chunk_enqueued = false;
                break;
            }
            // Groove accent (rack groove spec §Application, eseq-groove.5):
            // the member's groove scales the base trig's resolved velocity at
            // the same straight transport beat that keyed its timing. It lands
            // AFTER the process chain, exactly once per sounding event: the
            // chain reads the straight velocity (as it reads straight timing),
            // and everything the chain spawns (ratchets, `emit`s) is a process
            // event that `enqueue_due_process_emissions` grooves at its own
            // beat. Grooving here first would scale those spawned events twice.
            // The accumulator below builds on the grooved base like any other
            // base-event consumer.
            resolved.velocity = grooved_velocity(
                snapshot,
                Some(trigger.track),
                resolved.velocity,
                trigger.boundary_beats,
            );
            let rs = &mut accumulator_states[trigger.track];
            let builtin_count = ACCUMULATOR_REGISTRY.len();
            let actions = if let Some(def) = ACCUMULATOR_REGISTRY.get(track.params.accumulator_idx)
            {
                let (actions, raw_new) =
                    (def.func)(resolved, resolved.aux_a, rs.value, rs.reversed);
                rs.value = apply_limit_mode(
                    raw_new,
                    track.params.accum_limit,
                    AccumMode::from_u32(track.params.accum_mode),
                    &mut rs.reversed,
                );
                actions
            } else if track.params.accumulator_idx >= builtin_count {
                let delta = if rs.reversed {
                    -resolved.aux_a
                } else {
                    resolved.aux_a
                };
                let raw_new = rs.value + delta;
                rs.value = apply_limit_mode(
                    raw_new,
                    track.params.accum_limit,
                    AccumMode::from_u32(track.params.accum_mode),
                    &mut rs.reversed,
                );
                let print_overrides =
                    state.device_print_override.values_for_track(trigger.track);
                let mut effect_params = resolve_effect_params(
                    snapshot,
                    trigger.track,
                    trigger.step,
                    print_overrides.as_ref(),
                );
                effect_params.extend(resolve_track_send_params(
                    snapshot,
                    trigger.track,
                    trigger.step,
                ));
                let mut instrument_params = resolve_instrument_params(
                    snapshot,
                    trigger.track,
                    trigger.step,
                    print_overrides.as_ref(),
                );
                upsert_effect_params(&mut effect_params, process_overlay.effect_params.clone());
                upsert_instrument_params(
                    &mut instrument_params,
                    process_overlay.instrument_params.clone(),
                );
                let script_idx = if let Some(runtime) = scratch_runtime.as_ref() {
                    if let Some(name) = track.params.script_accumulator_name.as_ref() {
                        runtime
                            .accumulator_names()
                            .iter()
                            .position(|entry| entry == name)
                    } else {
                        track.params.accumulator_idx.checked_sub(builtin_count)
                    }
                } else {
                    None
                };
                if debug_accum && debug_accum_invocations < 200 {
                    let debug_note_spans =
                        track_note_spans_for_trigger(snapshot, trigger.track, trigger.step);
                    eprintln!(
                        "[accum] trigger track={} step={} acc_idx={} script_name={:?} runtime={} script_idx={:?} chord={:?} chord_durs={:?} dur={} note_spans={:?}",
                        trigger.track,
                        trigger.step,
                        track.params.accumulator_idx,
                        track.params.script_accumulator_name,
                        scratch_runtime.is_some(),
                        script_idx,
                        step_snapshot.chord,
                        step_snapshot.chord_durations,
                        resolved.duration,
                        debug_note_spans,
                    );
                }
                if let (Some(runtime), Some(script_idx)) = (scratch_runtime.as_mut(), script_idx) {
                    let note_spans =
                        track_note_spans_for_trigger(snapshot, trigger.track, trigger.step);
                    runtime.set_position(trigger.track, trigger.step);
                    match runtime.invoke_accumulator(
                        script_idx,
                        trigger.step,
                        rs.value,
                        resolved,
                        step_snapshot.chord.clone(),
                        step_snapshot.chord_durations.clone(),
                        step_snapshot.params[StepParam::Transpose.index()],
                        Some(note_spans.clone()),
                        trigger.samples_per_step
                            / (sample_rate as f32 * 60.0 / snapshot.transport.bpm as f32),
                        track.params.num_steps,
                        track.effect_slots.clone(),
                        track.instrument_slot.clone(),
                        effect_params,
                        instrument_params.to_vec(),
                    ) {
                        Ok(output) => {
                            if debug_accum && debug_accum_invocations < 200 {
                                eprintln!(
                                    "[accum] invoke ok track={} step={} suppressed={} emitted={} resolved={:?}",
                                    trigger.track,
                                    trigger.step,
                                    output.suppressed,
                                    output.emitted.len(),
                                    output.resolved,
                                );
                                for (idx, emitted) in output.emitted.iter().take(12).enumerate() {
                                    eprintln!(
                                        "[accum] emitted[{}] offset={} note={} dur={} vel={} chord={:?}",
                                        idx,
                                        emitted.offset_beats,
                                        emitted.resolved.transpose,
                                        emitted.resolved.duration,
                                        emitted.resolved.velocity,
                                        emitted.chord,
                                    );
                                }
                            }
                            debug_accum_invocations = debug_accum_invocations.saturating_add(1);
                            let samples_per_quarter =
                                sample_rate as f32 * 60.0 / snapshot.transport.bpm as f32;
                            let step_beats = trigger.samples_per_step / samples_per_quarter;
                            let mut accumulator_events = Vec::new();
                            if !output.suppressed && process_base_alive {
                                process_runtime.record_track_fire(
                                    trigger.track,
                                    trigger.absolute_beats,
                                    sample_time,
                                    crate::process::resolved_values_from_step(
                                        output.resolved,
                                        &step_snapshot.params,
                                    ),
                                );
                                let mut event_effect_params = output.effect_params.clone();
                                event_effect_params.extend(resolve_track_send_params(
                                    snapshot,
                                    trigger.track,
                                    trigger.step,
                                ));
                                let mut event_instrument_params =
                                    scheduled_instrument_params_from_vec(
                                        output.instrument_params.clone(),
                                    );
                                upsert_effect_params(
                                    &mut event_effect_params,
                                    process_overlay.effect_params.clone(),
                                );
                                upsert_instrument_params(
                                    &mut event_instrument_params,
                                    process_overlay.instrument_params.clone(),
                                );
                                accumulator_events.push(MidiFxEvent {
                                    live_origins: Vec::new(),
                                    offset_beats: 0.0,
                                    track: trigger.track,
                                    step: trigger.step,
                                    samples_per_step: trigger.samples_per_step,
                                    step_beats,
                                    resolved: output.resolved,
                                    chord: step_snapshot.chord.clone(),
                                    chord_durations: step_snapshot.chord_durations.clone(),
                                    chord_delays: step_snapshot.chord_delays.clone(),
                                    chord_step_transpose: step_snapshot.params
                                        [StepParam::Transpose.index()],
                                    note_spans: Some(note_spans.clone()),
                                    arp_phase_beats: trigger.absolute_beats as f32,
                                    midi_fx_params: process_overlay.midi_fx_params.clone(),
                                    effect_params: event_effect_params,
                                    instrument_params: event_instrument_params,
                                    instrument_tensor_params: resolve_instrument_tensor_params(
                                        snapshot,
                                        trigger.track,
                                        trigger.step,
                                    ),
                                    sampler_params: resolve_sampler_params(
                                        snapshot,
                                        trigger.track,
                                        trigger.step,
                                    ),
                                    rack_macro_values: process_overlay.rack_macro_values,
                                    rack_slot_params: Default::default(),
                                    source: EventSource::Step {
                                        track: trigger.track,
                                        step: trigger.step,
                                        instrument_fingerprint: 0,
                                    },
                                });
                            }
                            for emitted in output.emitted {
                                let target_track = emitted.track.unwrap_or(trigger.track);
                                if target_track >= snapshot.tracks.len() {
                                    continue;
                                }
                                let chord_len = emitted.chord.len();
                                let mut event_effect_params = emitted.effect_params;
                                event_effect_params.extend(resolve_track_send_params(
                                    snapshot,
                                    target_track,
                                    trigger.step,
                                ));
                                let mut event_instrument_params =
                                    scheduled_instrument_params_from_vec(emitted.instrument_params);
                                if target_track == trigger.track {
                                    upsert_effect_params(
                                        &mut event_effect_params,
                                        process_overlay.effect_params.clone(),
                                    );
                                    upsert_instrument_params(
                                        &mut event_instrument_params,
                                        process_overlay.instrument_params.clone(),
                                    );
                                }
                                let event = MidiFxEvent {
                                    live_origins: Vec::new(),
                                    offset_beats: emitted.offset_beats,
                                    track: trigger.track,
                                    step: trigger.step,
                                    samples_per_step: trigger.samples_per_step,
                                    step_beats,
                                    resolved: emitted.resolved,
                                    chord: emitted.chord,
                                    chord_durations: emitted.chord_durations,
                                    chord_delays: vec![0.0; chord_len],
                                    chord_step_transpose: emitted.chord_step_transpose,
                                    note_spans: None,
                                    arp_phase_beats: trigger.absolute_beats as f32,
                                    midi_fx_params: process_overlay.midi_fx_params.clone(),
                                    effect_params: event_effect_params,
                                    instrument_params: event_instrument_params,
                                    instrument_tensor_params: resolve_instrument_tensor_defaults(
                                        snapshot,
                                        target_track,
                                    ),
                                    sampler_params: resolve_sampler_params(
                                        snapshot,
                                        trigger.track,
                                        trigger.step,
                                    ),
                                    rack_macro_values: process_overlay.rack_macro_values,
                                    rack_slot_params: Default::default(),
                                    source: EventSource::Step {
                                        track: trigger.track,
                                        step: trigger.step,
                                        instrument_fingerprint: 0,
                                    },
                                };
                                if let Some(event) = rebind_midi_fx_event_to_track(
                                    snapshot,
                                    event,
                                    target_track,
                                    state
                                        .device_print_override
                                        .values_for_track(target_track)
                                        .as_ref(),
                                ) {
                                    accumulator_events.push(event);
                                }
                            }
                            for event in accumulator_events {
                                if track_has_live_midi_fx_notes(
                                    live_midi_fx_tracks,
                                    snapshot,
                                    midi_fx_descriptors_for_scheduling(),
                                    event.track,
                                ) {
                                    continue;
                                }
                                let final_events = if snapshot.tracks[event.track]
                                    .params
                                    .midi_fx_position
                                    == MidiFxPosition::PostAccumulator
                                    && !snapshot.tracks[event.track].params.midi_fx_chain.is_empty()
                                {
                                    run_midi_fx_chain_for_track(
                                        runtime,
                                        snapshot,
                                        event.track,
                                        vec![event],
                                        Some(&mut *midi_fx_quantizer_state),
                                        0,
                                        debug_accum,
                                    )
                                } else {
                                    vec![event]
                                };
                                if !enqueue_midi_fx_events(
                                    queue,
                                    snapshot,
                                    &mut track_output_events,
                                    pattern_epoch,
                                    sample_time,
                                    sample_time_to_beats(
                                        chunk_start_beats,
                                        scheduled_until_sample,
                                        sample_time,
                                        samples_per_quarter.into(),
                                    ),
                                    samples_per_quarter,
                                    process_runtime.global_transpose(),
                                    final_events,
                                ) {
                                    chunk_enqueued = false;
                                    break;
                                }
                            }
                            if !chunk_enqueued {
                                break;
                            }
                            continue;
                        }
                        Err(err) => {
                            if debug_accum && debug_accum_invocations < 200 {
                                eprintln!(
                                    "[accum] invoke err track={} step={} script_idx={} err={}",
                                    trigger.track, trigger.step, script_idx, err
                                );
                            }
                            debug_accum_invocations = debug_accum_invocations.saturating_add(1);
                        }
                    }
                } else if debug_accum && debug_accum_invocations < 200 {
                    eprintln!(
                        "[accum] no script runtime/index track={} step={} runtime={} script_idx={:?}",
                        trigger.track,
                        trigger.step,
                        scratch_runtime.is_some(),
                        script_idx
                    );
                    debug_accum_invocations = debug_accum_invocations.saturating_add(1);
                }
                crate::accumulator::ActionBuffer::just(StepAction::Play(resolved))
            } else {
                crate::accumulator::ActionBuffer::just(StepAction::Play(resolved))
            };

            let mut recorded_track_fire = false;
            // What this step plays is heard from its straight boundary, even
            // when groove or the step's delay sounds it later: a listener on
            // the same boundary takes this note, not the one before it.
            let played_mark = track_output_events.len();
            for action in actions.iter() {
                if !process_base_alive {
                    continue;
                }
                let (target_track, resolved) = match *action {
                    StepAction::Play(resolved) => (trigger.track, resolved),
                    StepAction::SendToTrack { track, resolved } => (track, resolved),
                    StepAction::Silence => continue,
                };
                if !recorded_track_fire {
                    process_runtime.record_track_fire(
                        trigger.track,
                        trigger.absolute_beats,
                        sample_time,
                        crate::process::resolved_values_from_step(resolved, &step_snapshot.params),
                    );
                    recorded_track_fire = true;
                }
                if target_track >= snapshot.tracks.len() {
                    continue;
                }
                if track_has_live_midi_fx_notes(
                    live_midi_fx_tracks,
                    snapshot,
                    midi_fx_descriptors_for_scheduling(),
                    target_track,
                ) {
                    continue;
                }
                let same_track_process_targets = target_track == trigger.track;
                let print_overrides =
                    state.device_print_override.values_for_track(target_track);
                let mut effect_params = resolve_effect_params(
                    snapshot,
                    target_track,
                    trigger.step,
                    print_overrides.as_ref(),
                );
                effect_params.extend(resolve_track_send_params(
                    snapshot,
                    target_track,
                    trigger.step,
                ));
                let mut instrument_params = resolve_instrument_params(
                    snapshot,
                    target_track,
                    trigger.step,
                    print_overrides.as_ref(),
                );
                let midi_fx_params = if same_track_process_targets {
                    upsert_effect_params(&mut effect_params, process_overlay.effect_params.clone());
                    upsert_instrument_params(
                        &mut instrument_params,
                        process_overlay.instrument_params.clone(),
                    );
                    process_overlay.midi_fx_params.clone()
                } else {
                    Vec::new()
                };
                let instrument_tensor_params =
                    resolve_instrument_tensor_params(snapshot, target_track, trigger.step);
                let samples_per_quarter = sample_rate as f32 * 60.0 / snapshot.transport.bpm as f32;
                if snapshot.tracks[target_track].params.midi_fx_position
                    == MidiFxPosition::PostAccumulator
                    && !snapshot.tracks[target_track]
                        .params
                        .midi_fx_chain
                        .is_empty()
                {
                    if let Some(runtime) = scratch_runtime.as_mut() {
                        let mut midi_fx_params = midi_fx_params;
                        let mut seed_event = step_event_from_resolved(
                            snapshot,
                            target_track,
                            trigger.step,
                            trigger.samples_per_step,
                            resolved,
                            step_chord_data(snapshot, target_track, trigger.step),
                            effect_params,
                            instrument_params,
                            instrument_tensor_params.clone(),
                        );
                        // The window events are built from the seed's parts,
                        // so a `seq-emit :lock` hold folds in here (its
                        // rack-slot values have nowhere to go on this path).
                        apply_lock_holds(
                            snapshot,
                            midi_fx_descriptor_source.as_ref(),
                            &process_runtime.lock_holds,
                            step_boundary_sample_time,
                            None,
                            &mut seed_event,
                            &mut midi_fx_params,
                        );
                        let resolved = seed_event.resolved;
                        let effect_params = seed_event.effect_params.clone();
                        let instrument_params = seed_event.instrument_params.clone();
                        let mut events = midi_fx_window_events_from_step(
                            snapshot,
                            midi_fx_descriptors_for_scheduling(),
                            target_track,
                            trigger.step,
                            trigger.samples_per_step,
                            trigger.samples_per_step / samples_per_quarter,
                            samples_per_quarter.into(),
                            trigger.absolute_beats as f32,
                            resolved,
                            effect_params,
                            instrument_params,
                            instrument_tensor_params,
                        );
                        for event in &mut events {
                            event.midi_fx_params = midi_fx_params.clone();
                        }
                        let events = run_midi_fx_chain_for_track(
                            runtime,
                            snapshot,
                            target_track,
                            events,
                            Some(&mut *midi_fx_quantizer_state),
                            0,
                            debug_accum,
                        );
                        if !enqueue_midi_fx_events(
                            queue,
                            snapshot,
                            &mut track_output_events,
                            pattern_epoch,
                            sample_time,
                            sample_time_to_beats(
                                chunk_start_beats,
                                scheduled_until_sample,
                                sample_time,
                                samples_per_quarter.into(),
                            ),
                            samples_per_quarter.into(),
                            process_runtime.global_transpose(),
                            events,
                        ) {
                            chunk_enqueued = false;
                            break;
                        }
                        let seed_beats = trigger.absolute_beats;
                        neural_runtime.process_seed_at(&seed_event, seed_beats);
                        if clock.graph_seed_is_new(seed_beats, samples_per_quarter.into()) {
                            seed_step_listeners(
                                graph_runtimes,
                                generator_runtime,
                                &generator_trigger_tracks,
                                &seed_event,
                                seed_beats,
                                trigger.boundary_beats,
                                samples_per_quarter.into(),
                            );
                        }
                    } else {
                        let mut chord = step_chord_data(snapshot, target_track, trigger.step);
                        if target_track == trigger.track {
                            shift_chord_durations_for_print(
                                &mut chord,
                                print_chord_duration_delta,
                            );
                        }
                        let mut step_event = step_event_from_resolved(
                            snapshot,
                            target_track,
                            trigger.step,
                            trigger.samples_per_step,
                            resolved,
                            chord,
                            effect_params,
                            instrument_params,
                            instrument_tensor_params,
                        );
                        apply_lock_holds(
                            snapshot,
                            midi_fx_descriptor_source.as_ref(),
                            &process_runtime.lock_holds,
                            step_boundary_sample_time,
                            None,
                            &mut step_event,
                            // No chain runs on this path.
                            &mut Vec::new(),
                        );
                        let ok = enqueue_step_event(
                            queue,
                            snapshot,
                            &mut track_output_events,
                            pattern_epoch,
                            sample_time,
                            sample_time_to_beats(
                                chunk_start_beats,
                                scheduled_until_sample,
                                sample_time,
                                samples_per_quarter.into(),
                            ),
                            samples_per_quarter,
                            process_runtime.global_transpose(),
                            step_event.clone(),
                        );
                        let seed_beats = trigger.absolute_beats;
                        neural_runtime.process_seed_at(&step_event, seed_beats);
                        if clock.graph_seed_is_new(seed_beats, samples_per_quarter.into()) {
                            seed_step_listeners(
                                graph_runtimes,
                                generator_runtime,
                                &generator_trigger_tracks,
                                &step_event,
                                seed_beats,
                                trigger.boundary_beats,
                                samples_per_quarter.into(),
                            );
                        }
                        if !ok {
                            chunk_enqueued = false;
                            break;
                        }
                    }
                } else {
                    let mut chord = step_chord_data(snapshot, target_track, trigger.step);
                    if target_track == trigger.track {
                        shift_chord_durations_for_print(&mut chord, print_chord_duration_delta);
                    }
                    let mut step_event = step_event_from_resolved(
                        snapshot,
                        target_track,
                        trigger.step,
                        trigger.samples_per_step,
                        resolved,
                        chord,
                        effect_params,
                        instrument_params,
                        instrument_tensor_params,
                    );
                    apply_lock_holds(
                        snapshot,
                        midi_fx_descriptor_source.as_ref(),
                        &process_runtime.lock_holds,
                        step_boundary_sample_time,
                        None,
                        &mut step_event,
                        // No chain runs on this path.
                        &mut Vec::new(),
                    );
                    let ok = enqueue_step_event(
                        queue,
                        snapshot,
                        &mut track_output_events,
                        pattern_epoch,
                        sample_time,
                        sample_time_to_beats(
                            chunk_start_beats,
                            scheduled_until_sample,
                            sample_time,
                            samples_per_quarter.into(),
                        ),
                        samples_per_quarter,
                        process_runtime.global_transpose(),
                        step_event.clone(),
                    );
                    let seed_beats = trigger.absolute_beats;
                    neural_runtime.process_seed_at(&step_event, seed_beats);
                    // A step the clock re-found below the last resync's old
                    // frontier already seeded the graphs, which were not
                    // rewound (their emissions are replayed instead).
                    if clock.graph_seed_is_new(seed_beats, samples_per_quarter.into()) {
                        seed_step_listeners(
                            graph_runtimes,
                            generator_runtime,
                            &generator_trigger_tracks,
                            &step_event,
                            seed_beats,
                            trigger.boundary_beats,
                            samples_per_quarter.into(),
                        );
                    }
                    if !ok {
                        chunk_enqueued = false;
                        break;
                    }
                }
            }
            for event in track_output_events.iter_mut().skip(played_mark) {
                event.step_beat.get_or_insert(trigger.absolute_beats);
            }
            if !chunk_enqueued {
                break;
            }
        }
        if chunk_enqueued {
            let conductor_invocations =
                process_runtime.take_conductor_invocations_through(chunk_end_beats);
            chunk_enqueued = invoke_conductor_invocations(
                scratch_runtime,
                process_runtime,
                graph_runtimes,
                conductor_invocations,
                debug_accum,
            ) && enqueue_due_process_emissions(
                queue,
                snapshot,
                &mut track_output_events,
                scratch_runtime,
                midi_fx_quantizer_state,
                process_runtime,
                pattern_epoch,
                chunk_start_beats,
                scheduled_until_sample,
                chunk_end_beats,
                samples_per_quarter,
                groove_floor,
                Some(&|track, beats| {
                    StepLanding::resolve(&*clock, state, snapshot, track, beats, samples_per_quarter)
                }),
                debug_accum,
            );
        }
        if !chunk_enqueued {
            break;
        }
        neural_runtime.process_boundaries_with_outputs(
            neural_cursor_beats,
            chunk_end_beats,
            neural_cursor_sample,
            samples_per_quarter,
            &mut neural_events,
        );
        state.set_neural_visualization(neural_runtime.visualization_snapshot());
        neural_events.retain_mut(|output| {
            if !output.emit_trigger {
                return true;
            }
            let event_beats = sample_time_to_beats(
                chunk_start_beats,
                scheduled_until_sample,
                output.sample_time,
                samples_per_quarter,
            );
            // A fire into another track lands on that track's step grid at
            // its straight beat and takes that step's device p-locks.
            if let Some(landing) = StepLanding::resolve(
                &*clock,
                state,
                snapshot,
                output.event.track,
                event_beats,
                samples_per_quarter,
            ) {
                land_network_event(snapshot, &landing, &mut output.event);
            }
            // `None`: an early groove hit that already sounded before a
            // mid-play resync.
            let Some(sample_time) = grooved_or_swung_network_sample_time(
                snapshot,
                &output.event,
                output.sample_time,
                event_beats,
                samples_per_quarter,
                groove_floor,
            ) else {
                return false;
            };
            output.sample_time = sample_time;
            output.event.resolved.velocity = grooved_velocity(
                snapshot,
                Some(output.event.track),
                output.event.resolved.velocity,
                event_beats,
            );
            true
        });
        neural_events.sort_by_key(|output| {
            let neuron = match output.event.source {
                EventSource::Network { neuron, .. } => neuron,
                EventSource::Step { .. } => 0,
            };
            (output.sample_time, output.event.track, neuron)
        });
        for output in merge_neural_output_accents(neural_events) {
            let sample_time = output.sample_time;
            let event_beats = sample_time_to_beats(
                chunk_start_beats,
                scheduled_until_sample,
                sample_time,
                samples_per_quarter,
            ) as f32;
            if output.emit_trigger {
                let dur_beats = if samples_per_quarter.is_finite() && samples_per_quarter > 0.0 {
                    (output.event.resolved.duration as f64 * output.event.samples_per_step as f64
                        / samples_per_quarter) as f32
                } else {
                    0.25
                };
                seed_graph_runtimes_from_hit(
                    graph_runtimes,
                    None,
                    output.event.track,
                    event_beats as f64,
                    output.event.resolved.transpose,
                    output.event.resolved.velocity,
                    dur_beats,
                );
            }
            if !enqueue_neural_output_with_midi_fx(
                queue,
                snapshot,
                &mut track_output_events,
                scratch_runtime,
                process_runtime,
                Some(&mut *midi_fx_quantizer_state),
                pattern_epoch,
                sample_time,
                samples_per_quarter as f32,
                event_beats,
                output,
                debug_accum,
            ) {
                chunk_enqueued = false;
                break;
            }
        }
        if !chunk_enqueued {
            break;
        }

        // Lisp-defined generators: self-clocked over this chunk, additive
        // (like the neural layer). Each boundary invokes the generator's
        // :tick on the scheduler-side VM; seq-emit output is resolved to a
        // NetworkTrigger here. Graph-gated generators run after the graph
        // stage below; `:before-steps` ones already ran.
        // Generator ticks read every track's harmony (jaki's `harmony`):
        // hand the process reads all output enqueued so far this chunk.
        if !generator_runtime.is_empty() {
            feed_track_output_reads(
                process_runtime,
                &track_output_events,
                &mut track_output_read_cursor,
            );
            record_recent_track_events(
                recent_track_events,
                &track_output_events,
                &mut track_event_record_cursor,
            );
        }
        if !generator_runtime.is_empty()
            && !run_generator_stage(
                generator_runtime,
                scratch_runtime,
                process_runtime,
                graph_runtimes,
                recent_track_events,
                parked_generators,
                slice_errors_reported,
                song_beat_offset,
                generator_owner_racks,
                clock,
                state,
                snapshot,
                queue,
                &mut track_output_events,
                midi_fx_quantizer_state,
                pattern_epoch,
                chunk_start_beats,
                chunk_end_beats,
                scheduled_until_sample,
                samples_per_quarter,
                groove_floor,
                debug_accum,
                false,
                &generator_trigger_tracks,
                |id| !gated_generators.contains(&id) && !generator_before_steps.contains(&id),
            )
        {
            break;
        }
        // …and what the generators just emitted: a track only a generator
        // plays (a jaki route, no steps) is otherwise never fed, so its
        // `:output` reads (and the next chunk's harmony) stay empty.
        feed_track_output_reads(process_runtime, &track_output_events, &mut track_output_read_cursor);
        record_recent_track_events(
            recent_track_events,
            &track_output_events,
            &mut track_event_record_cursor,
        );

        // Scheduler-owned processes: self-clocked like generators, but with
        // named inlets/outlets/channels and a pending store for future emits.
        if !process_runtime.is_empty() {
            if scratch_runtime.is_some() {
                // Listeners woken by this chunk's control-thread channel
                // writes run before the clocked processes, matching the beat
                // the writes were applied at.
                let mut invocations = std::mem::take(&mut channel_write_invocations);
                invocations.extend(process_runtime.process_block(
                    chunk_start_beats,
                    chunk_end_beats,
                    scheduled_until_sample,
                    samples_per_quarter,
                ));
                for invocation in invocations {
                    let mut pending_invocations = vec![invocation];
                    let mut processed_invocations = 0usize;
                    while let Some(invocation) = pending_invocations.pop() {
                        processed_invocations += 1;
                        if processed_invocations > PROCESS_EVENT_CASCADE_LIMIT {
                            if debug_accum || debug_routing_enabled() {
                                eprintln!(
                                    "[process] listener cascade limit exceeded limit={}",
                                    PROCESS_EVENT_CASCADE_LIMIT
                                );
                            }
                            chunk_enqueued = false;
                            break;
                        }
                        let invocation_beat = invocation.beat;
                        let process_runtime_id = invocation.runtime_id;
                        let Some(scratch) = scratch_runtime.as_mut() else {
                            break;
                        };
                        match scratch.invoke_process_run(invocation) {
                            Ok(result) => {
                                apply_graph_process_commands(graph_runtimes, &result.commands);
                                let mut followups = process_runtime.apply_run_result(result);
                                followups.reverse();
                                pending_invocations.extend(followups);
                            }
                            Err(err) => {
                                if debug_accum || debug_routing_enabled() {
                                    eprintln!(
                                        "[process] run error process={} beat={:.6} err={}",
                                        process_runtime_id, invocation_beat, err
                                    );
                                }
                            }
                        }
                        if !enqueue_due_process_emissions(
                            queue,
                            snapshot,
                            &mut track_output_events,
                            scratch_runtime,
                            midi_fx_quantizer_state,
                            process_runtime,
                            pattern_epoch,
                            chunk_start_beats,
                            scheduled_until_sample,
                            invocation_beat,
                            samples_per_quarter,
                            groove_floor,
                            Some(&|track, beats| {
                                StepLanding::resolve(&*clock, state, snapshot, track, beats, samples_per_quarter)
                            }),
                            debug_accum,
                        ) {
                            chunk_enqueued = false;
                            break;
                        }
                    }
                    if !chunk_enqueued {
                        break;
                    }
                }
                if chunk_enqueued
                    && !enqueue_due_process_emissions(
                        queue,
                        snapshot,
                        &mut track_output_events,
                        scratch_runtime,
                        midi_fx_quantizer_state,
                        process_runtime,
                        pattern_epoch,
                        chunk_start_beats,
                        scheduled_until_sample,
                        chunk_end_beats,
                        samples_per_quarter,
                        groove_floor,
                        Some(&|track, beats| {
                            StepLanding::resolve(&*clock, state, snapshot, track, beats, samples_per_quarter)
                        }),
                        debug_accum,
                    )
                {
                    chunk_enqueued = false;
                }
            } else if debug_routing_enabled() {
                eprintln!(
                    "[routing] skip process-block reason=no-scratch-runtime chunk=({:.6}..{:.6})",
                    chunk_start_beats, chunk_end_beats
                );
            }
        }

        // Publish after the process cascade so UI polling sees values written
        // by processes in this chunk, including contention with a live widget.
        // Replacing the complete map also removes channels dropped by a later
        // authoring sync. Unchanged chunks do no allocation or locking here.
        let channel_epoch = process_runtime.payload_epoch();
        if *published_process_channel_epoch != Some(channel_epoch) {
            state.publish_process_channel_values(process_runtime.channel_value_literals());
            *published_process_channel_epoch = Some(channel_epoch);
        }
        if let Some(scopes) = process_runtime.take_step_process_scopes_if_changed() {
            state.publish_process_scope_values(scopes);
        }
        if let Some(errors) = process_runtime.take_run_errors_if_changed() {
            state.publish_process_run_errors(errors);
        }
        if !chunk_enqueued {
            break;
        }

        // Graph-mode sequencers: native gather/scatter over this chunk. Each
        // fired node's :update predicate runs on the scheduler VM; firings
        // resolve to NetworkTriggers (velocity-merged + max_poly), additive
        // like the neural/generator layers.
        if log_graph_drive_chunk {
            eprintln!(
                "[graph-drive] runtimes={} scratch={} chunk=({:.3}..{:.3})",
                graph_runtimes.len(),
                scratch_runtime.is_some(),
                chunk_start_beats,
                chunk_end_beats
            );
            for (i, rt) in graph_runtimes.iter().enumerate() {
                eprintln!("[graph-drive]   runtime[{i}] is_empty={}", rt.is_empty());
            }
        }
        drive_graph_stage!(false);
        publish_graph_visualizations(state, &graph_runtimes, chunk_end_beats);
        if log_graph_drive_chunk {
            debug_graph_drive_chunks += 1;
        }
        if !chunk_enqueued {
            break;
        }
        record_recent_track_events(
            recent_track_events,
            &track_output_events,
            &mut track_event_record_cursor,
        );
        if !gated_generators.is_empty()
            && !run_generator_stage(
                generator_runtime,
                scratch_runtime,
                process_runtime,
                graph_runtimes,
                recent_track_events,
                parked_generators,
                slice_errors_reported,
                song_beat_offset,
                generator_owner_racks,
                clock,
                state,
                snapshot,
                queue,
                &mut track_output_events,
                midi_fx_quantizer_state,
                pattern_epoch,
                chunk_start_beats,
                chunk_end_beats,
                scheduled_until_sample,
                samples_per_quarter,
                groove_floor,
                debug_accum,
                false,
                &generator_trigger_tracks,
                |id| gated_generators.contains(&id),
            )
        {
            break;
        }
        // Ratchets a `:triggers :all` chain scheduled on a graph, generator
        // or neural hit above are due in this chunk too.
        if !enqueue_due_process_emissions(
            queue,
            snapshot,
            &mut track_output_events,
            scratch_runtime,
            midi_fx_quantizer_state,
            process_runtime,
            pattern_epoch,
            chunk_start_beats,
            scheduled_until_sample,
            chunk_end_beats,
            samples_per_quarter,
            groove_floor,
            Some(&|track, beats| {
                StepLanding::resolve(&*clock, state, snapshot, track, beats, samples_per_quarter)
            }),
            debug_accum,
        ) {
            break;
        }
        feed_track_output_reads(process_runtime, &track_output_events, &mut track_output_read_cursor);
        record_recent_track_events(
            recent_track_events,
            &track_output_events,
            &mut track_event_record_cursor,
        );

        if let Some(runtime) = scratch_runtime.as_mut() {
            for pending in midi_fx_quantizer_state.drain_due(chunk_end_beats) {
                let deadline_sample = scheduled_until_sample.saturating_add(
                    ((pending.deadline_beats - chunk_start_beats).max(0.0) * samples_per_quarter)
                        .round() as u64,
                );
                let events = run_midi_fx_chain_for_track_inner(
                    runtime,
                    snapshot,
                    pending.source_track,
                    vec![pending.event],
                    Some(&mut *midi_fx_quantizer_state),
                    pending.resume_stage_idx,
                    0,
                    [false; MAX_TRACKS],
                    debug_accum,
                );
                if !enqueue_midi_fx_events(
                    queue,
                    snapshot,
                    &mut track_output_events,
                    pattern_epoch,
                    deadline_sample,
                    pending.deadline_beats,
                    samples_per_quarter as f32,
                    process_runtime.global_transpose(),
                    events,
                ) {
                    chunk_enqueued = false;
                    break;
                }
            }
        }
        // Graph node patches ran above; their run errors (expr cards) reach
        // the UI with this chunk rather than the next.
        if let Some(errors) = process_runtime.take_run_errors_if_changed() {
            state.publish_process_run_errors(errors);
        }
        if !chunk_enqueued {
            break;
        }
        for request in pending_process_rolls.drain(..) {
            if scheduler.roll.engage_process_roll(request, clock, snapshot, state) {
                scheduler.roll.publish_windows(state, request.grid_beats);
            }
        }
        for (track, steps, fired_beats) in pending_pattern_lengths.drain(..) {
            clock.request_pattern_length(snapshot, track, steps, fired_beats);
        }

        // Track rolling (docs/rolling-core-spec.md 4.2): emit held-note roll
        // hits on every roll-grid boundary inside this chunk, layered on top
        // of pattern playback. The rate is re-read from the transport atomics
        // every chunk (F2) so mid-hold rate switches take effect at the next
        // boundary; note-offs drained before this pass cancel every hit not
        // yet inside the lookahead horizon (F3).
        if state.transport.roll_mode.load(Ordering::Relaxed) && scheduler.roll.any_held() {
            let roll_grid = crate::sequencer::Timebase::from_index(
                state.transport.roll_rate.load(Ordering::Relaxed),
            )
            .step_beats(MAX_STEPS);
            if !schedule_roll_hits(
                queue,
                snapshot,
                &mut track_output_events,
                state,
                &*clock,
                &mut scheduler.roll,
                roll_grid,
                chunk_start_beats,
                chunk_end_beats,
                scheduled_until_sample,
                rendered,
                samples_per_quarter,
                pattern_epoch,
                process_runtime.global_transpose(),
            ) {
                break;
            }
        }

        scheduled_until_sample = scheduled_until_sample.saturating_add(chunk_frames as u64);
    }
    // The last in-loop feed precedes the chunk's quantizer drain and roll
    // hits, and a queue-full `break` skips it entirely; `track_output_events`
    // is a per-call local, so anything not fed here would never reach the
    // `:output` reads or the harmony timeline.
    feed_track_output_reads(
        &mut scheduler.process_runtime,
        &track_output_events,
        &mut track_output_read_cursor,
    );

    scheduler.debug_graph_drive_chunks = debug_graph_drive_chunks;
    scheduler.debug_accum_invocations = debug_accum_invocations;
    state.set_track_output_current_beat(scheduler.clock.total_beats);
    state.append_track_output_events(track_output_events);
    SchedulerLookaheadResult {
        scheduled_until_sample,
    }
}

/// Collect the `length!` commands of one process run on `track`.
fn collect_pattern_length_requests(
    commands: &[crate::process::ProcessRunCommand],
    track: usize,
    fired_beats: f64,
    pending: &mut Vec<(usize, usize, f64)>,
) {
    for command in commands {
        if let crate::process::ProcessRunCommand::PatternLength(steps) = command {
            pending.push((track, *steps, fired_beats));
        }
    }
}

/// Whether an inactive step on `track` needs a `RackParams` event: the track
/// is an Instrument Rack and either something in the rack is p-locked at
/// `step` or a rack-macro print latch is held for the track (so a printing
/// knob is heard on sparse patterns, like the device-print latch is).
pub(super) fn rack_off_step_has_params(
    state: &SequencerState,
    snapshot: &SequencerSnapshot,
    track: usize,
    step: usize,
) -> bool {
    let Some(rack) = snapshot
        .tracks
        .get(track)
        .and_then(|track| track.rack_track.as_ref())
    else {
        return false;
    };
    rack.step_has_plocks(step)
        || state
            .rack_macro_print_override
            .values_for_track(track)
            .iter()
            .any(Option::is_some)
}

/// Hand the process reads every output event enqueued since the last call, so
/// `(read (track n :chord|:key :output))` follows what each instrument is
/// actually sent. Reads see output enqueued before them: a follower firing on
/// the same boundary as its source sees the source's new notes only when the
/// source was enqueued first (an earlier graph, or the trigger loop).
/// Steps that share a tick run in listening order: a track whose lanes listen
/// to another track plays after it, so what it reads is the note its source
/// plays on that same tick (docs/manual/process-lanes.md, "Listening to
/// another track"). Sorting is stable, so recovered groove trigs stay first
/// and tracks with no listening between them keep track order.
fn order_triggers_by_listening(
    triggers: &mut [super::clock::SnapshotTrigger],
    snapshot: &SequencerSnapshot,
) {
    if triggers.len() < 2 {
        return;
    }
    let num_tracks = snapshot.tracks.len();
    let sources: Vec<_> = snapshot
        .tracks
        .iter()
        .map(|track| crate::process::track_listening_sources(&track.process_chain, num_tracks))
        .collect();
    if sources.iter().all(|from| from.is_empty()) {
        return;
    }
    let rank = crate::process::track_listening_ranks(&sources);
    triggers.sort_by_key(|trigger| {
        (
            trigger.recovered_lag.is_none(),
            trigger.offset,
            rank.get(trigger.track).copied().unwrap_or(usize::MAX),
        )
    });
}

fn feed_track_output_reads(
    process_runtime: &mut crate::process::ProcessRuntime,
    events: &[TrackOutputEvent],
    cursor: &mut usize,
) {
    for event in events.get(*cursor..).unwrap_or(&[]) {
        process_runtime.record_track_played(
            event.track,
            event.beat,
            event.step_beat.unwrap_or(event.beat),
            event.harmony.end_beat,
            event.harmony.pitches(),
            event.values,
            event.harmony.step_beats,
        );
    }
    *cursor = events.len();
}

/// Resolve an emitted slice against its clip as the board holds it now: the
/// clip's start is the slice's origin, its end bounds it, and its gain and
/// transpose apply. Fails when `track` is not an audio track or has no such
/// clip. Returns the track that plays it: `track` itself, or for a slice
/// emitted into a combo the pool voice its chop claims
/// (docs/voice-pool-spec.md).
///
/// `live` is the song beat of a slice a sequencer fires while the
/// arrangement plays (`None` for one the combo lane itself plays, and in
/// session playback). Such a slice is noted by an open recording; with none
/// open it gives way, `Ok(None)`, where a recorded region has what it plays
/// into (docs/combo-recording-spec.md §4).
fn resolve_slice(
    state: &SequencerState,
    emission: &crate::generator::SliceEmission,
    host_rate: f64,
    live: Option<(f64, f64)>,
) -> Result<Option<(usize, crate::audio_track::SliceStart)>, String> {
    use crate::audio_track::combo_lane::{LaneTarget, Recorded, RecordedKind};
    let slice = &emission.slice;
    let slots = state.audio_player_slots();
    if !slots.track_has_slot(slice.track) {
        return Err(format!("seq-emit-slice: track {} is not an audio track", slice.track));
    }
    let (mut start, source) = slots
        .board
        .with_clip(slice.track, slice.clip, |clip| {
            let start_frame = clip.start_frame as f64 + slice.source_offset_frames;
            let end = clip.loop_end as f64;
            let start = crate::audio_track::SliceStart {
                sample_time: emission.sample_time,
                clip: slice.clip,
                start_frame,
                frames: slice.source_frames.unwrap_or(0.0),
                // 0 only for a clip with no end of its own (`loop_end` 0:
                // the source's end): a start past the clip's end plays nothing.
                limit_frame: end.max(0.0),
                max_host_frames: emission.max_host_frames,
                max_seconds: 0.0,
                audition: false,
                rate: slice.rate * 2f32.powf(clip.transpose / 12.0),
                gain: slice.gain * 10f32.powf(clip.gain_db / 20.0),
                fade_in_seconds: slice.fade_in_seconds,
                fade_out_seconds: slice.fade_out_seconds,
                source_slot: 0,
                cut: false,
            };
            (start, clip.source.clone())
        })
        .ok_or_else(|| format!("seq-emit-slice: track {} has no clip {}", slice.track, slice.clip))?;
    // The span as emitted, to the clip's end (or its source's) when the
    // slice names no length: what the chop plays, for "save what's
    // playing" (docs/combo-values-spec.md §4) and for a recording.
    let played = || {
        let end_frame = if start.limit_frame > 0.0 {
            start.limit_frame
        } else {
            slots.board.source_info(&source).map_or(0.0, |(_, frames)| frames as f64)
        };
        let frames = match slice.source_frames {
            Some(frames) if end_frame > 0.0 => frames.min(end_frame - start.start_frame),
            Some(frames) => frames,
            None => end_frame - start.start_frame,
        };
        crate::audio_track::voice_pool::PlayedChop {
            track: slice.track,
            clip: slice.clip,
            source: source.clone(),
            start_frame: start.start_frame,
            frames: frames.max(0.0),
            rate: slice.rate,
            gain: slice.gain,
        }
    };
    // Note a live slice in the open recording. One whose length is not
    // known yet (no `:len`, on a clip with no end whose source is still
    // decoding) cannot be saved as a chop, and is not noted.
    let record = |target: LaneTarget, key: Option<&str>, chop: &crate::audio_track::voice_pool::PlayedChop| {
        let Some((beat, samples_per_quarter)) = live else {
            return;
        };
        if !(chop.frames > 0.0) {
            return;
        }
        slots.lane.record(Recorded {
            target,
            beat,
            kind: RecordedKind::Slice {
                voice: key.map(str::to_string),
                chop: crate::combo_values::ChopValue {
                    source: chop.source.clone(),
                    start: chop.start_frame,
                    len: chop.frames,
                    rate: chop.rate,
                    pitch: 0.0,
                    gain: chop.gain,
                },
                clip: chop.clip,
                dur: (emission.max_host_frames > 0 && samples_per_quarter > 0.0)
                    .then(|| emission.max_host_frames as f64 / samples_per_quarter),
                fade_in: slice.fade_in_seconds,
                fade_out: slice.fade_out_seconds,
            },
        });
    };
    let Some(voice) = &slice.voice else {
        let target = LaneTarget::Track(slice.track);
        if live.is_some_and(|(beat, _)| slots.lane.silences_live(target, beat)) {
            return Ok(None);
        }
        record(target, None, &played());
        return Ok(Some((slice.track, start)));
    };
    let combo = match &voice.combo {
        crate::generator::ComboRef::Id(id) => *id,
        crate::generator::ComboRef::Name(name) => slots
            .pool
            .combo_named(name)
            .ok_or_else(|| format!("seq-emit-slice: there is no combo \"{name}\" (combo-ensure)"))?,
    };
    let target = LaneTarget::Combo(combo);
    if live.is_some_and(|(beat, _)| slots.lane.silences_live(target, beat)) {
        return Ok(None);
    }
    // When the slice is over, where that can be told: its `:dur`, else its
    // span at its rate once the source is decoded. The pool frees a
    // one-shot's voice for anything that starts after it.
    let span_frames = slots.board.source_info(&source).map(|(source_rate, frames)| {
        let total = frames as f64;
        let lo = start.start_frame.clamp(0.0, total);
        let limit = if start.limit_frame > 0.0 { start.limit_frame.min(total) } else { total };
        let hi = if start.frames > 0.0 { (lo + start.frames).min(limit) } else { limit };
        let step = f64::from(start.rate.abs()) * f64::from(source_rate.max(1)) / host_rate.max(1.0);
        if !(hi - lo >= 1.0) || !step.is_finite() || step < 1e-6 {
            0
        } else {
            ((hi - lo) / step).ceil() as u64
        }
    });
    // A decoded slice with zero playable span will be dropped by `voice_for`;
    // skip claiming (or stealing) a pool voice for silence.
    if span_frames == Some(0) {
        return Ok(Some((slice.track, start)));
    }
    let host_frames = match (span_frames, start.max_host_frames) {
        (Some(span), 0) => Some(span),
        (Some(span), cap) => Some(span.min(cap)),
        (None, 0) => None,
        (None, cap) => Some(cap),
    };
    let claim = slots
        .pool
        .claim(
            combo,
            &voice.key,
            start.sample_time,
            host_frames.map(|frames| start.sample_time.saturating_add(frames)),
            state.audio_rendered_sample(),
            |track| slots.slice_activity(track),
        )
        .map_err(|error| format!("seq-emit-slice: {error}"))?;
    let chop = played();
    record(target, Some(&voice.key), &chop);
    slots.pool.note_played(combo, &voice.key, start.sample_time, state.audio_rendered_sample(), chop);
    // The voice reads the clip from the slot of the track that owns it.
    start.source_slot = if claim.track == slice.track { 0 } else { slots.track_source_slot(slice.track) };
    start.cut = claim.cut;
    Ok(Some((claim.track, start)))
}

/// A slice of saved chop `hash`, starting on `sample_time`: the chop is
/// resolved to a clip the project holds now and, with `voice`, claims its
/// pool voice. `None` when it cannot play. For the combo lane and for a
/// combo launched by hand (`App::combo_launch_recorded`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn resolve_saved_chop(
    state: &SequencerState,
    library: &crate::combo_values::ComboLibrary,
    hash: &str,
    voice: Option<crate::generator::SliceVoiceTarget>,
    sample_time: u64,
    max_host_frames: u64,
    fades: (f32, f32),
    host_rate: f64,
) -> Option<(usize, crate::audio_track::SliceStart)> {
    let stored = library.chop_by_hash(hash)?;
    let place = crate::audio_track::voice_pool::resolve_chop(&state.audio_player_slots().board, stored)?;
    let chop = &stored.chop;
    let emission = crate::generator::SliceEmission {
        generator_id: 0,
        sample_time,
        max_host_frames,
        slice: crate::generator::EmittedSlice {
            track: place.track,
            clip: place.clip,
            offset_beats: 0.0,
            source_offset_frames: place.offset,
            source_frames: Some(place.len),
            duration_beats: None,
            rate: chop.rate * 2f32.powf(chop.pitch / 12.0),
            gain: chop.gain,
            fade_in_seconds: fades.0,
            fade_out_seconds: fades.1,
            voice,
        },
    };
    resolve_slice(state, &emission, host_rate, None).ok().flatten()
}

/// Play the arrangement's combo lane over song beats `[song.0, song.1)`,
/// the chunk that starts on `chunk_sample` (docs/combo-recording-spec.md
/// §4): every launch and slice recorded there is resolved now, its saved
/// chop to a clip the project holds, and starts on its own sample. Recalls
/// are the App's (`App::drive_combo_lane`): a strip is not sample-timed.
/// An event that cannot play is dropped and counted.
fn run_combo_lane_stage<const QUEUE_CAP: usize>(
    state: &SequencerState,
    queue: &ScheduledEventQueue<QUEUE_CAP>,
    pattern_epoch: u64,
    song: (f64, f64),
    chunk_sample: u64,
    samples_per_quarter: f64,
    host_rate: f64,
) {
    use crate::audio_track::combo_lane::LaneTarget;
    use crate::sequencer::ComboEventKind;
    let slots = state.audio_player_slots();
    let regions = slots.lane.regions();
    if regions.is_empty() {
        return;
    }
    let library = slots.pool.library();
    for region in regions.iter() {
        if region.end_beat <= song.0 || region.start_beat >= song.1 {
            continue;
        }
        let from = song.0 - region.start_beat;
        let until = song.1.min(region.end_beat) - region.start_beat;
        let first = region.events.partition_point(|event| event.beat < from);
        for event in region.events[first..].iter().take_while(|event| event.beat < until) {
            let beat = region.start_beat + event.beat;
            // A recording that has played into the target has it.
            if !slots.lane.region_has(region.target, beat) {
                continue;
            }
            let sample_time = chunk_sample
                .saturating_add(((beat - song.0) * samples_per_quarter).round().max(0.0) as u64);
            // (voice key, chop hash) of everything the event fires.
            let (fires, dur, fade_in, fade_out): (Vec<(Option<&str>, &str)>, _, _, _) = match &event.kind {
                ComboEventKind::Recall { .. } => continue,
                ComboEventKind::Slice { voice, chop, dur, fade_in, fade_out } => {
                    (vec![(voice.as_deref(), chop.as_str())], *dur, *fade_in, *fade_out)
                }
                ComboEventKind::Launch { value, dur, fade_in, fade_out } => {
                    match library.combo(&crate::combo_values::ValueRef::Hash(value.clone())) {
                        Some((_, combo)) => (
                            combo.chops.iter().map(|chop| (Some(chop.voice.as_str()), chop.chop.as_str())).collect(),
                            *dur,
                            *fade_in,
                            *fade_out,
                        ),
                        None => {
                            slots.lane.note_dropped();
                            continue;
                        }
                    }
                }
            };
            for (key, hash) in fires {
                let voice = match (region.target, key) {
                    (LaneTarget::Combo(combo), Some(key)) => Some(crate::generator::SliceVoiceTarget {
                        combo: crate::generator::ComboRef::Id(combo),
                        key: key.to_string(),
                    }),
                    (LaneTarget::Track(_), None) => None,
                    _ => {
                        slots.lane.note_dropped();
                        continue;
                    }
                };
                let max_host_frames =
                    dur.map_or(0, |beats| ((beats * samples_per_quarter).round().max(1.0)) as u64);
                match resolve_saved_chop(
                    state,
                    &library,
                    hash,
                    voice,
                    sample_time,
                    max_host_frames,
                    (fade_in, fade_out),
                    host_rate,
                ) {
                    Some((track, slice)) => {
                        let event = ScheduledEvent {
                            audition_generation: 0,
                            pattern_epoch,
                            sample_time,
                            kind: ScheduledEventKind::AudioSlice { track, slice },
                        };
                        if queue.push(event).is_err() {
                            slots.lane.note_dropped();
                            return;
                        }
                    }
                    // Its audio is not in the project any more, its combo
                    // is gone, or every voice is held.
                    None => slots.lane.note_dropped(),
                }
            }
        }
    }
}

/// Re-enqueue the graph emissions a mid-play resync cleared with the queue
/// (docs/rack-groove-spec.md §Early hits, eseq-groove.8). The resync rewinds
/// the step clock to `rendered` but not the graph runtimes, which already
/// evaluated every boundary up to the old frontier: re-running them would
/// fire those boundaries twice, and skipping them loses what they emitted.
/// So what they emitted is replayed through the CURRENT snapshot's groove,
/// routing and MIDI fx, exactly like a fresh emission, keeping only what
/// has not sounded: it must have been enqueued at or after `rendered` (so
/// it was still in the cleared queue) and its re-grooved sample must be at
/// or after `rendered` too (an early move that lands before it is dropped). Replayed emissions stay
/// retained under the current generation, for a later resync.
/// One pass of the Lisp-generator stage over a chunk: tick the generators
/// `include` accepts, resolve their `seq-emit` output to network triggers and
/// enqueue them. False when the queue filled (the chunk stops there).
///
/// When one of them has a `:trigger` track, the chunk is ticked boundary by
/// boundary, and on each boundary the generators without a trigger track
/// tick first, their hits enqueued (seeding gates) before the rest tick: a
/// hit one generator plays on another's trigger track then opens its gate on
/// that boundary whatever the buffer size.
const RECENT_TRACK_EVENTS_CAP: usize = 64;

fn record_recent_track_events(
    recent: &mut Vec<Vec<crate::lisp_host::GeneratorTrackEvent>>,
    events: &[TrackOutputEvent],
    cursor: &mut usize,
) {
    while *cursor < events.len() {
        let ev = &events[*cursor];
        *cursor += 1;
        if recent.len() <= ev.track {
            recent.resize_with(ev.track + 1, Vec::new);
        }
        let bucket = &mut recent[ev.track];
        bucket.push(crate::lisp_host::GeneratorTrackEvent {
            beat: ev.beat,
            note: ev.transpose,
            velocity: ev.velocity,
        });
        if bucket.len() > RECENT_TRACK_EVENTS_CAP {
            let drain = bucket.len() - RECENT_TRACK_EVENTS_CAP;
            bucket.drain(0..drain);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn run_generator_stage<const QUEUE_CAP: usize>(
    generator_runtime: &mut crate::generator::GeneratorRuntime,
    scratch_runtime: &mut Option<lisp_host::ScratchControlRuntime>,
    process_runtime: &mut crate::process::ProcessRuntime,
    graph_runtimes: &mut [crate::graph::GraphRuntime],
    recent_track_events: &[Vec<crate::lisp_host::GeneratorTrackEvent>],
    parked_generators: &mut std::collections::HashSet<u64>,
    slice_errors_reported: &mut std::collections::HashSet<u64>,
    song_beat_offset: Option<f64>,
    generator_owner_racks: &std::collections::HashMap<u64, u64>,
    clock: &SnapshotSequencerClock,
    state: &SequencerState,
    snapshot: &SequencerSnapshot,
    queue: &ScheduledEventQueue<QUEUE_CAP>,
    track_output_events: &mut Vec<TrackOutputEvent>,
    midi_fx_quantizer_state: &mut MidiFxQuantizerState,
    pattern_epoch: u64,
    chunk_start_beats: f64,
    chunk_end_beats: f64,
    scheduled_until_sample: u64,
    samples_per_quarter: f64,
    groove_floor: crate::groove::GrooveFloor,
    debug_accum: bool,
    allow_locks: bool,
    trigger_tracks: &[(u64, usize)],
    include: impl Fn(u64) -> bool,
) -> bool {
    if let Some(scratch) = scratch_runtime.as_mut() {
        // Channel snapshot for chan-get: ticks in this chunk observe
        // process-channel writes from earlier chunks (processes run
        // after generators within a chunk).
        scratch.set_generator_channel_values(
            process_runtime.payload_epoch(),
            process_runtime.channel_values(),
        );
        // Harmony for `gen-track-harmony` (jaki's `harmony` action): this
        // chunk's step boundaries are already recorded, so each tick reads
        // the step its source is on at the tick's own beat.
        scratch.set_generator_track_harmony(
            process_runtime.track_harmony_timeline(chunk_start_beats, chunk_end_beats),
        );
        scratch.set_generator_track_events(recent_track_events.to_vec());
    }
    let triggered = |id: u64| trigger_tracks.iter().any(|&(gated, _)| gated == id);
    // Splitting only reorders anything when the pass mixes generators with
    // and without a trigger track.
    let (mut any_triggered, mut any_untriggered) = (false, false);
    let included = (0..generator_runtime.len())
        .filter_map(|index| generator_runtime.id_at(index))
        .filter(|&id| include(id));
    for id in included {
        if triggered(id) {
            any_triggered = true;
        } else {
            any_untriggered = true;
        }
    }
    let split = any_triggered && any_untriggered;
    let phases: &[Option<bool>] = if split { &[Some(false), Some(true)] } else { &[None] };
    let mut from = chunk_start_beats;
    loop {
        let to = split
            .then(|| {
                generator_runtime.next_boundary_in(
                    from,
                    chunk_end_beats,
                    samples_per_quarter,
                    &include,
                )
            })
            .flatten()
            .unwrap_or(chunk_end_beats);
        for &phase in phases {
            if !run_generator_stage_range(
                generator_runtime,
                scratch_runtime,
                process_runtime,
                graph_runtimes,
                parked_generators,
                slice_errors_reported,
                song_beat_offset,
                generator_owner_racks,
                clock,
                state,
                snapshot,
                queue,
                track_output_events,
                midi_fx_quantizer_state,
                pattern_epoch,
                chunk_start_beats,
                chunk_end_beats,
                (from, to),
                scheduled_until_sample,
                samples_per_quarter,
                groove_floor,
                debug_accum,
                allow_locks,
                trigger_tracks,
                &|id| include(id) && phase.is_none_or(|gated| triggered(id) == gated),
            ) {
                return false;
            }
        }
        if to >= chunk_end_beats {
            return true;
        }
        from = to;
    }
}

/// [`run_generator_stage`] ticking `[tick_range.0, tick_range.1)` of the
/// chunk.
#[allow(clippy::too_many_arguments)]
fn run_generator_stage_range<const QUEUE_CAP: usize>(
    generator_runtime: &mut crate::generator::GeneratorRuntime,
    scratch_runtime: &mut Option<lisp_host::ScratchControlRuntime>,
    process_runtime: &mut crate::process::ProcessRuntime,
    graph_runtimes: &mut [crate::graph::GraphRuntime],
    parked_generators: &mut std::collections::HashSet<u64>,
    slice_errors_reported: &mut std::collections::HashSet<u64>,
    song_beat_offset: Option<f64>,
    generator_owner_racks: &std::collections::HashMap<u64, u64>,
    clock: &SnapshotSequencerClock,
    state: &SequencerState,
    snapshot: &SequencerSnapshot,
    queue: &ScheduledEventQueue<QUEUE_CAP>,
    track_output_events: &mut Vec<TrackOutputEvent>,
    midi_fx_quantizer_state: &mut MidiFxQuantizerState,
    pattern_epoch: u64,
    chunk_start_beats: f64,
    chunk_end_beats: f64,
    tick_range: (f64, f64),
    scheduled_until_sample: u64,
    samples_per_quarter: f64,
    groove_floor: crate::groove::GrooveFloor,
    debug_accum: bool,
    allow_locks: bool,
    trigger_tracks: &[(u64, usize)],
    include: &impl Fn(u64) -> bool,
) -> bool {
    let mut chunk_enqueued = true;
    let mut generator_emissions = Vec::new();
    let mut generator_control_emissions = Vec::new();
    let mut generator_lock_emissions = Vec::new();
    let mut generator_slice_emissions = Vec::new();
    if let Some(scratch) = scratch_runtime.as_mut() {
        // Naming a generator means locking the definition registry
        // and cloning every name; failures are rare, so collect ids
        // here and resolve names once, after the block.
        let mut tick_failures: Vec<(u64, String)> = Vec::new();
        generator_runtime.process_range_selected(
            (chunk_start_beats, scheduled_until_sample),
            tick_range.0,
            tick_range.1,
            samples_per_quarter,
            include,
            |input| {
                let generator_index = input.generator_index;
                let generator_id = input.id;
                let random_state = input.random_state;
                let fallback_state = input.state.clone();
                let empty = crate::generator::GeneratorTickResult {
                    emitted: Vec::new(),
                    controls: Vec::new(),
                    slices: Vec::new(),
                    locks: Vec::new(),
                    random_state,
                    state: fallback_state,
                };
                if parked_generators.contains(&generator_id) {
                    return empty;
                }
                // A switched-off kit's rack-owned generators do not tick
                // (docs/rig-spec.md §6).
                if !snapshot.parked_racks.is_empty()
                    && generator_owner_racks
                        .get(&generator_id)
                        .is_some_and(|group_id| snapshot.rack_parked(*group_id))
                {
                    return empty;
                }
                // A project-owned instance the scene switches off does not
                // tick either (docs/rig-spec.md §10).
                if snapshot.instance_parked(generator_id) {
                    return empty;
                }
                let tick_beat = input.beat;
                let timer = super::load_meter::TickTimer::start();
                let tick = scratch.invoke_sequencer_tick(generator_index, input);
                timer.finish(generator_id, tick_beat);
                match tick {
                    // A hit-window hold (`:lock true`) opened after the step
                    // stage would cover this chunk's steps only past the chunk
                    // edge. `:lock :sustain` is allowed on any stage.
                    Ok(result)
                        if !allow_locks
                            && result.locks.iter().any(|hold| !hold.sustain_only) =>
                    {
                        tick_failures.push((
                            generator_id,
                            "seq-emit :lock needs a :before-steps generator no graph gates"
                                .to_string(),
                        ));
                        parked_generators.insert(generator_id);
                        empty
                    }
                    Ok(mut result) => {
                        if let Some(group_id) = generator_owner_racks.get(&generator_id) {
                            let members = crate::graph::rack_members(
                                &snapshot.rack_memberships,
                                *group_id,
                            )
                            .unwrap_or(&[]);
                            map_rack_member_emissions(&mut result.emitted, members);
                            result.locks.retain_mut(|hold| {
                                hold.track = hold.track.and_then(|member| members.get(member).copied());
                                hold.track.is_some()
                            });
                        }
                        result
                    }
                    Err(error) => {
                        // Report the first failure and park: a broken
                        // tick must be one loud notice, not silence
                        // re-erroring every boundary. The park clears
                        // when definitions re-sync.
                        tick_failures.push((generator_id, error));
                        parked_generators.insert(generator_id);
                        empty
                    }
                }
            },
            &mut generator_emissions,
            &mut generator_control_emissions,
            &mut generator_lock_emissions,
            &mut generator_slice_emissions,
        );
        // Clip slices ride the event queue to their track's region player,
        // which starts each on its own sample
        // (docs/audio-slice-events-spec.md). One the track cannot play is
        // dropped and reported once: a clip can go between the edit that
        // removed it and the sequencer hearing of it, and the rest of what
        // the generator plays is still wanted.
        let mut slice_queue_full = false;
        for emission in generator_slice_emissions.drain(..) {
            if parked_generators.contains(&emission.generator_id) {
                continue;
            }
            let host_rate = samples_per_quarter * f64::from(snapshot.transport.bpm) / 60.0;
            // Where the slice lands in the song, while the arrangement
            // plays: a recording notes it there, and a recorded region
            // that has what it plays into is heard instead of it.
            let live = song_beat_offset.map(|offset| {
                let beats_in = (emission.sample_time as f64 - scheduled_until_sample as f64)
                    / samples_per_quarter.max(1.0);
                (chunk_start_beats + beats_in + offset, samples_per_quarter)
            });
            match resolve_slice(state, &emission, host_rate, live) {
                Ok(None) => {}
                Ok(Some((track, slice))) => {
                    let event = ScheduledEvent {
                        audition_generation: 0,
                        pattern_epoch,
                        sample_time: emission.sample_time,
                        kind: ScheduledEventKind::AudioSlice { track, slice },
                    };
                    if queue.push(event).is_err() {
                        slice_queue_full = true;
                        break;
                    }
                }
                Err(error) => {
                    if slice_errors_reported.insert(emission.generator_id) {
                        tick_failures.push((emission.generator_id, error));
                    }
                }
            }
        }
        if !tick_failures.is_empty() {
            let generator_names: std::collections::HashMap<u64, String> = scratch
                .sequencer_defs()
                .iter()
                .map(|definition| (definition.id, definition.name.clone()))
                .collect();
            for (generator_id, error) in tick_failures {
                let name = generator_names
                    .get(&generator_id)
                    .cloned()
                    .unwrap_or_else(|| format!("generator {generator_id}"));
                eprintln!("sequencer tick failed for {name} ({generator_id}): {error}");
                state.report_generator_tick_error(generator_id, name, error);
            }
        }
        // Mixer-control holds ride to the app thread through the
        // mailbox; the frame drain applies due ones
        // (docs/jaki-mixer-control-routes-spec.md).
        for emission in generator_control_emissions.drain(..) {
            state.scheduled_mixer_controls().push(
                emission.engage_sample,
                emission.release_sample,
                emission.generator_index,
                emission.control.op,
                emission.control.target,
            );
        }
        // Lock holds stay on the scheduler AND immediately stamp sustaining
        // voices / FX chains at `engage_sample` without retriggering notes.
        for emission in generator_lock_emissions.drain(..) {
            // Track-less, like a track-less `seq-emit`, means track 0.
            let track = emission.hold.track.unwrap_or(0);
            if track < snapshot.tracks.len() {
                if !enqueue_named_param_stamp(
                    queue,
                    snapshot,
                    pattern_epoch,
                    emission.engage_sample,
                    track,
                    &emission.hold.params,
                    Some((state, emission.generator_id, emission.release_sample)),
                ) {
                    chunk_enqueued = false;
                    break;
                }
                if emission.release_sample > emission.engage_sample {
                    process_runtime.lock_holds.engage(track, emission);
                }
            }
        }
        if !chunk_enqueued || slice_queue_full {
            return false;
        }
    } else if debug_routing_enabled() {
        eprintln!(
            "[routing] skip generator-block reason=no-scratch-runtime chunk=({:.6}..{:.6})",
            chunk_start_beats, chunk_end_beats
        );
    }
    // Velocity-merge coincident hits only when they are the same note.
    // Different notes at the same sample/track are polyphony.
    for mut emission in merge_generator_emission_accents(generator_emissions) {
        let generator_source = EmittedNetworkEventSource::Generator {
            index: emission.generator_index,
        };
        // The step the hit lands on, at its straight beat (before
        // the groove moves it), supplies its device p-locks.
        let landing = generator_source.resolve_track(emission.event.track).and_then(|track| {
            StepLanding::resolve(
                &*clock,
                state,
                snapshot,
                track,
                sample_time_to_beats(
                    chunk_start_beats,
                    scheduled_until_sample,
                    emission.sample_time,
                    samples_per_quarter,
                ),
                samples_per_quarter,
            )
        });
        // Like a step there, the hit opens the gate of other generators
        // whose `:trigger` is its track, and seeds graph sequencers whose
        // `:seed-from` listens to its track, at its straight beat.
        if let Some(track) = generator_source.resolve_track(emission.event.track) {
            let straight_beat = sample_time_to_beats(
                chunk_start_beats,
                scheduled_until_sample,
                emission.sample_time,
                samples_per_quarter,
            );
            seed_graph_runtimes_from_hit(
                graph_runtimes,
                None,
                track,
                straight_beat,
                emission.event.resolved.transpose,
                emission.event.resolved.velocity,
                emission.event.resolved.duration,
            );
            seed_generator_gates_from_hit(
                generator_runtime,
                trigger_tracks,
                track,
                crate::generator::GateTrigger {
                    kind: crate::generator::GateTriggerKind::Play,
                    beat: straight_beat,
                    duration_beats: emission.event.resolved.duration as f64,
                    note: emission.event.resolved.transpose as f32,
                    velocity: emission.event.resolved.velocity as f32,
                },
                generator_runtime.id_at(emission.generator_index),
            );
        }
        let straight_sample = emission.sample_time;
        // Generator hits aimed at a rack member play through its
        // groove like every other trig source; their sample time is
        // their straight beat. A track-less hit sounds on the generator's
        // default track, so it takes that track's groove.
        if let Some(track) = generator_source.resolve_track(emission.event.track) {
            if snapshot.track_groove(track).is_some() {
                let straight_beats = sample_time_to_beats(
                    chunk_start_beats,
                    scheduled_until_sample,
                    emission.sample_time,
                    samples_per_quarter,
                );
                // `None`: an early hit that already sounded before
                // a mid-play resync.
                let Some(sample_time) = grooved_emission_sample_time(
                    snapshot,
                    Some(track),
                    emission.sample_time,
                    straight_beats,
                    samples_per_quarter,
                    groove_floor,
                ) else {
                    continue;
                };
                emission.sample_time = sample_time;
                emission.event.resolved.velocity = grooved_velocity(
                    snapshot,
                    Some(track),
                    emission.event.resolved.velocity,
                    straight_beats,
                );
            }
        }
        let event_beats = sample_time_to_beats(
            chunk_start_beats,
            scheduled_until_sample,
            emission.sample_time,
            samples_per_quarter,
        ) as f32;
        if debug_routing_enabled() {
            eprintln!(
                "[routing] generator-emission generator={} track={:?} sample={} beats={:.6} chain={:?} transpose={} vel={}",
                emission.generator_index,
                emission.event.track,
                emission.sample_time,
                event_beats,
                emission
                    .event
                    .track
                    .and_then(|track| snapshot.tracks.get(track))
                    .map(|track| track.params.midi_fx_chain.as_slice())
                    .unwrap_or(&[]),
                emission.event.resolved.transpose,
                emission.event.resolved.velocity
            );
        }
        if !enqueue_emitted_network_event_with_midi_fx(
            queue,
            snapshot,
            track_output_events,
            scratch_runtime,
            process_runtime,
            Some(&mut *midi_fx_quantizer_state),
            pattern_epoch,
            emission.sample_time,
            samples_per_quarter as f32,
            event_beats,
            generator_source,
            emission.event,
            landing,
            Some(LockQuery {
                straight_sample,
                own_generator: generator_runtime.id_at(emission.generator_index),
            }),
            debug_accum,
        ) {
            chunk_enqueued = false;
            break;
        }
    }
    if !chunk_enqueued {
        return false;
    }
    true
}

#[allow(clippy::too_many_arguments)]
fn replay_retained_graph_emissions<const QUEUE_CAP: usize>(
    retained: &mut Vec<RetainedGraphEmission>,
    generation: u64,
    clock: &SnapshotSequencerClock,
    state: &SequencerState,
    graph_runtimes: &[crate::graph::GraphRuntime],
    queue: &ScheduledEventQueue<QUEUE_CAP>,
    snapshot: &SequencerSnapshot,
    track_output_events: &mut Vec<TrackOutputEvent>,
    scratch_runtime: &mut Option<lisp_host::ScratchControlRuntime>,
    midi_fx_quantizer_state: &mut MidiFxQuantizerState,
    process_runtime: &mut crate::process::ProcessRuntime,
    pattern_epoch: u64,
    rendered: u64,
    chunk_start_sample: u64,
    samples_per_quarter: f64,
    debug_accum: bool,
) {
    let floor = crate::groove::GrooveFloor {
        not_before: rendered,
        // Every retained emission was discovered before the resync.
        replayed_until: u64::MAX,
    };
    let chunk_start_beats = clock.total_beats;
    let mut entries = std::mem::take(retained);
    entries.retain(|entry| entry.generation == generation);
    entries.sort_by_key(|entry| entry.emission.sample_time);
    for mut entry in entries {
        // The cleared queue only held samples at or after `rendered`: an
        // entry enqueued before it already sounded, whatever a groove
        // change since would now move it to.
        if entry.enqueued_sample < rendered {
            continue;
        }
        let Some(graph_index) = graph_runtimes
            .iter()
            .position(|graph| graph.id == entry.graph_id)
        else {
            continue;
        };
        let route_now = graph_runtimes[graph_index].node_route(entry.emission.node_index);
        if entry.emission.event.track == entry.route && route_now != entry.route {
            entry.emission.event.track = route_now;
            entry.route = route_now;
        }
        if entry
            .emission
            .event
            .track
            .is_some_and(|track| track >= snapshot.tracks.len())
        {
            continue;
        }
        let mut emission = entry.emission.clone();
        let Some(sample_time) = grooved_emission_sample_time(
            snapshot,
            emission.event.track,
            emission.sample_time,
            emission.grid_beats,
            samples_per_quarter,
            floor,
        ) else {
            continue;
        };
        if sample_time < rendered {
            continue;
        }
        emission.sample_time = sample_time;
        emission.event.resolved.velocity = grooved_velocity(
            snapshot,
            emission.event.track,
            emission.event.resolved.velocity,
            emission.grid_beats,
        );
        let event_beats = sample_time_to_beats(
            chunk_start_beats,
            chunk_start_sample,
            sample_time,
            samples_per_quarter,
        ) as f32;
        let source = EmittedNetworkEventSource::Graph {
            graph_index,
            node_index: emission.node_index,
        };
        let landing = source.resolve_track(emission.event.track).and_then(|track| {
            StepLanding::resolve(
                clock,
                state,
                snapshot,
                track,
                emission.grid_beats,
                samples_per_quarter,
            )
        });
        if !enqueue_emitted_network_event_with_midi_fx(
            queue,
            snapshot,
            track_output_events,
            scratch_runtime,
            process_runtime,
            Some(&mut *midi_fx_quantizer_state),
            pattern_epoch,
            sample_time,
            samples_per_quarter as f32,
            event_beats,
            source,
            emission.event,
            landing,
            Some(LockQuery {
                straight_sample: entry.emission.sample_time,
                own_generator: None,
            }),
            debug_accum,
        ) {
            break;
        }
        entry.generation = clock.seek_generation;
        entry.enqueued_sample = sample_time;
        retained.push(entry);
    }
}

/// A rack-owned generator addresses its rack's members (docs/jaki-kind-spec.md
/// §4): emission `:track` n is member n, the same member-relative rule graph
/// routes use, so the instance plays its own pads wherever the rack sits. A
/// member index past the rack's size (or an untracked emission) drops.
pub(crate) fn map_rack_member_emissions(
    emitted: &mut Vec<crate::lisp_host::EmittedAccumulatorEvent>,
    members: &[usize],
) {
    emitted.retain_mut(|event| match event.track {
        Some(member) => match members.get(member) {
            Some(track) => {
                event.track = Some(*track);
                true
            }
            None => false,
        },
        None => false,
    });
}
