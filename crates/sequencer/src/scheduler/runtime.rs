/*!
Graph runtime reconciliation plus neural, generator, and graph emission merging.
*/

#[allow(unused_imports)]
use super::*;

/// A step's length in beats (0 when the tempo is unusable).
fn step_duration_beats(event: &StepEvent, samples_per_quarter: f64) -> f64 {
    if !(samples_per_quarter.is_finite() && samples_per_quarter > 0.0) {
        return 0.0;
    }
    let value = event.resolved.duration as f64 * event.samples_per_step as f64 / samples_per_quarter;
    if value.is_finite() { value.max(0.0) } else { 0.0 }
}

/// Everything a played step drives besides its own note: graph nodes it
/// seeds (`seed_beats`, its sounding beat) and generators whose `:trigger`
/// is its track (`boundary_beats`, its straight beat). The caller has
/// checked the step is new since the last resync.
pub(super) fn seed_step_listeners(
    graphs: &mut [crate::graph::GraphRuntime],
    generators: &mut crate::generator::GeneratorRuntime,
    trigger_tracks: &[(u64, usize)],
    event: &StepEvent,
    seed_beats: f64,
    boundary_beats: f64,
    samples_per_quarter: f64,
) {
    seed_graph_runtimes(graphs, event, seed_beats, samples_per_quarter);
    seed_generator_gates(generators, trigger_tracks, event, boundary_beats, samples_per_quarter);
}

/// Open the gate of each generator whose `:trigger` track the step played on
/// (`trigger_tracks`, generator id → track): a gate trigger at the step's
/// straight beat, for its length, carrying its note offset and velocity. The
/// step loop runs before the generators tick, so the gate is open on the
/// generator boundary that coincides with the step.
fn seed_generator_gates(
    generators: &mut crate::generator::GeneratorRuntime,
    trigger_tracks: &[(u64, usize)],
    event: &StepEvent,
    beat: f64,
    samples_per_quarter: f64,
) {
    seed_generator_gates_from_hit(
        generators,
        trigger_tracks,
        event.track,
        crate::generator::GateTrigger {
            kind: crate::generator::GateTriggerKind::Play,
            beat,
            duration_beats: step_duration_beats(event, samples_per_quarter),
            note: event.resolved.transpose as f32,
            velocity: event.resolved.velocity as f32,
        },
        None,
    );
}

/// Open the gate of each generator whose `:trigger` is `track` with `trigger`:
/// a played step, or a graph or generator hit landing there. `from` is the
/// generator that made the hit, which never gates itself.
pub(super) fn seed_generator_gates_from_hit(
    generators: &mut crate::generator::GeneratorRuntime,
    trigger_tracks: &[(u64, usize)],
    track: usize,
    trigger: crate::generator::GateTrigger,
    from: Option<u64>,
) {
    for &(id, trigger_track) in trigger_tracks {
        if trigger_track == track && Some(id) != from {
            generators.push_gate_trigger(id, trigger);
        }
    }
}

/// Seed every graph-mode runtime from a step-sequencer trigger (spec §4): each node
/// whose resolved `seed-from` includes the event's track receives a fire carrying the
/// step's note/velocity, after that node's delay. Mirrors the `neural` seed sites.
pub(super) fn seed_graph_runtimes(
    graphs: &mut [crate::graph::GraphRuntime],
    event: &StepEvent,
    seed_beats: f64,
    samples_per_quarter: f64,
) {
    if graphs.is_empty() {
        return;
    }
    let duration_beats = step_duration_beats(event, samples_per_quarter) as f32;
    seed_graph_runtimes_from_hit(
        graphs,
        None,
        event.track,
        seed_beats,
        event.resolved.transpose,
        event.resolved.velocity,
        duration_beats,
    );
}

/// Seed every graph-mode runtime (except `exclude_graph_index`, so a graph
/// never self-seeds through its own track output) from an audible hit on
/// `track` — whether produced by the step sequencer, another graph/neural
/// sequencer, or a Lisp generator.
pub(super) fn seed_graph_runtimes_from_hit(
    graphs: &mut [crate::graph::GraphRuntime],
    exclude_graph_index: Option<usize>,
    track: usize,
    seed_beats: f64,
    note: f32,
    velocity: f32,
    duration_beats: f32,
) {
    if graphs.is_empty() {
        return;
    }
    let payload = crate::graph::GraphPayload {
        note,
        velocity,
        duration_beats,
        aux: [0.0, velocity.clamp(0.0, 1.0), 0.0, 0.0],
    };
    let debug_graph = std::env::var_os("TINYSEQ_DEBUG_GRAPH").is_some();
    for (graph_idx, graph) in graphs.iter_mut().enumerate() {
        if exclude_graph_index == Some(graph_idx) {
            continue;
        }
        let seeded = graph.seed(track, seed_beats, payload);
        if debug_graph {
            eprintln!(
                "[graph-seed] graph={} track={} beat={:.6} seeded={} node0_mask={:#x} node0_pending={}",
                graph_idx,
                track,
                seed_beats,
                seeded,
                graph.seed_track_mask_for_node(0).unwrap_or(0),
                graph.pending_count_for_node(0).unwrap_or(0)
            );
        }
    }
}

pub(super) fn publish_graph_visualizations(
    state: &SequencerState,
    graphs: &[crate::graph::GraphRuntime],
    current_beat: f64,
) {
    state.set_graph_visualizations(
        graphs
            .iter()
            .map(|graph| graph.visualization_snapshot_at(current_beat))
            .collect(),
    );
}

pub(super) fn same_coincident_note(
    existing_sample_time: u64,
    existing_track: Option<usize>,
    existing_transpose: f32,
    incoming_sample_time: u64,
    incoming_track: Option<usize>,
    incoming_transpose: f32,
) -> bool {
    existing_sample_time == incoming_sample_time
        && existing_track == incoming_track
        && existing_transpose == incoming_transpose
}

pub(super) fn record_track_output_event(
    events: &mut Vec<TrackOutputEvent>,
    track: usize,
    sample_time: u64,
    beat: f64,
    resolved: ResolvedStep,
    harmony: crate::sequencer::TrackOutputPitches,
) {
    events.push(TrackOutputEvent {
        track,
        sample_time,
        beat,
        transpose: resolved.transpose,
        velocity: resolved.velocity,
        harmony,
        values: played_step_values(&resolved),
        step_beat: None,
    });
}

/// A trigger's resolved step values indexed by `StepParam`, for played-value
/// reads. Sync and delay are not part of a resolved step: they keep their
/// defaults (the delay is already in the event's beat).
pub(super) fn played_step_values(resolved: &ResolvedStep) -> [f32; crate::sequencer::NUM_PARAMS] {
    let mut values: [f32; crate::sequencer::NUM_PARAMS] =
        std::array::from_fn(|index| StepParam::ALL[index].default_value());
    values[StepParam::Duration.index()] = resolved.duration;
    values[StepParam::Velocity.index()] = resolved.velocity;
    values[StepParam::Speed.index()] = resolved.speed;
    values[StepParam::AuxA.index()] = resolved.aux_a;
    values[StepParam::AuxB.index()] = resolved.aux_b;
    values[StepParam::Transpose.index()] = resolved.transpose;
    values[StepParam::Pan.index()] = resolved.pan;
    values[StepParam::Chop.index()] = resolved.chop;
    values[StepParam::Retrig.index()] = resolved.retrig;
    values[StepParam::RetrigRate.index()] = resolved.retrig_rate;
    values[StepParam::Variant.index()] = resolved.variant;
    values
}

/// The pitches a trigger sounds and when its gate closes. `resolved` is the
/// step after fit-to-scale but before global transpose; chord notes sound at
/// `resolved_chord_transpose`, a plain trigger at its resolved transpose.
pub(super) fn track_output_pitches(
    resolved: &ResolvedStep,
    chord: &ScheduledChordData,
    beat: f64,
    samples_per_step: f32,
    samples_per_quarter: f32,
) -> crate::sequencer::TrackOutputPitches {
    let mut out = crate::sequencer::TrackOutputPitches::default();
    let step_beats = samples_per_step.max(0.0) as f64 / samples_per_quarter.max(1.0) as f64;
    let mut duration_steps = resolved.duration;
    if chord.count > 0 {
        for index in 0..chord.count.min(MAX_VOICES) {
            out.pitches[index] = crate::scheduled_event::resolved_chord_transpose(
                chord.notes[index],
                chord.step_transpose,
                resolved.transpose,
            );
            duration_steps = duration_steps.max(chord.durations[index]);
        }
        out.count = chord.count.min(MAX_VOICES);
    } else {
        out.pitches[0] = resolved.transpose;
        out.count = 1;
    }
    out.end_beat = beat + duration_steps.max(0.0) as f64 * step_beats;
    out.step_beats = step_beats;
    out
}

pub(super) fn neural_outputs_are_same_accent(existing: &NeuralOutput, incoming: &NeuralOutput) -> bool {
    same_coincident_note(
        existing.sample_time,
        Some(existing.event.track),
        existing.event.resolved.transpose,
        incoming.sample_time,
        Some(incoming.event.track),
        incoming.event.resolved.transpose,
    )
}

pub(super) fn merge_neural_output_accents(neural_events: Vec<NeuralOutput>) -> Vec<NeuralOutput> {
    let mut merged: Vec<NeuralOutput> = Vec::with_capacity(neural_events.len());
    for output in neural_events {
        if output.emit_trigger {
            if let Some(existing) = merged.iter_mut().find(|existing| {
                existing.emit_trigger && neural_outputs_are_same_accent(existing, &output)
            }) {
                existing.event.resolved.velocity =
                    (existing.event.resolved.velocity + output.event.resolved.velocity).min(1.0);
                continue;
            }
        }
        merged.push(output);
    }
    merged
}

pub(super) fn generator_emissions_are_same_accent(
    existing: &crate::generator::GeneratorEmission,
    incoming: &crate::generator::GeneratorEmission,
) -> bool {
    same_coincident_note(
        existing.sample_time,
        existing.event.track,
        existing.event.resolved.transpose,
        incoming.sample_time,
        incoming.event.track,
        incoming.event.resolved.transpose,
    )
}

pub(crate) fn merge_generator_emission_accents(
    generator_emissions: Vec<crate::generator::GeneratorEmission>,
) -> Vec<crate::generator::GeneratorEmission> {
    let mut merged: Vec<crate::generator::GeneratorEmission> =
        Vec::with_capacity(generator_emissions.len());
    for emission in generator_emissions {
        if let Some(existing) = merged
            .iter_mut()
            .find(|existing| generator_emissions_are_same_accent(existing, &emission))
        {
            existing.event.resolved.velocity =
                (existing.event.resolved.velocity + emission.event.resolved.velocity).min(1.0);
            // Per-hit `:params` survive the merge; applied in order, so
            // the later emission wins a shared name.
            existing.event.named_params.extend(emission.event.named_params);
            continue;
        }
        merged.push(emission);
    }
    merged
}

pub(super) fn graph_emissions_are_same_accent(
    existing: &crate::graph::GraphEmission,
    incoming: &crate::graph::GraphEmission,
) -> bool {
    same_coincident_note(
        existing.sample_time,
        existing.event.track,
        existing.event.resolved.transpose,
        incoming.sample_time,
        incoming.event.track,
        incoming.event.resolved.transpose,
    )
}

pub(super) fn merge_graph_emission_accents(
    graph_emissions: Vec<crate::graph::GraphEmission>,
) -> Vec<crate::graph::GraphEmission> {
    let mut merged: Vec<crate::graph::GraphEmission> = Vec::with_capacity(graph_emissions.len());
    for emission in graph_emissions {
        if let Some(existing) = merged
            .iter_mut()
            .find(|existing| graph_emissions_are_same_accent(existing, &emission))
        {
            existing.event.resolved.velocity =
                (existing.event.resolved.velocity + emission.event.resolved.velocity).min(1.0);
            continue;
        }
        merged.push(emission);
    }
    merged
}

pub(super) fn graph_overrides_for_manifest<'a>(
    manifest: &crate::graph::GraphManifest,
    overrides: &'a [crate::graph::ProjectGraphOverrides],
) -> Option<&'a crate::graph::ProjectGraphOverrides> {
    overrides.iter().find(|overrides| manifest.matches_overrides(overrides))
}

pub(super) fn apply_graph_control_commands(
    runtimes: &mut [crate::graph::GraphRuntime],
    commands: &[crate::graph::GraphControlCommand],
) {
    for command in commands {
        apply_graph_control_command(runtimes, command);
    }
}

fn apply_graph_control_command(
    runtimes: &mut [crate::graph::GraphRuntime],
    command: &crate::graph::GraphControlCommand,
) {
    match command {
        crate::graph::GraphControlCommand::Nudge(nudge) => {
            if let Some(runtime) = runtimes
                .iter_mut()
                .find(|runtime| runtime.matches_reference(nudge.graph_id, &nudge.graph_name))
            {
                let _ = runtime.nudge(nudge.key.clone(), nudge.amount);
            }
        }
        crate::graph::GraphControlCommand::Clear {
            graph_id,
            graph_name,
        } => {
            if let Some(runtime) = runtimes
                .iter_mut()
                .find(|runtime| runtime.matches_reference(*graph_id, graph_name))
            {
                runtime.clear_deltas();
            }
        }
        crate::graph::GraphControlCommand::SetLeak {
            graph_id,
            graph_name,
            factor,
        } => {
            if let Some(runtime) = runtimes
                .iter_mut()
                .find(|runtime| runtime.matches_reference(*graph_id, graph_name))
            {
                let _ = runtime.set_delta_leak_per_beat(*factor);
            }
        }
        crate::graph::GraphControlCommand::Reset {
            graph_id,
            graph_name,
            group,
        } => {
            if let Some(runtime) = runtimes
                .iter_mut()
                .find(|runtime| runtime.matches_reference(*graph_id, graph_name))
            {
                runtime.reset_now(*group);
            }
        }
    }
}

pub(super) fn apply_graph_process_commands(
    runtimes: &mut [crate::graph::GraphRuntime],
    commands: &[crate::process::ProcessRunCommand],
) {
    for command in commands {
        if let crate::process::ProcessRunCommand::Graph(command) = command {
            apply_graph_control_command(runtimes, command);
        }
    }
}

pub(super) fn reconcile_graph_runtimes(
    manifests: Vec<crate::graph::GraphManifest>,
    overrides: &[crate::graph::ProjectGraphOverrides],
    rack_memberships: &[crate::graph::RackMembership],
    runtimes: &mut Vec<crate::graph::GraphRuntime>,
    stored_manifests: &mut Vec<crate::graph::GraphManifest>,
    total_beats: f64,
) {
    let mut existing = std::mem::take(runtimes);
    let mut next_runtimes = Vec::with_capacity(manifests.len());
    for manifest in &manifests {
        let graph_overrides = graph_overrides_for_manifest(manifest, overrides);
        let mut config = manifest.runtime_config_with_overrides(graph_overrides);
        // Rack-owned instances author member-relative routes; the scheduler is
        // the one place that turns them into the tracks it schedules on.
        crate::graph::resolve_rack_member_routes(&mut config, manifest.owner_rack, rack_memberships);
        let next_runtime = if let Some(pos) = existing
            .iter()
            .position(|runtime| runtime.id == manifest.id)
        {
            let mut runtime = existing.swap_remove(pos);
            if runtime.config_compatible(&config) {
                runtime.apply_config_preserving_state(config, total_beats);
                runtime
            } else {
                let mut replacement = crate::graph::GraphRuntime::new_from_config(config);
                replacement.inherit_delta_state_from(&runtime);
                replacement.realign(total_beats);
                replacement
            }
        } else {
            let mut runtime = crate::graph::GraphRuntime::new_from_config(config);
            runtime.realign(total_beats);
            runtime
        };
        next_runtimes.push(next_runtime);
    }
    *runtimes = next_runtimes;
    *stored_manifests = manifests;
}
