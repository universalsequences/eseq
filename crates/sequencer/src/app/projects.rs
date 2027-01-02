use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Instant;


use crate::effects::{EffectDescriptor, BUILTIN_SLOT_COUNT};
use crate::lisp_host;
use crate::macro_engine::{MacroParamKey, ResolvedMacroTarget};
use crate::neural::ParamNodeId;
use crate::process::ParamTarget;
use crate::project::{
    self, chord_snapshot_from_steps_durations_and_delays, project_file_version, ProjectBusChannel,
    ProjectBusPatternSnapshot, ProjectFile, ProjectMacro, ProjectPattern, ProjectReverbState,
    ProjectScratchState, ProjectTrack, ProjectTrackKind,
};
use crate::sequencer::{
    BusId, BusPatternSnapshot, CustomInstrumentRunMode, InstrumentType,
    PatternSnapshot, RackTrackSnapshot, TrackOutput, BARS_PER_PATTERN, MAX_STEPS,
    TRACK_PATTERN_WORDS,
};

use super::fx_chain::{FxChainLocator, FxGraphEditBatch};
use super::graph::{
    RackCustomBuildSpec, RackSamplerBuildSpec, RackSlotBuildSpec, RackSlotInstrumentBuildSpec,
};
use super::{
    App, BusChannelState, InputMode, ProjectSampleAsset, Region, SidebarMode, SidebarTab,
};

/// Everything a save reads from the app, taken on the main thread by
/// [`App::prepare_project_capture`]. The live pattern state is `Arc`-shared,
/// so taking this is cheap; flattening it into a [`ProjectFile`]
/// ([`ProjectCapture::build`]) is the expensive part and needs no `App`, so a
/// save runs it on a worker thread.
pub(crate) struct ProjectCapture {
    project_name: String,
    num_tracks: usize,
    current_pattern: usize,
    current_track: usize,
    default_bus_snapshot: Vec<BusPatternSnapshot>,
    /// Bus patterns ride the scenes (`Scene::bus_patterns`).
    scenes: crate::sequencer::ProjectScenes,
    tracks: Vec<ProjectTrack>,
    custom_effects: Vec<Vec<Option<String>>>,
    device_instances: crate::project::ProjectDeviceInstances,
    sample_paths: SampleSourcePaths,
    groups: Vec<crate::project::ProjectTrackGroup>,
    arrangement: crate::sequencer::ProjectArrangement,
    bpm: u32,
    master_volume: f32,
    reverb: ProjectReverbState,
    buses: Vec<ProjectBusChannel>,
    scratch: ProjectScratchState,
    macros: Vec<ProjectMacro>,
    next_macro_id: u32,
    record_armed: Vec<bool>,
    instances: crate::project::ProjectInstances,
    grooves: Vec<crate::project::ProjectGroove>,
    views: String,
    track_lane_rosters: Vec<crate::process::TrackLaneRoster>,
    track_order: Vec<crate::sequencer::TrackId>,
    audio_inputs: Vec<crate::audio_input::ProjectAudioInput>,
    audio_clips: Vec<crate::sequencer::ProjectAudioClip>,
}

/// The sample-source registries [`App::capture_sampler_source_path`]
/// resolves through, copied so a worker thread can resolve the same paths.
pub(crate) struct SampleSourcePaths {
    blank_buffers: std::collections::HashSet<i32>,
    by_buffer: std::collections::HashMap<i32, PathBuf>,
    by_name: std::collections::HashMap<String, PathBuf>,
}

impl SampleSourcePaths {
    /// The source path and name a sampler lane serializes with: both empty
    /// for a non-sampler lane, and the name blank when no path resolves.
    fn sampler_source(
        &self,
        snapshot: &PatternSnapshot,
        track: usize,
    ) -> Result<(Option<String>, String), String> {
        if snapshot
            .instrument_types
            .get(track)
            .copied()
            .unwrap_or(InstrumentType::Sampler)
            != InstrumentType::Sampler
        {
            return Ok((None, String::new()));
        }
        let (buffer, name) = snapshot
            .sample_ids
            .get(track)
            .map(|(buffer, name, _)| (*buffer, name.clone()))
            .unwrap_or((-1, String::new()));
        let path = resolve_sampler_source_path(
            &self.blank_buffers,
            &self.by_buffer,
            &self.by_name,
            buffer,
            &name,
        )?
        .map(|path| path.to_string_lossy().to_string());
        let name = if path.is_some() { name } else { String::new() };
        Ok((path, name))
    }

    /// Give every rack sampler slot of `pattern` the source path of the
    /// sample *that pattern's* slot holds. The track layout only records the
    /// live slot's path, and scenes and rack clips routinely hold different
    /// samples per slot; without a path of its own a slot can only be
    /// reloaded by name, which is ambiguous. Best effort: a slot whose sample
    /// resolves nowhere keeps its name alone, as before.
    fn fill_rack_slot_paths(&self, snapshot: &PatternSnapshot, pattern: &mut ProjectPattern) {
        for (lane, rack) in snapshot.rack_tracks.iter().enumerate() {
            let (Some(rack), Some(Some(saved))) = (rack, pattern.rack_tracks.get_mut(lane)) else {
                continue;
            };
            for (slot, saved_slot) in rack.slots.iter().zip(&mut saved.slots) {
                let Some((buffer, name, _)) = slot.sample_id.as_ref() else {
                    continue;
                };
                if slot.instrument_type != InstrumentType::Sampler || saved_slot.sample_path.is_some() {
                    continue;
                }
                saved_slot.sample_path = resolve_sampler_source_path(
                    &self.blank_buffers,
                    &self.by_buffer,
                    &self.by_name,
                    *buffer,
                    name,
                )
                .ok()
                .flatten()
                .map(|path| path.to_string_lossy().to_string());
            }
        }
    }
}

/// Shared body of [`App::capture_sampler_source_path`] and
/// [`SampleSourcePaths::resolve`].
pub(super) fn resolve_sampler_source_path(
    blank_buffers: &std::collections::HashSet<i32>,
    by_buffer: &std::collections::HashMap<i32, PathBuf>,
    by_name: &std::collections::HashMap<String, PathBuf>,
    buffer: i32,
    name: &str,
) -> Result<Option<PathBuf>, String> {
    if blank_buffers.contains(&buffer) || (buffer < 0 && name.is_empty()) {
        return Ok(None);
    }
    lookup_sample_path(blank_buffers, by_buffer, by_name, buffer, name)
        .or_else(|| find_sample_by_stem(name))
        .map(Some)
        .ok_or_else(|| format!("Sample buffer {buffer} ('{name}') has no source reference"))
}

/// Registry lookup behind [`App::sample_path_for_buffer`]: the buffer's
/// registered path, else the path registered under its sample name.
pub(super) fn lookup_sample_path(
    blank_buffers: &std::collections::HashSet<i32>,
    by_buffer: &std::collections::HashMap<i32, PathBuf>,
    by_name: &std::collections::HashMap<String, PathBuf>,
    buffer: i32,
    name: &str,
) -> Option<PathBuf> {
    if blank_buffers.contains(&buffer) {
        return None;
    }
    by_buffer.get(&buffer).or_else(|| by_name.get(name)).cloned()
}

/// Find a sample under the user's `samples/` directory by file stem.
fn find_sample_by_stem(sample_name: &str) -> Option<PathBuf> {
    fn walk(dir: &Path, sample_name: &str) -> Option<PathBuf> {
        let entries = std::fs::read_dir(dir).ok()?;
        for entry in entries {
            let entry = entry.ok()?;
            let path = entry.path();
            if path.is_dir() {
                if let Some(found) = walk(&path, sample_name) {
                    return Some(found);
                }
                continue;
            }
            let stem = path.file_stem().and_then(|stem| stem.to_str())?;
            if stem == sample_name {
                return Some(path);
            }
        }
        None
    }

    walk(&crate::app_paths::app_paths().samples_dir(), sample_name)
}

pub(super) fn resolve_live_macro_target(
    state: &crate::sequencer::SequencerState,
    effect_descriptors: &[Vec<EffectDescriptor>],
    instrument_descriptors: &[EffectDescriptor],
    buses: &[super::BusChannelState],
    scope: crate::macro_engine::ParamScope,
    target: &ParamTarget,
) -> Option<ResolvedMacroTarget> {
    if let crate::macro_engine::ParamScope::Bus(bus_id) = scope {
        let ParamTarget::EffectParam {
            slot,
            effect,
            param,
            param_id: previous_param_id,
        } = target
        else {
            return None;
        };
        let bus = buses.iter().find(|bus| bus.id == bus_id)?;
        let descriptor = bus.effect_descriptors.get(*slot)?;
        if !descriptor.name.eq_ignore_ascii_case(effect) {
            return None;
        }
        let param_idx = resolve_saved_macro_param_index(
            descriptor,
            param,
            "project macro mapping for bus effect",
        )?;
        let canonical_param = descriptor.params[param_idx].name.clone();
        let live_slot = bus.effect_slots.get(*slot)?;
        let raw_idx = live_slot.node_param_idx(param_idx)?;
        let param_id =
            ParamNodeId::from_slot_param(live_slot.node_id, live_slot.modulator_node_id, raw_idx);
        if previous_param_id.is_some() && param_id.is_none() {
            return None;
        }
        return Some(ResolvedMacroTarget {
            target: ParamTarget::EffectParam {
                slot: *slot,
                effect: effect.clone(),
                param: canonical_param,
                param_id,
            },
            key: MacroParamKey::for_bus_effect(bus_id, *slot, param_idx, param_id),
        });
    }
    let crate::macro_engine::ParamScope::Track(track) = scope else {
        unreachable!()
    };
    match target {
        ParamTarget::EffectParam {
            slot,
            effect,
            param,
            param_id: previous_param_id,
        } => {
            let descriptor = effect_descriptors.get(track)?.get(*slot)?;
            if !descriptor.name.eq_ignore_ascii_case(effect) {
                return None;
            }
            let param_idx = resolve_saved_macro_param_index(
                descriptor,
                param,
                "project macro mapping for track effect",
            )?;
            let canonical_param = descriptor.params[param_idx].name.clone();
            let live_slot = state.pattern.effect_chains.get(track)?.get(*slot)?;
            if param_idx >= live_slot.num_params.load(Ordering::Relaxed) as usize {
                return None;
            }
            let raw_idx = live_slot.resolve_node_idx(param_idx) as u32;
            let param_id = ParamNodeId::from_slot_param(
                live_slot.node_id.load(Ordering::Relaxed),
                live_slot.modulator_node_id.load(Ordering::Relaxed),
                raw_idx,
            );
            if previous_param_id.is_some() && param_id.is_none() {
                return None;
            }
            Some(ResolvedMacroTarget {
                target: ParamTarget::EffectParam {
                    slot: *slot,
                    effect: effect.clone(),
                    param: canonical_param,
                    param_id,
                },
                key: MacroParamKey::for_effect(track, *slot, param_idx, param_id),
            })
        }
        ParamTarget::InstrumentParam {
            param,
            param_id: previous_param_id,
        } => {
            let descriptor = instrument_descriptors.get(track)?;
            let param_idx = resolve_saved_macro_param_index(
                descriptor,
                param,
                "project macro mapping for instrument",
            )?;
            let canonical_param = descriptor.params[param_idx].name.clone();
            let live_slot = state.pattern.instrument_slots.get(track)?;
            if param_idx >= live_slot.num_params.load(Ordering::Relaxed) as usize {
                return None;
            }
            let raw_idx = live_slot.resolve_node_idx(param_idx) as u32;
            let param_id = ParamNodeId::from_slot_param(
                live_slot.node_id.load(Ordering::Relaxed),
                live_slot.modulator_node_id.load(Ordering::Relaxed),
                raw_idx,
            );
            if previous_param_id.is_some() && param_id.is_none() {
                return None;
            }
            Some(ResolvedMacroTarget {
                target: ParamTarget::InstrumentParam {
                    param: canonical_param,
                    param_id,
                },
                key: MacroParamKey::for_instrument(track, param_idx, param_id),
            })
        }
        ParamTarget::BusSend { bus } => {
            let dest = BusId(*bus);
            if track >= state.active_track_count() || !buses.iter().any(|b| b.id == dest) {
                return None;
            }
            Some(ResolvedMacroTarget {
                target: target.clone(),
                key: MacroParamKey::for_bus_send(track, dest),
            })
        }
        ParamTarget::StepParam { .. } | ParamTarget::ProcessInlet { .. } => None,
        _ => Some(ResolvedMacroTarget {
            target: target.clone(),
            key: MacroParamKey::from_target(scope, target, None)?,
        }),
    }
}

fn project_slot_into_synced_snapshot(
    slot: project::ProjectEffectSlot,
    desc: &EffectDescriptor,
    node_id: u32,
) -> crate::effects::EffectSlotSnapshot {
    project_slot_into_synced_snapshot_with_modulator(slot, desc, node_id, 0)
}

fn project_slot_into_synced_snapshot_with_modulator(
    slot: project::ProjectEffectSlot,
    desc: &EffectDescriptor,
    node_id: u32,
    modulator_node_id: u32,
) -> crate::effects::EffectSlotSnapshot {
    let mut snapshot = slot.into_snapshot_with_node_ids(node_id, modulator_node_id);
    snapshot.sync_to_descriptor_with_modulator(desc, node_id, modulator_node_id);
    snapshot
}

fn project_track_effect_slot_into_synced_snapshot(
    slot: project::ProjectEffectSlot,
    desc: &EffectDescriptor,
    live_slot: &crate::effects::EffectSlotState,
) -> crate::effects::EffectSlotSnapshot {
    let node_id = live_slot.node_id.load(Ordering::Relaxed);
    let modulator_node_id = live_slot.modulator_node_id.load(Ordering::Relaxed);
    project_slot_into_synced_snapshot_with_modulator(slot, desc, node_id, modulator_node_id)
}

fn project_midi_fx_slot_into_synced_snapshot(
    slot: project::ProjectEffectSlot,
    fx_name: Option<&str>,
) -> crate::effects::EffectSlotSnapshot {
    if let Some(desc) = fx_name.and_then(crate::lisp_host::load_midi_fx_descriptor) {
        project_slot_into_synced_snapshot(slot, &desc, 0)
    } else {
        slot.into_snapshot_with_node_id(0)
    }
}

fn restore_saved_bus_effect_slot_runtime_ids(
    slot: &mut crate::effects::EffectSlotSnapshot,
    saved_slot: crate::effects::EffectSlotSnapshot,
) {
    let live_node_id = slot.node_id;
    let live_modulator_node_id = slot.modulator_node_id;
    *slot = saved_slot;
    slot.node_id = live_node_id;
    slot.modulator_node_id = live_modulator_node_id;
}

/// Restore a saved bus effect slot onto the freshly created live slot and sync
/// it to the live descriptor, exactly like track effect slots on load
/// (`project_track_effect_slot_into_synced_snapshot`).
///
/// A project saved before a builtin grew params (Space Echo's `tension`,
/// `spring type` and `stereo width` were appended after its modulator block)
/// carries a shorter slot. Without the sync the live slot kept that old
/// `num_params`/`defaults` length, so `set_bus_effect_param` on any appended
/// param wrote past the end of `defaults`, silently changing nothing in state
/// and leaving the panel stuck on the old value.
fn restore_saved_bus_effect_slot(
    slot: &mut crate::effects::EffectSlotSnapshot,
    saved_slot: crate::effects::EffectSlotSnapshot,
    desc: &crate::effects::EffectDescriptor,
) {
    restore_saved_bus_effect_slot_runtime_ids(slot, saved_slot);
    let node_id = slot.node_id;
    let modulator_node_id = slot.modulator_node_id;
    slot.sync_to_descriptor_with_modulator(desc, node_id, modulator_node_id);
}

fn slot_param_node_relative_idx(raw_idx: u32) -> Option<u32> {
    if raw_idx == u32::MAX {
        return None;
    }
    Some(if raw_idx >= crate::instruments::voice_modulator::MOD_PARAM_BASE {
        raw_idx - crate::instruments::voice_modulator::MOD_PARAM_BASE
    } else {
        raw_idx
    })
}

fn refreshed_slot_param_id(
    slot: &crate::effects::EffectSlotSnapshot,
    saved_param_idx: usize,
    saved_param_id: ParamNodeId,
) -> Option<(usize, ParamNodeId)> {
    let live_param_id = |param_idx: usize| {
        let raw_idx = slot.param_node_indices.get(param_idx).copied()?;
        let node_relative_idx = slot_param_node_relative_idx(raw_idx)?;
        (node_relative_idx == saved_param_id.node_param_idx)
            .then(|| ParamNodeId::from_slot_param(slot.node_id, slot.modulator_node_id, raw_idx))?
    };

    if let Some(param_id) = live_param_id(saved_param_idx) {
        return Some((saved_param_idx, param_id));
    }

    let matches = slot
        .param_node_indices
        .iter()
        .enumerate()
        .filter_map(|(param_idx, raw_idx)| {
            let node_relative_idx = slot_param_node_relative_idx(*raw_idx)?;
            (node_relative_idx == saved_param_id.node_param_idx).then(|| {
                ParamNodeId::from_slot_param(slot.node_id, slot.modulator_node_id, *raw_idx)
                    .map(|param_id| (param_idx, param_id))
            })?
        })
        .collect::<Vec<_>>();

    (matches.len() == 1).then(|| matches[0])
}

fn refresh_neural_output_override_param_ids(snapshot: &mut PatternSnapshot) {
    for network in &mut snapshot.neural_networks {
        for neuron in &mut network.neurons {
            for override_param in &mut neuron.output_overrides.instrument {
                let Some(slot) = snapshot.instrument_slots.get(override_param.target_track) else {
                    continue;
                };
                if let Some((param_index, param_id)) = refreshed_slot_param_id(
                    slot,
                    override_param.param_index,
                    override_param.param_id,
                ) {
                    override_param.param_index = param_index;
                    override_param.param_id = param_id;
                }
            }

            for override_param in &mut neuron.output_overrides.effects {
                let Some(slot) = snapshot
                    .effect_slots
                    .get(override_param.target_track)
                    .and_then(|slots| slots.get(override_param.slot_index))
                else {
                    continue;
                };
                if let Some((param_index, param_id)) = refreshed_slot_param_id(
                    slot,
                    override_param.param_index,
                    override_param.param_id,
                ) {
                    override_param.param_index = param_index;
                    override_param.param_id = param_id;
                }
            }
        }
    }
}

fn default_project_effect_slot(desc: &EffectDescriptor) -> project::ProjectEffectSlot {
    let num_params = desc.params.len();
    project::ProjectEffectSlot {
        num_params: num_params as u32,
        defaults: desc.params.iter().map(|param| param.default).collect(),
        plocks: crate::effects::StepLockRows::default(),
        plock_param_ids: crate::effects::StepLockRows::default(),
        key_locks: std::collections::BTreeMap::new(),
        key_lock_param_ids: std::collections::BTreeMap::new(),
        tensor_params: desc
            .tensor_params
            .iter()
            .map(|tensor| crate::effects::TensorParamSnapshot {
                name: tensor.name.clone(),
                shape: tensor.shape.clone(),
                cell_offset: tensor.cell_offset,
                default: tensor.default.clone(),
                plocks: Vec::new(),
            })
            .collect(),
        param_node_indices: desc
            .params
            .iter()
            .map(|param| param.node_param_idx)
            .collect(),
        param_node_spans: desc
            .params
            .iter()
            .map(|param| param.node_param_span.max(1))
            .collect(),
        ir: None,
        table: None,
        sampler_slice_edits: None,
    }
}

fn project_builtin_effect_name_for_save(name: &str) -> Option<String> {
    crate::effects::builtin_effect_project_name(name)
}

fn project_builtin_effect_name_for_load(name: &str) -> Option<String> {
    crate::effects::builtin_effect_name_from_project_name(name).map(str::to_string)
}

fn migrate_dgen_builtin_effect_names(project: &mut ProjectFile) {
    fn migrate_name(name: &mut Option<String>) {
        let Some(raw_name) = name.as_deref() else {
            return;
        };
        if crate::effects::dgen_builtin::contains(raw_name.trim()) {
            *name = project_builtin_effect_name_for_save(raw_name);
        }
    }

    for track_effects in &mut project.custom_effects {
        for name in track_effects {
            migrate_name(name);
        }
    }
    for bus in &mut project.buses {
        for name in &mut bus.custom_effects {
            migrate_name(name);
        }
    }
}

/// Version-1 project files were saved when dgenlisp node state used a 6-slot
/// header. Version 2 grew the header to 10 slots (the node-owned process
/// identity refactor), which shifted every dgen param's node-state index by
/// +4. The migration below rewrites saved indices for dgen-hosted slots so
/// they address the same memory cells under the new layout. Native builtin
/// effects (filter, OTT, DJ mixer, EQ8, …) and MIDI FX own their layouts,
/// which did not change, and are left untouched.
const LEGACY_DGEN_HEADER_SLOTS: u32 = 6;

fn legacy_dgen_header_delta() -> u32 {
    crate::lisp_host::HEADER_SLOTS as u32 - LEGACY_DGEN_HEADER_SLOTS
}

fn shifted_legacy_dgen_node_index(idx: u32) -> Option<u32> {
    (idx >= LEGACY_DGEN_HEADER_SLOTS && idx < crate::instruments::voice_modulator::LEGACY_FIXED_MOD_PARAM_BASE)
        .then(|| idx + legacy_dgen_header_delta())
}

/// Shift a legacy dgen slot's saved node indices to the 10-slot header
/// layout. Returns the set of pre-migration indices that were shifted so
/// callers can rebase saved `ParamNodeId`s referencing this slot.
fn migrate_legacy_dgen_effect_slot(
    slot: &mut project::ProjectEffectSlot,
) -> std::collections::BTreeSet<u32> {
    let shifted_sources: std::collections::BTreeSet<u32> = slot
        .param_node_indices
        .iter()
        .copied()
        .filter(|&idx| shifted_legacy_dgen_node_index(idx).is_some())
        .collect();
    for idx in &mut slot.param_node_indices {
        if let Some(shifted) = shifted_legacy_dgen_node_index(*idx) {
            *idx = shifted;
        }
    }
    fn migrate_param_id(
        shifted_sources: &std::collections::BTreeSet<u32>,
        param_id: &mut Option<ParamNodeId>,
    ) {
        if let Some(param_id) = param_id {
            if shifted_sources.contains(&param_id.node_param_idx) {
                param_id.node_param_idx += legacy_dgen_header_delta();
            }
        }
    }
    slot.plock_param_ids.for_each_value_mut(|param_id| {
        if shifted_sources.contains(&param_id.node_param_idx) {
            param_id.node_param_idx += legacy_dgen_header_delta();
        }
    });
    for row in slot.key_lock_param_ids.values_mut() {
        for param_id in row {
            migrate_param_id(&shifted_sources, param_id);
        }
    }
    shifted_sources
}

/// True when a saved effect-chain slot name refers to a dgenlisp-hosted
/// effect: any custom (non-builtin) effect, or a dgenlisp-backed builtin.
fn project_effect_name_is_dgen_hosted(name: Option<&str>) -> bool {
    let Some(name) = name else {
        return false;
    };
    match crate::effects::EffectDescriptor::strip_builtin_insert_project_name(name) {
        Some(builtin) => crate::effects::dgen_builtin::contains(builtin),
        None => true,
    }
}

fn migrate_legacy_dgen_param_node_indices(project: &mut ProjectFile) {
    let custom_instrument_tracks: Vec<bool> = project
        .tracks
        .iter()
        .map(|track| matches!(track.kind, project::ProjectTrackKind::Custom { .. }))
        .collect();
    let track_effect_names = project.custom_effects.clone();
    let bus_effect_names: std::collections::HashMap<u64, Vec<Option<String>>> = project
        .buses
        .iter()
        .map(|bus| (bus.id, bus.custom_effects.clone()))
        .collect();
    let slot_name_is_dgen = |names: Option<&Vec<Option<String>>>, slot_idx: usize| {
        project_effect_name_is_dgen_hosted(
            names
                .and_then(|names| names.get(slot_idx))
                .and_then(|name| name.as_deref()),
        )
    };

    for bus in &mut project.buses {
        let names = bus.custom_effects.clone();
        for (slot_idx, slot) in bus.effect_slots.iter_mut().enumerate() {
            if slot_name_is_dgen(Some(&names), slot_idx) {
                migrate_legacy_dgen_effect_slot(slot);
            }
        }
    }

    for pattern in &mut project.patterns {
        let mut instrument_shifted: std::collections::HashMap<
            usize,
            std::collections::BTreeSet<u32>,
        > = std::collections::HashMap::new();
        let mut effect_shifted: std::collections::HashMap<
            (usize, usize),
            std::collections::BTreeSet<u32>,
        > = std::collections::HashMap::new();

        for (track, slot) in pattern.instrument_slots.iter_mut().enumerate() {
            if custom_instrument_tracks
                .get(track)
                .copied()
                .unwrap_or(false)
            {
                instrument_shifted.insert(track, migrate_legacy_dgen_effect_slot(slot));
            }
        }
        for (track, slots) in pattern.effect_slots.iter_mut().enumerate() {
            for (slot_idx, slot) in slots.iter_mut().enumerate() {
                if slot_name_is_dgen(track_effect_names.get(track), slot_idx) {
                    effect_shifted.insert((track, slot_idx), migrate_legacy_dgen_effect_slot(slot));
                }
            }
        }
        for bus_pattern in &mut pattern.bus_patterns {
            let names = bus_effect_names.get(&bus_pattern.id);
            for (slot_idx, slot) in bus_pattern.effect_slots.iter_mut().enumerate() {
                if slot_name_is_dgen(names, slot_idx) {
                    migrate_legacy_dgen_effect_slot(slot);
                }
            }
        }
        for rack in pattern.rack_tracks.iter_mut().flatten() {
            for slot in &mut rack.slots {
                if matches!(slot.instrument_type, project::ProjectInstrumentType::Custom) {
                    migrate_legacy_dgen_effect_slot(&mut slot.instrument_slot);
                }
                let names = slot.custom_effects.clone();
                for (fx_idx, fx_slot) in slot.effect_slots.iter_mut().enumerate() {
                    if slot_name_is_dgen(Some(&names), fx_idx) {
                        migrate_legacy_dgen_effect_slot(fx_slot);
                    }
                }
            }
        }

        for network in &mut pattern.neural_networks {
            for neuron in &mut network.neurons {
                for override_param in &mut neuron.output_overrides.instrument {
                    if let Some(shifted_sources) =
                        instrument_shifted.get(&override_param.target_track)
                    {
                        if shifted_sources.contains(&override_param.param_id.node_param_idx) {
                            override_param.param_id.node_param_idx += legacy_dgen_header_delta();
                        }
                    }
                }
                for override_param in &mut neuron.output_overrides.effects {
                    if let Some(shifted_sources) = effect_shifted
                        .get(&(override_param.target_track, override_param.slot_index))
                    {
                        if shifted_sources.contains(&override_param.param_id.node_param_idx) {
                            override_param.param_id.node_param_idx += legacy_dgen_header_delta();
                        }
                    }
                }
            }
        }
    }
}

/// The file-level half of a project load: every migration that rewrites the
/// parsed `ProjectFile` before any of it reaches the App (compact carriers
/// widened, legacy effect names and DGen param indices, qualified instrument
/// ids, device instance records, legacy kind sources, reserved instance ids).
/// Shared by the loader and by controlled import (docs/rig-spec.md §8), which
/// reads another project through the same migrations without loading it.
/// Returns the instance migration notes.
pub(crate) fn prepare_project_file_for_load(
    project: &mut ProjectFile,
) -> Result<Vec<String>, String> {
    if project.version > project::project_file_version() {
        return Err(format!("Unsupported project version {}", project.version));
    }
    // In-memory captures (bounce) arrive compact; parsed files already
    // expanded during deserialization.
    project.expand_compact_patterns();
    migrate_dgen_builtin_effect_names(project);
    if project.version < 2 {
        migrate_legacy_dgen_param_node_indices(project);
    }
    project
        .map_instrument_ids(|name| {
            crate::lisp_host::qualify_instrument_id(name).map_err(|error| error.to_string())
        })
        .map_err(|error| format!("Could not resolve project instrument id: {error}"))?;
    project.normalize_device_instances()?;
    let mut migration_notes = super::instances::migrate_legacy_kind_sources(
        project.version,
        &mut project.groups,
        &mut project.scratch,
        &mut project.instances,
        crate::lisp_host::declared_kinds_for_module,
    );
    migration_notes.extend(super::instances::rekey_reserved_instance_ids(project));
    Ok(migration_notes)
}

/// One track of `project` as a Sound (the container preset the Sounds
/// browser saves and a kit pad carries), with `pattern` as the scene state
/// it is read from. A pure read of the file, so controlled import
/// (docs/rig-spec.md §8) builds pads and tracks from a project it never
/// loads.
pub(crate) fn sound_preset_from_project(
    project: &ProjectFile,
    track: usize,
    pattern: &ProjectPattern,
    name: &str,
    tags: Vec<String>,
    author: String,
) -> Result<crate::project::ProjectSoundPreset, String> {
    let source_track = project
        .tracks
        .get(track)
        .cloned()
        .ok_or_else(|| format!("Invalid track index {}", track + 1))?;
    let ProjectTrack {
        id,
        name: track_name,
        name_user_authored,
        color,
        collapsed,
        kind,
    } = source_track;
    let (track_payload, rack_payload) = match kind {
        ProjectTrackKind::Rack { .. } => {
            let rack = pattern
                .rack_tracks
                .get(track)
                .cloned()
                .flatten()
                .ok_or_else(|| "Rack pattern data is missing".to_string())?;
            (project.tracks[track].clone(), rack)
        }
        // A plain sampler or instrument track is a one-slot rack Sound.
        ProjectTrackKind::Sampler { .. } | ProjectTrackKind::Custom { .. } => {
            use crate::project::ProjectInstrumentType as Type;
            let (instrument_type, sample_path, sample_name, instrument_name, run_mode) = match kind {
                ProjectTrackKind::Sampler { sample_path } => (
                    Type::Sampler,
                    sample_path,
                    pattern.sample_names.get(track).cloned(),
                    None,
                    crate::project::ProjectCustomInstrumentRunMode::Instrument,
                ),
                ProjectTrackKind::Custom { instrument_name } => (
                    Type::Custom,
                    None,
                    None,
                    Some(instrument_name),
                    pattern.instrument_run_modes.get(track).copied().unwrap_or_default(),
                ),
                _ => unreachable!("matched above"),
            };
            let slot_source = crate::project::ProjectRackTrackSlot {
                instrument_type,
                sample_path: sample_path.clone(),
                sample_name: sample_name.clone(),
                instrument_name,
            };
            let slot = crate::project::ProjectRackSlotPattern {
                id: 0,
                instrument_type,
                instrument_run_mode: run_mode,
                instrument_base_note_offset: pattern
                    .instrument_base_note_offsets
                    .get(track)
                    .copied()
                    .unwrap_or(0.0),
                choke_group: None,
                gain: 1.0,
                pan: 0.0,
                mute: false,
                solo: false,
                enabled: true,
                max_polyphony: crate::audio::DEFAULT_RACK_SLOT_MAX_POLYPHONY,
                param_plocks: Vec::new(),
                instrument_slot: pattern.instrument_slots.get(track).cloned().unwrap_or_default(),
                effect_slots: pattern.effect_slots.get(track).cloned().unwrap_or_default(),
                custom_effects: project.custom_effects.get(track).cloned().unwrap_or_default(),
                track_sound_state: pattern.track_sound_states.get(track).cloned().unwrap_or_default(),
                sample_path,
                sample_name,
            };
            (
                ProjectTrack {
                    id,
                    name: track_name,
                    name_user_authored,
                    color,
                    collapsed,
                    kind: ProjectTrackKind::Rack {
                        routing: crate::project::ProjectRackRouting::Broadcast,
                        slots: vec![slot_source],
                    },
                },
                crate::project::ProjectRackTrackPattern {
                    routing: crate::project::ProjectRackRouting::Broadcast,
                    slots: vec![slot],
                    macros: crate::project::default_project_rack_macros(),
                },
            )
        }
        ProjectTrackKind::Empty | ProjectTrackKind::Modulator | ProjectTrackKind::Audio => {
            return Err("Empty, modulator and audio tracks cannot be saved as Sounds".to_string())
        }
    };
    let sound = crate::project::ProjectSoundPreset {
        version: crate::project::project_file_version(),
        metadata: crate::project::ProjectSoundMetadata {
            name: name.trim().to_string(),
            tags,
            author,
        },
        track: track_payload,
        rack: rack_payload,
        voice: pattern.track_params.get(track).map(crate::project::ProjectSoundVoice::from),
        sequencers: pattern
            .sequencer_slots
            .get(track)
            .cloned()
            .unwrap_or_default(),
    };
    Ok(sound)
}

fn resolve_project_current_track(
    saved_current_track: Option<usize>,
    track_count: usize,
    current_pattern_track_bits: Option<&[[u64; TRACK_PATTERN_WORDS]]>,
) -> usize {
    if track_count == 0 {
        return 0;
    }
    saved_current_track
        .or_else(|| {
            current_pattern_track_bits.and_then(|track_bits| {
                track_bits
                    .iter()
                    .position(|bits| bits.iter().any(|word| *word != 0))
            })
        })
        .unwrap_or(0)
        .min(track_count - 1)
}

fn project_custom_instrument_slot_into_synced_snapshot(
    slot: project::ProjectEffectSlot,
    desc: &crate::effects::EffectDescriptor,
    node_id: u32,
    modulator_node_id: u32,
) -> crate::effects::EffectSlotSnapshot {
    if project_slot_matches_descriptor_param_layout(&slot, desc) {
        let mut snapshot = project_slot_into_synced_snapshot_with_modulator(
            slot,
            desc,
            node_id,
            modulator_node_id,
        );
        snapshot.recompute_modulation_active_params(desc);
        return snapshot;
    }

    let new_np = desc.params.len();
    let has_legacy_fixed_voice_mod_params = slot.param_node_indices.iter().any(|&node_idx| {
        node_idx >= crate::instruments::voice_modulator::LEGACY_FIXED_MOD_PARAM_BASE
            && node_idx < crate::instruments::voice_modulator::LEGACY_FIXED_MOD_PARAM_BASE_END
    });
    let has_generated_mod_params = desc
        .params
        .iter()
        .any(|param| is_generated_mod_runtime_param_name(&param.name));
    let inserted_enabled = desc
        .params
        .iter()
        .position(|param| param.name.eq_ignore_ascii_case("enabled"))
        .filter(|_| {
            let comparable_new_params = desc
                .params
                .iter()
                .filter(|param| !is_generated_mod_runtime_param_name(&param.name))
                .count();
            slot.num_params as usize + 1 == comparable_new_params
        });

    let old_non_generated_idx_for_new_idx = |new_idx: usize| {
        desc.params[..new_idx]
            .iter()
            .filter(|param| !is_generated_mod_runtime_param_name(&param.name))
            .count()
    };

    let find_old_idx_by_node = |target: u32| {
        slot.param_node_indices
            .iter()
            .position(|&saved| saved == target)
    };

    // The Modulator's params each name a fixed node cell, so a saved value
    // belongs to whichever param has its cell now, wherever it sits.
    let fixed_cells = crate::instruments::track_modulator::is_descriptor(desc);

    let old_idx_for = |new_idx: usize, param: &crate::effects::ParamDescriptor| -> Option<usize> {
        if fixed_cells {
            return find_old_idx_by_node(param.node_param_idx);
        }
        if has_legacy_fixed_voice_mod_params
            && param.node_param_idx >= crate::instruments::voice_modulator::MOD_PARAM_BASE
        {
            return None;
        }

        if is_generated_mod_runtime_param_name(&param.name) {
            return None;
        }

        if inserted_enabled == Some(new_idx) {
            return None;
        }

        if let Some(enabled_idx) = inserted_enabled {
            if !has_generated_mod_params {
                if param.node_param_idx >= crate::lisp_host::HEADER_SLOTS as u32
                    && param.node_param_idx < crate::instruments::voice_modulator::MOD_PARAM_BASE
                {
                    if let Some(old_idx) = find_old_idx_by_node(param.node_param_idx - 1) {
                        return Some(old_idx);
                    }
                } else if let Some(old_idx) = find_old_idx_by_node(param.node_param_idx) {
                    return Some(old_idx);
                }
            }

            return Some(if new_idx > enabled_idx {
                old_non_generated_idx_for_new_idx(new_idx) - 1
            } else {
                old_non_generated_idx_for_new_idx(new_idx)
            })
            .filter(|&old_idx| old_idx < slot.defaults.len());
        }

        if !has_generated_mod_params {
            find_old_idx_by_node(param.node_param_idx)
                .or_else(|| (new_idx < slot.defaults.len()).then_some(new_idx))
        } else if param.node_param_idx >= crate::instruments::voice_modulator::MOD_PARAM_BASE {
            // The shared modulator block has stable node indices, so match on
            // those: a control the saved layout never had (`modN_lfo_phase`
            // was appended after the slot block) takes its default instead of
            // whatever generated depth lane the positional count lands on.
            find_old_idx_by_node(param.node_param_idx)
        } else {
            Some(old_non_generated_idx_for_new_idx(new_idx))
                .filter(|&old_idx| old_idx < slot.defaults.len())
        }
    };

    let mut defaults = desc
        .params
        .iter()
        .map(|param| param.default)
        .collect::<Vec<_>>();
    for (new_idx, param) in desc.params.iter().enumerate() {
        if let Some(old_idx) = old_idx_for(new_idx, param) {
            if let Some(value) = slot.defaults.get(old_idx).copied() {
                defaults[new_idx] = value;
            }
        }
    }

    let mut plocks = crate::effects::StepLockRows::default();
    let mut plock_param_ids = crate::effects::StepLockRows::default();
    let mut key_locks = std::collections::BTreeMap::new();
    let mut key_lock_param_ids = std::collections::BTreeMap::new();
    for step in 0..MAX_STEPS {
        for (new_idx, param) in desc.params.iter().enumerate() {
            let Some(old_idx) = old_idx_for(new_idx, param) else {
                continue;
            };
            if let Some(value) = slot
                .plocks
                .get(step)
                .and_then(|row| row.get(old_idx))
                .copied()
                .flatten()
            {
                plocks.set(step, new_idx, Some(value));
                plock_param_ids.set(step, new_idx,
                    ParamNodeId::from_slot_param(node_id, modulator_node_id, param.node_param_idx));
            }
        }
    }
    for (&note, saved_row) in &slot.key_locks {
        for (new_idx, param) in desc.params.iter().enumerate() {
            let Some(old_idx) = old_idx_for(new_idx, param) else {
                continue;
            };
            if let Some(value) = saved_row.get(old_idx).copied().flatten() {
                key_locks.entry(note).or_insert_with(|| vec![None; new_np])[new_idx] = Some(value);
                key_lock_param_ids
                    .entry(note)
                    .or_insert_with(|| vec![None; new_np])[new_idx] =
                    ParamNodeId::from_slot_param(node_id, modulator_node_id, param.node_param_idx);
            }
        }
    }

    let mut snapshot = crate::effects::EffectSlotSnapshot {
        node_id,
        modulator_node_id,
        num_params: new_np as u32,
        defaults,
        plocks,
        plock_param_ids,
        key_locks,
        key_lock_param_ids,
        tensor_params: slot.tensor_params.clone(),
        param_node_indices: desc.params.iter().map(|p| p.node_param_idx).collect(),
        param_node_spans: desc
            .params
            .iter()
            .map(|p| p.node_param_span.max(1))
            .collect(),
        instrument_voice_controls: crate::effects::instrument_voice::InstrumentVoiceControls::from_descriptor(desc),
        transport_phase_param_idx: desc
            .transport_phase_param_idx()
            .unwrap_or(crate::effects::NO_TRANSPORT_PHASE_PARAM),
        ir: slot.ir.clone(),
        table: slot.table.clone(),
        sampler_slice_edits: slot.sampler_slice_edits.clone(),
    };
    snapshot.recompute_modulation_active_params(desc);
    snapshot
}

fn project_slot_matches_descriptor_param_layout(
    slot: &project::ProjectEffectSlot,
    desc: &crate::effects::EffectDescriptor,
) -> bool {
    // A slot saved before the keytrack settings existed is the descriptor
    // minus that tail (they are appended behind everything else): the saved
    // positions still line up and the new settings take their defaults.
    let num_params = slot.num_params as usize;
    let only_keytrack_appended = desc.params.get(num_params..).is_some_and(|appended| {
        appended
            .iter()
            .all(|param| crate::instruments::voice_modulator::is_keytrack_param_name(&param.name))
    });
    if !only_keytrack_appended
        || slot.defaults.len() < num_params
        || slot.param_node_indices.len() < num_params
        || slot.param_node_spans.len() < num_params
    {
        return false;
    }
    // A DSP revision that adds state ahead of its params (Digi FM's harmonic
    // table) moves every cell by the same amount without changing the params.
    // Positions still line up, and the fallback remap below would drop every
    // generated modulation lane, so accept one uniform DGen cell shift.
    let mut cell_shift = None;
    desc.params
        .iter()
        .take(num_params)
        .zip(slot.param_node_indices.iter())
        .zip(slot.param_node_spans.iter())
        .all(|((param, &saved_node_idx), saved_node_span)| {
            if param.node_param_span.max(1) != (*saved_node_span).max(1) {
                return false;
            }
            let live_node_idx = param.node_param_idx;
            let is_dgen_cell = |idx: u32| {
                idx >= crate::lisp_host::HEADER_SLOTS as u32
                    && idx < crate::instruments::voice_modulator::MOD_PARAM_BASE
            };
            if !is_dgen_cell(live_node_idx) || !is_dgen_cell(saved_node_idx) {
                return live_node_idx == saved_node_idx;
            }
            let shift = i64::from(live_node_idx) - i64::from(saved_node_idx);
            *cell_shift.get_or_insert(shift) == shift
        })
}

fn is_generated_mod_runtime_param_name(name: &str) -> bool {
    name.starts_with("__host_mod__")
        || name.starts_with("__dgen_mod_active__")
        || (name.starts_with("mod ") && name.contains(" slot ") && name.ends_with(" amt"))
}

fn project_bus_pattern_snapshot_from_ui(
    snapshot: &BusPatternSnapshot,
) -> ProjectBusPatternSnapshot {
    ProjectBusPatternSnapshot {
        id: snapshot.id.0,
        output: snapshot.output,
        effect_slots: snapshot
            .effect_plocks
            .iter()
            .enumerate()
            .map(|(slot_idx, plocks)| {
                let defaults = snapshot
                    .effect_defaults
                    .get(slot_idx)
                    .cloned()
                    .unwrap_or_default();
                let num_params = plocks
                    .iter()
                    .map(Vec::len)
                    .max()
                    .unwrap_or(0)
                    .max(defaults.len()) as u32;
                crate::project::ProjectEffectSlot {
                    num_params,
                    defaults,
                    plocks: plocks.clone().into(),
                    plock_param_ids: crate::effects::StepLockRows::default(),
                    key_locks: std::collections::BTreeMap::new(),
                    key_lock_param_ids: std::collections::BTreeMap::new(),
                    tensor_params: Vec::new(),
                    param_node_indices: Vec::new(),
                    param_node_spans: Vec::new(),
                    ir: None,
                    table: None,
                    sampler_slice_edits: None,
                }
            })
            .collect(),
    }
}

fn project_bus_pattern_snapshot_to_ui(snapshot: ProjectBusPatternSnapshot) -> BusPatternSnapshot {
    BusPatternSnapshot {
        id: BusId(snapshot.id),
        output: snapshot.output,
        effect_defaults: snapshot
            .effect_slots
            .iter()
            .map(|slot| slot.defaults.clone())
            .collect(),
        effect_plocks: snapshot
            .effect_slots
            .into_iter()
            .map(|slot| slot.plocks.to_vec())
            .collect(),
    }
}

impl From<BusChannelState> for ProjectBusChannel {
    fn from(value: BusChannelState) -> Self {
        Self {
            id: value.id.0,
            name: value.name,
            volume: value.volume,
            mute: value.mute,
            solo: value.solo,
            custom_effects: value
                .custom_effect_names
                .into_iter()
                .map(|name| {
                    name.and_then(|name| {
                        project_builtin_effect_name_for_save(&name).or_else(|| Some(name))
                    })
                })
                .collect(),
            effect_slots: value
                .effect_slots
                .iter()
                .map(crate::project::ProjectEffectSlot::from)
                .collect(),
            output: value.output,
        }
    }
}

impl From<ProjectBusChannel> for BusChannelState {
    fn from(value: ProjectBusChannel) -> Self {
        let mut bus = Self::new(BusId(value.id), value.name);
        bus.volume = value.volume.clamp(0.0, 1.0);
        bus.mute = value.mute;
        bus.solo = value.solo;
        bus.output = value.output;
        for (idx, name) in value.custom_effects.into_iter().enumerate() {
            if idx < bus.custom_effect_names.len() {
                bus.custom_effect_names[idx] = name;
            }
        }
        for (idx, slot) in value.effect_slots.into_iter().enumerate() {
            if idx < bus.effect_slots.len() {
                bus.effect_slots[idx] = slot.into_snapshot_with_node_id(0);
            }
        }
        bus
    }
}

impl App {
    /// Drop every piece of state whose identity belongs to the current
    /// arrangement before the project's track topology is torn down.
    ///
    /// This must run before `clear_all_tracks`: new-track registration
    /// reconciles committed arrangement lanes against the live topology and
    /// must never see lanes from the project being replaced.
    fn clear_project_arrangement_state(&mut self) {
        self.state.note_audition.stop();
        self.retrospective = super::retrospective::RetrospectiveCapture::default();
        self.state.clear_committed_arrangement();
        self.song_capture_armed = false;
        self.arrangement_held.clear();
        self.take_armed.clear();
        self.take_arm_holds.clear();
        self.recording_kind = None;
        // The manual-override latch now survives transport stop; a project
        // switch is the one boundary it must never cross.
        self.state.clear_song_manual_latch();
        self.song_clip_selection = None;
        self.session_clip_edit_focus.clear();
        self.song_region_selection = None;
        self.song_edit_error = None;
        // In-flight capture/take state is keyed by the OUTGOING project's
        // track indices and pattern pools; carrying it across a load would let
        // the next stop-commit splice stale chunks into the new project.
        self.discard_song_capture_take();
        self.active_runtime_song = None;
        self.active_song_start_beat = None;
        self.song_mirrored_row = None;
        self.song_transport_mode = crate::app::song_transport::SongTransportMode::Stopped;
    }

    /// Drop every trace of the outgoing project's authored jaki sequencers,
    /// processes and channels (bead eseq-jo7.21). Package-level `def-process`
    /// classes loaded from `content/` are library declarations rather than
    /// live state, so they survive; everything the project itself authored —
    /// `def-sequencer` publications, process instances, channels, patches,
    /// conductor attachments, `defscene` declarations — is cleared before the
    /// incoming project's Lisp is evaluated.
    pub(crate) fn clear_project_authored_processes(&mut self) {
        self.state.clear_project_authored_processes();
        // The UI VM's registry is the source of truth that republishes the
        // snapshot on the next authoring call, so clearing only the published
        // copy above would let project A's graph reappear the moment the user
        // evaluates anything in project B.
        if let Some(authoring) = self.editor.ui_process_authoring.clone() {
            authoring.reset_project_authored();
        }
    }

    /// Shared startup/New Project topology; saved projects bypass these defaults.
    pub fn initialize_default_project(&mut self) -> Result<(), String> {
        if !self.tracks.is_empty() || self.state.active_track_count() != 0
            || self.buses.iter().any(|bus| bus.effect_slots.iter().any(|slot| slot.node_id != 0))
        {
            return Err("Default project initialization requires an empty project".to_string());
        }
        for _ in 0..2 {
            self.graph_controller().add_empty_track()?;
        }
        for (bus_id, name, wet_node_param) in [
            (BusId::DEFAULT_A, "Reverb", crate::effects::reverb::REVERB_PARAM_MIX),
            (BusId::DEFAULT_B, "Str8 Delay", crate::effects::str8_delay::STR8_DELAY_PARAM_WET),
        ] {
            let bus_idx = self.buses.iter().position(|bus| bus.id == bus_id)
                .ok_or_else(|| format!("Missing default bus for {name}"))?;
            let slot_idx = self.add_builtin_bus_effect_sync(bus_idx, name)?;
            let param_idx = self.buses[bus_idx].effect_descriptors[slot_idx].params.iter()
                .position(|param| param.node_param_idx == wet_node_param as u32)
                .ok_or_else(|| format!("Missing wet parameter for {name}"))?;
            self.set_bus_effect_param(bus_idx, slot_idx, param_idx, 1.0)?;
            if bus_id == BusId::DEFAULT_A {
                let mode_idx = self.buses[bus_idx].effect_descriptors[slot_idx].params.iter()
                    .position(|param| param.node_param_idx == crate::effects::reverb::REVERB_PARAM_MODE as u32)
                    .ok_or_else(|| "Missing mode parameter for Reverb".to_string())?;
                self.set_bus_effect_param(bus_idx, slot_idx, mode_idx, crate::effects::reverb::MODE_PLATE)?;
            }
        }
        self.publish_bus_effect_runtime();
        self.ui.cursor_track = 0;
        Ok(())
    }

    pub fn start_new_project(&mut self) {
        // A preset preview belongs to the project being replaced.
        self.preset_preview = None;
        // Import-shared samples belong to the project being replaced.
        self.import_samples.clear();
        self.editor.pending_project_load = None;
        self.groups.clear();
        self.track_order.clear();
        self.grooves.clear();
        self.macro_engine = crate::macro_engine::MacroEngine::default();
        self.state
            .publish_macro_overrides(self.macro_engine.override_snapshot());
        self.replace_instances(crate::project::ProjectInstances::default());
        self.publish_rack_choke_runtime();
        self.clear_project_arrangement_state();
        // The session clips go with the project: track ids restart, so a
        // new project's first audio track would otherwise find them.
        self.load_audio_clips(Vec::new());

        {
            let mut graph = self.graph_controller();
            graph.clear_all_tracks();
            graph.clear_all_bus_effect_chains();
        }

        let removable_bus_ids = self
            .buses
            .iter()
            .map(|bus| bus.id)
            .filter(|id| *id != BusId::MIX && *id != BusId::DEFAULT_A && *id != BusId::DEFAULT_B)
            .collect::<Vec<_>>();
        for id in removable_bus_ids {
            self.delete_bus_channel(id);
        }

        self.buses = BusChannelState::default_buses();
        for bus in self.buses.clone() {
            self.graph_controller()
                .ensure_bus_graph_node(bus.id, &bus.name);
        }
        let default_bus_snapshot = self.capture_bus_pattern_snapshot();
        self.state
            .replace_bus_pattern_repository(Vec::new(), &default_bus_snapshot);
        self.restore_bus_pattern_snapshot(&default_bus_snapshot);
        for bus in &self.buses {
            let Some(nodes) = self
                .graph
                .bus_node_ids
                .iter()
                .find(|nodes| nodes.id == bus.id)
            else {
                continue;
            };
            unsafe {
                crate::audiograph::params_push_wrapper(
                    self.graph.lg.0,
                    crate::audiograph::ParamMsg {
                        idx: crate::effects::stereo_panner::STEREO_PANNER_PARAM_VOLUME,
                        logical_id: nodes.volume_id as u64,
                        fvalue: crate::mixer_volume::fader_to_gain(bus.volume),
                    },
                );
                crate::audiograph::params_push_wrapper(
                    self.graph.lg.0,
                    crate::audiograph::ParamMsg {
                        idx: crate::effects::stereo_panner::STEREO_PANNER_PARAM_MUTE,
                        logical_id: nodes.volume_id as u64,
                        fvalue: if bus.mute { 1.0 } else { 0.0 },
                    },
                );
            }
        }

        self.state
            .transport
            .bpm
            .store(crate::sequencer::DEFAULT_BPM, Ordering::Relaxed);
        self.state
            .transport
            .master_volume
            .store(1.0_f32.to_bits(), Ordering::Relaxed);
        self.push_master_volume();
        self.set_reverb_param_unrecorded(0, 0.2);
        self.set_reverb_param_unrecorded(1, 0.8);
        self.set_reverb_param_unrecorded(2, 0.3);

        self.current_project_name = None;
        self.editor.views_state.clear();
        self.editor.scratch_buffer.clear();
        self.editor.scratch_cursor = (0, 0);
        self.editor.scratch_runtime = None;
        self.state.set_scratch_source(String::new());
        self.clear_project_authored_processes();
        self.clear_control_hooks();

        self.ui.value_buffer.clear();
        self.ui.input_mode = InputMode::Normal;
        self.ui.cursor_track = 0;
        self.ui.cursor_step = 0;
        self.ui.pattern_page = 0;
        self.ui.focused_region = Region::Sidebar;
        self.ui.sidebar_tab = SidebarTab::Sounds;
        self.ui.sidebar_mode = SidebarMode::InstrumentPicker;
        self.ui.sidebar_search_focused = false;
        self.ui.selection_anchor = None;
        self.ui.track_selection_anchor = None;
        self.ui.visual_steps.clear();
        self.ui.recording = false;
        self.recording_history = None;

        self.history.reset();
        self.device_registry.clear();
        if let Err(error) = self.initialize_default_project() {
            self.editor.status_message = Some((format!("New project: {error}"), Instant::now()));
            return;
        }

        // Empty-arrangement spec 4.3: the arrangement always exists. The
        // teardown above cleared it to `None` (its lanes were indexed by the
        // outgoing project's tracks); with the new topology in place, install
        // the empty arrangement the project starts on.
        if let Err(error) = self
            .state
            .set_committed_arrangement(Some(self.empty_arrangement()))
        {
            debug_assert!(false, "empty arrangement failed to install: {error}");
        }

        self.editor.status_message = Some(("New project".to_string(), Instant::now()));
    }

    pub fn add_bus_channel(&mut self, name: impl Into<String>) -> BusId {
        // Above every live bus AND every bus a group still names: should a
        // group ever outlive its bus, a new group must not adopt that id and
        // end up sharing one bus with it. Nor may it take over the automation
        // a dissolved group left in the arrangement.
        let automated: Vec<u64> = self.state.with_committed_arrangement(|arrangement| {
            (arrangement.into_iter().flat_map(|arrangement| &arrangement.automation))
                .filter_map(|lane| match lane.scope {
                    crate::macro_engine::ParamScope::Bus(bus) => Some(bus.0),
                    crate::macro_engine::ParamScope::Track(_) => None,
                })
                .collect()
        });
        let next_id = self
            .buses
            .iter()
            .map(|bus| bus.id.0)
            .chain(self.groups.iter().map(|group| group.bus_id))
            .chain(automated)
            .max()
            .unwrap_or(crate::sequencer::DEFAULT_BUS_B_ID)
            .saturating_add(1);
        let id = BusId(next_id.max(crate::sequencer::DEFAULT_BUS_B_ID + 1));
        self.buses.push(BusChannelState::new(id, name));
        if let Some(bus) = self.buses.iter().find(|bus| bus.id == id).cloned() {
            self.graph_controller()
                .ensure_bus_graph_node(bus.id, &bus.name);
        }
        self.publish_bus_effect_runtime();
        id
    }

    pub(crate) fn add_bus_channel_with_id(
        &mut self,
        id: BusId,
        name: impl Into<String>,
    ) -> Result<usize, String> {
        if self.buses.iter().any(|bus| bus.id == id) {
            return Err(format!("Bus {:?} already exists", id));
        }
        self.buses.push(BusChannelState::new(id, name));
        let index = self.buses.len() - 1;
        let bus = self.buses[index].clone();
        self.graph_controller().ensure_bus_graph_node(bus.id, &bus.name);
        self.publish_bus_effect_runtime();
        Ok(index)
    }

    pub fn delete_bus_channel(&mut self, id: BusId) -> bool {
        if id == BusId::MIX {
            return false;
        }

        let Some(bus_idx) = self.buses.iter().position(|bus| bus.id == id) else {
            return false;
        };

        let batch = FxGraphEditBatch::new(self.graph.lg.0);
        if let Err(err) = self
            .editor
            .effect_chain_leases
            .retire_host(FxChainLocator::Bus(id), batch.serial)
        {
            self.editor.status_message = Some((format!("Error: {err}"), Instant::now()));
            return false;
        }

        if let Some(bus) = self.buses.get(bus_idx) {
            for slot in &bus.effect_slots {
                if slot.node_id != 0 {
                    unsafe {
                        crate::audiograph::delete_node(self.graph.lg.0, slot.node_id as i32);
                    }
                    crate::effects::dgen_builtin::clear_instance(slot.node_id as i32);
                }
                if slot.modulator_node_id != 0 {
                    unsafe {
                        crate::audiograph::delete_node(
                            self.graph.lg.0,
                            slot.modulator_node_id as i32,
                        );
                    }
                }
            }
        }

        self.buses.remove(bus_idx);

        // Anything chained into this bus loses its destination; drop those
        // back to the master mix before the node pair disappears, or their
        // audio would vanish with it (docs/drum-rack-v2-spec.md).
        let orphans = self
            .buses
            .iter_mut()
            .filter(|bus| bus.output.destination() == Some(id.0))
            .map(|bus| {
                bus.output = crate::project::BusOutput::Mix;
                bus.id
            })
            .collect::<Vec<_>>();
        for orphan in orphans {
            self.graph_controller().apply_bus_output_routing(orphan);
        }

        self.remove_bus_references_from_live_pattern(id);
        {
            let track_count = self.tracks.len();
            let mut graph = self.graph_controller();
            for track_idx in 0..track_count {
                graph.apply_track_output_routing(track_idx);
                graph.apply_track_bus_sends(track_idx);
            }
        }
        self.graph_controller().delete_bus_graph_node(id);
        self.publish_bus_effect_runtime();
        self.state.remove_bus_references_from_all_track_patterns(id);
        true
    }

    /// Route a track's output to `output` in the live pattern AND every stored
    /// scene, then apply graph routing. Group membership is global, so its
    /// members must keep this routing across every scene — see
    /// `SequencerState::set_track_output_in_all_track_patterns`.
    #[doc(hidden)]
    pub fn set_track_output_all_scenes_unrecorded(
        &mut self,
        track: usize,
        output: TrackOutput,
    ) -> bool {
        if track >= self.state.pattern.track_params.len() {
            return false;
        }
        let live_changed = self.state.pattern.track_params[track].output() != output;
        self.state.pattern.track_params[track].set_output(output.clone());
        let stored_changed = self.state
            .set_track_output_in_all_track_patterns(track, output);
        self.graph_controller().apply_track_output_routing(track);
        live_changed || stored_changed
    }

    fn remove_bus_references_from_live_pattern(&self, id: BusId) {
        for track in 0..self.state.active_track_count() {
            let params = &self.state.pattern.track_params[track];
            if params.output() == TrackOutput::Bus(id) {
                params.set_output(TrackOutput::Mix);
            }
            let sends = params
                .sends()
                .into_iter()
                .filter(|send| send.destination != id)
                .collect();
            params.set_sends(sends);
        }
    }

    /// A fresh, never-edited project has no saved revision yet but nothing to
    /// lose either; every other departure from the saved revision counts.
    pub fn has_unsaved_changes(&self) -> bool {
        let history = &self.history;
        if history.is_at_saved_revision() || self.current_state_is_being_saved() {
            return false;
        }
        !(history.saved_revision().is_none() && history.current_revision() == 0)
    }

    pub fn queue_project_load_named(&mut self, name: &str) -> Result<(), String> {
        eprintln!("project-load: queue requested name={name}");
        let project = project::load_project(name).map_err(|error| error.to_string())?;
        self.queue_loaded_project(name, project)
    }

    pub fn queue_project_load_from_path(&mut self, name: &str, path: &Path) -> Result<(), String> {
        eprintln!(
            "project-load: queue requested name={name} path={}",
            path.display()
        );
        let project = project::load_project_from_path(path)
            .map_err(|error| format!("Failed to load project '{}': {error}", path.display()))?;
        self.queue_loaded_project(name, project)
    }

    pub(crate) fn queue_loaded_project(
        &mut self,
        name: &str,
        mut project: project::ProjectFile,
    ) -> Result<(), String> {
        // A preset preview belongs to the project being replaced.
        self.preset_preview = None;
        eprintln!(
            "project-load: file loaded name={} version={} tracks={} patterns={} custom_effect_tracks={}",
            name,
            project.version,
            project.tracks.len(),
            project.patterns.len(),
            project.custom_effects.len()
        );
        let migration_notes = prepare_project_file_for_load(&mut project)?;
        for note in &migration_notes {
            eprintln!("project-load: instance migration: {note}");
        }

        let precompile_tasks =
            super::project_precompile::collect_project_precompile_tasks(&project);
        let precompile_total = precompile_tasks.len();
        let phase = if precompile_tasks.is_empty() {
            super::PendingProjectLoadPhase::ClearExisting
        } else {
            eprintln!(
                "project-load: starting background precompile name={name} targets={precompile_total}"
            );
            super::PendingProjectLoadPhase::Precompile(
                super::project_precompile::ProjectPrecompileJob::start(
                    precompile_tasks,
                    self.editor.dylib_cache.clone(),
                    self.graph.sample_rate,
                ),
            )
        };

        self.editor.pending_project_load = Some(super::PendingProjectLoad {
            name: name.to_string(),
            tick: 0,
            project,
            sample_assets: std::collections::HashMap::new(),
            built_patterns: Vec::new(),
            built_bus_patterns: Vec::new(),
            fallback_samples: 0,
            strict_samples: false,
            precompile_total,
            phase,
            migration_notes,
        });
        Ok(())
    }

    pub fn has_pending_project_load(&self) -> bool {
        self.editor.pending_project_load.is_some()
    }

    /// Toast text and completed fraction for the pending project load, naming
    /// the step the next `advance_pending_project_load` call will run.
    pub fn pending_project_load_progress(&self) -> Option<(String, f32)> {
        self.editor.pending_project_load.as_ref().map(super::PendingProjectLoad::progress)
    }

    fn create_blank_project_sample(&mut self) -> Result<ProjectSampleAsset, String> {
        Ok(ProjectSampleAsset {
            buffer_id: self.create_blank_sampler_buffer()?,
            sample_rate: self.graph.sample_rate,
            decoded_name: String::new(),
        })
    }

    fn load_project_sample_asset(
        &mut self,
        sample_assets: &mut std::collections::HashMap<PathBuf, ProjectSampleAsset>,
        wav_path: &Path,
    ) -> Result<ProjectSampleAsset, String> {
        // Content-addressed references ("samples/<sha>.wav") resolve against
        // the sample store before canonicalization.
        let wav_path = &crate::app_paths::resolve_sample_ref(wav_path);
        // Canonical paths collapse relative, absolute, and symlinked references
        // before any decode, graph allocation, or analyzer submission occurs.
        let canonical_path = wav_path.canonicalize().map_err(|error| {
            format!(
                "Failed to resolve sample '{}': {error}",
                wav_path.display()
            )
        })?;
        if let Some(asset) = sample_assets.get(&canonical_path) {
            return Ok(asset.clone());
        }

        let loaded =
            crate::instruments::sampler::load_wav_buffer(self.graph.lg.0, &canonical_path)?;
        self.submit_sample_analysis(&loaded);
        let asset = ProjectSampleAsset {
            buffer_id: loaded.buffer_id,
            sample_rate: loaded.sample_rate,
            decoded_name: loaded.name,
        };
        sample_assets.insert(canonical_path, asset.clone());
        Ok(asset)
    }

    pub(crate) fn queue_bounce_project(&mut self, name: &str, project: ProjectFile) -> Result<(), String> {
        self.queue_loaded_project(name, project)?;
        self.editor.pending_project_load.as_mut().unwrap().strict_samples = true;
        Ok(())
    }

    pub fn advance_pending_project_load(&mut self) -> Result<(), String> {
        let result = self.advance_project_load_with_mode(true);
        if result.is_err() {
            self.editor.pending_project_load = None;
        }
        result
    }

    /// UI-loop entry point: polls background DSP precompilation without
    /// blocking the main thread so window events, animations, and the loading
    /// toast remain responsive while `DGenLisp` compiles off-thread.
    pub fn advance_pending_project_load_nonblocking(&mut self) -> Result<(), String> {
        let result = self.advance_project_load_with_mode(false);
        if result.is_err() {
            self.editor.pending_project_load = None;
        }
        result
    }

    pub(super) fn open_project_name_prompt(&mut self) {
        self.ui.value_buffer = self.current_project_name.clone().unwrap_or_default();
        self.ui.input_mode = InputMode::ProjectNameEntry;
    }

    pub(super) fn open_project_picker(&mut self) {
        match project::list_project_names() {
            Ok(items) => {
                self.editor.picker_items = items;
                self.editor.picker_cursor = 0;
                self.editor.picker_filter.clear();
                self.ui.input_mode = InputMode::ProjectPicker;
            }
            Err(error) => {
                self.editor.status_message = Some((format!("Error: {error}"), Instant::now()));
            }
        }
    }



    pub(super) fn filtered_project_items(&self) -> Vec<String> {
        if self.editor.picker_filter.is_empty() {
            return self.editor.picker_items.clone();
        }
        let filter = self.editor.picker_filter.to_lowercase();
        self.editor
            .picker_items
            .iter()
            .filter(|item| item.to_lowercase().contains(&filter))
            .cloned()
            .collect()
    }

    pub(super) fn capture_track_as_container_preset(
        &mut self,
        track: usize,
        name: &str,
        tags: Vec<String>,
        author: String,
    ) -> Result<crate::project::ProjectSoundPreset, String> {
        if track >= self.tracks.len() {
            return Err(format!("Invalid track index {}", track + 1));
        }
        let project = self.capture_project(name)?;
        let pattern = project
            .patterns
            .get(project.current_pattern)
            .ok_or_else(|| "Current pattern is missing while saving Sound".to_string())?;
        sound_preset_from_project(&project, track, pattern, name, tags, author)
    }


    pub fn load_sound_onto_track(&mut self, track: usize, path: &Path) -> Result<(), String> {
        let sound = crate::project::load_sound_preset(path).map_err(|error| error.to_string())?;
        let fallback_name = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or("Sound");
        self.load_sound_preset_onto_track(track, sound, fallback_name)
    }

    fn load_sound_preset_onto_track(
        &mut self,
        track: usize,
        sound: crate::project::ProjectSoundPreset,
        fallback_name: &str,
    ) -> Result<(), String> {
        if track >= self.tracks.len() {
            return Err(format!("Invalid track index {}", track + 1));
        }
        let track_id = self.track_registry.id_at(track)
            .ok_or_else(|| format!("Track {} has no stable identity", track + 1))?;
        let voice = sound.voice;
        let history_len = self.history.undo_len();
        self.apply_recorded_instrument_binding_mutation(track, "Load Sound", |app| {
            app.load_container_preset_onto_track(track, sound, fallback_name)?;
            app.device_registry.clear_rack_track(track_id);
            Ok(())
        })?;
        if let Some(voice) = voice {
            self.apply_sound_voice_recorded(track, voice)?;
            crate::app::edit::squash_history_since(self, history_len, "Load Sound");
        }
        Ok(())
    }

    /// Write a Sound's voice settings onto an existing track through the
    /// same recorded commands the track panel uses, so they land on the
    /// entity that owns the track's sound and undo with the load.
    fn apply_sound_voice_recorded(
        &mut self,
        track: usize,
        voice: crate::project::ProjectSoundVoice,
    ) -> Result<(), String> {
        use crate::app::AppCommand as Command;
        let params = &self.state.pattern.track_params[track];
        let mut commands = Vec::new();
        if params.is_gate_on() != voice.gate {
            commands.push(Command::ToggleTrackGate { track });
        }
        if params.is_polyphonic() != voice.polyphonic {
            commands.push(Command::ToggleTrackPolyphonic { track });
        }
        if params.get_max_polyphony() != voice.max_polyphony {
            commands.push(Command::SetTrackMaxPolyphony { track, value: voice.max_polyphony });
        }
        if params.get_attack_ms() != voice.attack_ms {
            commands.push(Command::SetTrackAttack { track, ms: voice.attack_ms });
        }
        if params.get_release_ms() != voice.release_ms {
            commands.push(Command::SetTrackRelease { track, ms: voice.release_ms });
        }
        if params.get_mono_trigger() != voice.mono_trigger {
            commands.push(Command::SetTrackMonoTrigger { track, mode: voice.mono_trigger });
        }
        if params.get_voice_priority() != voice.voice_priority {
            commands.push(Command::SetTrackVoicePriority { track, priority: voice.voice_priority });
        }
        for command in commands {
            crate::app::edit::try_apply_command(self, command)
                .map_err(|error| format!("Failed to restore Sound voice settings: {error:?}"))?;
        }
        Ok(())
    }

    /// [`App::apply_sound_voice_recorded`] for a track this load just
    /// created and has not committed to history yet: every pattern of the
    /// new track gets the settings, and the track's own creation entry is
    /// what undoes them.
    fn apply_sound_voice_to_new_track(&self, track: usize, voice: crate::project::ProjectSoundVoice) {
        use std::sync::atomic::Ordering;
        let params = &self.state.pattern.track_params[track];
        params.gate.store(voice.gate, Ordering::Relaxed);
        params.polyphonic.store(voice.polyphonic, Ordering::Relaxed);
        params.set_max_polyphony(voice.max_polyphony);
        params.set_attack_ms(voice.attack_ms);
        params.set_release_ms(voice.release_ms);
        params.set_mono_trigger(voice.mono_trigger);
        params.set_voice_priority(voice.voice_priority);
        self.state.update_patch_params_in_all_track_patterns(track, |patch| {
            patch.gate = voice.gate;
            patch.polyphonic = voice.polyphonic;
            patch.max_polyphony = voice.max_polyphony;
            patch.attack_ms = voice.attack_ms;
            patch.release_ms = voice.release_ms;
            patch.mono_trigger = voice.mono_trigger;
            patch.voice_priority = voice.voice_priority;
        });
    }

    pub fn add_track_from_sound(&mut self, path: &Path) -> Result<usize, String> {
        // Parse and validate before changing topology. Loading samples and engines
        // still happens after the shell exists, so roll that shell back on error.
        let sound = crate::project::load_sound_preset(path).map_err(|error| error.to_string())?;
        let fallback_name = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or("Sound");
        self.add_track_from_sound_preset(sound, fallback_name)
    }

    /// Track-creating half of [`App::add_track_from_sound`], for callers that
    /// already hold the parsed Sound (a kit rebuilds one member track per pad
    /// from Sounds it carries inline rather than from files).
    pub fn add_track_from_sound_preset(
        &mut self,
        sound: crate::project::ProjectSoundPreset,
        fallback_name: &str,
    ) -> Result<usize, String> {
        let track = self.graph_controller().add_empty_track()?;
        let voice = sound.voice;
        if let Err(error) = self.load_container_preset_onto_track(track, sound, fallback_name) {
            let rollback = self.graph_controller().delete_track(track);
            return match rollback {
                Ok(_) => Err(error),
                Err(rollback_error) => Err(format!(
                    "{error}; failed to roll back new track: {rollback_error}"
                )),
            };
        }
        if let Some(voice) = voice {
            self.apply_sound_voice_to_new_track(track, voice);
        }
        Ok(track)
    }

    fn load_container_preset_onto_track(
        &mut self,
        track: usize,
        sound: crate::project::ProjectSoundPreset,
        fallback_name: &str,
    ) -> Result<(), String> {
        let saved_sequencers = sound.sequencers;
        let source_slots = match &sound.track.kind {
            ProjectTrackKind::Rack { slots, .. } => slots.clone(),
            _ => return Err("Container preset does not contain a rack".to_string()),
        };
        if source_slots.len() != sound.rack.slots.len() {
            return Err("Container preset source/state slot counts do not match".to_string());
        }
        let mut rack = RackTrackSnapshot::from(sound.rack);
        for (slot_idx, (source, slot)) in source_slots.iter().zip(&mut rack.slots).enumerate() {
            match source.instrument_type {
                crate::project::ProjectInstrumentType::Sampler => {
                    let asset = if let Some(sample_path) = source.sample_path.as_deref() {
                        // Shared with earlier imports while one runs
                        // (docs/rig-spec.md §8, `project_import::assets`).
                        self.load_sound_sample_asset(Path::new(sample_path)).map_err(|error| format!(
                            "Failed to load Sound sample '{}' for slot {}: {error}",
                            sample_path, slot_idx + 1,
                        ))?
                    } else {
                        self.create_blank_project_sample()?
                    };
                    let sample_name = source.sample_name.clone()
                        .unwrap_or_else(|| asset.decoded_name.clone());
                    if let Some(sample_path) = &source.sample_path {
                        self.register_loaded_sample_path(
                            &sample_name, asset.buffer_id, PathBuf::from(sample_path),
                        );
                    }
                    slot.instrument_type = InstrumentType::Sampler;
                    slot.sample_id = Some((asset.buffer_id, sample_name, asset.sample_rate));
                    slot.track_sound_state.engine_id = None;
                }
                crate::project::ProjectInstrumentType::Custom => {
                    let instrument_name = source.instrument_name.as_deref().ok_or_else(|| {
                        format!("Sound slot {} has no instrument name", slot_idx + 1)
                    })?;
                    let prepared =
                        self.prepare_saved_instrument_for_rack_slot_sync(instrument_name)?;
                    slot.instrument_type = InstrumentType::Custom;
                    slot.instrument_run_mode = prepared.run_mode;
                    slot.track_sound_state.engine_id = Some(prepared.engine_id);
                    slot.sample_id = None;
                }
                crate::project::ProjectInstrumentType::Empty
                | crate::project::ProjectInstrumentType::Modulator
                | crate::project::ProjectInstrumentType::Rack => {
                    return Err(format!(
                        "Sound slot {} has unsupported instrument type",
                        slot_idx + 1
                    ));
                }
            }
        }
        let saved_effects = rack
            .slots
            .iter()
            .enumerate()
            .flat_map(|(rack_slot, slot)| {
                slot.custom_effect_names.iter().enumerate().filter_map(
                    move |(effect_slot, name)| {
                        let name = name.as_ref()?.trim();
                        if name.is_empty() {
                            return None;
                        }
                        Some((
                            rack_slot,
                            effect_slot,
                            name.to_string(),
                            slot.effect_slots[effect_slot].clone(),
                        ))
                    },
                )
            })
            .collect::<Vec<_>>();
        for slot in &mut rack.slots {
            for effect in &mut slot.effect_slots {
                effect.node_id = 0;
                effect.modulator_node_id = 0;
            }
        }
        let display_name = sound.metadata.name.trim();
        let display_name = if display_name.is_empty() {
            fallback_name
        } else {
            display_name
        };
        self.graph_controller()
            .replace_track_instrument_container_with_rack(track, rack, display_name)?;
        for (rack_slot, effect_slot, name, saved) in saved_effects {
            if let Some(builtin_name) = project_builtin_effect_name_for_load(&name) {
                self.load_builtin_rack_slot_effect_to_slot_sync(
                    track,
                    rack_slot,
                    effect_slot,
                    &builtin_name,
                )?;
            } else {
                self.load_rack_slot_effect_to_slot_sync(track, rack_slot, effect_slot, &name)?;
            }
            // Before the param restore below pins node ids: a Filter Table
            // engine change recompiles the slot onto a new node.
            self.restore_conv_reverb_ir_rack_slot_ref(
                track,
                rack_slot,
                effect_slot,
                saved.ir.as_deref(),
            )?;
            self.restore_filter_table_rack_slot(
                track,
                rack_slot,
                effect_slot,
                saved.table.as_deref(),
            )?;
            let live = self
                .state
                .pattern
                .rack_tracks
                .lock()
                .unwrap()
                .get(track)
                .and_then(Option::as_ref)
                .and_then(|rack| rack.slots.get(rack_slot))
                .cloned()
                .ok_or_else(|| "Loaded Sound rack slot disappeared".to_string())?;
            let mut restored = saved;
            restored.node_id = live.effect_slots[effect_slot].node_id;
            restored.modulator_node_id = live.effect_slots[effect_slot].modulator_node_id;
            restored.sync_to_descriptor_with_modulator(
                &live.effect_descriptors[effect_slot],
                restored.node_id,
                restored.modulator_node_id,
            );
            if !self
                .state
                .update_rack_slot_in_all_pattern_snapshots(track, rack_slot, |slot| {
                    slot.effect_slots[effect_slot] = restored.clone()
                })
            {
                return Err("Failed to restore Sound effect parameters".to_string());
            }
            self.push_rack_slot_effect_defaults(track, rack_slot, effect_slot);
        }
        if !saved_sequencers.is_empty() {
            self.restore_sequencer_slots_from_project(track, saved_sequencers)?;
        }
        self.push_all_restored_defaults();
        Ok(())
    }

    pub fn save_rack_preset(
        &mut self,
        track: usize,
        name: &str,
        overwrite: bool,
    ) -> Result<PathBuf, String> {
        if self.graph.track_instrument_types.get(track) != Some(&InstrumentType::Rack) {
            return Err("Current track is not an instrument rack".to_string());
        }
        if crate::project::rack_preset_path(name).exists() && !overwrite {
            return Err(format!("Preset '{name}' already exists"));
        }
        let preset =
            self.capture_track_as_container_preset(track, name, Vec::new(), String::new())?;
        let path =
            crate::project::save_rack_preset(name, &preset).map_err(|error| error.to_string())?;
        self.set_track_sound_state(track, None, Some(name.to_string()), false);
        Ok(path)
    }

    /// Captures a drum rack as a **kit** (`docs/drum-rack-v2-spec.md`,
    /// "Polish"): the rack's identity, one Sound per pad in pad order, and the
    /// rack bus's insert chain. Patterns are deliberately left behind — see
    /// [`ProjectKitPreset`].
    ///
    /// [`ProjectKitPreset`]: crate::project::ProjectKitPreset
    /// `scene_selection` is the "Export as kit…" scene checklist (§7.2): the
    /// project scenes, in order, whose rack clips become kit clips 1..n named
    /// after them. Empty means today's kit — instruments and bus chain only.
    /// Returns the preset and one warning per sequencer that will not travel
    /// cleanly.
    pub fn capture_rack_as_kit(
        &mut self,
        group_id: u64,
        name: &str,
        tags: Vec<String>,
        author: String,
        scene_selection: &[usize],
    ) -> Result<(crate::project::ProjectKitPreset, Vec<String>), String> {
        // The clip capture may convert a legacy rack first, which rewrites the
        // group; read the rack only after it.
        let content = self.capture_kit_content(group_id, scene_selection)?;
        // The clip whose groove the kit carries: the first exported scene's,
        // else the one the rack plays now. On a clip rack every groove edit
        // lands in that clip's own groove, so `rack.groove` alone is often a
        // stale default. Read after the capture, which may have converted a
        // legacy rack.
        let groove_clip = self.state.with_scenes(|scenes| {
            scene_selection
                .iter()
                .find_map(|scene| scenes.scene_rack_clip(*scene, group_id))
                .or_else(|| scenes.current_rack_clip(group_id))
        });
        let group = self
            .groups
            .iter()
            .find(|group| group.id == group_id)
            .ok_or_else(|| format!("Track group {group_id} does not exist"))?;
        let Some(rack) = group.rack.as_ref() else {
            return Err(format!("Track group {group_id} is not a drum rack"));
        };
        // The rack's pocket travels with it (kit version 6): a copy of its
        // active pool groove plus the amounts. Pad rows are keyed by pad
        // note, which is already kit space. A kit carries ONE groove, so
        // clips playing a different one of their own lose it (warned below).
        let carried_settings = rack.groove_for_clip(groove_clip);
        let groove = crate::groove::KitGroove::from_rack(carried_settings, &self.grooves)
            .map(crate::project::KitGrooveField::Copy);
        let dropped_clip_grooves = rack
            .clip_grooves
            .iter()
            .filter(|entry| &entry.settings != carried_settings)
            .count();
        let color = group.color;
        let bus_id = group.bus_id;
        // Resolve every pad against the member list up front: capturing a pad
        // borrows `self` mutably, and a capture must not see a half-built kit.
        // The roster is the same pad space the clips were just written in;
        // its warnings already travelled with `content`.
        let roster = self.kit_pad_roster(group_id)?;
        if roster.pads.iter().all(|pad| pad.modulator) {
            return Err("A kit needs at least one pad with a sound on it".to_string());
        }
        let super::break_kits::CapturedKitContent { sequencers, instances, clips, mut warnings } =
            content;
        warnings.extend(roster.warnings.iter().cloned());
        if dropped_clip_grooves > 0 {
            warnings.push(format!(
                "{dropped_clip_grooves} clip{} {} a groove of {} own; only one groove travels with the kit",
                if dropped_clip_grooves == 1 { "" } else { "s" },
                if dropped_clip_grooves == 1 { "has" } else { "have" },
                if dropped_clip_grooves == 1 { "its" } else { "their" },
            ));
        }
        // The rack's internal cables (§7.5), read before the pad captures
        // below, which snapshot the project.
        let (mod_connections, dropped_cables) =
            self.capture_kit_mod_connections(group_id, &roster.member_to_pad)?;
        if dropped_cables > 0 {
            warnings.push(format!(
                "{dropped_cables} modulation cable{} leaving the rack {} not carried",
                if dropped_cables == 1 { "" } else { "s" },
                if dropped_cables == 1 { "was" } else { "were" }
            ));
        }
        let mut kit_pads = Vec::with_capacity(roster.pads.len());
        for pad in roster.pads {
            let (sound, modulator) = if pad.modulator {
                (None, Some(self.capture_modulator_instrument_slot(pad.track, &pad.name)?))
            } else {
                let sound = self.capture_track_as_container_preset(
                    pad.track,
                    &pad.name,
                    Vec::new(),
                    String::new(),
                )?;
                (Some(sound), None)
            };
            kit_pads.push(crate::project::ProjectKitPad {
                pad_note: pad.pad_note,
                choke_group: pad.choke_group,
                role: pad.role,
                name: pad.name,
                sound,
                modulator,
                variants: pad.variants,
            });
        }
        let bus_chain = Some(self.capture_kit_bus_chain(bus_id)?);
        Ok((
            crate::project::ProjectKitPreset {
                version: crate::project::project_file_version(),
                kit_version: crate::project::KIT_PRESET_VERSION,
                metadata: crate::project::ProjectSoundMetadata {
                    name: name.trim().to_string(),
                    tags,
                    author,
                },
                color,
                pads: kit_pads,
                bus_chain,
                sequencers,
                instances,
                mod_connections,
                clips,
                groove,
                legacy_grooves: Vec::new(),
            },
            warnings,
        ))
    }

    /// A modulator member's instrument slot as the current scene has it
    /// (§7.5): rate, shape and the rest of the modulator's settings, read
    /// through the same project capture a Sound pad uses.
    fn capture_modulator_instrument_slot(
        &mut self,
        track: usize,
        name: &str,
    ) -> Result<crate::project::ProjectEffectSlot, String> {
        let project = self.capture_project(name)?;
        let pattern = project
            .patterns
            .get(project.current_pattern)
            .ok_or_else(|| "Current pattern is missing while saving kit".to_string())?;
        pattern
            .instrument_slots
            .get(track)
            .cloned()
            .ok_or_else(|| format!("Modulator '{name}' has no instrument slot to save"))
    }

    /// The rack bus insert chain as a kit carries it: every occupied slot in
    /// chain order, with its live parameter snapshot. Mirrors how
    /// `capture_project` reads a bus (`custom_effect_names` up to the first
    /// empty slot, `effect_slots` alongside).
    pub(super) fn capture_kit_bus_chain(
        &self,
        bus_id: u64,
    ) -> Result<crate::project::ProjectKitBusChain, String> {
        let bus = self
            .buses
            .iter()
            .find(|bus| bus.id.0 == bus_id)
            .ok_or_else(|| format!("Rack bus {bus_id} does not exist"))?;
        let effects = bus
            .custom_effect_names
            .iter()
            .enumerate()
            .map_while(|(slot_idx, name)| {
                let name = name.as_deref()?.trim();
                if name.is_empty() {
                    return None;
                }
                let slot = bus
                    .effect_slots
                    .get(slot_idx)
                    .map(crate::project::ProjectEffectSlot::from)
                    .unwrap_or_else(|| {
                        crate::project::ProjectEffectSlot::from(
                            &crate::effects::EffectSlotSnapshot::new_empty(),
                        )
                    });
                Some(crate::project::ProjectKitBusEffect { name: name.to_string(), slot })
            })
            .collect();
        Ok(crate::project::ProjectKitBusChain { effects })
    }

    /// Replaces a rack bus's insert chain with the one a kit carries, as one
    /// recorded bus-effect edit (so it undoes with the rest of the kit load).
    /// The restore mirrors project load: load each effect into its slot, put
    /// the saved parameters back under the live node ids, push defaults, then
    /// re-point host-managed refs (Convolution Reverb IR, Filter Table).
    pub(super) fn restore_kit_bus_chain(
        &mut self,
        bus_id: u64,
        chain: &crate::project::ProjectKitBusChain,
    ) -> Result<(), String> {
        if chain.effects.len() > crate::lisp_host::MAX_CUSTOM_FX {
            return Err(format!(
                "Kit bus chain has {} effects; a bus holds at most {}",
                chain.effects.len(),
                crate::lisp_host::MAX_CUSTOM_FX
            ));
        }
        let bus_idx = self
            .buses
            .iter()
            .position(|bus| bus.id.0 == bus_id)
            .ok_or_else(|| format!("Rack bus {bus_id} does not exist"))?;
        let chain = chain.clone();
        self.apply_recorded_bus_effect_chain_mutation(bus_idx, "Load kit bus effects", |app| {
            let occupied = app.buses[bus_idx]
                .effect_slots
                .iter()
                .enumerate()
                .filter(|(_, slot)| slot.node_id != 0)
                .map(|(slot_idx, _)| slot_idx)
                .collect::<Vec<_>>();
            for slot_idx in occupied.into_iter().rev() {
                app.delete_bus_effect_slot(bus_idx, slot_idx)?;
            }
            for (slot_idx, effect) in chain.effects.into_iter().enumerate() {
                let saved = effect.slot.into_snapshot_with_node_id(0);
                let saved_ir = saved.ir.clone();
                let saved_table = saved.table.clone();
                if let Some(builtin_name) = project_builtin_effect_name_for_load(&effect.name) {
                    app.load_builtin_bus_effect_to_slot_sync(bus_idx, slot_idx, &builtin_name)?;
                } else {
                    app.load_bus_effect_to_slot_sync(bus_idx, slot_idx, &effect.name)?;
                }
                if let Some(bus) = app.buses.get_mut(bus_idx) {
                    if let (Some(slot), Some(desc)) = (
                        bus.effect_slots.get_mut(slot_idx),
                        bus.effect_descriptors.get(slot_idx),
                    ) {
                        restore_saved_bus_effect_slot(slot, saved, desc);
                    }
                }
                app.push_bus_effect_slot_defaults(bus_idx, slot_idx);
                app.restore_conv_reverb_ir_bus(bus_idx, slot_idx, saved_ir.as_deref())?;
                app.restore_filter_table_bus(bus_idx, slot_idx, saved_table.as_deref())?;
            }
            app.save_current_bus_pattern();
            Ok(())
        })
    }

    /// Saves a drum rack to the kit browser. `overwrite` guards an existing
    /// kit of the same name.
    pub fn save_rack_as_kit(
        &mut self,
        group_id: u64,
        name: &str,
        overwrite: bool,
        scene_selection: &[usize],
    ) -> Result<(PathBuf, Vec<String>), String> {
        if name.trim().is_empty() {
            return Err("A kit needs a name".to_string());
        }
        if crate::project::kit_preset_path(name).exists() && !overwrite {
            return Err(format!("Kit '{name}' already exists"));
        }
        let (kit, warnings) =
            self.capture_rack_as_kit(group_id, name, Vec::new(), String::new(), scene_selection)?;
        let path =
            crate::project::save_kit_preset(name, &kit).map_err(|error| error.to_string())?;
        Ok((path, warnings))
    }

    /// Rebuilds a saved kit as a fresh drum rack: the group and its bus, then
    /// one member track per pad loaded from the pad's Sound, then the pad map
    /// and choke groups. A BREAK kit (§7.3) additionally registers the rack's
    /// graph sequencers and fills its clip bank, with every existing project
    /// scene left pointing at `None` so the rack is silent until a clip is
    /// launched. Returns the new group id along with a message per pad that
    /// failed to load — a kit missing one sample still loads the rest — and the
    /// whole load squashes into one undo entry.
    pub fn load_kit_as_rack(&mut self, path: &Path) -> Result<(u64, Vec<String>), String> {
        let kit = crate::project::load_kit_preset(path).map_err(|error| error.to_string())?;
        let fallback_name = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or("Kit");
        self.load_kit_preset_as_rack_recorded(kit, fallback_name)
    }

    /// [`App::load_kit_as_rack`] for a kit already parsed into memory (used by
    /// the UI after background DSP precompilation so the `.kit` file is read
    /// once). Squashes into one undo entry and syncs imported expr classes.
    pub fn load_kit_preset_as_rack_recorded(
        &mut self,
        kit: crate::project::ProjectKitPreset,
        fallback_name: &str,
    ) -> Result<(u64, Vec<String>), String> {
        let history_len = self.history.undo_len();
        // As a controlled import: the load's patches must all survive until
        // the squash, whatever the byte budget.
        self.history.hold_budget();
        let result = self
            .load_kit_preset_as_rack(kit, fallback_name)
            .map(|(group_id, failures, _)| (group_id, failures));
        if result.is_ok() {
            crate::app::edit::squash_history_since(self, history_len, "Load kit");
            self.sync_expr_process_classes_after_import();
        }
        self.history.release_budget();
        result
    }

    /// Compile the class of every expr card body that arrived without one
    /// (docs/expr-process-spec.md §2.1): a kit carries node patches whose
    /// hidden `expr#<hash>` classes exist only in the session that saved it,
    /// and the scheduler skips a slot whose class is unknown. Cheap when
    /// every body is already registered.
    pub(super) fn sync_expr_process_classes_after_import(&self) {
        for (source, error) in crate::lisp_host::sync_expr_process_classes(&self.state) {
            eprintln!("[expr] imported body does not compile ({error}): {source}");
        }
    }

    /// [`App::load_kit_as_rack`] for a kit already in hand (one read from a
    /// `.kit` file, or extracted from another project by controlled import,
    /// docs/rig-spec.md §8). Unsquashed: the caller owns the undo entry.
    /// Also returns where each kit-local sequencer id landed (kit id -> the
    /// new instance or rack-script id).
    pub(crate) fn load_kit_preset_as_rack(
        &mut self,
        mut kit: crate::project::ProjectKitPreset,
        fallback_name: &str,
    ) -> Result<(u64, Vec<String>, std::collections::HashMap<u64, u64>), String> {
        let migration_notes = super::break_kits::migrate_kit_sequencers(
            &mut kit,
            crate::lisp_host::declared_kinds_for_module,
        );
        super::break_kits::lift_plain_pad_clip_lanes(&mut kit);
        let kit_name = if kit.metadata.name.trim().is_empty() {
            fallback_name.to_string()
        } else {
            kit.metadata.name.trim().to_string()
        };
        let (group_id, bus) = self.create_drum_rack_recorded(Some(kit_name))?;
        if let Some(group) = self.groups.iter_mut().find(|group| group.id == group_id) {
            group.color = kit.color;
        }
        let mut failures = migration_notes;
        if let Some(chain) = &kit.bus_chain {
            if let Err(error) = self.restore_kit_bus_chain(bus.0, chain) {
                failures.push(format!("bus effects: {error}"));
            }
        }
        let carries_grooves = kit.carries_grooves();
        let kit_groove = kit.carried_groove();
        let kit_pad_notes: Vec<i32> = kit.pads.iter().map(|pad| pad.pad_note).collect();
        // Variant pads ride on their member's kit pad; they land once every
        // plain pad holds its note (a variant never takes a plain pad's).
        let mut pad_variants = Vec::new();
        for pad in kit.pads {
            let pad_name = if pad.name.trim().is_empty() {
                format!("Pad {}", pad.pad_note)
            } else {
                pad.name.trim().to_string()
            };
            let track = match self.add_kit_pad_track(&pad, &pad_name) {
                Ok(track) => track,
                Err(error) => {
                    failures.push(format!("{pad_name}: {error}"));
                    continue;
                }
            };
            if let Err(error) = self.attach_track_to_group(track, group_id, Some(pad.pad_note)) {
                // The track exists but has no pad; drop it rather than leave a
                // loose member of nothing.
                let _ = self.graph_controller().delete_track(track);
                failures.push(format!("{pad_name}: {error}"));
                continue;
            }
            if let Err(error) = self.commit_created_track(track, "Load kit pad") {
                failures.push(format!("{pad_name}: {error}"));
                continue;
            }
            if let Some(choke) = pad.choke_group {
                if let Err(error) =
                    self.set_rack_pad_choke_group_recorded(group_id, pad.pad_note, Some(choke))
                {
                    failures.push(format!("{pad_name}: {error}"));
                }
            }
            if pad.role.is_some() {
                if let Err(error) = self.set_rack_pad_role_recorded(group_id, pad.pad_note, pad.role)
                {
                    failures.push(format!("{pad_name}: {error}"));
                }
            }
            if !pad.variants.is_empty() {
                pad_variants.push((pad.pad_note, pad.variants));
            }
        }
        if !pad_variants.is_empty() {
            if let Err(error) = self.install_kit_pad_variants(group_id, &pad_variants) {
                failures.push(format!("pad variants: {error}"));
            }
        }
        // Break-kit payload (§7.3). Plain-script sequencer ids are re-derived
        // for THIS rack, every instance gets a fresh id (instance-kinds spec
        // §9), and the clip overrides follow that map; the host evaluates each
        // recorded plain source afterwards, because the App cannot run Lisp.
        let id_map = self.register_kit_sequencers(
            group_id,
            &kit.sequencers,
            &kit.instances,
            kit.clips.is_empty(),
            &kit_pad_notes,
            &mut failures,
        );
        if !kit.clips.is_empty() {
            if let Err(error) = self.install_kit_clips(group_id, kit.clips, &id_map, &kit_pad_notes) {
                failures.push(format!("clips: {error}"));
            }
        }
        self.remap_kit_process_owners(group_id, &id_map);
        // The rack's internal cables (§7.5), once every member exists.
        if let Err(error) = self.install_kit_mod_connections(group_id, &kit.mod_connections, &kit_pad_notes) {
            failures.push(format!("modulation cables: {error}"));
        }
        // The kit's groove (kit version 5+): its copy enters the project
        // pool (reusing an identical pool groove) and the new rack plays it.
        if carries_grooves {
            if let Err(error) = self.install_kit_groove(group_id, kit_groove.as_ref()) {
                failures.push(format!("groove: {error}"));
            }
        }
        let ids = id_map.into_iter().map(|(old, rekey)| (old, rekey.id)).collect();
        Ok((group_id, failures, ids))
    }

    /// Add a loaded kit's variant pads to the new rack `group_id`, each on
    /// the member its plain pad (keyed by note) landed on. One recorded pad
    /// map edit. A note or variant id already taken drops that variant
    /// rather than the load, as loading onto an existing rack does.
    fn install_kit_pad_variants(
        &mut self,
        group_id: u64,
        pad_variants: &[(i32, Vec<crate::project::ProjectKitPadVariant>)],
    ) -> Result<(), String> {
        let before = self.rack_pads_state(group_id)?;
        let mut rack = crate::project::ProjectRackConfig {
            pads: before.pads,
            choke_groups: before.choke_groups,
            ..Default::default()
        };
        let pads_before = rack.pads.len();
        for (plain_note, variants) in pad_variants {
            let Some(member) = rack.pad_index_for_note(*plain_note).map(|pad| rack.pads[pad].member)
            else {
                continue;
            };
            for variant in variants {
                if variant.variant == 0
                    || rack.pad_index_for_note(variant.pad_note).is_some()
                    || rack.pad_index_for_variant(member, variant.variant).is_some()
                {
                    continue;
                }
                rack.push_pad(variant.to_pad(member));
            }
        }
        if rack.pads.len() == pads_before {
            return Ok(());
        }
        let after = super::history::RackPadsState {
            pads: rack.pads,
            choke_groups: rack.choke_groups,
        };
        let key = crate::app::history::MergeKey::new(format!("rack-pad-kit-variants:{group_id}"));
        self.apply_rack_pads_edit(group_id, "Load kit pad variants", key, after)
            .map_err(|error| format!("{error:?}"))?;
        crate::app::edit::finish_active_gesture(self);
        Ok(())
    }

    /// A loaded kit's pad chains name the kit file's instance ids as owners
    /// (`TrackProcessSlot::owner_instance`, docs/rig-spec.md §10): re-key
    /// them to the fresh ids `id_map` gave, dropping any it does not name.
    fn remap_kit_process_owners(
        &self,
        group_id: u64,
        id_map: &std::collections::HashMap<u64, super::break_kits::KitSequencerRekey>,
    ) {
        let members = self
            .groups
            .iter()
            .find(|group| group.id == group_id)
            .map(|group| group.members.clone())
            .unwrap_or_default();
        let map: std::collections::HashMap<u64, u64> = id_map.iter().map(|(old, rekey)| (*old, rekey.id)).collect();
        self.state.remap_process_slot_owners(&members, &map);
    }

    /// Build the member track for one kit pad: a track from the pad's Sound,
    /// or a modulator track with the pad's saved settings (§7.5).
    fn add_kit_pad_track(
        &mut self,
        pad: &crate::project::ProjectKitPad,
        pad_name: &str,
    ) -> Result<usize, String> {
        match (&pad.sound, &pad.modulator) {
            (_, Some(slot)) => {
                let track = self.graph_controller().add_modulator_track()?;
                self.tracks[track] = pad_name.to_string();
                if let Some(authored) = self.track_name_user_authored.get_mut(track) {
                    *authored = true;
                }
                self.apply_kit_modulator_settings(track, slot);
                Ok(track)
            }
            (Some(sound), None) => self.add_track_from_sound_preset(sound.clone(), pad_name),
            (None, None) => Err("kit pad carries neither a Sound nor a modulator".to_string()),
        }
    }

    /// Write a kit modulator pad's saved settings onto `track`'s live
    /// instrument slot, through the same per-parameter command the panel
    /// uses, so the values reach the engine and the current scene alike.
    /// The live slot's own parameter count wins over the saved one.
    pub(super) fn apply_kit_modulator_settings(
        &mut self,
        track: usize,
        slot: &crate::project::ProjectEffectSlot,
    ) {
        let live_params = self
            .state
            .pattern
            .instrument_slots
            .get(track)
            .map(|live| live.num_params.load(Ordering::Relaxed) as usize)
            .unwrap_or(0);
        for (param_idx, value) in slot.defaults.iter().enumerate().take(live_params) {
            super::command::apply_command(
                self,
                super::command::AppCommand::SetInstrumentParam {
                    track,
                    param_idx,
                    value: *value,
                },
            );
        }
    }

    /// Auditions a kit into an existing drum rack as one atomic authoring edit.
    /// Existing lanes are reused by pad note, so their patterns stay put while
    /// the sounds behind them change; pads absent from the new kit disappear
    /// and new notes receive new, empty member lanes. Undo restores the exact
    /// previous rack topology and every member instrument.
    pub fn load_kit_onto_rack(&mut self, group_id: u64, path: &Path) -> Result<String, String> {
        let kit = crate::project::load_kit_preset(path).map_err(|error| error.to_string())?;
        let fallback_name = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or("Kit");
        self.load_kit_preset_onto_rack(group_id, kit, fallback_name)
    }

    /// [`App::load_kit_onto_rack`] for a kit already parsed into memory (used
    /// by the UI after background DSP precompilation).
    pub fn load_kit_preset_onto_rack(
        &mut self,
        group_id: u64,
        mut kit: crate::project::ProjectKitPreset,
        fallback_name: &str,
    ) -> Result<String, String> {
        let migration_notes = super::break_kits::migrate_kit_sequencers(
            &mut kit,
            crate::lisp_host::declared_kinds_for_module,
        );
        super::break_kits::lift_plain_pad_clip_lanes(&mut kit);
        let kit_name = if kit.metadata.name.trim().is_empty() {
            fallback_name.to_string()
        } else {
            kit.metadata.name.trim().to_string()
        };
        let group = self.groups.iter().find(|group| group.id == group_id)
            .ok_or_else(|| format!("Track group {group_id} does not exist"))?;
        let rack = group.rack.as_ref()
            .ok_or_else(|| format!("Track group {group_id} is not a drum rack"))?;
        let old_ids = group.members.iter().map(|track| {
            self.track_registry.id_at(*track)
                .ok_or_else(|| format!("Drum rack member {} has no stable identity", track + 1))
        }).collect::<Result<Vec<_>, String>>()?;
        let old_by_note = rack.pads.iter().filter_map(|pad| {
            group.members.get(pad.member)
                .and_then(|track| self.track_registry.id_at(*track))
                .map(|id| (pad.pad_note, id))
        }).collect::<std::collections::HashMap<_, _>>();

        let mut seen_notes = std::collections::HashSet::new();
        for pad in &kit.pads {
            if !(crate::sequencer::DRUM_RACK_FIRST_PAD_NOTE..=crate::sequencer::DRUM_RACK_LAST_PAD_NOTE)
                .contains(&pad.pad_note)
            {
                return Err(format!("Kit pad note {} is outside the drum rack range", pad.pad_note));
            }
            if !seen_notes.insert(pad.pad_note) {
                return Err(format!("Kit contains duplicate pad note {}", pad.pad_note));
            }
        }
        let resulting_track_count = self.tracks.len() - old_ids.len() + kit.pads.len();
        if resulting_track_count == 0 {
            return Err("A kit cannot remove the last remaining track".to_string());
        }

        let kit_carries_grooves = kit.carries_grooves();
        let kit_carried_groove = kit.carried_groove();
        // A kit with clips replaces the rack's clip bank below; one without
        // keeps it (and the clips' own grooves with it).
        let kit_installs_clips = !kit.clips.is_empty();
        let history_checkpoint = self.history.clone();
        let history_len = self.history.undo_len();
        let result = (|| {
            // The rack config is replaced wholesale below, which drops the
            // rack's current sequencer entries; their published instances must
            // go with them or they keep firing, unrecorded. (Undo restores the
            // entries with the group structure and the project-open replay
            // republishes them.)
            for sequencer in self.rack_sequencers(group_id) {
                self.state.unpublish_sequencer_by_id(sequencer.sequencer_id);
            }
            // The rack's instances go too, overrides included (recorded, so
            // the audition's one undo entry brings them back).
            self.delete_rack_instances_recorded(group_id)?;
            let mut desired = Vec::with_capacity(kit.pads.len());
            let kit_pad_notes: Vec<i32> = kit.pads.iter().map(|pad| pad.pad_note).collect();
            for pad in kit.pads {
                let pad_name = if pad.name.trim().is_empty() {
                    format!("Pad {}", pad.pad_note)
                } else {
                    pad.name.trim().to_string()
                };
                // An existing lane is reused by note only when it is the same
                // kind of member; a Sound cannot land on a modulator track or
                // the reverse, so those pads get a fresh track and the old
                // one goes with the pads absent from the kit.
                let reusable = old_by_note.get(&pad.pad_note).copied().filter(|track_id| {
                    self.track_registry.index_of(*track_id).is_some_and(|track| {
                        let is_modulator = self.graph.track_instrument_types.get(track).copied()
                            == Some(InstrumentType::Modulator);
                        is_modulator == pad.is_modulator()
                    })
                });
                let track_id = if let Some(track_id) = reusable {
                    let track = self.track_registry.index_of(track_id)
                        .ok_or_else(|| format!("Kit pad {pad_name} lost its member track"))?;
                    match (&pad.sound, &pad.modulator) {
                        (_, Some(slot)) => {
                            self.tracks[track] = pad_name.clone();
                            self.apply_kit_modulator_settings(track, slot);
                        }
                        (Some(sound), None) => {
                            self.load_sound_preset_onto_track(track, sound.clone(), &pad_name)?;
                        }
                        (None, None) => {
                            return Err(format!("Kit pad {pad_name} carries neither a Sound nor a modulator"));
                        }
                    }
                    track_id
                } else {
                    let track = self.add_kit_pad_track(&pad, &pad_name)?;
                    if let Err(error) = self.commit_created_track(track, "Load kit pad") {
                        let rollback = self.graph_controller().delete_track(track);
                        return match rollback {
                            Ok(_) => Err(error),
                            Err(rollback_error) => Err(format!(
                                "{error}; failed to remove the uncommitted kit member: {rollback_error}"
                            )),
                        };
                    }
                    self.track_registry.id_at(track)
                        .ok_or_else(|| format!("Kit pad {pad_name} has no stable identity"))?
                };
                desired.push((pad.pad_note, pad.choke_group, track_id, pad.role, pad.variants.clone()));
            }

            let desired_ids = desired.iter().map(|(_, _, id, _, _)| *id)
                .collect::<std::collections::HashSet<_>>();
            let desired_for_group = desired.clone();
            let kit_name_for_group = kit_name.clone();
            let kit_color = kit.color;
            let kit_groove = kit_carries_grooves.then(|| kit_carried_groove.clone());
            self.apply_recorded_bus_group_structure_mutation("Load kit into drum rack", |app| {
                let group_index = app.groups.iter().position(|group| group.id == group_id)
                    .ok_or_else(|| format!("Track group {group_id} does not exist"))?;
                let bus = BusId(app.groups[group_index].bus_id);
                let mut members = desired_for_group.iter().map(|(_, _, id, _, _)| {
                    app.track_registry.index_of(*id)
                        .ok_or_else(|| "A loaded kit member disappeared".to_string())
                }).collect::<Result<Vec<_>, String>>()?;
                members.sort_unstable();
                members.dedup();
                for track in &members {
                    app.set_track_output_all_scenes_unrecorded(*track, TrackOutput::Bus(bus));
                }
                for old_id in &old_ids {
                    if !desired_ids.contains(old_id) {
                        if let Some(track) = app.track_registry.index_of(*old_id) {
                            app.set_track_output_all_scenes_unrecorded(track, TrackOutput::Mix);
                        }
                    }
                }
                let pads = desired_for_group.iter().map(|(note, _, id, role, _)| {
                    let track = app.track_registry.index_of(*id)
                        .ok_or_else(|| "A loaded kit member disappeared".to_string())?;
                    let member = members.binary_search(&track)
                        .map_err(|_| "A loaded kit member was not assigned to the rack".to_string())?;
                    Ok(crate::project::ProjectRackPad { role: *role, ..crate::project::ProjectRackPad::new(*note, member) })
                }).collect::<Result<Vec<_>, String>>()?;
                let group = &mut app.groups[group_index];
                group.name.clone_from(&kit_name_for_group);
                group.color = kit_color;
                group.members = members;
                // A kit that carries grooves (version 5+) brings its groove
                // and amounts: the copy enters the project pool (an identical
                // pool groove is reused, so re-auditioning a kit does not
                // pile up copies) and the rack plays it; a kit whose rack
                // played none turns the groove off. An older kit says nothing
                // about grooves and leaves the rack's selection alone. The
                // pool itself is never trimmed here. Pad rows key on pad
                // note, so pads without a row play the shared row.
                //
                // Clip grooves are keyed by the scene bank's clip ids. A kit
                // without clips keeps that bank, so its clips keep their own
                // grooves, unless the kit carries a groove: that one plays on
                // every clip ("Apply to All Clips" semantics). A kit with
                // clips replaces the bank, so the old entries go.
                let (groove, old_clip_grooves) = group
                    .rack
                    .take()
                    .map(|rack| (rack.groove, rack.clip_grooves))
                    .unwrap_or_default();
                let mut rack = crate::project::ProjectRackConfig {
                    sequencers: Vec::new(),
                    pads,
                    choke_groups: desired_for_group.iter().map(|(_, choke, _, _, _)| *choke).collect(),
                    clips: Vec::new(),
                    next_clip_id: 0,
                    groove,
                    clip_grooves: if kit_installs_clips {
                        Vec::new()
                    } else {
                        old_clip_grooves
                    },
                };
                // Variant pads ride on their member's kit pad: land each on
                // that member (one per plain pad above, same order). A note
                // already taken drops the variant rather than the load.
                for (plain_index, (_, _, _, _, variants)) in desired_for_group.iter().enumerate() {
                    let member = rack.pads[plain_index].member;
                    for variant in variants {
                        if variant.variant == 0
                            || rack.pad_index_for_note(variant.pad_note).is_some()
                            || rack.pad_index_for_variant(member, variant.variant).is_some()
                        {
                            continue;
                        }
                        rack.push_pad(variant.to_pad(member));
                    }
                }
                if let Some(kit_groove) = &kit_groove {
                    rack.groove = super::rack_grooves::kit_groove_settings(
                        &mut app.grooves,
                        kit_groove.as_ref(),
                    );
                    rack.clip_grooves.clear();
                }
                app.groups[group_index].rack = Some(rack);
                Ok(())
            })?;

            let mut removed = old_ids.iter().filter(|id| !desired_ids.contains(id))
                .filter_map(|id| self.track_registry.index_of(*id)).collect::<Vec<_>>();
            removed.sort_unstable_by(|a, b| b.cmp(a));
            for track in removed {
                self.delete_track_recorded(track)?;
            }
            if let Some(chain) = &kit.bus_chain {
                let bus_id = self.groups.iter().find(|group| group.id == group_id)
                    .map(|group| group.bus_id)
                    .ok_or_else(|| format!("Track group {group_id} does not exist"))?;
                self.restore_kit_bus_chain(bus_id, chain)?;
            }
            // A kit's processing and its clips are part of the kit, so
            // auditioning a BREAK kit replaces the rack's sequencers and its
            // whole clip bank, in this same undo entry (§7.3 decision). A kit
            // with no clips of its own leaves the bank alone, which is what
            // keeps every pre-feature `.kit` file behaving exactly as before.
            let mut notes = migration_notes.clone();
            let id_map = self.register_kit_sequencers(
                group_id,
                &kit.sequencers,
                &kit.instances,
                kit.clips.is_empty(),
                &kit_pad_notes,
                &mut notes,
            );
            if !kit.clips.is_empty() {
                if let Err(error) = self.install_kit_clips(group_id, kit.clips, &id_map, &kit_pad_notes) {
                    notes.push(format!("clips: {error}"));
                }
            }
            self.remap_kit_process_owners(group_id, &id_map);
            if let Err(error) = self.install_kit_mod_connections(group_id, &kit.mod_connections, &kit_pad_notes) {
                notes.push(format!("modulation cables: {error}"));
            }
            crate::app::edit::squash_history_since(self, history_len, "Audition kit on drum rack");
            if notes.is_empty() {
                Ok(kit_name.clone())
            } else {
                Ok(format!("{kit_name} ({})", notes.join("; ")))
            }
        })();
        match result {
            Ok(name) => {
                self.sync_expr_process_classes_after_import();
                Ok(name)
            }
            Err(error) => match crate::app::edit::rollback_history_to(self, history_checkpoint) {
                Ok(()) => Err(error),
                Err(rollback_error) => Err(format!(
                    "Kit audition failed ({error}); restoring the rack also failed ({rollback_error:?})"
                )),
            },
        }
    }

    /// Replaces a selected drum rack with one Sound while preserving the
    /// rack's first lane as the resulting track. This is the rack equivalent
    /// of swapping a track instrument: the lane's patterns remain, nested
    /// parent-group membership is transferred, and one undo restores the rack.
    pub fn replace_rack_with_sound(&mut self, group_id: u64, path: &Path) -> Result<usize, String> {
        let sound = crate::project::load_sound_preset(path).map_err(|error| error.to_string())?;
        let fallback_name = path.file_stem().and_then(|stem| stem.to_str()).unwrap_or("Sound");
        let group = self.groups.iter().find(|group| group.id == group_id)
            .ok_or_else(|| format!("Track group {group_id} does not exist"))?;
        if !group.is_rack() {
            return Err(format!("Track group {group_id} is not a drum rack"));
        }
        let member_ids = group.members.iter().map(|track| {
            self.track_registry.id_at(*track)
                .ok_or_else(|| format!("Drum rack member {} has no stable identity", track + 1))
        }).collect::<Result<Vec<_>, String>>()?;
        let parent_id = crate::project::rack_parent(&self.groups, group_id)
            .map(|parent| self.groups[parent].id);

        let history_checkpoint = self.history.clone();
        let history_len = self.history.undo_len();
        let result = (|| {
            let replacement_id = if let Some(id) = member_ids.first().copied() {
                let track = self.track_registry.index_of(id)
                    .ok_or_else(|| "The rack's first member disappeared".to_string())?;
                self.load_sound_preset_onto_track(track, sound, fallback_name)?;
                id
            } else {
                let track = self.add_track_from_sound_preset(sound, fallback_name)?;
                if let Err(error) = self.commit_created_track(track, "Create Sound track") {
                    let rollback = self.graph_controller().delete_track(track);
                    return match rollback {
                        Ok(_) => Err(error),
                        Err(rollback_error) => Err(format!(
                            "{error}; failed to remove the uncommitted Sound track: {rollback_error}"
                        )),
                    };
                }
                self.track_registry.id_at(track)
                    .ok_or_else(|| "The replacement Sound track has no stable identity".to_string())?
            };

            self.apply_recorded_bus_group_structure_mutation("Replace drum rack with Sound", |app| {
                let replacement = app.track_registry.index_of(replacement_id)
                    .ok_or_else(|| "The replacement Sound track disappeared".to_string())?;
                let rack_index = app.groups.iter().position(|group| group.id == group_id)
                    .ok_or_else(|| format!("Track group {group_id} does not exist"))?;
                if let Some(position) = app.groups[rack_index].members.iter()
                    .position(|track| *track == replacement)
                {
                    app.groups[rack_index].members.remove(position);
                    app.groups[rack_index].rack.as_mut()
                        .expect("validated rack")
                        .remap_after_member_removed(position);
                }
                if let Some(parent_id) = parent_id {
                    let parent = app.groups.iter().position(|group| group.id == parent_id)
                        .ok_or_else(|| "The rack's parent group disappeared".to_string())?;
                    app.groups[parent].rack_members.retain(|id| *id != group_id);
                    let bus = BusId(app.groups[parent].bus_id);
                    let position = app.groups[parent].members.partition_point(|track| *track < replacement);
                    app.groups[parent].members.insert(position, replacement);
                    app.set_track_output_all_scenes_unrecorded(replacement, TrackOutput::Bus(bus));
                } else {
                    app.set_track_output_all_scenes_unrecorded(replacement, TrackOutput::Mix);
                }
                Ok(())
            })?;

            let mut removed = member_ids.iter().skip(1)
                .filter_map(|id| self.track_registry.index_of(*id)).collect::<Vec<_>>();
            removed.sort_unstable_by(|a, b| b.cmp(a));
            for track in removed {
                self.delete_track_recorded(track)?;
            }
            // The rack's instances die with it (instance-kinds spec §5).
            self.delete_rack_instances_recorded(group_id)?;
            self.delete_group_recorded(group_id)?;
            crate::app::edit::squash_history_since(self, history_len, "Audition Sound on drum rack");
            self.track_registry.index_of(replacement_id)
                .ok_or_else(|| "The replacement Sound track disappeared".to_string())
        })();
        match result {
            Ok(track) => Ok(track),
            Err(error) => match crate::app::edit::rollback_history_to(self, history_checkpoint) {
                Ok(()) => Err(error),
                Err(rollback_error) => Err(format!(
                    "Sound audition failed ({error}); restoring the rack also failed ({rollback_error:?})"
                )),
            },
        }
    }

    pub fn load_rack_preset_onto_track(&mut self, track: usize, name: &str) -> Result<(), String> {
        if self.graph.track_instrument_types.get(track) != Some(&InstrumentType::Rack) {
            return Err("Rack presets can only be loaded onto an instrument rack".to_string());
        }
        let preset = crate::project::load_rack_preset(name).map_err(|error| error.to_string())?;
        let track_id = self.track_registry.id_at(track)
            .ok_or_else(|| format!("Track {} has no stable identity", track + 1))?;
        let preset_name = name.to_string();
        self.apply_recorded_instrument_binding_mutation(track, "Load rack preset", |app| {
            app.load_container_preset_onto_track(track, preset, &preset_name)?;
            app.set_track_sound_state(track, None, Some(preset_name), false);
            app.device_registry.clear_rack_track(track_id);
            Ok(())
        })
    }

    pub fn promote_preset_to_sound(
        &mut self,
        track: usize,
        preset_name: &str,
    ) -> Result<PathBuf, String> {
        let mut sound = match self.graph.track_instrument_types.get(track).copied() {
            Some(InstrumentType::Rack) => {
                crate::project::load_rack_preset(preset_name).map_err(|error| error.to_string())?
            }
            Some(InstrumentType::Custom) => {
                let engine_id = self
                    .graph
                    .track_engine_ids
                    .get(track)
                    .and_then(|id| *id)
                    .ok_or_else(|| "Current custom instrument engine is unavailable".to_string())?;
                let instrument_name = self
                    .editor
                    .engine_registry
                    .get(engine_id)
                    .map(|engine| engine.name.clone())
                    .ok_or_else(|| "Current custom instrument is unavailable".to_string())?;
                let preset = crate::lisp_host::load_instrument_presets_shared(&instrument_name)
                    .map_err(|error| error.to_string())?
                    .iter()
                    .find(|preset| preset.name == preset_name)
                    .cloned()
                    .ok_or_else(|| format!("Preset '{preset_name}' not found"))?;
                let descriptor = self
                    .graph
                    .instrument_descriptors
                    .get(track)
                    .cloned()
                    .ok_or_else(|| "Instrument descriptor unavailable".to_string())?;
                let mut sound = self.capture_track_as_container_preset(
                    track,
                    preset_name,
                    Vec::new(),
                    String::new(),
                )?;
                let slot = sound
                    .rack
                    .slots
                    .first_mut()
                    .ok_or_else(|| "Captured instrument preset has no rack slot".to_string())?;
                apply_instrument_preset_to_container_slot(
                    &mut slot.instrument_slot,
                    &mut slot.instrument_base_note_offset,
                    &descriptor,
                    &preset,
                );
                // Track insert FX are not part of an ordinary instrument preset.
                // Only container presets (racks) carry their saved slot chains.
                for effect in &mut slot.effect_slots {
                    *effect = crate::project::ProjectEffectSlot::default();
                }
                slot.custom_effects.fill(None);
                slot.track_sound_state.loaded_preset = Some(preset.name.clone());
                slot.track_sound_state.dirty = false;
                sound
            }
            Some(InstrumentType::Sampler) => {
                return Err("Sampler tracks do not have instrument presets".to_string())
            }
            _ => return Err("Current track cannot promote presets to Sounds".to_string()),
        };
        sound.metadata.name = preset_name.to_string();
        crate::project::save_sound_preset(preset_name, &sound).map_err(|error| error.to_string())
    }

    /// Saves `track` as it stands (instrument, insert chain, voice settings)
    /// as the Sound `name`, replacing a Sound of that name.
    pub fn save_track_as_sound(&mut self, track: usize, name: &str) -> Result<PathBuf, String> {
        if name.trim().is_empty() {
            return Err("A Sound needs a name".to_string());
        }
        let sound =
            self.capture_track_as_container_preset(track, name, Vec::new(), String::new())?;
        crate::project::save_sound_preset(name, &sound).map_err(|error| error.to_string())
    }

    /// Capture current authoring state for an isolated export without saving the
    /// project, assigning a name, or marking the edit history as saved.
    pub fn capture_export_project(&mut self) -> Result<ProjectFile, String> {
        let name = self.current_project_name.clone().unwrap_or_else(|| "Untitled".into());
        self.capture_project(&name)
    }

    pub(crate) fn capture_project(&mut self, project_name: &str) -> Result<ProjectFile, String> {
        self.prepare_project_capture(project_name)?.build()
    }

    /// The main-thread half of [`Self::capture_project`]: settle live state
    /// into the scene pools and take what [`ProjectCapture::build`] reads.
    pub(crate) fn prepare_project_capture(
        &mut self,
        project_name: &str,
    ) -> Result<ProjectCapture, String> {
        let num_tracks = self.tracks.len();
        self.state.save_current_pattern_snapshot(
            num_tracks,
            &self.graph.track_buffer_ids,
            &self.graph.track_sample_rates,
            &self.tracks,
            &self.graph.track_instrument_types,
        );
        self.state
            .reconcile_committed_arrangement_track_lanes()
            .map_err(|error| {
                format!("Could not reconcile arrangement tracks before save: {error}")
            })?;
        self.save_current_bus_pattern();

        let default_bus_snapshot = self.capture_bus_pattern_snapshot();
        self.state
            .ensure_bus_pattern_repository_len(self.state.stored_scene_len(), &default_bus_snapshot);
        let tracks = self.capture_project_tracks()?;
        let custom_effects = self.capture_custom_effects();
        let mut identities = self.device_registry.clone();
        let device_instances = self.capture_project_device_instances(&tracks, &custom_effects, &mut identities)?;
        self.device_registry = identities;
        self.state.prune_unreferenced_sounds();
        let scenes = self.state.capture_project_scenes();
        Ok(ProjectCapture {
            project_name: project_name.to_string(),
            num_tracks,
            current_pattern: self.state.current_scene_index(),
            current_track: self.ui.cursor_track.min(num_tracks.saturating_sub(1)),
            default_bus_snapshot,
            scenes,
            tracks,
            custom_effects,
            device_instances,
            sample_paths: SampleSourcePaths {
                blank_buffers: self.blank_sample_buffers.clone(),
                by_buffer: self.sample_buffer_path_registry.clone(),
                by_name: self.sample_path_registry.clone(),
            },
            // Live groups never carry clips: `build` writes them from the bank.
            groups: self.groups.clone(),
            arrangement: self
                .state
                .committed_arrangement()
                .unwrap_or_else(|| self.empty_arrangement()),
            bpm: self.state.transport.bpm.load(Ordering::Relaxed),
            master_volume: f32::from_bits(
                self.state.transport.master_volume.load(Ordering::Relaxed),
            ),
            reverb: ProjectReverbState {
                size: self.ui.reverb_size,
                brightness: self.ui.reverb_brightness,
                replace: self.ui.reverb_replace,
            },
            buses: self
                .buses
                .iter()
                .cloned()
                .map(ProjectBusChannel::from)
                .collect(),
            scratch: ProjectScratchState {
                buffer: self.editor.scratch_buffer.clone(),
                evaluated_buffer: Some(self.state.scratch_source()),
                cursor_row: self.editor.scratch_cursor.0,
                cursor_col: self.editor.scratch_cursor.1,
            },
            macros: self
                .macro_engine
                .macros()
                .iter()
                .map(ProjectMacro::from)
                .collect(),
            next_macro_id: self.macro_engine.next_id(),
            record_armed: if self.graph.record_armed.iter().any(|armed| *armed) {
                self.graph.record_armed.clone()
            } else {
                Vec::new()
            },
            instances: self.instances.clone(),
            grooves: self.grooves.clone(),
            views: self.editor.views_state.clone(),
            // Scene-independent per-track process slot rosters (eseq-53y7).
            track_lane_rosters: {
                let rosters = (0..self.tracks.len())
                    .map(|track| self.state.track_lane_roster(track).unwrap_or_default())
                    .collect::<Vec<_>>();
                if rosters.iter().all(|roster| roster.is_empty()) {
                    Vec::new()
                } else {
                    rosters
                }
            },
            track_order: self.saved_track_order(),
            audio_inputs: self.saved_audio_inputs(),
            audio_clips: self.saved_audio_clips(),
        })
    }
}

impl ProjectCapture {
    /// Flatten the capture into a [`ProjectFile`]. Needs no `App`, so a save
    /// runs it off the main thread.
    pub(crate) fn build(self) -> Result<ProjectFile, String> {
        let num_tracks = self.num_tracks;
        let current_pattern = self.current_pattern;
        let current_track = self.current_track;
        let scenes_for_takes = &self.scenes;
        let bank = scenes_for_takes.snapshots();
        let patterns = bank
            .iter()
            .enumerate()
            .map(|(pattern_idx, snapshot)| {
                let mut sample_paths = Vec::with_capacity(num_tracks);
                let mut sample_names = Vec::with_capacity(num_tracks);
                for track_idx in 0..num_tracks {
                    let (sample_path, sample_name) =
                        self.sample_paths.sampler_source(snapshot, track_idx)?;
                    sample_names.push(sample_name);
                    sample_paths.push(sample_path);
                }
                let mut pattern = ProjectPattern::from_snapshot(
                    snapshot,
                    sample_paths,
                    sample_names,
                    scenes_for_takes
                        .scenes
                        .get(pattern_idx)
                        .map(|scene| scene.bus_patterns.as_slice())
                        .unwrap_or(&self.default_bus_snapshot)
                        .iter()
                        .map(project_bus_pattern_snapshot_from_ui)
                        .collect(),
                );
                self.sample_paths.fill_rack_slot_paths(snapshot, &mut pattern);
                Ok(pattern)
            })
            .collect::<Result<Vec<_>, String>>()?;

        let scene_banks = scenes_for_takes
            .banks
            .iter()
            .map(|bank| crate::project::ProjectSceneBank {
                id: bank.id.0,
                name: bank.name.clone(),
                len: bank.len,
            })
            .collect();
        let scene_cell_presence: Vec<Vec<bool>> = scenes_for_takes
            .scenes
            .iter()
            .map(|scene| {
                (0..num_tracks)
                    .map(|track| scene.cells.get(track).copied().flatten().is_some())
                    .collect()
            })
            .collect();
        // Skip the field entirely when every cell is present, keeping files
        // byte-identical to the pre-takes format.
        let scene_cell_presence = if scene_cell_presence
            .iter()
            .all(|mask| mask.iter().all(|present| *present))
        {
            Vec::new()
        } else {
            scene_cell_presence
        };
        let mut pattern_clip_meta = Vec::new();
        for track in 0..num_tracks {
            let resolved_slots = scenes_for_takes.resolved_pattern_slots(track);
            let Some(pool) = scenes_for_takes.track_pools.get(track) else {
                continue;
            };
            for (scene_idx, scene) in scenes_for_takes.scenes.iter().enumerate() {
                let Some(pid) = scene.cells.get(track).copied().flatten() else {
                    continue;
                };
                let slot = resolved_slots.get(&pid).copied().flatten();
                let name = pool.name(pid);
                if slot != Some(scene_idx) || !name.is_empty() {
                    pattern_clip_meta.push(crate::project::ProjectPatternClipMeta {
                        track,
                        scene: scene_idx,
                        slot,
                        name: name.to_string(),
                    });
                }
            }
        }
        let mut take_pools = Vec::new();
        for (track, takes) in scenes_for_takes.take_pools.iter().enumerate() {
            let mut file_takes = Vec::new();
            for take in &takes.takes {
                let mut chunks = Vec::with_capacity(take.chunks.len());
                for chunk_id in &take.chunks {
                    let data = scenes_for_takes
                        .track_pools
                        .get(track)
                        .and_then(|pool| pool.get(*chunk_id))
                        .ok_or_else(|| {
                            format!(
                                "Track {} take '{}' references chunk pattern {} which is \
                                 not in the track's pattern pool",
                                track + 1,
                                take.name,
                                chunk_id.0
                            )
                        })?;
                    chunks.push(self.compact_pattern(vec![(track, data)], num_tracks)?);
                }
                file_takes.push(crate::project::ProjectTake {
                    id: take.id.0,
                    name: take.name.clone(),
                    total_len_steps: take.total_len_steps,
                    chunks,
                });
            }
            take_pools.push(crate::project::ProjectTrackTakePool {
                takes: file_takes,
                next_take_id: takes.next_take_id,
            });
        }
        // Skip the field when no track holds any take.
        let take_pools = if take_pools.iter().all(|pool| pool.takes.is_empty()) {
            Vec::new()
        } else {
            take_pools
        };

        // The patterns no scene plays, which the scene bank does not carry.
        let loose = scenes_for_takes.loose_patterns(&self.arrangement, num_tracks);
        let mut loose_patterns = Vec::new();
        for (track, ids) in loose.iter().enumerate() {
            let slots = scenes_for_takes.resolved_pattern_slots(track);
            for (index, id) in ids.iter().enumerate() {
                let pool = &scenes_for_takes.track_pools[track];
                let (Some(data), Some(sound)) = (pool.get(*id), pool.refs(*id)) else {
                    return Err(format!("Track {} pattern {} has no content", track + 1, id.0));
                };
                loose_patterns.push(crate::project::ProjectLoosePattern {
                    track,
                    id: crate::sequencer::loose_pattern_file_id(scenes_for_takes.scenes.len(), index),
                    slot: slots.get(id).copied().flatten(),
                    name: pool.name(*id).to_string(),
                    sound: crate::project::ProjectSoundRefs {
                        patch: sound.patch.0,
                        mix: sound.mix.0,
                    },
                    data: self.compact_pattern(vec![(track, data)], num_tracks)?,
                });
            }
        }

        // Sound ref structure (takes spec 18.1 step 5): per track, which
        // entity each scene cell, cell pattern, and take references. Entity
        // ids are the live per-track PatchId/MixId values — unique within
        // the track, meaningful only within this file. Content stays in the
        // dense bank / take chunks, except entities referenced ONLY by bare
        // cells (no pattern to carry them), which serialize as
        // `orphan_sounds` carriers. Unreferenced entities are pruned simply
        // by never being named here (§17.4 prune-on-save).
        let mut track_sounds: Vec<crate::project::ProjectTrackSounds> =
            Vec::with_capacity(num_tracks);
        for track in 0..num_tracks {
            let pool = scenes_for_takes.track_pools.get(track);
            let to_refs = |refs: crate::sequencer::SoundRefs| crate::project::ProjectSoundRefs {
                patch: refs.patch.0,
                mix: refs.mix.0,
            };
            let cells: Vec<crate::project::ProjectSoundRefs> = scenes_for_takes
                .scenes
                .iter()
                .map(|scene| {
                    scene
                        .cell_sounds
                        .get(track)
                        .copied()
                        .map(to_refs)
                        .unwrap_or(crate::project::ProjectSoundRefs {
                            patch: u64::MAX,
                            mix: u64::MAX,
                        })
                })
                .collect();
            let patterns: Vec<Option<crate::project::ProjectSoundRefs>> = scenes_for_takes
                .scenes
                .iter()
                .map(|scene| {
                    scene
                        .cells
                        .get(track)
                        .copied()
                        .flatten()
                        .and_then(|id| pool.and_then(|pool| pool.refs(id)))
                        .map(to_refs)
                })
                .collect();
            let takes: Vec<crate::project::ProjectSoundRefs> = scenes_for_takes
                .take_pools
                .get(track)
                .map(|takes| takes.takes.iter().map(|take| to_refs(take.sound)).collect())
                .unwrap_or_default();
            // Which entity ids the file already carries content for: cell
            // patterns ride the dense bank, take chunks their take entry.
            let mut carried_patches: std::collections::HashSet<u64> =
                std::collections::HashSet::new();
            let mut carried_mixes: std::collections::HashSet<u64> =
                std::collections::HashSet::new();
            let loose_refs = loose_patterns
                .iter()
                .filter(|pattern| pattern.track == track)
                .map(|pattern| &pattern.sound);
            for refs in patterns.iter().flatten().chain(loose_refs) {
                carried_patches.insert(refs.patch);
                carried_mixes.insert(refs.mix);
            }
            for refs in &takes {
                carried_patches.insert(refs.patch);
                carried_mixes.insert(refs.mix);
            }
            // The track sound (track-sound spec §2.1) serializes its refs
            // like a cell does; content rides a carrier below when nothing
            // else carries the pair.
            let track_refs = scenes_for_takes
                .track_sound_refs(track)
                .map(to_refs);
            // Any cell (or the track sound) naming an uncarried entity gets
            // a content carrier for its pair (one per distinct pair — bare
            // cells left behind by a pattern delete can share). A pair whose
            // carried half is duplicated into the carrier is harmless: the
            // loader seeds only ids that content-carrying referents didn't
            // already claim.
            let mut orphan_sounds = Vec::new();
            let mut emitted: std::collections::HashSet<(u64, u64)> =
                std::collections::HashSet::new();
            for refs in cells.iter().chain(track_refs.iter()) {
                if refs.patch == u64::MAX || refs.mix == u64::MAX {
                    continue;
                }
                if carried_patches.contains(&refs.patch) && carried_mixes.contains(&refs.mix) {
                    continue;
                }
                if !emitted.insert((refs.patch, refs.mix)) {
                    continue;
                }
                let data = pool.and_then(|pool| {
                    pool.compose_bare_sound(crate::sequencer::SoundRefs {
                        patch: crate::sequencer::PatchId(refs.patch),
                        mix: crate::sequencer::MixId(refs.mix),
                    })
                });
                let data = data.ok_or_else(|| format!(
                    "Track {} sound references patch {} and mix {} that cannot be resolved",
                    track + 1, refs.patch, refs.mix,
                ))?;
                orphan_sounds.push(crate::project::ProjectOrphanSound {
                    patch: refs.patch,
                    mix: refs.mix,
                    data: self.compact_pattern(vec![(track, data)], num_tracks)?,
                });
            }
            // §17.11 display metadata for every entity this file names —
            // pruned entities are never named, so their meta drops with them.
            let mut named_patches: std::collections::HashSet<u64> = carried_patches;
            let mut named_mixes: std::collections::HashSet<u64> = carried_mixes;
            for refs in cells.iter().chain(track_refs.iter()) {
                if refs.patch != u64::MAX {
                    named_patches.insert(refs.patch);
                }
                if refs.mix != u64::MAX {
                    named_mixes.insert(refs.mix);
                }
            }
            let meta_entry = |id: u64, meta: Option<&crate::sequencer::SoundEntityMeta>| {
                meta.map(|meta| crate::project::ProjectSoundEntityMeta {
                    id,
                    name: meta.name.clone(),
                    color: meta.color.map(i32::from).unwrap_or(-1),
                })
            };
            let mut patch_meta: Vec<crate::project::ProjectSoundEntityMeta> = named_patches
                .iter()
                .filter_map(|id| {
                    meta_entry(
                        *id,
                        pool.and_then(|pool| {
                            pool.sounds.patch_meta.get(&crate::sequencer::PatchId(*id))
                        }),
                    )
                })
                .collect();
            patch_meta.sort_by_key(|meta| meta.id);
            let mut mix_meta: Vec<crate::project::ProjectSoundEntityMeta> = named_mixes
                .iter()
                .filter_map(|id| {
                    meta_entry(
                        *id,
                        pool.and_then(|pool| {
                            pool.sounds.mix_meta.get(&crate::sequencer::MixId(*id))
                        }),
                    )
                })
                .collect();
            mix_meta.sort_by_key(|meta| meta.id);
            track_sounds.push(crate::project::ProjectTrackSounds {
                cells,
                patterns,
                takes,
                track: track_refs,
                orphan_sounds,
                patch_meta,
                mix_meta,
            });
        }

        // Rack clips (rack-clips spec 3). The bank lives in `ProjectScenes`;
        // it serializes onto each rack's config, and the per-scene pointers
        // onto the file.
        let (mut rack_clip_banks, scene_rack_clips) =
            self.capture_rack_clips(scenes_for_takes, num_tracks)?;
        // Scene-owned swap state (docs/rig-spec.md 3.2), outer index scene.
        let scene_slot_enable = scenes_for_takes.slot_enable_to_wire(num_tracks);
        // Kits on/off per scene (docs/rig-spec.md 6), outer index scene.
        let scene_parked_kits = scenes_for_takes.parked_kits_to_wire();
        // Project-owned sequencers on/off per scene (docs/rig-spec.md 10).
        let scene_parked_instances = scenes_for_takes.parked_to_wire(crate::sequencer::ParkedSet::Instances);
        // The arrangement always exists (empty-arrangement spec 7): every
        // save writes one, the empty arrangement included. Serialization maps
        // live pattern-pool ids into the deterministic ids the loader rebuilds
        // from scene cells and the loose patterns; a clip referencing any other fails
        // the save naming the clip and its track instead of silently dropping
        // the reference (docs/arrangement-lane-model-spec.md 10).
        let arrangement = crate::sequencer::arrangement_for_serialization(
            &self.arrangement,
            scenes_for_takes,
            &loose,
        )?;
        let mut groups = self.groups;
        for group in &mut groups {
            let Some(rack) = group.rack.as_mut() else {
                continue;
            };
            if let Some((_, clips, next_clip_id)) =
                rack_clip_banks.iter_mut().find(|(gid, _, _)| *gid == group.id)
            {
                rack.clips = std::mem::take(clips);
                rack.next_clip_id = *next_clip_id;
            }
        }

        Ok(ProjectFile {
            version: project_file_version(),
            name: self.project_name,
            bpm: self.bpm,
            master_volume: self.master_volume,
            current_pattern,
            current_track: Some(current_track),
            reverb: self.reverb,
            buses: self.buses,
            tracks: self.tracks,
            custom_effects: self.custom_effects,
            device_instances: self.device_instances,
            scratch: self.scratch,
            patterns,
            groups,
            scene_banks,
            arrangement: Some(arrangement),
            macros: self.macros,
            next_macro_id: self.next_macro_id,
            // Vestigial since docs/unified-transport-spec.md 7: kept on the
            // wire for parse tolerance, never read back.
            use_arrangement: true,
            record_armed: self.record_armed,
            scene_cell_presence,
            scene_rack_clips,
            scene_slot_enable,
            scene_parked_kits,
            scene_parked_instances,
            instances: self.instances,
            grooves: self.grooves,
            views: self.views,
            take_pools,
            track_sounds,
            track_lane_rosters: self.track_lane_rosters,
            track_order: self.track_order,
            audio_inputs: self.audio_inputs,
            audio_clips: self.audio_clips,
            pattern_clip_meta,
            loose_patterns,
        })
    }

    /// A carrier pattern holding only `lanes` (track, data): lane `i` is
    /// track `lanes[i].0`, recorded in `lane_tracks` so the loader can widen
    /// it back ([`ProjectPattern::expand_compact`]). With no lanes it is the
    /// full-width default, since an empty `lane_tracks` means full width.
    fn compact_pattern(
        &self,
        lanes: Vec<(usize, crate::sequencer::TrackPatternData)>,
        num_tracks: usize,
    ) -> Result<ProjectPattern, String> {
        if lanes.is_empty() {
            return Ok(ProjectPattern::default_width(num_tracks));
        }
        let mut snapshot = PatternSnapshot::new_default(lanes.len(), &[]);
        let mut lane_tracks = Vec::with_capacity(lanes.len());
        for (lane, (track, data)) in lanes.into_iter().enumerate() {
            snapshot.set_track_pattern_data(lane, data);
            lane_tracks.push(track);
        }
        let (sample_paths, sample_names) = (0..lane_tracks.len())
            .map(|lane| self.sample_paths.sampler_source(&snapshot, lane))
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .unzip();
        let mut pattern =
            ProjectPattern::from_snapshot(&snapshot, sample_paths, sample_names, Vec::new());
        self.sample_paths.fill_rack_slot_paths(&snapshot, &mut pattern);
        pattern.lane_tracks = lane_tracks;
        Ok(pattern)
    }

    /// Serialize every rack's clip bank (rack-clips spec 3). A clip's member
    /// lanes ride in ONE compact `ProjectPattern` (see
    /// [`Self::compact_pattern`]) — the same wire form take chunks use, so
    /// clip content reuses the scene pattern conversion and sample resolution
    /// unchanged. Returns the per-rack banks and the per-scene pointers.
    #[allow(clippy::type_complexity)]
    fn capture_rack_clips(
        &self,
        scenes: &crate::sequencer::ProjectScenes,
        num_tracks: usize,
    ) -> Result<
        (
            Vec<(u64, Vec<crate::project::ProjectRackClip>, u64)>,
            Vec<Vec<(u64, crate::project::RackClipId)>>,
        ),
        String,
    > {
        let mut banks = Vec::new();
        for bank in scenes.rack_banks() {
            let mut clips = Vec::with_capacity(bank.clips.len());
            for clip in &bank.clips {
                let mut lanes = Vec::with_capacity(clip.cells.len());
                let mut members = Vec::with_capacity(clip.cells.len());
                for (position, cell) in clip.cells.iter().enumerate() {
                    let track = bank.members.get(position).copied();
                    let data = cell.zip(track).and_then(|(id, track)| {
                        scenes.track_pools.get(track).and_then(|pool| pool.get(id))
                    });
                    members.push(data.is_some());
                    let (Some(track), Some(data)) = (track, data) else {
                        continue;
                    };
                    if track >= num_tracks {
                        continue;
                    }
                    lanes.push((track, data));
                }
                clips.push(crate::project::ProjectRackClip {
                    id: clip.id,
                    name: clip.name.clone(),
                    color: clip.color,
                    members,
                    pattern: self.compact_pattern(lanes, num_tracks)?,
                    graph_overrides: clip.graph_overrides.clone(),
                    scene_slots: clip.scene_slots.values().clone(),
                    bus_chain: None,
                });
            }
            banks.push((bank.group_id, clips, bank.next_clip_id));
        }
        let pointers: Vec<Vec<(u64, crate::project::RackClipId)>> = scenes
            .scenes
            .iter()
            .map(|scene| scene.rack_clips.clone())
            .collect();
        // Skip the field entirely when no scene points at a clip, keeping
        // pre-feature projects byte-identical.
        let pointers = if pointers.iter().all(|scene| scene.is_empty()) {
            Vec::new()
        } else {
            pointers
        };
        Ok((banks, pointers))
    }
}

impl App {
    fn capture_project_tracks(&self) -> Result<Vec<ProjectTrack>, String> {
        self.tracks
            .iter()
            .enumerate()
            .map(|(track_idx, name)| {
                let id = self
                    .track_registry
                    .id_at(track_idx)
                    .ok_or_else(|| format!("Missing stable id for track {}", track_idx + 1))?;
                let color = self.track_colors.get(track_idx).copied();
                let collapsed = self
                    .track_collapsed
                    .get(track_idx)
                    .copied()
                    .unwrap_or(false);
                if self.graph.track_instrument_types.get(track_idx) == Some(&InstrumentType::Rack)
                {
                    let rack = self
                        .state
                        .pattern
                        .rack_tracks
                        .lock()
                        .unwrap()
                        .get(track_idx)
                        .cloned()
                        .flatten()
                        .ok_or_else(|| {
                            format!("Rack track '{}' has no rack metadata", name)
                        })?;
                    let mut slots = Vec::with_capacity(rack.slots.len());
                    for (slot_idx, slot) in rack.slots.iter().enumerate() {
                        match slot.instrument_type {
                            InstrumentType::Sampler => {
                                let sample_name = slot
                                    .sample_id
                                    .as_ref()
                                    .map(|(_, name, _)| name.clone())
                                    .unwrap_or_default();
                                let path = slot.sample_id.as_ref()
                                    .map(|(id, name, _)| self.capture_sampler_source_path(*id, name))
                                    .transpose()?.flatten();
                                slots.push(crate::project::ProjectRackTrackSlot {
                                    instrument_type: crate::project::ProjectInstrumentType::Sampler,
                                    sample_path: path.map(|path| path.to_string_lossy().to_string()),
                                    sample_name: (!sample_name.is_empty()).then_some(sample_name),
                                    instrument_name: None,
                                });
                            }
                            InstrumentType::Custom => {
                                let engine_id = slot.track_sound_state.engine_id.ok_or_else(|| {
                                    format!(
                                        "Rack track '{}' slot {} has no custom engine binding",
                                        name,
                                        slot_idx + 1
                                    )
                                })?;
                                let instrument_name = self
                                    .editor
                                    .engine_registry
                                    .get(engine_id)
                                    .map(|engine| engine.name.clone())
                                    .ok_or_else(|| {
                                        format!(
                                            "Rack track '{}' slot {} engine {} is missing from registry",
                                            name,
                                            slot_idx + 1,
                                            engine_id
                                        )
                                    })?;
                                let instrument_name =
                                    crate::lisp_host::qualify_instrument_id(&instrument_name)
                                        .map_err(|error| format!(
                                            "Could not qualify instrument for rack track '{}' slot {}: {error}",
                                            name, slot_idx + 1,
                                        ))?;
                                slots.push(crate::project::ProjectRackTrackSlot {
                                    instrument_type: crate::project::ProjectInstrumentType::Custom,
                                    sample_path: None,
                                    sample_name: None,
                                    instrument_name: Some(instrument_name),
                                });
                            }
                            InstrumentType::Empty | InstrumentType::Audio | InstrumentType::Modulator | InstrumentType::Rack => {
                                return Err(format!(
                                    "Rack track '{}' slot {} has unsupported instrument type",
                                    name,
                                    slot_idx + 1
                                ));
                            }
                        }
                    }
                    Ok(ProjectTrack {
                        id,
                        name: Some(name.clone()),
                        name_user_authored: self.track_name_user_authored
                            .get(track_idx)
                            .copied()
                            .unwrap_or(false),
                        color,
                        collapsed,
                        kind: ProjectTrackKind::Rack {
                            routing: crate::project::ProjectRackRouting::Broadcast,
                            slots,
                        },
                    })
                } else if self.is_sampler_track(track_idx) {
                    let path = self.capture_sampler_source_path(
                        self.graph.track_buffer_ids[track_idx], name,
                    )?;
                    Ok(ProjectTrack {
                        id,
                        name: Some(name.clone()),
                        name_user_authored: self.track_name_user_authored
                            .get(track_idx)
                            .copied()
                            .unwrap_or(false),
                        color,
                        collapsed,
                        kind: ProjectTrackKind::Sampler {
                            sample_path: path.map(|path| path.to_string_lossy().to_string()),
                        },
                    })
                } else if matches!(self.graph.track_instrument_types.get(track_idx),
                    Some(InstrumentType::Empty | InstrumentType::Modulator | InstrumentType::Audio))
                {
                    Ok(ProjectTrack {
                        id,
                        name: Some(name.clone()),
                        name_user_authored: self.track_name_user_authored
                            .get(track_idx)
                            .copied()
                            .unwrap_or(false),
                        color,
                        collapsed,
                        kind: match self.graph.track_instrument_types[track_idx] {
                            InstrumentType::Empty => ProjectTrackKind::Empty,
                            InstrumentType::Audio => ProjectTrackKind::Audio,
                            _ => ProjectTrackKind::Modulator,
                        },
                    })
                } else {
                    let instrument_name = self
                        .graph
                        .track_engine_ids
                        .get(track_idx)
                        .and_then(|engine_id| *engine_id)
                        .and_then(|engine_id| self.editor.engine_registry.get(engine_id))
                        .map(|engine| engine.name.clone())
                        .unwrap_or_else(|| name.clone());
                    let instrument_name =
                        crate::lisp_host::qualify_instrument_id(&instrument_name).map_err(|error| {
                            format!("Could not qualify instrument for track '{}': {error}", name)
                        })?;
                    Ok(ProjectTrack {
                        id,
                        name: Some(name.clone()),
                        name_user_authored: self.track_name_user_authored
                            .get(track_idx)
                            .copied()
                            .unwrap_or(false),
                        color,
                        collapsed,
                        kind: ProjectTrackKind::Custom { instrument_name },
                    })
                }
            })
            .collect()
    }

    fn capture_custom_effects(&self) -> Vec<Vec<Option<String>>> {
        self.tracks
            .iter()
            .enumerate()
            .map(|(track_idx, _)| {
                (BUILTIN_SLOT_COUNT..self.graph.effect_descriptors[track_idx].len())
                    .map(|slot_idx| {
                        let slot = &self.state.pattern.effect_chains[track_idx][slot_idx];
                        if slot.node_id.load(Ordering::Relaxed) == 0 {
                            None
                        } else {
                            let name = self.graph.effect_descriptors[track_idx][slot_idx]
                                .name
                                .trim()
                                .to_string();
                            if name.is_empty() {
                                None
                            } else if let Some(project_name) =
                                project_builtin_effect_name_for_save(&name)
                            {
                                Some(project_name)
                            } else {
                                Some(name)
                            }
                        }
                    })
                    .collect()
            })
            .collect()
    }

    fn capture_project_device_instances(
        &self,
        tracks: &[ProjectTrack],
        custom_effects: &[Vec<Option<String>>],
        identities: &mut super::DeviceIdentityRegistry,
    ) -> Result<crate::project::ProjectDeviceInstances, String> {
        let mut result = crate::project::ProjectDeviceInstances::default();
        for (track, project_track) in tracks.iter().enumerate() {
            let sources = custom_effects.get(track).cloned().unwrap_or_default();
            let active_sources = sources.into_iter().take_while(Option::is_some)
                .flatten().collect::<Vec<_>>();
            let ids = identities.audio_effect_chain(
                project_track.id,
                (0..active_sources.len()).map(|offset| BUILTIN_SLOT_COUNT + offset),
            );
            identities.bind_audio_effect_chain(
                project_track.id,
                BUILTIN_SLOT_COUNT,
                &ids,
            )?;
            result.track_effects.push(crate::project::ProjectTrackEffectChain {
                track_id: project_track.id.0,
                instances: ids.into_iter().zip(active_sources).map(|(id, name)| {
                    crate::project::ProjectEffectInstance {
                        id: id.0,
                        source: crate::project::ProjectEffectSource::from_project_name(&name),
                    }
                }).collect(),
            });

            let midi_names = self.state.pattern.track_params.get(track)
                .map(|params| params.midi_fx_chain())
                .unwrap_or_default();
            let midi_ids = identities.midi_effect_chain(project_track.id, midi_names.len());
            identities.bind_midi_effect_chain(project_track.id, &midi_ids)?;
            result.midi_effects.push(crate::project::ProjectMidiEffectChain {
                track_id: project_track.id.0,
                instances: midi_ids.into_iter().zip(midi_names).map(|(id, name)| {
                    crate::project::ProjectMidiEffectInstance { id: id.0, name }
                }).collect(),
            });
        }
        for bus in &self.buses {
            let names = bus.custom_effect_names.iter().take_while(|name| name.is_some())
                .filter_map(|name| name.clone()).collect::<Vec<_>>();
            let ids = (0..names.len()).map(|slot| {
                identities.bus_audio_effect(bus.id, slot)
            }).collect::<Vec<_>>();
            identities.bind_bus_audio_effect_chain(bus.id, &ids)?;
            result.bus_effects.push(crate::project::ProjectBusEffectChain {
                bus_id: bus.id.0,
                instances: ids.into_iter().zip(names).map(|(id, name)| {
                    crate::project::ProjectEffectInstance {
                        id: id.0,
                        source: crate::project::ProjectEffectSource::from_project_name(&name),
                    }
                }).collect(),
            });
        }
        let racks = self.state.pattern.rack_tracks.lock().unwrap().clone();
        for (track, rack) in racks.into_iter().enumerate() {
            let (Some(project_track), Some(rack)) = (tracks.get(track), rack) else { continue };
            for (slot_index, slot) in rack.slots.into_iter().enumerate() {
                let rack_slot_id = identities.rack_slot(project_track.id, slot_index);
                let names = slot.custom_effect_names.into_iter().take_while(Option::is_some)
                    .flatten().collect::<Vec<_>>();
                let ids = (0..names.len()).map(|effect_slot| {
                    identities.rack_audio_effect(rack_slot_id, effect_slot)
                }).collect::<Vec<_>>();
                identities.bind_rack_audio_effect_chain(rack_slot_id, &ids)?;
                result.rack_effects.push(crate::project::ProjectRackEffectChain {
                    track_id: project_track.id.0,
                    slot_index,
                    rack_slot_id: rack_slot_id.0,
                    instances: ids.into_iter().zip(names).map(|(id, name)| {
                        crate::project::ProjectEffectInstance {
                            id: id.0,
                            source: crate::project::ProjectEffectSource::from_project_name(&name),
                        }
                    }).collect(),
                });
            }
        }
        Ok(result)
    }

    fn restore_project_device_instances(
        &mut self,
        instances: &crate::project::ProjectDeviceInstances,
    ) -> Result<(), String> {
        let mut seen = std::collections::HashSet::new();
        let mut observe = |id: u64, label: &str| -> Result<(), String> {
            if id == 0 {
                return Err(format!("{label} has an invalid zero identity"));
            }
            if !seen.insert(id) {
                return Err(format!("project device identity {id} is duplicated"));
            }
            Ok(())
        };
        for chain in &instances.track_effects {
            for instance in &chain.instances { observe(instance.id, "track effect")?; }
        }
        for chain in &instances.midi_effects {
            for instance in &chain.instances { observe(instance.id, "MIDI effect")?; }
        }
        for chain in &instances.bus_effects {
            for instance in &chain.instances { observe(instance.id, "bus effect")?; }
        }
        for chain in &instances.rack_effects {
            observe(chain.rack_slot_id, "rack slot")?;
            for instance in &chain.instances { observe(instance.id, "rack-slot effect")?; }
        }

        let expected_tracks = self.track_registry.ids().iter()
            .map(|id| id.0).collect::<std::collections::HashSet<_>>();
        let track_effect_owners = instances.track_effects.iter()
            .map(|chain| chain.track_id).collect::<std::collections::HashSet<_>>();
        if track_effect_owners.len() != instances.track_effects.len()
            || track_effect_owners != expected_tracks
        {
            return Err("project track-effect records do not cover every track exactly once".to_string());
        }
        let midi_effect_owners = instances.midi_effects.iter()
            .map(|chain| chain.track_id).collect::<std::collections::HashSet<_>>();
        if midi_effect_owners.len() != instances.midi_effects.len()
            || midi_effect_owners != expected_tracks
        {
            return Err("project MIDI-effect records do not cover every track exactly once".to_string());
        }
        let expected_buses = self.buses.iter()
            .map(|bus| bus.id.0).collect::<std::collections::HashSet<_>>();
        let bus_effect_owners = instances.bus_effects.iter()
            .map(|chain| chain.bus_id).collect::<std::collections::HashSet<_>>();
        if bus_effect_owners.len() != instances.bus_effects.len()
            || bus_effect_owners != expected_buses
        {
            return Err("project bus-effect records do not cover every bus exactly once".to_string());
        }
        let racks = self.state.pattern.rack_tracks.lock().unwrap().clone();
        let mut expected_rack_slots = std::collections::HashSet::new();
        for (track, rack) in racks.iter().enumerate() {
            let Some(rack) = rack else { continue };
            let track_id = self.track_registry.id_at(track)
                .ok_or_else(|| format!("rack at track {} has no stable track identity", track + 1))?;
            expected_rack_slots.extend(
                (0..rack.slots.len()).map(|slot_index| (track_id.0, slot_index)),
            );
        }
        let rack_effect_owners = instances.rack_effects.iter()
            .map(|chain| (chain.track_id, chain.slot_index))
            .collect::<std::collections::HashSet<_>>();
        if rack_effect_owners.len() != instances.rack_effects.len()
            || rack_effect_owners != expected_rack_slots
        {
            return Err("project rack-effect records do not cover every rack slot exactly once".to_string());
        }

        // A per-track device record that disagrees with the chain the
        // patterns rebuilt is a stale record (a live lane that was never
        // saved back), not a reason to refuse the whole project: the chain
        // the patterns hold is what the project plays, so those instance ids
        // are dropped (the registry mints fresh ones on demand) and the load
        // goes on. Bus and rack-slot records stay strict below.
        let mut track_effects = Vec::with_capacity(instances.track_effects.len());
        for chain in &instances.track_effects {
            let track_id = crate::sequencer::TrackId(chain.track_id);
            let track = self.track_registry.index_of(track_id)
                .ok_or_else(|| format!("effect chain references missing track {}", chain.track_id))?;
            let live_count = self.state.pattern.effect_chains[track]
                .iter().skip(BUILTIN_SLOT_COUNT)
                .take_while(|slot| slot.node_id.load(Ordering::Relaxed) != 0)
                .count();
            if live_count != chain.instances.len() {
                eprintln!(
                    "Project load: track {} effect-instance record ({}) does not match its chain ({live_count}); dropping the stale record",
                    track + 1,
                    chain.instances.len()
                );
                continue;
            }
            track_effects.push(chain);
        }
        let mut midi_effects = Vec::with_capacity(instances.midi_effects.len());
        for chain in &instances.midi_effects {
            let track_id = crate::sequencer::TrackId(chain.track_id);
            let track = self.track_registry.index_of(track_id)
                .ok_or_else(|| format!("MIDI chain references missing track {}", chain.track_id))?;
            let live_count = self.state.pattern.track_params[track].midi_fx_chain().len();
            if live_count != chain.instances.len() {
                eprintln!(
                    "Project load: track {} MIDI-instance record ({}) does not match its chain ({live_count}); dropping the stale record",
                    track + 1,
                    chain.instances.len()
                );
                continue;
            }
            midi_effects.push(chain);
        }
        for chain in &instances.bus_effects {
            let bus_id = BusId(chain.bus_id);
            let bus = self.buses.iter().position(|bus| bus.id == bus_id)
                .ok_or_else(|| format!("effect chain references missing bus {}", chain.bus_id))?;
            let live_count = self.buses[bus].effect_slots.iter()
                .take_while(|slot| slot.node_id != 0).count();
            if live_count != chain.instances.len() {
                return Err(format!("bus {} effect-instance count does not match the live chain", chain.bus_id));
            }
        }
        for chain in &instances.rack_effects {
            let track_id = crate::sequencer::TrackId(chain.track_id);
            let track = self.track_registry.index_of(track_id)
                .ok_or_else(|| format!("rack chain references missing track {}", chain.track_id))?;
            let rack_slot_id = crate::sequencer::RackSlotId(chain.rack_slot_id);
            let slot = self.state.pattern.rack_tracks.lock().unwrap()
                .get(track).and_then(Option::as_ref)
                .and_then(|rack| rack.slots.get(chain.slot_index)).cloned()
                .ok_or_else(|| format!("rack chain references missing track {} slot {}", track + 1, chain.slot_index + 1))?;
            let live_count = slot.effect_slots.iter().take_while(|slot| slot.node_id != 0).count();
            if live_count != chain.instances.len() {
                return Err(format!("rack-slot effect-instance count does not match the live chain"));
            }
        }

        self.device_registry.clear();
        for chain in track_effects {
            let track_id = crate::sequencer::TrackId(chain.track_id);
            let ids = chain.instances.iter()
                .map(|instance| crate::sequencer::EffectInstanceId(instance.id))
                .collect::<Vec<_>>();
            self.device_registry.bind_audio_effect_chain(track_id, BUILTIN_SLOT_COUNT, &ids)?;
        }
        for chain in midi_effects {
            let track_id = crate::sequencer::TrackId(chain.track_id);
            let ids = chain.instances.iter()
                .map(|instance| crate::sequencer::MidiFxInstanceId(instance.id))
                .collect::<Vec<_>>();
            self.device_registry.bind_midi_effect_chain(track_id, &ids)?;
        }
        for chain in &instances.bus_effects {
            let bus_id = BusId(chain.bus_id);
            let ids = chain.instances.iter()
                .map(|instance| crate::sequencer::EffectInstanceId(instance.id))
                .collect::<Vec<_>>();
            self.device_registry.bind_bus_audio_effect_chain(bus_id, &ids)?;
        }
        for chain in &instances.rack_effects {
            let track_id = crate::sequencer::TrackId(chain.track_id);
            let rack_slot_id = crate::sequencer::RackSlotId(chain.rack_slot_id);
            self.device_registry.bind_rack_slot(track_id, chain.slot_index, rack_slot_id)?;
            let ids = chain.instances.iter()
                .map(|instance| crate::sequencer::EffectInstanceId(instance.id))
                .collect::<Vec<_>>();
            self.device_registry.bind_rack_audio_effect_chain(rack_slot_id, &ids)?;
        }
        Ok(())
    }

    pub fn resolve_sample_path_by_name(&self, sample_name: &str) -> Option<PathBuf> {
        find_sample_by_stem(sample_name)
    }

    /// Resolve a saved Convolution Reverb / ConVerb IR reference to an absolute path:
    /// bundled default, factory impulse catalog ref (`impulse:<rel>`), existing absolute
    /// file path (e.g. dropped from Finder), or sample looked up by stem under `samples/`.
    fn resolve_conv_reverb_ir_path(&self, ir_ref: &str) -> Option<PathBuf> {
        if let Some(p) = crate::effects::converb::ir::resolve_catalog_ir_ref(ir_ref) {
            return Some(p);
        }
        let resolved = crate::app_paths::resolve_sample_ref(Path::new(ir_ref));
        if resolved.is_file() {
            return Some(resolved);
        }
        self.resolve_sample_path_by_name(ir_ref)
    }

    /// Re-apply a saved IR (and synchronous ConVerb IR shape) to a freshly-created
    /// track Convolution Reverb or ConVerb.
    fn restore_conv_reverb_ir_track(
        &mut self,
        track: usize,
        slot_idx: usize,
        ir_ref: Option<&str>,
    ) -> Result<(), String> {
        // Sync ConVerb shape params (Attack / Decay / Size) synchronously on restore
        // even when using the default IR.
        if let (Some(desc), Some(slot)) = (
            self.graph
                .effect_descriptors
                .get(track)
                .and_then(|d| d.get(slot_idx)),
            self.state
                .pattern
                .effect_chains
                .get(track)
                .and_then(|c| c.get(slot_idx)),
        ) {
            let node_id = slot.node_id.load(Ordering::Relaxed) as i32;
            let defaults: Vec<f32> = (0..desc.params.len())
                .map(|i| slot.defaults.get(i))
                .collect();
            self.sync_converb_shape_from_defaults(node_id, desc, &defaults);
        }
        let Some(ir_ref) = ir_ref else { return Ok(()); };
        if ir_ref.is_empty() || ir_ref == crate::effects::conv_reverb::DEFAULT_IR_REF {
            return Ok(());
        }
        let path = self.resolve_conv_reverb_ir_path(ir_ref)
            .ok_or_else(|| format!("Convolution Reverb IR '{ir_ref}' could not be resolved"))?;
        self.set_conv_reverb_ir(track, slot_idx, &path, ir_ref)
            .map_err(|error| format!("track Convolution Reverb IR '{ir_ref}' could not be restored: {error}"))
    }

    fn restore_filter_table_track(
        &mut self,
        track: usize,
        slot_idx: usize,
        table_ref: Option<&str>,
    ) -> Result<(), String> {
        let Some(table_ref) = table_ref else { return Ok(()); };
        // Restore the engine before its table: changing engines replaces the node.
        let (table_ref, engine) = crate::effects::filter_table::split_engine_ref(table_ref);
        if engine != crate::effects::filter_table::TableEngine::default() {
            self.set_track_filter_table_engine(track, slot_idx, engine)
                .map_err(|error| format!("track Filter Table engine could not be restored: {error}"))?;
        }
        let (sample_name, _mode) = crate::effects::filter_table::decode_table_ref(table_ref);
        if table_ref.is_empty() || sample_name == crate::effects::filter_table::DEFAULT_TABLE_REF {
            return Ok(());
        }
        let path = self.resolve_filter_table_source_path(sample_name)
            .ok_or_else(|| format!("Filter Table '{table_ref}' could not be resolved"))?;
        self.set_filter_table_source(track, slot_idx, &path, table_ref)
            .map_err(|error| format!("track Filter Table '{table_ref}' could not be restored: {error}"))
    }

    /// Resolve a decoded Filter Table reference to a file on disk: an asset
    /// stem to a `.fltab` asset, anything else to a sample by name.
    pub fn resolve_filter_table_source_path(&self, sample_name: &str) -> Option<PathBuf> {
        match crate::effects::filter_table_asset::decode_asset_ref(sample_name) {
            Some(stem) => crate::effects::filter_table_asset::resolve_asset_path(stem),
            None => self.resolve_sample_path_by_name(sample_name),
        }
    }

    fn restore_filter_table_bus(
        &mut self,
        bus_idx: usize,
        slot_idx: usize,
        table_ref: Option<&str>,
    ) -> Result<(), String> {
        let Some(table_ref) = table_ref else { return Ok(()); };
        // Restore the engine before its table: changing engines replaces the node.
        let (table_ref, engine) = crate::effects::filter_table::split_engine_ref(table_ref);
        if engine != crate::effects::filter_table::TableEngine::default() {
            self.set_bus_filter_table_engine(bus_idx, slot_idx, engine)
                .map_err(|error| format!("bus Filter Table engine could not be restored: {error}"))?;
        }
        let (sample_name, _mode) = crate::effects::filter_table::decode_table_ref(table_ref);
        if table_ref.is_empty() || sample_name == crate::effects::filter_table::DEFAULT_TABLE_REF {
            return Ok(());
        }
        let path = self.resolve_filter_table_source_path(sample_name)
            .ok_or_else(|| format!("Filter Table '{table_ref}' could not be resolved"))?;
        self.set_filter_table_source_bus(bus_idx, slot_idx, &path, table_ref)
            .map_err(|error| format!("bus Filter Table '{table_ref}' could not be restored: {error}"))
    }

    /// Rack-slot counterpart of `restore_filter_table_track`. A Filter Table
    /// inside a rack slot saves its table reference like any other host, but
    /// nothing used to re-apply it, so the reloaded rack ran the default table
    /// (eseq-zck).
    fn restore_filter_table_rack_slot(
        &mut self,
        track: usize,
        rack_slot: usize,
        effect_slot: usize,
        table_ref: Option<&str>,
    ) -> Result<(), String> {
        let Some(table_ref) = table_ref else { return Ok(()); };
        // Restore the engine before its table: changing engines replaces the node.
        let (table_ref, engine) = crate::effects::filter_table::split_engine_ref(table_ref);
        if engine != crate::effects::filter_table::TableEngine::default() {
            self.set_rack_filter_table_engine(track, rack_slot, effect_slot, engine)
                .map_err(|error| format!("rack Filter Table engine could not be restored: {error}"))?;
        }
        let (sample_name, _mode) = crate::effects::filter_table::decode_table_ref(table_ref);
        if table_ref.is_empty() || sample_name == crate::effects::filter_table::DEFAULT_TABLE_REF {
            return Ok(());
        }
        let path = self.resolve_filter_table_source_path(sample_name)
            .ok_or_else(|| format!("Filter Table '{table_ref}' could not be resolved"))?;
        self.set_filter_table_source_rack_slot(track, rack_slot, effect_slot, &path, table_ref)
            .map_err(|error| format!("rack Filter Table '{table_ref}' could not be restored: {error}"))
    }

    /// Rack-slot counterpart of `restore_conv_reverb_ir_track`.
    fn restore_conv_reverb_ir_rack_slot_ref(
        &mut self,
        track: usize,
        rack_slot: usize,
        effect_slot: usize,
        ir_ref: Option<&str>,
    ) -> Result<(), String> {
        if let Ok(rack) = self.rack_slot_effect_snapshot(track, rack_slot) {
            if let (Some(desc), Some(slot)) = (
                rack.effect_descriptors.get(effect_slot),
                rack.effect_slots.get(effect_slot),
            ) {
                self.sync_converb_shape_from_defaults(slot.node_id as i32, desc, &slot.defaults);
            }
        }
        let Some(ir_ref) = ir_ref else { return Ok(()); };
        if ir_ref.is_empty() || ir_ref == crate::effects::conv_reverb::DEFAULT_IR_REF {
            return Ok(());
        }
        let path = self.resolve_conv_reverb_ir_path(ir_ref)
            .ok_or_else(|| format!("Convolution Reverb IR '{ir_ref}' could not be resolved"))?;
        self.set_conv_reverb_ir_rack_slot(track, rack_slot, effect_slot, &path, ir_ref)
            .map_err(|error| format!("rack Convolution Reverb IR '{ir_ref}' could not be restored: {error}"))
    }

    /// Bus counterpart of `restore_conv_reverb_ir_track`.
    fn restore_conv_reverb_ir_bus(
        &mut self,
        bus_idx: usize,
        slot_idx: usize,
        ir_ref: Option<&str>,
    ) -> Result<(), String> {
        if let Some(bus) = self.buses.get(bus_idx) {
            if let (Some(desc), Some(slot)) = (
                bus.effect_descriptors.get(slot_idx),
                bus.effect_slots.get(slot_idx),
            ) {
                self.sync_converb_shape_from_defaults(slot.node_id as i32, desc, &slot.defaults);
            }
        }
        let Some(ir_ref) = ir_ref else { return Ok(()); };
        if ir_ref.is_empty() || ir_ref == crate::effects::conv_reverb::DEFAULT_IR_REF {
            return Ok(());
        }
        let path = self.resolve_conv_reverb_ir_path(ir_ref)
            .ok_or_else(|| format!("Convolution Reverb IR '{ir_ref}' could not be resolved"))?;
        self.set_conv_reverb_ir_bus(bus_idx, slot_idx, &path, ir_ref)
            .map_err(|error| format!("bus Convolution Reverb IR '{ir_ref}' could not be restored: {error}"))
    }

    pub(super) fn advance_project_load_with_mode(
        &mut self,
        block_on_precompile: bool,
    ) -> Result<(), String> {
        let Some(mut pending) = self.editor.pending_project_load.take() else {
            return Ok(());
        };
        pending.tick += 1;

        match pending.phase {
            super::PendingProjectLoadPhase::Precompile(mut job) => {
                if block_on_precompile {
                    job.wait_all()?;
                    eprintln!(
                        "project-load: tick={} phase=Precompile done compiled={} total={}",
                        pending.tick,
                        job.compiled_count(),
                        job.total()
                    );
                    pending.phase = super::PendingProjectLoadPhase::ClearExisting;
                } else {
                    match job.poll_nonblocking() {
                        super::project_precompile::PrecompilePoll::Pending => {
                            pending.phase = super::PendingProjectLoadPhase::Precompile(job);
                        }
                        super::project_precompile::PrecompilePoll::Done => {
                            eprintln!(
                                "project-load: tick={} phase=Precompile done compiled={} total={}",
                                pending.tick,
                                job.compiled_count(),
                                job.total()
                            );
                            pending.phase = super::PendingProjectLoadPhase::ClearExisting;
                        }
                        super::project_precompile::PrecompilePoll::Failed(error) => {
                            return Err(error);
                        }
                    }
                }
            }
            super::PendingProjectLoadPhase::ClearExisting => {
                eprintln!(
                    "project-load: tick={} phase=ClearExisting existing_tracks={}",
                    pending.tick,
                    self.tracks.len()
                );
                self.clear_project_arrangement_state();
                // Import-shared samples belong to the project being replaced.
                self.import_samples.clear();
                {
                    let mut graph = self.graph_controller();
                    graph.clear_all_tracks();
                    graph.clear_all_bus_effect_chains();
                }
                pending.phase = super::PendingProjectLoadPhase::AddTrack(0);
            }
            super::PendingProjectLoadPhase::AddTrack(track_idx) => {
                eprintln!(
                    "project-load: tick={} phase=AddTrack index={} total={}",
                    pending.tick,
                    track_idx,
                    pending.project.tracks.len()
                );
                if track_idx >= pending.project.tracks.len() {
                    self.track_registry = crate::sequencer::TrackRegistry::from_ids(
                        pending.project.tracks.iter().map(|track| track.id),
                    )
                    .map_err(|error| format!("Invalid project track ids: {error:?}"))?;
                    pending.phase = super::PendingProjectLoadPhase::AddEffect {
                        track_idx: 0,
                        offset: 0,
                    };
                } else {
                    let saved_name = pending.project.tracks[track_idx]
                        .name
                        .as_ref()
                        .filter(|name| !name.trim().is_empty())
                        .cloned();
                    let saved_name_user_authored =
                        pending.project.tracks[track_idx].name_user_authored && saved_name.is_some();
                    let saved_color = pending.project.tracks[track_idx].color();
                    let saved_collapsed = pending.project.tracks[track_idx].collapsed();
                    match &pending.project.tracks[track_idx].kind {
                        ProjectTrackKind::Empty => {
                            self.graph_controller().add_empty_track()?;
                        }
                        ProjectTrackKind::Sampler { sample_path: None } => {
                            self.graph_controller().add_blank_sampler_track()?;
                        }
                        ProjectTrackKind::Sampler { sample_path: Some(sample_path) } => {
                            eprintln!(
                                "project-load: add sampler track index={} path={}",
                                track_idx, sample_path
                            );
                            let sample_path = Path::new(sample_path);
                            let asset = self
                                .load_project_sample_asset(
                                    &mut pending.sample_assets,
                                    sample_path,
                                )
                                .map_err(|error| {
                                    format!(
                                        "Failed to load sample '{}': {error}",
                                        sample_path.display()
                                    )
                                })?;
                            let track_name =
                                crate::sample_db::display_title_for_sample_path(sample_path)
                                    .unwrap_or_else(|| asset.decoded_name.clone());
                            self.graph_controller().add_track_from_sample(
                                sample_path,
                                asset.buffer_id,
                                asset.sample_rate,
                                track_name,
                            )?;
                        }
                        ProjectTrackKind::Custom { instrument_name } => {
                            eprintln!(
                                "project-load: add custom track index={} instrument={}",
                                track_idx, instrument_name
                            );
                            self.add_saved_instrument_track_sync(instrument_name)?;
                        }
                        ProjectTrackKind::Modulator => {
                            eprintln!("project-load: add modulator track index={track_idx}");
                            self.graph_controller().add_modulator_track()?;
                        }
                        ProjectTrackKind::Audio => {
                            self.graph_controller().add_audio_track()?;
                        }
                        ProjectTrackKind::Rack { routing, slots } => {
                            eprintln!(
                                "project-load: add rack track index={} slots={}",
                                track_idx,
                                slots.len()
                            );
                            enum PreparedRackSlotSource {
                                Sampler(RackSamplerBuildSpec),
                                Custom(usize),
                            }
                            let current_pattern_idx = pending
                                .project
                                .current_pattern
                                .min(pending.project.patterns.len().saturating_sub(1));
                            // Rack slot topology and effects are instance state
                            // (one rack_effects chain per slot regardless of
                            // scene), but the snapshot is stored per pattern and
                            // scenes without a presence cell for this track save
                            // it as None. Fall back to any pattern that has one
                            // so loading with a bare current scene doesn't drop
                            // the slot state and fail instance validation.
                            let rack_pattern = pending
                                .project
                                .patterns
                                .get(current_pattern_idx)
                                .and_then(|pattern| pattern.rack_tracks.get(track_idx))
                                .and_then(|rack| rack.as_ref())
                                .cloned()
                                .or_else(|| {
                                    pending.project.patterns.iter().find_map(|pattern| {
                                        pattern
                                            .rack_tracks
                                            .get(track_idx)
                                            .and_then(|rack| rack.as_ref())
                                            .cloned()
                                    })
                                });
                            let mut prepared_customs = Vec::new();
                            let mut prepared_sources = Vec::with_capacity(slots.len());
                            for (slot_idx, slot) in slots.iter().enumerate() {
                                match slot.instrument_type {
                                    crate::project::ProjectInstrumentType::Sampler => {
                                        let saved_pattern_slot = rack_pattern
                                            .as_ref()
                                            .and_then(|rack| rack.slots.get(slot_idx));
                                        let sample_path = slot
                                            .sample_path
                                            .as_ref()
                                            .or_else(|| {
                                                saved_pattern_slot
                                                    .and_then(|slot| slot.sample_path.as_ref())
                                            });
                                        let asset = if let Some(sample_path) = sample_path {
                                            self.load_project_sample_asset(
                                                &mut pending.sample_assets, Path::new(sample_path),
                                            ).map_err(|error| format!(
                                                "Failed to load rack sample '{}' for track {} slot {}: {error}",
                                                sample_path, track_idx + 1, slot_idx + 1,
                                            ))?
                                        } else {
                                            self.create_blank_project_sample()?
                                        };
                                        let sample_name = slot
                                            .sample_name
                                            .clone()
                                            .or_else(|| {
                                                saved_pattern_slot
                                                    .and_then(|slot| slot.sample_name.clone())
                                            })
                                            .unwrap_or_else(|| asset.decoded_name.clone());
                                        if let Some(sample_path) = sample_path {
                                            self.register_loaded_sample_path(
                                                &sample_name, asset.buffer_id, PathBuf::from(sample_path),
                                            );
                                        }
                                        prepared_sources.push(PreparedRackSlotSource::Sampler(
                                            RackSamplerBuildSpec {
                                                buffer_id: asset.buffer_id,
                                                sample_rate: asset.sample_rate,
                                                sample_name,
                                            },
                                        ));
                                    }
                                    crate::project::ProjectInstrumentType::Custom => {
                                        let instrument_name = slot
                                            .instrument_name
                                            .as_deref()
                                            .ok_or_else(|| {
                                                format!(
                                                    "Rack track {} slot {} is custom but has no instrument_name",
                                                    track_idx + 1,
                                                    slot_idx + 1
                                                )
                                            })?;
                                        let prepared = self
                                            .prepare_saved_instrument_for_rack_slot_sync(
                                                instrument_name,
                                            )?;
                                        prepared_customs.push(prepared);
                                        prepared_sources.push(PreparedRackSlotSource::Custom(
                                            prepared_customs.len() - 1,
                                        ));
                                    }
                                    crate::project::ProjectInstrumentType::Empty
                                    | crate::project::ProjectInstrumentType::Modulator
                                    | crate::project::ProjectInstrumentType::Rack => {
                                        return Err(format!(
                                            "Rack track {} slot {} has unsupported instrument type",
                                            track_idx + 1,
                                            slot_idx + 1
                                        ));
                                    }
                                }
                            }
                            let mut build_specs = Vec::with_capacity(prepared_sources.len());
                            for (slot_idx, source) in prepared_sources.iter().enumerate() {
                                let saved_slot = rack_pattern
                                    .as_ref()
                                    .and_then(|rack| rack.slots.get(slot_idx))
                                    .cloned()
                                    .map(crate::sequencer::RackSlotSnapshot::from);
                                let instrument = match source {
                                    PreparedRackSlotSource::Sampler(sampler) => {
                                        RackSlotInstrumentBuildSpec::Sampler(sampler.clone())
                                    }
                                    PreparedRackSlotSource::Custom(prepared_idx) => {
                                        let prepared = &prepared_customs[*prepared_idx];
                                        let lib_ptr: *const lisp_host::LoadedDGenLib =
                                            &self.editor.instrument_libs[prepared.lib_index];
                                        RackSlotInstrumentBuildSpec::Custom(RackCustomBuildSpec {
                                            instrument_name: &prepared.name,
                                            engine_id: prepared.engine_id,
                                            manifest: &prepared.manifest,
                                            lib: unsafe { &*lib_ptr },
                                            run_mode: prepared.run_mode,
                                        })
                                    }
                                };
                                build_specs.push(RackSlotBuildSpec {
                                    instrument,
                                    instrument_base_note_offset: saved_slot
                                        .as_ref()
                                        .map(|slot| slot.instrument_base_note_offset)
                                        .unwrap_or(0.0),
                                    choke_group: saved_slot
                                        .as_ref()
                                        .and_then(|slot| slot.choke_group),
                                    gain: saved_slot.as_ref().map(|slot| slot.gain).unwrap_or(1.0),
                                    pan: saved_slot.as_ref().map(|slot| slot.pan).unwrap_or(0.0),
                                    mute: saved_slot
                                        .as_ref()
                                        .map(|slot| slot.mute)
                                        .unwrap_or(false),
                                    solo: saved_slot
                                        .as_ref()
                                        .map(|slot| slot.solo)
                                        .unwrap_or(false),
                                    enabled: saved_slot
                                        .as_ref()
                                        .map(|slot| slot.enabled)
                                        .unwrap_or(true),
                                    max_polyphony: saved_slot
                                        .as_ref()
                                        .map(|slot| slot.max_polyphony)
                                        .unwrap_or(crate::audio::MAX_VOICES),
                                    param_plocks: saved_slot
                                        .as_ref()
                                        .map(|slot| slot.param_plocks.clone()),
                                    instrument_slot: saved_slot
                                        .as_ref()
                                        .map(|slot| slot.instrument_slot.clone()),
                                    effect_slots: saved_slot
                                        .as_ref()
                                        .map(|slot| slot.effect_slots.clone()),
                                    effect_descriptors: saved_slot
                                        .as_ref()
                                        .map(|slot| slot.effect_descriptors.clone()),
                                    custom_effect_names: saved_slot
                                        .as_ref()
                                        .map(|slot| slot.custom_effect_names.clone()),
                                    track_sound_state: saved_slot
                                        .as_ref()
                                        .map(|slot| slot.track_sound_state.clone()),
                                });
                            }
                            // Legacy `by_pitch` racks load as layering racks:
                            // drum racks are track groups now
                            // (docs/drum-rack-v2-spec.md).
                            self.graph_controller()
                                .add_rack_track("Layer Rack", build_specs)?;
                            // Scene restoration intentionally preserves live macro
                            // labels. Seed those authoring-level labels from the
                            // project before restoring any scene, rather than
                            // preserving the freshly built rack's default names.
                            if let Some(saved_rack) = &rack_pattern {
                                let mut racks = self.state.pattern.rack_tracks.lock().unwrap();
                                let live_rack = racks[track_idx].as_mut()
                                    .ok_or_else(|| "Loaded rack disappeared".to_string())?;
                                for live_macro in &mut live_rack.macros {
                                    if let Some(saved_macro) = saved_rack.macros.iter()
                                        .find(|saved| saved.id as usize == live_macro.id.index())
                                    {
                                        live_macro.name = saved_macro.name.clone();
                                    }
                                }
                            }
                            let saved_rack_effects = rack_pattern
                                .as_ref()
                                .into_iter()
                                .flat_map(|rack| rack.slots.iter().enumerate())
                                .flat_map(|(rack_slot, slot)| {
                                    slot.custom_effects.iter().enumerate().filter_map(
                                        move |(effect_slot, name)| {
                                            let name = name.as_ref()?.trim();
                                            if name.is_empty() {
                                                return None;
                                            }
                                            let saved = slot.effect_slots.get(effect_slot)?.clone();
                                            Some((rack_slot, effect_slot, name.to_string(), saved))
                                        },
                                    )
                                })
                                .collect::<Vec<_>>();
                            for (rack_slot, effect_slot, name, saved) in saved_rack_effects {
                                if let Some(builtin_name) =
                                    project_builtin_effect_name_for_load(&name)
                                {
                                    self.load_builtin_rack_slot_effect_to_slot_sync(
                                        track_idx,
                                        rack_slot,
                                        effect_slot,
                                        &builtin_name,
                                    )?;
                                } else {
                                    self.load_rack_slot_effect_to_slot_sync(
                                        track_idx,
                                        rack_slot,
                                        effect_slot,
                                        &name,
                                    )?;
                                }
                                // Ahead of the param restore: a Filter Table
                                // engine change recompiles onto a new node.
                                self.restore_conv_reverb_ir_rack_slot_ref(
                                    track_idx,
                                    rack_slot,
                                    effect_slot,
                                    saved.ir.as_deref(),
                                )?;
                                self.restore_filter_table_rack_slot(
                                    track_idx,
                                    rack_slot,
                                    effect_slot,
                                    saved.table.as_deref(),
                                )?;
                                let graph_slot = self
                                    .state
                                    .pattern
                                    .rack_tracks
                                    .lock()
                                    .unwrap()
                                    .get(track_idx)
                                    .and_then(Option::as_ref)
                                    .and_then(|rack| rack.slots.get(rack_slot))
                                    .cloned()
                                    .ok_or_else(|| "Loaded rack slot disappeared".to_string())?;
                                let descriptor = graph_slot.effect_descriptors[effect_slot].clone();
                                let live_effect = &graph_slot.effect_slots[effect_slot];
                                let restored = project_slot_into_synced_snapshot_with_modulator(
                                    saved,
                                    &descriptor,
                                    live_effect.node_id,
                                    live_effect.modulator_node_id,
                                );
                                if !self.state.update_rack_slot_in_current_pattern(
                                    track_idx,
                                    rack_slot,
                                    |slot| slot.effect_slots[effect_slot] = restored.clone(),
                                ) {
                                    return Err("Failed to restore rack-slot FX state".to_string());
                                }
                                self.push_rack_slot_effect_defaults(
                                    track_idx,
                                    rack_slot,
                                    effect_slot,
                                );
                            }
                            // A parked slot's whole chain (built-in FX with
                            // no saved custom effect included) starts
                            // bypassed, even on a track that is only ever
                            // played live (eseq-bw9v).
                            let slot_count = self
                                .state
                                .pattern
                                .rack_tracks
                                .lock()
                                .unwrap()
                                .get(track_idx)
                                .and_then(Option::as_ref)
                                .map_or(0, |rack| rack.slots.len());
                            for rack_slot in 0..slot_count {
                                self.push_rack_slot_fx_gate(track_idx, rack_slot);
                            }
                        }
                    }
                    // Device-less tracks use the current automatic name, but
                    // an explicitly authored track name always survives loading.
                    if let Some(name) = saved_name.filter(|_| saved_name_user_authored
                        || self.graph.track_instrument_types[track_idx] != InstrumentType::Empty)
                    {
                        self.tracks[track_idx] = name;
                    }
                    self.normalize_track_name_authorship();
                    self.track_name_user_authored[track_idx] = saved_name_user_authored;
                    if let Some(color) = saved_color {
                        self.set_track_color(track_idx, color);
                    }
                    self.set_track_collapsed(track_idx, saved_collapsed);
                    pending.phase = super::PendingProjectLoadPhase::AddTrack(track_idx + 1);
                }
            }
            super::PendingProjectLoadPhase::AddEffect { track_idx, offset } => {
                eprintln!(
                    "project-load: tick={} phase=AddEffect track={} offset={}",
                    pending.tick, track_idx, offset
                );
                if track_idx >= pending.project.custom_effects.len() {
                    pending.phase = super::PendingProjectLoadPhase::BuildPattern(0);
                } else if offset >= pending.project.custom_effects[track_idx].len() {
                    pending.phase = super::PendingProjectLoadPhase::AddEffect {
                        track_idx: track_idx + 1,
                        offset: 0,
                    };
                } else {
                    if let Some(effect_name) = pending.project.custom_effects[track_idx][offset]
                        .as_ref()
                        .map(|name| name.trim())
                        .filter(|name| !name.is_empty())
                    {
                        eprintln!(
                            "project-load: load effect track={} slot={} name={}",
                            track_idx,
                            BUILTIN_SLOT_COUNT + offset,
                            effect_name
                        );
                        if let Some(builtin_name) =
                            project_builtin_effect_name_for_load(effect_name)
                        {
                            self.load_builtin_effect_to_slot_sync(
                                track_idx,
                                BUILTIN_SLOT_COUNT + offset,
                                &builtin_name,
                            )?;
                        } else {
                            self.load_saved_effect_to_slot_sync(
                                track_idx,
                                BUILTIN_SLOT_COUNT + offset,
                                effect_name,
                            )?;
                        }
                        // Restore a saved Convolution Reverb IR for this slot. The
                        // ref is the same across patterns (instance state), so take
                        // the first pattern that recorded one.
                        let saved_ir = pending.project.patterns.iter().find_map(|p| {
                            p.effect_slots
                                .get(track_idx)
                                .and_then(|slots| slots.get(offset))
                                .and_then(|slot| slot.ir.clone())
                        });
                        self.restore_conv_reverb_ir_track(
                            track_idx,
                            BUILTIN_SLOT_COUNT + offset,
                            saved_ir.as_deref(),
                        )?;
                        let saved_table = pending.project.patterns.iter().find_map(|pattern| {
                            pattern.effect_slots
                                .get(track_idx)
                                .and_then(|slots| slots.get(offset))
                                .and_then(|slot| slot.table.clone())
                        });
                        self.restore_filter_table_track(
                            track_idx,
                            BUILTIN_SLOT_COUNT + offset,
                            saved_table.as_deref(),
                        )?;
                    }
                    pending.phase = super::PendingProjectLoadPhase::AddEffect {
                        track_idx,
                        offset: offset + 1,
                    };
                }
            }
            super::PendingProjectLoadPhase::BuildPattern(pattern_idx) => {
                eprintln!(
                    "project-load: tick={} phase=BuildPattern index={} total={}",
                    pending.tick,
                    pattern_idx,
                    pending.project.patterns.len()
                );
                if pattern_idx >= pending.project.patterns.len() {
                    pending.phase = super::PendingProjectLoadPhase::Finalize;
                } else {
                    let (snapshot, bus_patterns, fallback_count) = self
                        .project_pattern_into_snapshot_with_policy(
                            pending.project.patterns[pattern_idx].clone(),
                            &mut pending.sample_assets, pending.strict_samples,
                        )?;
                    pending.built_patterns.push(snapshot);
                    pending.built_bus_patterns.push(bus_patterns);
                    pending.fallback_samples += fallback_count;
                    pending.phase = super::PendingProjectLoadPhase::BuildPattern(pattern_idx + 1);
                }
            }
            super::PendingProjectLoadPhase::Finalize => {
                eprintln!(
                    "project-load: tick={} phase=Finalize built_patterns={} fallback_samples={}",
                    pending.tick,
                    pending.built_patterns.len(),
                    pending.fallback_samples
                );
                self.finish_project_load(pending)?;
                return Ok(());
            }
        }

        self.editor.pending_project_load = Some(pending);
        Ok(())
    }

    /// Rebuild the live clip banks from the loaded rack configs, inserting each
    /// clip's member lanes into that member's pattern pool, then install the
    /// per-scene pointers. A rack with no serialized clips installs nothing and
    /// stays legacy (spec 4.3).
    fn install_rack_clips(
        &mut self,
        scene_rack_clips: &[Vec<(u64, crate::project::RackClipId)>],
        arrangement: &crate::sequencer::ProjectArrangement,
        sample_assets: &mut std::collections::HashMap<PathBuf, ProjectSampleAsset>,
        strict_samples: bool,
        fallback_samples: &mut usize,
    ) -> Result<(), String> {
        let serialized: Vec<(u64, Vec<usize>, u64, Vec<crate::project::ProjectRackClip>)> = self
            .groups
            .iter()
            .filter_map(|group| {
                let rack = group.rack.as_ref()?;
                (!rack.clips.is_empty()).then(|| {
                    (
                        group.id,
                        group.members.clone(),
                        rack.next_clip_id,
                        rack.clips.clone(),
                    )
                })
            })
            .collect();
        // The live `App` groups never carry clips: the bank in `ProjectScenes`
        // is the single authority, and save rebuilds the serialized form.
        for group in &mut self.groups {
            if let Some(rack) = group.rack.as_mut() {
                // A clip's own groove only means something while that clip
                // exists. Drop orphans (a clip deleted by an older build, or
                // a rack with no clips at all): a rack whose bank is not
                // rebuilt here restarts clip ids at 1, and a reissued id
                // must not inherit a deleted clip's groove.
                let live_clips: Vec<crate::project::RackClipId> =
                    rack.clips.iter().map(|clip| clip.id).collect();
                rack.clip_grooves.retain(|entry| live_clips.contains(&entry.clip));
                rack.clips = Vec::new();
                rack.next_clip_id = 0;
            }
        }
        let mut converted: Vec<(
            u64,
            Vec<usize>,
            u64,
            Vec<(
                crate::project::RackClipId,
                String,
                Option<[f32; 3]>,
                (Vec<crate::graph::ProjectGraphOverrides>, crate::sequencer::SceneSlotStore),
                Vec<Option<crate::sequencer::TrackPatternData>>,
            )>,
        )> = Vec::new();
        for (group_id, members, next_clip_id, clips) in serialized {
            let mut built = Vec::with_capacity(clips.len());
            for clip in clips {
                let (snapshot, _, fallback_count) = self
                    .project_pattern_into_snapshot_with_policy(
                        clip.pattern,
                        sample_assets,
                        strict_samples,
                    )?;
                *fallback_samples += fallback_count;
                let cells = members
                    .iter()
                    .enumerate()
                    .map(|(position, track)| {
                        clip.members
                            .get(position)
                            .copied()
                            .unwrap_or(false)
                            .then(|| snapshot.track_pattern_data(*track))
                            .flatten()
                    })
                    .collect();
                let slots = crate::sequencer::SceneSlotStore::from_values(clip.scene_slots)?;
                built.push((clip.id, clip.name, clip.color, (clip.graph_overrides, slots), cells));
            }
            converted.push((group_id, members, next_clip_id, built));
        }
        if converted.is_empty() {
            return Ok(());
        }
        let pointers = scene_rack_clips.to_vec();
        self.state.with_scenes_mut(|scenes| {
            let mut banks = Vec::with_capacity(converted.len());
            let mut member_tracks: Vec<usize> = Vec::new();
            for (group_id, members, next_clip_id, clips) in converted {
                let mut bank = crate::sequencer::RackClipBank {
                    group_id,
                    members: members.clone(),
                    clips: Vec::with_capacity(clips.len()),
                    next_clip_id: next_clip_id.max(1),
                };
                for (id, name, color, (graph_overrides, scene_slots), cells) in clips {
                    let cells = cells
                        .into_iter()
                        .enumerate()
                        .map(|(position, data)| {
                            let track = *members.get(position)?;
                            let data = data?;
                            scenes
                                .track_pools
                                .get_mut(track)
                                .map(|pool: &mut crate::sequencer::TrackPatternPool| pool.insert(data))
                        })
                        .collect();
                    bank.clips.push(crate::sequencer::RackClip {
                        id,
                        name,
                        color,
                        cells,
                        graph_overrides,
                        scene_slots,
                    });
                }
                member_tracks.extend(members);
                banks.push(bank);
            }
            scenes.install_rack_banks(banks);
            for (scene_idx, entries) in pointers.into_iter().enumerate() {
                for (group_id, clip) in entries {
                    scenes.set_scene_rack_clip(scene_idx, group_id, Some(clip));
                }
            }
            // A clip-bearing rack's members resolve through the clip, so the
            // dense bank's duplicate of the same lanes must not linger as a
            // second, divergent copy: not in the cell, nor in the pool, where
            // the mixer would show it and the next save keep it. One the
            // arrangement plays stays.
            for scene in &mut scenes.scenes {
                for &track in &member_tracks {
                    let Some(id) = scene.cells.get_mut(track).and_then(Option::take) else {
                        continue;
                    };
                    let arranged = arrangement
                        .track_lanes
                        .get(track)
                        .is_some_and(|lane| lane.iter().any(|clip| clip.pattern_id == Some(id.0)));
                    if let Some(pool) = scenes.track_pools.get_mut(track).filter(|_| !arranged) {
                        pool.remove(id);
                    }
                }
            }
            scenes.repair_rack_clips();
            // The banks adopted while every pointer was still empty; now that
            // the pointers are in, record that the live lanes hold the
            // current scene's clips, or every member lane reads as stale and
            // the first edits after load are dropped until a relaunch.
            scenes.adopt_live_rack_clips();
        });
        self.publish_rack_choke_runtime();
        Ok(())
    }

    fn finish_project_load(
        &mut self,
        mut pending: super::PendingProjectLoad,
    ) -> Result<(), String> {
        eprintln!(
            "project-load: finish start name={} tracks={} built_patterns={} fallback_samples={}",
            pending.name,
            self.tracks.len(),
            pending.built_patterns.len(),
            pending.fallback_samples
        );
        let ProjectFile {
            version: file_version,
            name: _,
            bpm,
            master_volume,
            current_pattern: saved_current_pattern,
            current_track: saved_current_track,
            reverb,
            buses,
            scratch,
            tracks: _,
            custom_effects: _,
            device_instances,
            patterns: _,
            groups,
            scene_banks,
            arrangement,
            macros,
            next_macro_id,
            use_arrangement: _,
            record_armed,
            scene_cell_presence,
            scene_rack_clips,
            scene_slot_enable,
            scene_parked_kits,
            scene_parked_instances,
            take_pools,
            track_sounds,
            track_lane_rosters,
            track_order,
            audio_inputs,
            audio_clips,
            pattern_clip_meta,
            loose_patterns,
            instances,
            grooves,
            views,
        } = pending.project;
        let bank = pending.built_patterns;
        let bus_pattern_bank = pending.built_bus_patterns;
        let current_pattern = saved_current_pattern.min(bank.len().saturating_sub(1));
        let current_track = resolve_project_current_track(
            saved_current_track,
            self.tracks.len(),
            bank.get(current_pattern)
                .map(|snapshot| snapshot.track_bits.as_slice()),
        );
        self.normalize_track_colors();
        self.normalize_track_collapsed();

        let pattern_repository = if bank.is_empty() {
            vec![PatternSnapshot::new_default(
                self.tracks.len(),
                &self.graph.effect_descriptors,
            )]
        } else {
            bank
        };
        self.state
            .replace_pattern_repository(pattern_repository, current_pattern);
        self.state.install_project_scene_banks(
            scene_banks
                .into_iter()
                .map(|bank| crate::sequencer::SceneBank {
                    id: crate::sequencer::SceneBankId(bank.id),
                    name: bank.name,
                    len: bank.len,
                })
                .collect(),
        );
        // Takes spec 6.1/11.1: re-apply per-scene cell absence (bare lanes)
        // and rebuild each track's take pool. Chunk patterns convert through
        // the same snapshot path as scene patterns (sample resolution
        // included) and are inserted into the freshly rebuilt pools; take
        // ids are restored verbatim so serialized song overrides stay valid.
        let mut loaded_take_pools = Vec::with_capacity(take_pools.len());
        for (track, pool) in take_pools.into_iter().enumerate() {
            let mut takes = Vec::with_capacity(pool.takes.len());
            for take in pool.takes {
                let mut chunk_data = Vec::with_capacity(take.chunks.len());
                for chunk in take.chunks {
                    let (snapshot, _, fallback_count) =
                        self.project_pattern_into_snapshot_with_policy(
                            chunk,
                            &mut pending.sample_assets, pending.strict_samples,
                        )?;
                    let data = snapshot.track_pattern_data(track).ok_or_else(|| {
                        format!(
                            "Take '{}' chunk is missing lane data for track {}",
                            take.name,
                            track + 1
                        )
                    })?;
                    pending.fallback_samples += fallback_count;
                    chunk_data.push(data);
                }
                takes.push((take.id, take.name, take.total_len_steps, chunk_data));
            }
            loaded_take_pools.push((pool.next_take_id, takes));
        }
        self.state
            .install_project_arrangement(&scene_cell_presence, loaded_take_pools);
        // The patterns no scene plays, after the takes: their live ids differ
        // from the file's, so the arrangement clips naming them are remapped.
        let mut loose_meta = Vec::with_capacity(loose_patterns.len());
        let mut loose_data = Vec::with_capacity(loose_patterns.len());
        for pattern in loose_patterns {
            let track = pattern.track;
            let (snapshot, _, fallback_count) = self.project_pattern_into_snapshot_with_policy(
                pattern.data,
                &mut pending.sample_assets,
                pending.strict_samples,
            )?;
            let data = snapshot.track_pattern_data(track).ok_or_else(|| {
                format!("Pattern {} is missing lane data for track {}", pattern.id, track + 1)
            })?;
            pending.fallback_samples += fallback_count;
            loose_meta.push((track, pattern.id, pattern.slot, pattern.sound));
            loose_data.push((track, pattern.slot, pattern.name, data));
        }
        let loose_ids = self.state.install_loose_patterns(loose_data);
        let loose: Vec<_> = loose_meta
            .into_iter()
            .zip(loose_ids)
            .filter_map(|((track, file_id, slot, sound), id)| {
                Some((track, file_id, slot, (sound.patch, sound.mix), id?))
            })
            .collect();
        let mut arrangement = arrangement;
        if let Some(arrangement) = arrangement.as_mut() {
            for (track, lane) in arrangement.track_lanes.iter_mut().enumerate() {
                for clip in lane {
                    let live = loose.iter().find(|(loose_track, file_id, ..)| {
                        *loose_track == track && clip.pattern_id == Some(*file_id)
                    });
                    if let Some((.., id)) = live {
                        clip.pattern_id = Some(id.0);
                    }
                }
            }
        }
        if !pattern_clip_meta.is_empty() || !loose.is_empty() {
            self.state.with_project_scenes_mut(|scenes| {
                // Load pins every per-scene copy to its own scene row, so a
                // saved slot can land on a row another copy still claims
                // (one pattern shared by several scenes saves only the moved
                // copy). Saved slots win; colliding default pins are dropped
                // so `resolved_pattern_slots` picks a free row for them.
                let mut claimed: std::collections::HashMap<
                    usize,
                    std::collections::HashMap<usize, crate::sequencer::PatternId>,
                > = std::collections::HashMap::new();
                for (track, _, slot, _, id) in &loose {
                    if let Some(row) = slot {
                        claimed.entry(*track).or_default().insert(*row, *id);
                    }
                }
                for entry in &pattern_clip_meta {
                    let Some(pid) = scenes
                        .scenes
                        .get(entry.scene)
                        .and_then(|scene| scene.cells.get(entry.track).copied().flatten())
                    else {
                        continue;
                    };
                    if let Some(pool) = scenes.track_pools.get_mut(entry.track) {
                        let rows = claimed.entry(entry.track).or_default();
                        match entry.slot {
                            Some(row) if rows.get(&row).is_some_and(|&owner| owner != pid) => {
                                pool.slots.remove(&pid);
                            }
                            slot => {
                                if let Some(row) = slot {
                                    rows.insert(row, pid);
                                }
                                pool.slots.insert(pid, slot);
                            }
                        }
                        pool.set_name(pid, entry.name.clone());
                    }
                }
                for (track, rows) in &claimed {
                    let Some(pool) = scenes.track_pools.get_mut(*track) else {
                        continue;
                    };
                    pool.slots.retain(|pid, slot| match slot {
                        Some(row) => rows.get(row).is_none_or(|owner| owner == pid),
                        None => true,
                    });
                }
            });
        }
        // v7 sound ref structure (takes spec 18.1 step 5): re-link referents
        // that shared an entity when the file was saved. Legacy files carry
        // no structure — the canonical migration above (private entities per
        // pattern, take chunks collapsed) is already the correct shape.
        // Orphan-sound carriers (bare-cell content) convert through the same
        // snapshot path as take chunks, sample resolution included.
        let mut sound_model = Vec::with_capacity(track_sounds.len());
        for (track, sounds) in track_sounds.into_iter().enumerate() {
            let mut carriers = Vec::with_capacity(sounds.orphan_sounds.len());
            for carrier in sounds.orphan_sounds {
                let (snapshot, _, fallback_count) = self
                    .project_pattern_into_snapshot_with_policy(
                        carrier.data, &mut pending.sample_assets, pending.strict_samples,
                    )?;
                let data = snapshot.track_pattern_data(track).ok_or_else(|| {
                    format!(
                        "Sound carrier is missing lane data for track {}",
                        track + 1
                    )
                })?;
                pending.fallback_samples += fallback_count;
                carriers.push((carrier.patch, carrier.mix, data));
            }
            sound_model.push((
                sounds
                    .cells
                    .into_iter()
                    .map(|refs| (refs.patch, refs.mix))
                    .collect::<Vec<_>>(),
                sounds
                    .patterns
                    .into_iter()
                    .map(|refs| refs.map(|refs| (refs.patch, refs.mix)))
                    .collect::<Vec<_>>(),
                sounds
                    .takes
                    .into_iter()
                    .map(|refs| (refs.patch, refs.mix))
                    .collect::<Vec<_>>(),
                carriers,
                sounds
                    .patch_meta
                    .into_iter()
                    .map(|meta| (meta.id, meta.name, meta.color))
                    .collect::<Vec<_>>(),
                sounds
                    .mix_meta
                    .into_iter()
                    .map(|meta| (meta.id, meta.name, meta.color))
                    .collect::<Vec<_>>(),
                sounds.track.map(|refs| (refs.patch, refs.mix)),
                loose
                    .iter()
                    .filter(|(loose_track, ..)| *loose_track == track)
                    .map(|(_, _, _, sound, id)| (*id, *sound))
                    .collect::<Vec<_>>(),
            ));
        }
        self.state.apply_project_sound_model(&sound_model);
        // Relinking abandons the privately minted entities of every referent
        // that adopted a canonical one; drop those orphans now instead of
        // carrying them until the first save prunes them.
        self.state.prune_unreferenced_sounds();
        // Per-track process lane rosters (eseq-53y7). Installed after the
        // pattern pools exist so the roster reconciles into every stored
        // chain — and into the live one — in one pass. Files below v11 carry
        // no roster and install nothing.
        self.state.install_track_lane_rosters(track_lane_rosters);
        // The display order (eseq-ssd6): ids the file no longer holds are
        // dropped by the reader, so a hand-edited list cannot hide a track.
        self.track_order = track_order;
        self.load_audio_inputs(audio_inputs);
        self.load_audio_clips(audio_clips);
        // Per-track record-arm flags (takes spec 8.1), persisted like
        // mute/solo. The UI-shared arm vector syncs FROM `graph.record_armed`
        // on the next tick via `record_arm_sync_pending`.
        let mut loaded_armed = record_armed;
        loaded_armed.resize(self.tracks.len(), false);
        self.graph.record_armed = loaded_armed;
        self.record_arm_sync_pending = true;
        // The serialized arrangement was structurally validated at
        // deserialize time against `SerializedSongContext`, which knows only
        // the id domain — it can see neither scene cells nor timebases, so a
        // compile against it would silently produce no scene-backdrop phase
        // overrides at all. Compile here instead: `replace_pattern_repository`
        // and `install_project_arrangement` above have just installed the
        // rebuilt pattern pools, scene cells, and take pools, so the live
        // scenes are exactly the context the compiler needs.
        // `set_committed_arrangement` validates, compiles, and installs the
        // arrangement together with its compiled song, and installs nothing
        // if the arrangement no longer fits the project.
        //
        // Version <= 5 files were authored under the retired backdrop model,
        // where a lane GAP played the governing scene's cell. Under the
        // current model a gap is silence, so loading such a file untouched
        // would silently gut the arrangement. Freeze what every gap sounded
        // like into real clips first (lane spec 10, v5 -> v6): the project
        // sounds identical, and the file saves back as version 6.
        let arrangement = match arrangement {
            Some(arrangement) if file_version < 6 => {
                let scenes = self.state.capture_project_scenes();
                Some(
                    crate::sequencer::migrate_legacy_backdrops(&arrangement, &scenes)
                        .map_err(|error| format!("Project arrangement failed to load: {error}"))?,
                )
            }
            other => other,
        };
        // A file with no arrangement (any version) loads the empty one:
        // the arrangement always exists (empty-arrangement spec 7).
        // Its rack lanes validate against the rack clip banks, which install
        // further down with the groups: it is committed after them.
        let arrangement = arrangement.unwrap_or_else(|| self.empty_arrangement());
        self.state
            .transport
            .pattern_epoch
            .fetch_add(1, Ordering::Relaxed);
        self.state.transport.bpm.store(bpm, Ordering::Relaxed);
        self.state
            .transport
            .master_volume
            .store(master_volume.clamp(0.0, 2.0).to_bits(), Ordering::Relaxed);
        let mut buses = buses;
        // Bus chaining is only structurally acyclic while the nesting rule
        // holds; a file is not a proof, so repair dangling/cyclic outputs
        // before they reach the graph (docs/drum-rack-v2-spec.md).
        if crate::project::sanitize_bus_outputs(&mut buses) {
            eprintln!("Project load: reset an invalid bus output chain to the master mix");
        }
        self.buses = if buses.is_empty() {
            BusChannelState::default_buses()
        } else {
            buses.into_iter().map(BusChannelState::from).collect()
        };
        if let Some(mix) = self.buses.iter_mut().find(|bus| bus.id == BusId::MIX) {
            mix.output = crate::project::BusOutput::Mix;
        }
        if !self.buses.iter().any(|bus| bus.id == BusId::MIX) {
            self.buses
                .insert(0, BusChannelState::new(BusId::MIX, "Mix"));
        }
        self.graph_controller().reconcile_bus_graph_nodes()?;
        // Defensively drop dangling groups: every backing bus must resolve and
        // every member index must be in range (track count is known here).
        let group_track_count = self.tracks.len();
        // The groove pool first: racks are repaired against it below.
        let mut grooves = grooves;
        if crate::groove::repair_groove_pool(&mut grooves) {
            eprintln!("Project load: dropped malformed grooves from the groove pool");
        }
        self.grooves = grooves;
        self.groups = groups
            .into_iter()
            .filter(|group| {
                self.buses.iter().any(|bus| bus.id.0 == group.bus_id)
                    // A drum rack with zero members is legal: its pads are
                    // lazy, and a plain group is legal while it holds a rack.
                    && (group.is_rack()
                        || !group.members.is_empty()
                        || !group.rack_members.is_empty())
                    && group.members.iter().all(|&m| m < group_track_count)
            })
            .map(|mut group| {
                // Enforce the rack invariants on load: pads point at live
                // members, pad notes are unique, one pad per member.
                let member_count = group.members.len();
                let group_name = group.name.clone();
                if let Some(rack) = group.rack.as_mut() {
                    rack.sanitize(member_count);
                    if rack.repair_groove_selection(&self.grooves) {
                        eprintln!(
                            "Project load: repaired the groove selection on drum rack '{group_name}'"
                        );
                    }
                    // Repair projects saved before every attach path mapped a
                    // pad: a member with no pad is unreachable from the grid,
                    // so give it the next free note in member order.
                    let repaired = rack.map_unmapped_members(member_count);
                    if repaired > 0 {
                        eprintln!(
                            "Project load: mapped {repaired} padless member(s) of drum rack '{group_name}' onto free pads"
                        );
                    }
                }
                group
            })
            .collect();
        // Nesting can only be judged once the surviving group set is known: a
        // child rack dropped above must not leave a stale parent reference.
        if crate::project::sanitize_group_nesting(&mut self.groups) {
            eprintln!("Project load: dropped group nesting that breaks the rack nesting rule");
        }
        self.reconcile_rack_group_bus_outputs();
        self.publish_rack_choke_runtime();
        // Rack clips (rack-clips spec 3/4.3). Racks that carry no bank are
        // legacy and install nothing, so pre-v13 projects are untouched.
        {
            let strict = pending.strict_samples;
            let mut assets = std::mem::take(&mut pending.sample_assets);
            let mut fallback = 0usize;
            let result =
                self.install_rack_clips(&scene_rack_clips, &arrangement, &mut assets, strict, &mut fallback);
            pending.sample_assets = assets;
            pending.fallback_samples += fallback;
            result?;
        }
        // Scene-owned swap state (docs/rig-spec.md 3). Every pool pattern
        // and rack clip cell is installed by now; the live mirror is
        // restored from the current scene below, so it picks up the ids.
        if file_version < crate::project::SCENE_SLOT_ENABLE_VERSION {
            self.state.migrate_legacy_rack_slot_scene_state();
        } else {
            self.state.install_scene_slot_enable(&scene_slot_enable);
            self.state.normalize_rack_slot_ids();
        }
        // Kits on/off (docs/rig-spec.md 6): files below v19 carry none and
        // load with every kit on.
        self.state.install_scene_parked(crate::sequencer::ParkedSet::Kits, &scene_parked_kits);
        // Project-owned sequencers on/off (docs/rig-spec.md 10): files below
        // v20 carry none and load with every instance on everywhere.
        self.state.install_scene_parked(crate::sequencer::ParkedSet::Instances, &scene_parked_instances);
        self.state
            .set_committed_arrangement(Some(arrangement))
            .map_err(|error| format!("Project arrangement failed to load: {error}"))?;
        // Audio-track sources (docs/audio-tracks-spec.md §9.4): a missing
        // file loads offline (drawn, silent) rather than failing the load —
        // except for a bounce, which must not render silence in its place.
        let offline_audio = self.load_audio_sources();
        if pending.strict_samples && !offline_audio.is_empty() {
            return Err(offline_audio.join("; "));
        }
        for error in offline_audio {
            eprintln!("Project load: {error}");
        }
        self.sync_audio_track_playback();
        // Reconcile group routing: a group's members must reach its backing bus
        // in every scene. Output is stored per-scene, so older saves (or any
        // pre-fix grouping) can have members still pointing at Mix in some/all
        // scenes — repair that here so the group actually submixes on load.
        for group in self.groups.clone() {
            let output = TrackOutput::Bus(BusId(group.bus_id));
            for &member in &group.members {
                self.set_track_output_all_scenes_unrecorded(member, output.clone());
            }
        }
        let saved_bus_effects: Vec<(usize, usize, String, crate::effects::EffectSlotSnapshot)> =
            self.buses
                .iter()
                .enumerate()
                .flat_map(|(bus_idx, bus)| {
                    bus.custom_effect_names.iter().enumerate().filter_map(
                        move |(slot_idx, name)| {
                            let name = name.as_ref()?.trim();
                            if name.is_empty() {
                                return None;
                            }
                            let slot = bus
                                .effect_slots
                                .get(slot_idx)
                                .cloned()
                                .unwrap_or_else(crate::effects::EffectSlotSnapshot::new_empty);
                            Some((bus_idx, slot_idx, name.to_string(), slot))
                        },
                    )
                })
                .collect();
        for (bus_idx, slot_idx, name, saved_slot) in saved_bus_effects {
            let saved_ir = saved_slot.ir.clone();
            let saved_table = saved_slot.table.clone();
            if let Some(builtin_name) = project_builtin_effect_name_for_load(&name) {
                self.load_builtin_bus_effect_to_slot_sync(bus_idx, slot_idx, &builtin_name)?;
            } else {
                self.load_bus_effect_to_slot_sync(bus_idx, slot_idx, &name)?;
            }
            if let Some(bus) = self.buses.get_mut(bus_idx) {
                if let (Some(slot), Some(desc)) = (
                    bus.effect_slots.get_mut(slot_idx),
                    bus.effect_descriptors.get(slot_idx),
                ) {
                    restore_saved_bus_effect_slot(slot, saved_slot, desc);
                }
            }
            self.push_bus_effect_slot_defaults(bus_idx, slot_idx);
            // Restore a saved Convolution Reverb IR (the default was auto-loaded
            // on create, so only override for a non-default reference).
            self.restore_conv_reverb_ir_bus(bus_idx, slot_idx, saved_ir.as_deref())?;
            self.restore_filter_table_bus(bus_idx, slot_idx, saved_table.as_deref())?;
        }
        let default_bus_snapshot = self.capture_bus_pattern_snapshot();
        self.state
            .replace_bus_pattern_repository(bus_pattern_bank, &default_bus_snapshot);
        let current_bus_snapshot = self
            .state
            .bus_pattern_snapshot_or_default(current_pattern, &default_bus_snapshot);
        self.restore_bus_pattern_snapshot(&current_bus_snapshot);
        for bus in &self.buses {
            let Some(nodes) = self
                .graph
                .bus_node_ids
                .iter()
                .find(|nodes| nodes.id == bus.id)
            else {
                continue;
            };
            unsafe {
                crate::audiograph::params_push_wrapper(
                    self.graph.lg.0,
                    crate::audiograph::ParamMsg {
                        idx: crate::effects::stereo_panner::STEREO_PANNER_PARAM_VOLUME,
                        logical_id: nodes.volume_id as u64,
                        fvalue: crate::mixer_volume::fader_to_gain(bus.volume),
                    },
                );
                crate::audiograph::params_push_wrapper(
                    self.graph.lg.0,
                    crate::audiograph::ParamMsg {
                        idx: crate::effects::stereo_panner::STEREO_PANNER_PARAM_MUTE,
                        logical_id: nodes.volume_id as u64,
                        fvalue: if bus.mute { 1.0 } else { 0.0 },
                    },
                );
            }
        }
        self.publish_bus_effect_runtime();

        self.ui.cursor_track = current_track;
        self.ui.cursor_step = 0;
        self.ui.pattern_page = current_pattern / 10;
        self.ui.focused_region = if self.tracks.is_empty() {
            Region::Sidebar
        } else {
            Region::Cirklon
        };
        self.ui.sidebar_tab = if self.tracks.is_empty() {
            SidebarTab::Sounds
        } else {
            SidebarTab::Tools
        };
        self.ui.sidebar_mode = if self.tracks.is_empty() {
            SidebarMode::InstrumentPicker
        } else {
            self.effective_sidebar_mode()
        };

        // Track-sound spec §2.10 (v22): older files kept `track_sounds`
        // dormant outside the arrangement view, so the mirror must load the
        // current scene's sound, not a stock carrier forked at track-add time.
        if file_version < crate::project::ACTIVE_TRACK_SOUND_VERSION {
            self.state
                .with_scenes_mut(|scenes| scenes.adopt_effective_pattern_sounds());
        }
        let current_sample_ids = self
            .state
            .restore_current_pattern_from_repository()
            .unwrap_or_default();
        {
            let mut graph = self.graph_controller();
            graph.sync_track_instrument_run_modes_from_live_state()?;
        }
        eprintln!(
            "project-load: restored current_pattern={} sample_ids={} graph_tracks={}",
            current_pattern,
            current_sample_ids.len(),
            self.graph.track_node_ids.len()
        );
        self.sync_all_sequencer_audio_runtimes();
        self.state.publish_scheduler_snapshot();
        {
            let mut graph = self.graph_controller();
            graph.apply_sample_ids(&current_sample_ids);
            graph.sync_current_pattern_mod_routes();
        }
        {
            let track_count = self.tracks.len();
            let mut graph = self.graph_controller();
            for track_idx in 0..track_count {
                graph.apply_track_output_routing(track_idx);
                graph.apply_track_bus_sends(track_idx);
            }
        }
        self.set_reverb_param_unrecorded(0, reverb.size);
        self.set_reverb_param_unrecorded(1, reverb.brightness);
        self.set_reverb_param_unrecorded(2, reverb.replace);
        let mut macro_engine = crate::macro_engine::MacroEngine::default();
        let mut restored_values = Vec::with_capacity(macros.len());
        for project_macro in macros {
            let macro_definition = crate::macro_engine::Macro::try_from(project_macro)
                .map_err(|error| format!("invalid persisted macro: {error:?}"))?;
            restored_values.push((macro_definition.id, macro_definition.value));
            macro_engine
                .insert_macro(macro_definition)
                .map_err(|error| format!("invalid persisted macro id: {error:?}"))?;
        }
        macro_engine.ensure_next_id_at_least(next_macro_id);
        for (id, value) in restored_values {
            macro_engine.set_value(id, value);
        }
        self.macro_engine = macro_engine;
        // The new engine holds no scene push; a replay owner from the old
        // project would otherwise only send values to a push never begun.
        self.scene_push_owner = super::scene_push_lane::ScenePushOwner::Idle;
        self.restore_project_device_instances(&device_instances)?;
        self.push_all_restored_defaults();
        self.push_all_delay_bpm();

        if !self.tracks.is_empty() {
            self.clamp_cursor_to_steps();
        }

        self.current_project_name = Some(pending.name.clone());
        if let Err(error) = crate::recent_projects::record(&pending.name) { eprintln!("Could not update recent projects: {error}"); }
        let evaluated_scratch = scratch
            .evaluated_buffer
            .unwrap_or_else(|| scratch.buffer.clone());
        self.editor.scratch_buffer = scratch.buffer;
        self.editor.views_state = views;
        self.editor.scratch_cursor = (scratch.cursor_row, scratch.cursor_col);
        self.editor.scratch_runtime = None;
        // Instances before the scratch replays: their kinds register as the
        // scratch imports the defining modules, and the UI publishes each
        // instance once its kind is known (instance-kinds spec §5).
        self.replace_instances(instances);
        self.state.set_scratch_source(evaluated_scratch);
        self.clear_project_authored_processes();
        // Expr cards store their body: recompile every one this project holds
        // (docs/expr-process-spec.md §2.1). A body that no longer compiles
        // leaves its slot inert and says why on the card.
        for (source, error) in crate::lisp_host::sync_expr_process_classes(&self.state) {
            eprintln!("[expr] project body does not compile ({error}): {source}");
        }
        self.clear_control_hooks();
        let repaired_sidechains = self.repair_stale_sidechain_effect_slots()?;
        let status = if pending.fallback_samples > 0 {
            format!(
                "Opened project '{}' with {} fallback sample{}",
                pending.name,
                pending.fallback_samples,
                if pending.fallback_samples == 1 {
                    ""
                } else {
                    "s"
                }
            )
        } else {
            format!("Opened project '{}'", pending.name)
        };
        let status = if repaired_sidechains > 0 {
            format!("{status}; repaired {repaired_sidechains} sidechain effect route")
        } else {
            status
        };
        let status = if pending.migration_notes.is_empty() {
            status
        } else {
            format!("{status}; {}", pending.migration_notes.join("; "))
        };
        eprintln!("project-load: finish complete status={status}");
        // Effect slots restore before the full track list settles, so any
        // FxSidechain enum (Compressor, Filterbank FM/AM sources) may still
        // hold its "off"-only placeholder labels — re-patch with the loaded
        // track names.
        self.refresh_effect_sidechain_labels();
        self.ui.recording = false;
        self.recording_history = None;
        self.history.reset();
        self.device_registry.clear();
        self.history.mark_saved();
        self.editor.status_message = Some((status, Instant::now()));
        self.editor.pending_project_load = None;
        Ok(())
    }

    /// The sample each rack sampler slot of one saved pattern holds, loaded,
    /// positional over `[track][slot]`. `None` means "the slot holds the live
    /// graph's sample": a slot naming the live slot's sample needs no load,
    /// and a slot whose sample resolves nowhere falls back to it (counted).
    ///
    /// Scenes and rack clips each keep their own sample per slot, so binding
    /// every pattern to the live slot's buffer would play the scene that was
    /// current at save time everywhere — and the next save writes it back.
    fn load_project_rack_slot_samples(
        &mut self,
        rack_tracks: &[Option<crate::project::ProjectRackTrackPattern>],
        num_tracks: usize,
        sample_assets: &mut std::collections::HashMap<PathBuf, ProjectSampleAsset>,
        fallback_count: &mut usize,
    ) -> Result<Vec<Vec<Option<(i32, String, u32)>>>, String> {
        let mut samples = Vec::with_capacity(num_tracks);
        for track_idx in 0..num_tracks {
            let live_slots = (self.graph.track_instrument_types.get(track_idx)
                == Some(&InstrumentType::Rack))
                .then(|| self.state.live_rack_track_snapshot(track_idx))
                .flatten()
                .map(|rack| rack.slots)
                .unwrap_or_default();
            let saved_slots = rack_tracks
                .get(track_idx)
                .and_then(Option::as_ref)
                .map(|rack| rack.slots.as_slice())
                .unwrap_or_default();
            let mut track_samples = Vec::with_capacity(live_slots.len());
            for (slot_idx, live_slot) in live_slots.iter().enumerate() {
                let saved = saved_slots.get(slot_idx).filter(|saved| {
                    live_slot.instrument_type == InstrumentType::Sampler
                        && matches!(saved.instrument_type, crate::project::ProjectInstrumentType::Sampler)
                });
                let Some(saved) = saved else {
                    track_samples.push(None);
                    continue;
                };
                let saved_name = saved
                    .sample_name
                    .as_deref()
                    .map(str::trim)
                    .filter(|name| !name.is_empty());
                let saved_path = saved
                    .sample_path
                    .as_deref()
                    .map(|path| crate::app_paths::resolve_sample_ref(Path::new(path)));
                let live_name = live_slot.sample_id.as_ref().map(|(_, name, _)| name.as_str());
                if saved_path.is_none() && (saved_name.is_none() || saved_name == live_name) {
                    track_samples.push(None);
                    continue;
                }
                let resolved = saved_path.filter(|path| path.is_file()).or_else(|| {
                    let name = saved_name?;
                    self.sample_path_registry
                        .get(name)
                        .cloned()
                        .or_else(|| crate::sample_db::unique_sample_path_for_title(name))
                        .or_else(|| self.resolve_sample_path_by_name(name))
                });
                let Some(path) = resolved else {
                    eprintln!(
                        "project-load: couldn't resolve rack sample '{}' for track {} slot {}; \
                         keeping the live slot's sample",
                        saved_name.unwrap_or_default(),
                        track_idx + 1,
                        slot_idx + 1,
                    );
                    *fallback_count += 1;
                    track_samples.push(None);
                    continue;
                };
                let asset = self
                    .load_project_sample_asset(sample_assets, &path)
                    .map_err(|error| {
                        format!(
                            "Failed to load rack sample '{}' for track {} slot {}: {error}",
                            path.display(),
                            track_idx + 1,
                            slot_idx + 1,
                        )
                    })?;
                let name = saved_name
                    .map(str::to_string)
                    .or_else(|| crate::sample_db::display_title_for_sample_path(&path))
                    .unwrap_or_else(|| asset.decoded_name.clone());
                self.register_loaded_sample_path(&name, asset.buffer_id, path);
                track_samples.push(Some((asset.buffer_id, name, asset.sample_rate)));
            }
            samples.push(track_samples);
        }
        Ok(samples)
    }

    fn rebind_project_rack_tracks_to_graph(
        &self,
        rack_tracks: Vec<Option<crate::project::ProjectRackTrackPattern>>,
        slot_samples: &[Vec<Option<(i32, String, u32)>>],
        num_tracks: usize,
    ) -> Vec<Option<RackTrackSnapshot>> {
        let live_rack_tracks = self.state.pattern.rack_tracks.lock().unwrap();
        (0..num_tracks)
            .map(|track_idx| {
                if self.graph.track_instrument_types.get(track_idx) != Some(&InstrumentType::Rack) {
                    return None;
                }
                let graph_rack = live_rack_tracks.get(track_idx).cloned().flatten()?;
                let mut saved_rack = rack_tracks
                    .get(track_idx)
                    .cloned()
                    .flatten()
                    .map(RackTrackSnapshot::from)
                    .unwrap_or_else(|| graph_rack.clone());
                let mut rebound_slots = Vec::with_capacity(graph_rack.slots.len());
                for (slot_idx, graph_slot) in graph_rack.slots.iter().enumerate() {
                    let mut slot = saved_rack
                        .slots
                        .get(slot_idx)
                        .cloned()
                        .unwrap_or_else(|| graph_slot.clone());
                    slot.instrument_type = graph_slot.instrument_type;
                    slot.track_sound_state.engine_id = graph_slot.track_sound_state.engine_id;
                    slot.sample_id = slot_samples
                        .get(track_idx)
                        .and_then(|slots| slots.get(slot_idx))
                        .cloned()
                        .flatten()
                        .or_else(|| graph_slot.sample_id.clone());
                    match graph_slot.instrument_type {
                        InstrumentType::Sampler => {
                            let desc = EffectDescriptor::builtin_sampler();
                            slot.instrument_slot.sync_to_descriptor_with_modulator(
                                &desc,
                                graph_slot.instrument_slot.node_id,
                                graph_slot.instrument_slot.modulator_node_id,
                            );
                        }
                        InstrumentType::Custom => {
                            slot.instrument_run_mode = graph_slot.instrument_run_mode;
                            // Restore this pattern's own saved values against the
                            // live descriptor, exactly as a plain instrument track
                            // does. A saved layout that differs from the live one
                            // (params appended since, e.g. the keytrack settings)
                            // must still keep its per-scene values: replacing them
                            // with the live slot's gave every scene the one sound.
                            let saved_instrument = rack_tracks
                                .get(track_idx)
                                .and_then(Option::as_ref)
                                .and_then(|rack| rack.slots.get(slot_idx))
                                .map(|saved| &saved.instrument_slot)
                                .filter(|saved| saved.num_params > 0);
                            if let (Some(saved), Some(desc)) =
                                (saved_instrument, self.rack_slot_descriptor(graph_slot))
                            {
                                slot.instrument_slot = project_custom_instrument_slot_into_synced_snapshot(
                                    saved.clone(),
                                    desc,
                                    graph_slot.instrument_slot.node_id,
                                    graph_slot.instrument_slot.modulator_node_id,
                                );
                            } else {
                                slot.instrument_slot.node_id = graph_slot.instrument_slot.node_id;
                                slot.instrument_slot.modulator_node_id =
                                    graph_slot.instrument_slot.modulator_node_id;
                                slot.instrument_slot.param_node_indices =
                                    graph_slot.instrument_slot.param_node_indices.clone();
                                slot.instrument_slot.param_node_spans =
                                    graph_slot.instrument_slot.param_node_spans.clone();
                                slot.instrument_slot.transport_phase_param_idx =
                                    graph_slot.instrument_slot.transport_phase_param_idx;
                                slot.instrument_slot.num_params = graph_slot.instrument_slot.num_params;
                                if slot.instrument_slot.defaults.len()
                                    != graph_slot.instrument_slot.defaults.len()
                                {
                                    slot.instrument_slot.defaults =
                                        graph_slot.instrument_slot.defaults.clone();
                                }
                                let num_params = slot.instrument_slot.num_params as usize;
                                slot.instrument_slot.plocks.truncate_params(num_params);
                                slot.instrument_slot.rebuild_lock_param_ids();
                            }
                        }
                        InstrumentType::Empty | InstrumentType::Audio | InstrumentType::Modulator | InstrumentType::Rack => {}
                    }
                    slot.effect_descriptors = graph_slot.effect_descriptors.clone();
                    slot.custom_effect_names = graph_slot.custom_effect_names.clone();
                    slot.effect_slots.resize_with(
                        crate::lisp_host::MAX_CUSTOM_FX,
                        crate::effects::EffectSlotSnapshot::new_empty,
                    );
                    for effect_idx in 0..crate::lisp_host::MAX_CUSTOM_FX {
                        let graph_effect = &graph_slot.effect_slots[effect_idx];
                        let descriptor = &graph_slot.effect_descriptors[effect_idx];
                        if graph_effect.node_id == 0 {
                            slot.effect_slots[effect_idx] =
                                crate::effects::EffectSlotSnapshot::new_empty();
                        } else {
                            slot.effect_slots[effect_idx].sync_to_descriptor_with_modulator(
                                descriptor,
                                graph_effect.node_id,
                                graph_effect.modulator_node_id,
                            );
                        }
                    }
                    rebound_slots.push(slot);
                }
                saved_rack.slots = rebound_slots;
                let slots = &saved_rack.slots;
                for rack_macro in &mut saved_rack.macros {
                    rack_macro.mappings.retain_mut(|mapping| {
                        let (descriptor, param, param_index) = match &mut mapping.target {
                            crate::sequencer::RackMacroTarget::SlotParam { .. } => return true,
                            crate::sequencer::RackMacroTarget::SlotInstrumentParam {
                                slot, param, param_index,
                            } => (
                                slots.get(*slot)
                                    .and_then(|slot| self.rack_slot_instrument_descriptor(slot)),
                                param,
                                param_index,
                            ),
                            crate::sequencer::RackMacroTarget::SlotEffectParam {
                                slot, effect_slot, param, param_index,
                            } => (
                                slots.get(*slot)
                                    .and_then(|slot| slot.effect_descriptors.get(*effect_slot))
                                    .cloned(),
                                param,
                                param_index,
                            ),
                            crate::sequencer::RackMacroTarget::SequencerParam { .. } => return true,
                        };
                        // Only a genuinely ambiguous legacy name is dropped.
                        // A descriptor that is not loadable here (an engine that
                        // failed to compile, a nested rack) keeps the saved
                        // mapping untouched, exactly as before namespacing.
                        let Some(descriptor) = descriptor else { return true };
                        match descriptor.resolve_persisted_param_name(param) {
                            crate::effects::PersistedParamNameResolution::Unique(index) => {
                                *param = descriptor.params[index].name.clone();
                                *param_index = index;
                                true
                            }
                            crate::effects::PersistedParamNameResolution::Ambiguous(
                                candidates,
                            ) => {
                                eprintln!(
                                    "project rack macro mapping: dropped ambiguous legacy parameter '{param}' (candidates: {})",
                                    candidates.join(", ")
                                );
                                false
                            }
                            crate::effects::PersistedParamNameResolution::Missing => true,
                        }
                    });
                }
                Some(saved_rack)
            })
            .collect()
    }

    pub(super) fn project_pattern_into_snapshot(
        &mut self,
        pattern: ProjectPattern,
        sample_assets: &mut std::collections::HashMap<PathBuf, ProjectSampleAsset>,
    ) -> Result<(PatternSnapshot, Vec<BusPatternSnapshot>, usize), String> {
        self.project_pattern_into_snapshot_with_policy(pattern, sample_assets, false)
    }

    pub(super) fn project_pattern_into_snapshot_with_policy(
        &mut self,
        pattern: ProjectPattern,
        sample_assets: &mut std::collections::HashMap<PathBuf, ProjectSampleAsset>,
        strict_samples: bool,
    ) -> Result<(PatternSnapshot, Vec<BusPatternSnapshot>, usize), String> {
        // Columns are read positionally as tracks; a compact pattern must
        // be widened first (`ProjectFile::expand_compact_patterns`).
        if !pattern.lane_tracks.is_empty() {
            return Err("internal: a compact project pattern reached the loader unexpanded".into());
        }
        let num_tracks = self.tracks.len();
        let mut sample_ids = Vec::with_capacity(num_tracks);
        let mut fallback_count = 0;
        for track_idx in 0..num_tracks {
            if self.is_sampler_track(track_idx) {
                let saved_path = pattern
                    .sample_paths
                    .get(track_idx)
                    .and_then(|path| path.as_ref())
                    .map(|path| crate::app_paths::resolve_sample_ref(Path::new(path)));
                let saved_name = pattern
                    .sample_names
                    .get(track_idx)
                    .cloned()
                    .unwrap_or_default();

                // Full-width take chunks only populate their owning lane. Empty
                // sampler lanes are intentionally unbound, not missing assets
                // to be replaced with an arbitrary file from the sample tree.
                if saved_path.is_none() && saved_name.trim().is_empty() {
                    sample_ids.push((-1, String::new(), self.graph.sample_rate));
                    continue;
                }

                if strict_samples && saved_path.as_ref().is_none_or(|path| !path.is_file()) {
                    return Err(format!("Export cannot reopen sample for track {}: {}",
                        track_idx + 1, saved_path.as_ref().map(|path| path.display().to_string())
                            .unwrap_or_else(|| format!("missing path for '{saved_name}'"))));
                }
                let resolved_path = saved_path
                    .as_ref()
                    .filter(|path| path.exists())
                    .cloned()
                    .or_else(|| {
                        if saved_name.is_empty() {
                            None
                        } else {
                            self.sample_path_registry
                                .get(&saved_name)
                                .cloned()
                                .or_else(|| self.resolve_sample_path_by_name(&saved_name))
                        }
                    });

                // A moved or renamed asset must never make the project
                // unopenable: leave the lane unbound (as an empty lane is) and
                // count it so the load reports the substitution.
                let Some(path_buf) = resolved_path else {
                    let reference = saved_path
                        .as_ref()
                        .map(|path| format!("path '{}'", path.display()))
                        .unwrap_or_else(|| format!("name '{saved_name}'"));
                    eprintln!(
                        "project-load: couldn't resolve saved sample {reference} for track {}; leaving lane unbound",
                        track_idx + 1,
                    );
                    fallback_count += 1;
                    sample_ids.push((-1, String::new(), self.graph.sample_rate));
                    continue;
                };
                let asset = self
                    .load_project_sample_asset(sample_assets, &path_buf)
                    .map_err(|error| {
                        format!(
                            "Failed to load sample '{}' for track {}: {}",
                            path_buf.display(),
                            track_idx + 1,
                            error
                        )
                    })?;
                let buffer_id = asset.buffer_id;
                let sample_rate = asset.sample_rate;
                let sample_name = crate::sample_db::display_title_for_sample_path(&path_buf)
                    .or_else(|| {
                        let saved_name = saved_name.trim();
                        (!saved_name.is_empty()).then(|| saved_name.to_string())
                    })
                    .unwrap_or(asset.decoded_name);
                if saved_path.as_ref() != Some(&path_buf) {
                    fallback_count += 1;
                }
                self.register_loaded_sample_path(&sample_name, buffer_id, path_buf);
                sample_ids.push((buffer_id, sample_name, sample_rate));
            } else {
                sample_ids.push((-1, String::new(), self.graph.sample_rate));
            }
        }

        let crate::project::ProjectPattern {
            track_bits,
            neural_reset_bits,
            step_data,
            track_params,
            effect_slots,
            midi_fx_slots,
            sequencer_slots,
            instrument_slots,
            instrument_base_note_offsets,
            track_sound_states,
            chord_snapshots,
            chord_duration_snapshots,
            chord_delay_snapshots,
            timebase_plock_snapshots,
            bar_transpose_snapshots,
            swing_plock_snapshots,
            swing_resolution_plock_snapshots,
            track_send_plock_snapshots,
            bus_patterns,
            mod_connections,
            neural_networks,
            graph_overrides,
            scene_slots,
            instrument_types: _,
            instrument_run_modes,
            sample_paths: pattern_sample_paths,
            sample_names: _,
            rack_tracks,
            process_chains,
            project_process_lane_overrides,
            project_process_chain,
            plock_variant_registries,
            key_lock_variant_registries,
            lane_tracks: _,
        } = pattern;
        let bus_patterns = bus_patterns
            .into_iter()
            .map(project_bus_pattern_snapshot_to_ui)
            .collect();

        // Pre-extract attack/release for sampler instrument slot migration
        // before track_params is consumed by into_iter().
        let sampler_attack_release: Vec<(f32, f32)> = track_params
            .iter()
            .map(|tp| (tp.attack_ms, tp.release_ms))
            .collect();
        let midi_fx_chains: Vec<Vec<String>> = track_params
            .iter()
            .map(|tp| tp.midi_fx_chain.clone())
            .collect();

        let mut snapshot = PatternSnapshot {
            track_bits,
            neural_reset_bits,
            step_data,
            track_params: track_params.into_iter().map(Into::into).collect(),
            effect_slots: effect_slots
                .into_iter()
                .enumerate()
                .map(|(track_idx, slots)| {
                    slots
                        .into_iter()
                        .enumerate()
                        .map(|(slot_idx, slot)| {
                            if let Some(desc) = self
                                .graph
                                .effect_descriptors
                                .get(track_idx)
                                .and_then(|descs| descs.get(slot_idx))
                            {
                                project_track_effect_slot_into_synced_snapshot(
                                    slot,
                                    desc,
                                    &self.state.pattern.effect_chains[track_idx][slot_idx],
                                )
                            } else {
                                let node_id = self.state.pattern.effect_chains[track_idx][slot_idx]
                                    .node_id
                                    .load(Ordering::Relaxed);
                                slot.into_snapshot_with_node_id(node_id)
                            }
                        })
                        .collect()
                })
                .collect(),
            midi_fx_slots: (0..num_tracks)
                .map(|track_idx| {
                    midi_fx_slots
                        .get(track_idx)
                        .cloned()
                        .unwrap_or_default()
                        .into_iter()
                        .enumerate()
                        .map(|(slot_idx, slot)| {
                            project_midi_fx_slot_into_synced_snapshot(
                                slot,
                                midi_fx_chains
                                    .get(track_idx)
                                    .and_then(|chain| chain.get(slot_idx))
                                    .map(String::as_str),
                            )
                        })
                        .collect()
                })
                .collect(),
            sequencer_slots: (0..num_tracks)
                .map(|track_idx| {
                    sequencer_slots
                        .get(track_idx)
                        .cloned()
                        .unwrap_or_default()
                        .into_iter()
                        .map(|saved_slot| {
                            let fallback_name = saved_slot.kind.display_name().to_string();
                            match self.hydrate_project_sequencer_slot(saved_slot.clone()) {
                                Ok(hydrated) => hydrated,
                                Err(error) => {
                                    eprintln!(
                                        "Project load: failed to hydrate sequencer '{fallback_name}' on track {}: {error}",
                                        track_idx + 1
                                    );
                                    saved_slot.into_snapshot_placeholder()
                                }
                            }
                        })
                        .collect()
                })
                .collect(),
            instrument_slots: (0..num_tracks)
                .map(|track_idx| {
                    let node_id = self.state.pattern.instrument_slots[track_idx]
                        .node_id
                        .load(Ordering::Relaxed);
                    let modulator_node_id = self.state.pattern.instrument_slots[track_idx]
                        .modulator_node_id
                        .load(Ordering::Relaxed);
                    if self.graph.track_instrument_types.get(track_idx)
                        == Some(&InstrumentType::Rack)
                    {
                        crate::effects::EffectSlotSnapshot::new_empty()
                    } else if self.is_sampler_track(track_idx) {
                        let mut saved_slot =
                            instrument_slots.get(track_idx).cloned().unwrap_or_else(|| {
                                crate::project::ProjectEffectSlot {
                                    num_params: 0,
                                    defaults: Vec::new(),
                                    plocks: crate::effects::StepLockRows::default(),
                                    plock_param_ids: crate::effects::StepLockRows::default(),
                                    key_locks: std::collections::BTreeMap::new(),
                                    key_lock_param_ids: std::collections::BTreeMap::new(),
                                    tensor_params: Vec::new(),
                                    param_node_indices: Vec::new(),
                                    param_node_spans: Vec::new(),
                                    ir: None,
                                    table: None,
                                    sampler_slice_edits: None,
                                }
                            });
                        // Validate the edits against the sample *this pattern*
                        // saved, not against whatever is bound to the live
                        // track right now: during a load `sampler_paths` still
                        // reflects the previous project, and across scenes two
                        // patterns on one track routinely hold different
                        // samples. Only fall back to the live binding when the
                        // pattern saved no path of its own.
                        let resolved_sample_path = pattern_sample_paths
                            .get(track_idx)
                            .and_then(|path| path.clone())
                            .map(PathBuf::from)
                            .or_else(|| self.sampler_path_for_track(track_idx));
                        let sample_path = resolved_sample_path
                            .as_ref()
                            .map(|path| path.to_string_lossy());
                        saved_slot
                            .discard_slice_edits_for_other_sample(sample_path.as_deref());
                        if saved_slot.num_params >= 4 {
                            // Sampler params already saved; sync to pick up params added after
                            // the project was written, such as enabled.
                            let sampler_desc = crate::effects::EffectDescriptor::builtin_sampler();
                            project_slot_into_synced_snapshot_with_modulator(
                                saved_slot,
                                &sampler_desc,
                                node_id,
                                modulator_node_id,
                            )
                        } else {
                            // Old project: migrate attack/release from TrackParams
                            let sampler_desc = crate::effects::EffectDescriptor::builtin_sampler();
                            let mut defaults: Vec<f32> =
                                sampler_desc.params.iter().map(|p| p.default).collect();
                            let (attack, release) = sampler_attack_release
                                .get(track_idx)
                                .copied()
                                .unwrap_or((0.0, 0.0));
                            defaults[0] = attack;
                            defaults[1] = release;
                            // start=0.0, end=1.0 already set from defaults
                            crate::effects::EffectSlotSnapshot {
                                node_id,
                                modulator_node_id,
                                num_params: defaults.len() as u32,
                                defaults,
                                plocks: crate::effects::StepLockRows::default(),
                                plock_param_ids: crate::effects::StepLockRows::default(),
                                key_locks: std::collections::BTreeMap::new(),
                                key_lock_param_ids: std::collections::BTreeMap::new(),
                                tensor_params: Vec::new(),
                                param_node_indices: sampler_desc
                                    .params
                                    .iter()
                                    .map(|p| p.node_param_idx)
                                    .collect(),
                                param_node_spans: sampler_desc
                                    .params
                                    .iter()
                                    .map(|p| p.node_param_span.max(1))
                                    .collect(),
                                instrument_voice_controls: None,
                                transport_phase_param_idx: sampler_desc
                                    .transport_phase_param_idx()
                                    .unwrap_or(crate::effects::NO_TRANSPORT_PHASE_PARAM),
                                ir: None,
                                table: None,
                                sampler_slice_edits: None,
                            }
                        }
                    } else {
                        let desc = self.graph.instrument_descriptors[track_idx].clone();
                        let slot = instrument_slots.get(track_idx).cloned().unwrap_or_else(|| {
                            crate::project::ProjectEffectSlot {
                                num_params: 0,
                                defaults: Vec::new(),
                                plocks: crate::effects::StepLockRows::default(),
                                plock_param_ids: crate::effects::StepLockRows::default(),
                                key_locks: std::collections::BTreeMap::new(),
                                key_lock_param_ids: std::collections::BTreeMap::new(),
                                tensor_params: Vec::new(),
                                param_node_indices: Vec::new(),
                                param_node_spans: Vec::new(),
                                ir: None,
                                table: None,
                                sampler_slice_edits: None,
                            }
                        });
                        if slot.num_params == 0 {
                            crate::effects::EffectSlotSnapshot::capture(
                                &self.state.pattern.instrument_slots[track_idx],
                            )
                        } else {
                            // Sync against the current descriptor so old projects inherit params
                            // added after save, while remapping custom-instrument params across
                            // the inserted enabled slot.
                            project_custom_instrument_slot_into_synced_snapshot(
                                slot,
                                &desc,
                                node_id,
                                modulator_node_id,
                            )
                        }
                    }
                })
                .collect(),
            instrument_base_note_offsets,
            track_sound_states: track_sound_states
                .into_iter()
                .enumerate()
                .map(|(track_idx, sound)| {
                    let engine_id = self
                        .graph
                        .track_engine_ids
                        .get(track_idx)
                        .and_then(|id| *id);
                    sound.into_track_sound_state(engine_id)
                })
                .collect(),
            sample_ids,
            chord_snapshots: chord_snapshots
                .into_iter()
                .zip(
                    chord_duration_snapshots
                        .into_iter()
                        .chain(std::iter::repeat_with(|| vec![Vec::new(); MAX_STEPS])),
                )
                .zip(
                    chord_delay_snapshots
                        .into_iter()
                        .chain(std::iter::repeat_with(|| vec![Vec::new(); MAX_STEPS])),
                )
                .map(|((steps, durations), delays)| {
                    chord_snapshot_from_steps_durations_and_delays(steps, durations, delays)
                })
                .collect(),
            timebase_plock_snapshots: timebase_plock_snapshots
                .into_iter()
                .map(|steps| {
                    let mut snapshot = [None; MAX_STEPS];
                    for (idx, value) in steps.into_iter().take(MAX_STEPS).enumerate() {
                        snapshot[idx] = value;
                    }
                    snapshot
                })
                .collect(),
            bar_transpose_snapshots: bar_transpose_snapshots
                .into_iter()
                .map(|bars| {
                    let mut snapshot = [0.0f32; BARS_PER_PATTERN];
                    for (idx, value) in bars.into_iter().take(BARS_PER_PATTERN).enumerate() {
                        snapshot[idx] = value;
                    }
                    snapshot
                })
                .collect(),
            swing_plock_snapshots: swing_plock_snapshots
                .into_iter()
                .map(|steps| {
                    let mut snapshot = [None; MAX_STEPS];
                    for (idx, value) in steps.into_iter().take(MAX_STEPS).enumerate() {
                        snapshot[idx] = value;
                    }
                    snapshot
                })
                .collect(),
            swing_resolution_plock_snapshots: swing_resolution_plock_snapshots
                .into_iter()
                .map(|steps| {
                    let mut snapshot = [None; MAX_STEPS];
                    for (idx, value) in steps.into_iter().take(MAX_STEPS).enumerate() {
                        snapshot[idx] = value;
                    }
                    snapshot
                })
                .collect(),
            track_send_plock_snapshots: track_send_plock_snapshots
                .into_iter()
                .map(|steps| steps.into_iter().take(MAX_STEPS).map(|sends| {
                    sends.into_iter().map(Into::into).collect()
                }).chain(std::iter::repeat_with(Vec::new)).take(MAX_STEPS).collect())
                .collect(),
            instrument_types: self.graph.track_instrument_types.clone(),
            instrument_run_modes: instrument_run_modes
                .into_iter()
                .map(CustomInstrumentRunMode::from)
                .collect(),
            mod_connections: mod_connections.into_iter().map(Into::into).collect(),
            neural_networks,
            graph_overrides,
            scene_slots: crate::sequencer::SceneSlotStore::from_values(scene_slots)?,
            rack_tracks: {
                let slot_samples = self.load_project_rack_slot_samples(
                    &rack_tracks,
                    num_tracks,
                    sample_assets,
                    &mut fallback_count,
                )?;
                self.rebind_project_rack_tracks_to_graph(rack_tracks, &slot_samples, num_tracks)
            },
            process_chains,
            project_process_lane_overrides,
            project_process_chain,
            plock_variant_registries,
            key_lock_variant_registries,
        };
        snapshot.normalize_track_count(num_tracks, &self.graph.effect_descriptors);
        snapshot.refresh_process_binding_param_ids(
            &self.graph.effect_descriptors,
            &self.graph.instrument_descriptors,
        );
        refresh_neural_output_override_param_ids(&mut snapshot);

        Ok((snapshot, bus_patterns, fallback_count))
    }

    pub fn push_all_restored_defaults(&mut self) {
        self.push_all_restored_defaults_except(0);
    }

    /// `push_all_restored_defaults` sparing the lanes in `hold_mask`.
    ///
    /// The song row mirror holds back lanes whose sound the row does not
    /// change (takes spec §17.3's gap hold): their mirror still carries the
    /// borrowed sound, so re-pushing it is at best redundant, and the
    /// instrument/effect DEFAULTS half actively flattens the p-locks of a
    /// note that is still ringing across the boundary — the same stomp the
    /// sampler/custom-instrument exemptions already avoid.
    pub fn push_all_restored_defaults_except(&mut self, hold_mask: u64) {
        let scene_macro_touched = self.sync_scene_backed_macros();
        let state = Arc::clone(&self.state);
        let effect_descriptors = &self.graph.effect_descriptors;
        let instrument_descriptors = &self.graph.instrument_descriptors;
        let buses = &self.buses;
        self.macro_engine.revalidate_mappings(|scope, target| {
            resolve_live_macro_target(
                &state,
                effect_descriptors,
                instrument_descriptors,
                buses,
                scope,
                target,
            )
        });
        self.state
            .publish_macro_overrides(self.macro_engine.override_snapshot());
        let bus_macro_touched: Vec<_> = scene_macro_touched
            .into_iter()
            .filter(|(scope, _)| matches!(scope, crate::macro_engine::ParamScope::Bus(_)))
            .collect();
        if !bus_macro_touched.is_empty() {
            self.send_macro_targets(bus_macro_touched);
        }

        self.push_master_volume();
        for track_idx in 0..self.tracks.len() {
            if track_idx < 64 && hold_mask >> track_idx & 1 == 1 {
                continue;
            }
            self.push_track_volume(track_idx);
            self.push_track_pan(track_idx);
            self.push_track_mute(track_idx);
            self.push_send_gain(track_idx);
            self.graph_controller().apply_track_bus_sends(track_idx);
            for slot_idx in 0..self.state.pattern.effect_chains[track_idx].len() {
                let slot = &self.state.pattern.effect_chains[track_idx][slot_idx];
                let num_params = slot.num_params.load(Ordering::Relaxed) as usize;
                for param_idx in 0..num_params {
                    let value = slot.defaults.get(param_idx);
                    let host_control = self
                        .graph
                        .effect_descriptors
                        .get(track_idx)
                        .and_then(|slots| slots.get(slot_idx))
                        .and_then(|desc| desc.params.get(param_idx))
                        .and_then(|param| param.host_control.as_ref());
                    if matches!(
                        host_control,
                        Some(crate::effects::HostControl::FxSidechain { .. })
                    ) {
                        self.apply_effect_sidechain_selection(
                            track_idx,
                            slot_idx,
                            param_idx,
                            value.round().max(0.0) as usize,
                        );
                    } else {
                        self.send_effective_slot_param(track_idx, slot_idx, param_idx);
                    }
                }
            }
        }
        // Track output is scene-locked too: the restored pattern may route a
        // track to a different bus than the one whose edge is currently
        // wired. Diffed, so an unchanged route (every held lane included:
        // the hold means the lane's source did not change) is a no-op. Runs
        // before the solo pass, which derives solo audibility from routing.
        for track_idx in 0..self.tracks.len() {
            self.graph_controller().sync_track_output_routing(track_idx);
        }
        self.push_solo_mutes();
        self.push_all_restored_instrument_defaults_except(hold_mask);
        self.sync_all_sequencer_audio_runtimes();
        self.state.publish_scheduler_snapshot();
    }
}

/// Macro mappings historically stored either a parameter name or one of its
/// `:tag`/`@role` aliases, so they keep the legacy tag fallback on top of the
/// canonical-id/display-alias rule.
fn resolve_saved_macro_param_index(
    descriptor: &crate::effects::EffectDescriptor,
    saved_name: &str,
    context: &str,
) -> Option<usize> {
    match descriptor.resolve_param_index_by_tag_or_name(saved_name) {
        Ok(index) => index,
        Err(candidates) => {
            eprintln!(
                "{context}: dropped ambiguous legacy parameter '{saved_name}' (candidates: {})",
                candidates.join(", ")
            );
            None
        }
    }
}

fn resolve_saved_param_index(
    descriptor: &crate::effects::EffectDescriptor,
    saved_name: &str,
    context: &str,
) -> Option<usize> {
    match descriptor.resolve_persisted_param_name(saved_name) {
        crate::effects::PersistedParamNameResolution::Unique(index) => Some(index),
        crate::effects::PersistedParamNameResolution::Ambiguous(candidates) => {
            eprintln!(
                "{context}: dropped ambiguous legacy parameter '{saved_name}' (candidates: {})",
                candidates.join(", ")
            );
            None
        }
        crate::effects::PersistedParamNameResolution::Missing => None,
    }
}

fn apply_instrument_preset_to_container_slot(
    slot: &mut crate::project::ProjectEffectSlot,
    base_note_offset: &mut f32,
    descriptor: &crate::effects::EffectDescriptor,
    preset: &crate::lisp_host::InstrumentPreset,
) {
    *base_note_offset = preset.base_note_offset;
    for (index, param) in descriptor.params.iter().enumerate() {
        if index < slot.defaults.len() {
            slot.defaults[index] = param.default;
        }
    }
    // Apply aliases first and canonical ids second, so a bank that happens to
    // contain both always treats the canonical value as authoritative.
    for canonical_pass in [false, true] {
        for (saved_name, value) in &preset.params {
            let is_canonical = descriptor.params.iter().any(|param| param.name == *saved_name);
            if is_canonical != canonical_pass {
                continue;
            }
            let Some(index) = resolve_saved_param_index(
                descriptor,
                saved_name,
                &format!("instrument preset '{}'", preset.name),
            ) else {
                continue;
            };
            if let (Some(param), Some(target)) =
                (descriptor.params.get(index), slot.defaults.get_mut(index))
            {
                *target = param.clamp(*value);
            }
        }
    }
    slot.key_locks.clear();
    slot.key_lock_param_ids.clear();
    for (&note, locks) in &preset.key_locks {
        let mut row = vec![None; descriptor.params.len()];
        for (param_name, value) in locks {
            let Some(index) = resolve_saved_param_index(
                descriptor,
                param_name,
                &format!("instrument preset '{}' key lock {note}", preset.name),
            ) else {
                continue;
            };
            if value.is_finite() {
                row[index] = Some(descriptor.params[index].clamp(*value));
            }
        }
        if row.iter().any(Option::is_some) {
            slot.key_locks.insert(note, row);
        }
    }
}

/// Canonical persisted project state used by undo/redo tests.
///
/// Serialization deliberately excludes runtime graph identities. The project
/// name, active scene/track, and scratch editor are normalized because they
/// are session or text-editor state rather than sequencer authoring state.
#[cfg(test)]
#[derive(Clone, PartialEq, Eq)]
pub(super) struct AuthoringStateSnapshot(Vec<u8>);

#[cfg(test)]
impl std::fmt::Debug for AuthoringStateSnapshot {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AuthoringStateSnapshot")
            .field("serialized_bytes", &self.0.len())
            .finish()
    }
}

#[cfg(test)]
impl AuthoringStateSnapshot {
    pub(super) fn first_difference(&self, other: &Self) -> Option<(usize, String, String)> {
        let index = self
            .0
            .iter()
            .zip(&other.0)
            .position(|(left, right)| left != right)
            .or_else(|| {
                (self.0.len() != other.0.len()).then_some(self.0.len().min(other.0.len()))
            })?;
        let start = index.saturating_sub(48);
        let left_end = (index + 48).min(self.0.len());
        let right_end = (index + 48).min(other.0.len());
        Some((
            index,
            String::from_utf8_lossy(&self.0[start..left_end]).into_owned(),
            String::from_utf8_lossy(&other.0[start..right_end]).into_owned(),
        ))
    }
}

#[cfg(test)]
impl App {
    pub(super) fn capture_authoring_state_snapshot(
        &mut self,
    ) -> Result<AuthoringStateSnapshot, String> {
        let mut project = self.capture_project("__authoring_state_snapshot__")?;
        project.name.clear();
        project.current_pattern = 0;
        project.current_track = None;
        project.scratch.buffer.clear();
        project.scratch.evaluated_buffer = None;
        project.scratch.cursor_row = 0;
        project.scratch.cursor_col = 0;
        serde_json::to_vec(&project)
            .map(AuthoringStateSnapshot)
            .map_err(|error| format!("could not serialize authoring-state snapshot: {error}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn effect_asset_restore_rejects_missing_references_for_every_host() {
        let engine = crate::audio::engine::init_headless_engine(48_000, 2).unwrap();
        let mut app = App::new(Arc::clone(&engine.state), engine.lg_ptr, engine.sample_rate,
            engine.buses.clone(), Arc::clone(&engine.master_recorder), engine.keyboard_tx.clone());
        let missing = format!("__missing-effect-asset-{}__", std::process::id());
        for result in [
            app.restore_conv_reverb_ir_track(0, 0, Some(&missing)),
            app.restore_conv_reverb_ir_bus(0, 0, Some(&missing)),
            app.restore_conv_reverb_ir_rack_slot_ref(0, 0, 0, Some(&missing)),
            app.restore_filter_table_track(0, 0, Some(&missing)),
            app.restore_filter_table_bus(0, 0, Some(&missing)),
            app.restore_filter_table_rack_slot(0, 0, 0, Some(&missing)),
        ] {
            let error = result.unwrap_err();
            assert!(error.contains(&missing) && error.contains("could not be resolved"), "{error}");
        }
        drop(app);
        unsafe { engine.destroy(); }
    }

    #[test]
    fn export_snapshot_includes_unsaved_edits_without_saving_project() {
        let engine = crate::audio::engine::init_headless_engine(48_000, 2).unwrap();
        let mut app = App::new(Arc::clone(&engine.state), engine.lg_ptr, engine.sample_rate,
            engine.buses.clone(), Arc::clone(&engine.master_recorder), engine.keyboard_tx.clone());
        app.graph_controller().add_blank_sampler_track().unwrap();
        let initial = app.capture_export_project().unwrap();
        assert_eq!(initial.name, "Untitled");
        assert!(app.current_project_name.is_none());

        let folder = tempfile::tempdir().unwrap();
        let saved_path = folder.path().join("song.json");
        let saved_bytes = serde_json::to_vec(&initial).unwrap();
        std::fs::write(&saved_path, &saved_bytes).unwrap();
        app.current_project_name = Some("Song".into());
        app.state.pattern.patterns[0].set_step_active(7, true);
        let saved_revision = app.history.saved_revision();
        let edited = app.capture_export_project().unwrap();
        assert_eq!(app.history.saved_revision(), saved_revision);
        assert_eq!(edited.name, "Song");
        assert_eq!(edited.patterns[0].track_bits[0][0] & (1 << 7), 1 << 7);
        assert_eq!(initial.patterns[0].track_bits[0][0] & (1 << 7), 0);
        assert_eq!(std::fs::read(&saved_path).unwrap(), saved_bytes);
        assert_eq!(app.current_project_name.as_deref(), Some("Song"));
        app.state.pattern.patterns[0].set_step_active(7, false);
        assert_eq!(edited.patterns[0].track_bits[0][0] & (1 << 7), 1 << 7);
        drop(app);
        unsafe { engine.destroy(); }
    }

    #[test]
    fn blank_sampler_project_and_sound_roundtrip_preserves_unassigned_sources() {
        let engine = crate::audio::engine::init_headless_engine(48_000, 2).unwrap();
        let lg = engine.lg_ptr;
        let mut app = App::new(engine.state, lg, engine.sample_rate,
            engine.buses, engine.master_recorder, engine.keyboard_tx);
        app.graph_controller().add_blank_sampler_track().unwrap();
        assert!(app.capture_sampler_source_path(i32::MAX, "unregistered").is_err());
        app.register_sample_path(&app.tracks[0].clone(), PathBuf::from("/unrelated-same-name.wav"));
        assert_eq!(app.capture_sampler_source_path(app.graph.track_buffer_ids[0], &app.tracks[0]).unwrap(), None);
        assert!(app.sampler_path_for_track(0).is_none());
        app.sample_path_registry.clear();
        let rack = app.graph_controller().add_empty_layer_rack_track().unwrap();
        let buffer = app.create_blank_sampler_buffer().unwrap();
        app.graph_controller().add_sampler_slot_to_rack_buffer(rack, buffer, 48_000, "").unwrap();
        app.state.pattern.patterns[0].set_step_active(7, true);
        let snapshot = app.capture_project("blank-samplers").unwrap();
        assert!(matches!(snapshot.tracks[0].kind, ProjectTrackKind::Sampler { sample_path: None }));
        assert!(snapshot.patterns[0].sample_paths[0].is_none());
        assert!(snapshot.patterns[0].sample_names[0].is_empty());
        let encoded = serde_json::to_value(&snapshot).unwrap();
        assert!(encoded["tracks"][0].get("sample_path").is_none());
        let restored: ProjectFile = serde_json::from_value(encoded).unwrap();
        app.queue_loaded_project("blank-samplers", restored).unwrap();
        let mut last_progress = 0.0;
        for _ in 0..100 {
            let Some((message, progress)) = app.pending_project_load_progress() else { break; };
            // The loading toast only ever moves forward and never reads done early.
            assert!(message.starts_with("Loading blank-samplers"), "{message}");
            assert!((last_progress..1.0).contains(&progress), "{last_progress} -> {progress}");
            last_progress = progress;
            app.advance_pending_project_load().unwrap();
            unsafe { crate::audiograph::prepare_graph_for_render(lg.0); }
        }
        assert!(last_progress > 0.5);
        assert!(!app.has_pending_project_load());
        assert_eq!(app.graph.track_instrument_types[0], InstrumentType::Sampler);
        assert!(app.sampler_path_for_track(0).is_none());
        assert!(app.state.pattern.patterns[0].is_active(7));
        let saved = app.capture_project("blank-samplers").unwrap();
        assert!(matches!(saved.tracks[0].kind, ProjectTrackKind::Sampler { sample_path: None }));
        let ProjectTrackKind::Rack { slots, .. } = &saved.tracks[rack].kind else { panic!("missing rack") };
        assert!(slots[0].sample_path.is_none());
        for track in [0, rack] {
            let sound = app.capture_track_as_container_preset(
                track, "Blank sampler", Vec::new(), String::new(),
            ).unwrap();
            let added = app.add_track_from_sound_preset(sound, "Blank sampler").unwrap();
            assert_eq!(app.graph.track_instrument_types[added], InstrumentType::Rack);
        }
        let mut output = [0.0_f32; 1024];
        unsafe { lg.process_next_block(output.as_mut_ptr(), 512); }
        assert!(output.iter().all(|sample| *sample == 0.0));
        // An explicit missing file must not be reinterpreted as a blank sampler.
        let mut missing = saved;
        missing.tracks[0].kind = ProjectTrackKind::Sampler {
            sample_path: Some("/missing-eseq-sampler-roundtrip.wav".into()),
        };
        app.queue_loaded_project("missing-sample", missing).unwrap();
        app.advance_pending_project_load().unwrap();
        assert!(app.advance_pending_project_load().unwrap_err().contains("Failed to resolve sample"));
        unsafe {
            crate::audiograph::engine_stop_workers();
            crate::audiograph::destroy_live_graph(lg.0);
        }
    }

    #[test]
    fn nonblocking_project_load_precompiles_dgen_dsp_in_background_with_monotonic_progress() {
        if !crate::lisp_host::dgenlisp_tool_path().exists() {
            eprintln!("skipping: DGenLisp tool not found");
            return;
        }
        let engine = crate::audio::engine::init_headless_engine(48_000, 1).unwrap();
        let mut app = App::new(
            Arc::clone(&engine.state),
            engine.lg_ptr,
            engine.sample_rate,
            engine.buses.clone(),
            Arc::clone(&engine.master_recorder),
            engine.keyboard_tx.clone(),
        );
        app.graph_controller()
            .add_blank_sampler_track()
            .expect("add sampler track");
        app.load_builtin_effect_to_slot_sync(
            0,
            crate::effects::BUILTIN_SLOT_COUNT,
            crate::effects::es_compressor::NAME,
        )
        .expect("install ES Compressor");
        let saved = app.capture_project("cold-precompile").expect("capture project");

        // Switch to a brand-new cold cache root so the reload must compile ES Compressor.
        let cold_root = std::env::temp_dir().join(format!(
            "eseq-project-precompile-cold-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        app.editor.dylib_cache =
            crate::lisp_host::dylib_cache::DylibCacheManager::new(cold_root.clone());

        app.queue_loaded_project("cold-precompile", saved)
            .expect("queue project load");
        let (initial_msg, initial_progress) = app
            .pending_project_load_progress()
            .expect("precompile progress should be present");
        assert!(initial_msg.starts_with("Loading cold-precompile"), "{initial_msg}");
        assert!(initial_msg.contains("compiling"), "{initial_msg}");
        assert_eq!(initial_progress, 0.0);

        // Existing track must remain intact while Precompile is still running.
        assert_eq!(app.tracks.len(), 1);

        let mut last_progress = 0.0f32;
        let mut saw_pending_precompile_poll = false;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while app.has_pending_project_load() {
            assert!(
                std::time::Instant::now() < deadline,
                "nonblocking project load timed out"
            );
            let (message, progress) = app
                .pending_project_load_progress()
                .expect("pending project load progress");
            assert!(message.starts_with("Loading cold-precompile"), "{message}");
            assert!(
                (last_progress..1.0).contains(&progress),
                "progress regressed: {last_progress} -> {progress} ({message})"
            );
            let still_precompiling = message.contains("compiling");
            last_progress = progress;
            app.advance_pending_project_load_nonblocking()
                .expect("nonblocking project load advance");
            unsafe {
                crate::audiograph::prepare_graph_for_render(engine.lg_ptr.0);
            }
            if still_precompiling
                && app
                    .pending_project_load_progress()
                    .is_some_and(|(m, _)| m.contains("compiling"))
            {
                saw_pending_precompile_poll = true;
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        }
        assert!(
            saw_pending_precompile_poll,
            "cold DGenLisp compile should yield non-blocking polls while running off-thread"
        );
        assert!(last_progress > 0.5);
        assert_eq!(
            app.graph.effect_descriptors[0][crate::effects::BUILTIN_SLOT_COUNT].name,
            crate::effects::es_compressor::NAME
        );

        unsafe {
            crate::audiograph::engine_stop_workers();
            crate::audiograph::destroy_live_graph(engine.lg_ptr.0);
        }
        let _ = std::fs::remove_dir_all(cold_root);
    }

    /// Bead eseq-jo7.21: a project switch used to leave the outgoing
    /// project's jaki sequencers, process instances and channels registered,
    /// so they kept scheduling under the incoming project. Package-level
    /// `def-process` classes are library declarations and must survive.
    #[test]
    fn project_switch_clears_project_authored_processes_but_keeps_package_defs() {
        use crate::app::AudioBuses;
        use crate::audiograph::LiveGraphPtr;
        use crate::recorder::MasterRecorder;
        use crate::sequencer::{default_empty_effect_chain, SequencerState};
        use std::sync::atomic::AtomicUsize;
        use std::sync::Mutex;

        let state = Arc::new(SequencerState::new(1, vec![default_empty_effect_chain()]));
        let mut runtime = eseqlisp::Runtime::new();
        let authoring = lisp_host::register_published_process_authoring_natives(
            &mut runtime,
            Arc::clone(&state),
            Arc::new(AtomicUsize::new(0)),
        );
        // The package layer: what `content/processes/builtin.lisp` contributes
        // at runtime construction, before any project source runs.
        runtime
            .eval_str(
                r#"(def-process package-veto
                     :in ((prob :float 0 1 :default 1))
                     :run (if (> (rand) (in :prob)) (veto!) nil))"#,
            )
            .expect("evaluate the package process library");
        authoring.mark_package_defs();

        // Project A authors its own class, an instance of it, and a channel.
        runtime
            .eval_str(
                r#"
                (def-process project-a-thing
                  :in ((amount :float 0 1 :default 0.5))
                  :run nil)
                (def a-chan (defchan a-chan 0.25))
                (def a-chain (processes :track 0 (project-a-thing :amount 0.75)))
                "#,
            )
            .expect("evaluate project A authoring source");
        state.publish_sequencer(crate::sequencer::PublishedSequencer {
            id: 7,
            name: "project-a-seq".to_string(),
            resolution: 0,
            tick_source: "(lambda () nil)".to_string(),
            requires: Vec::new(),
            graph: None,
            owner_rack: None,
            trigger_source: None,
            before_steps: false,
        });
        state.publish_scene_slot_declaration(
            "a-slot".to_string(),
            crate::process::ProcessLiteral::Number(1.0),
        );

        let published = state.published_process_authoring();
        assert!(
            published.defs.iter().any(|def| def.name == "project-a-thing"),
            "project A's def should be published before the switch"
        );
        assert!(
            !published.instances.is_empty() && !published.channels.is_empty(),
            "project A's instance and channel should be published before the switch"
        );

        let (keyboard_tx, _keyboard_rx) = std::sync::mpsc::channel();
        let mut app = App::new(
            Arc::clone(&state),
            LiveGraphPtr(std::ptr::null_mut()),
            44_100,
            AudioBuses {
                bus_l_id: 0,
                bus_r_id: 0,
                default_bus_nodes: Vec::new(),
                bus_effect_runtime: Arc::new(Mutex::new(Arc::new(Vec::new()))),
                reverb_bus_id: 0,
                reverb_node_id: 0,
            },
            Arc::new(MasterRecorder::new(44_100, 2)),
            keyboard_tx,
        );
        app.editor.ui_process_authoring = Some(authoring);

        app.clear_project_authored_processes();

        let published = state.published_process_authoring();
        assert_eq!(
            published
                .defs
                .iter()
                .map(|def| def.name.as_str())
                .collect::<Vec<_>>(),
            vec!["package-veto"],
            "only package definitions survive a project switch"
        );
        assert!(
            published.instances.is_empty()
                && published.channels.is_empty()
                && published.patches.is_empty()
                && published.conductors.is_empty(),
            "project A's live process state must not survive the switch"
        );
        assert!(
            state.published_sequencers().is_empty(),
            "project A's def-sequencer must not survive the switch"
        );
        assert!(
            state.published_scene_slot_declaration("a-slot").is_none(),
            "project A's defscene declaration must not survive the switch"
        );

        // The UI VM republishes from its own registry on the next authoring
        // call; project A must not reappear through that path.
        runtime
            .eval_str("(defchan b-chan 0.5)")
            .expect("evaluate project B authoring source");
        let published = state.published_process_authoring();
        assert_eq!(
            published
                .channels
                .iter()
                .filter_map(|channel| channel.name.as_deref())
                .collect::<Vec<_>>(),
            vec!["b-chan"],
            "republishing after the switch must not resurrect project A's channels"
        );
        assert!(
            published.instances.is_empty(),
            "republishing after the switch must not resurrect project A's instances"
        );
    }

    #[test]
    fn legacy_dgen_slot_migration_shifts_only_header_relative_indices() {
        let mut slot = project::ProjectEffectSlot {
            num_params: 4,
            defaults: vec![1.0, 0.5, 0.25, 0.7],
            plocks: vec![vec![None; 4]; 2].into(),
            plock_param_ids: vec![
                vec![
                    None,
                    Some(ParamNodeId {
                        logical_id: 11,
                        node_param_idx: 6,
                    }),
                    None,
                    // Modulator-relative index that happens to be small but
                    // does not match any effect-node index in this slot.
                    Some(ParamNodeId {
                        logical_id: 12,
                        node_param_idx: 64,
                    }),
                ],
                vec![None; 4],
            ].into(),
            key_locks: std::collections::BTreeMap::new(),
            key_lock_param_ids: std::collections::BTreeMap::from([(
                60,
                vec![
                    Some(ParamNodeId {
                        logical_id: 11,
                        node_param_idx: 9,
                    }),
                    None,
                    None,
                    None,
                ],
            )]),
            tensor_params: Vec::new(),
            // enabled param (4), two dgen cells (6, 9), one modulator param.
            param_node_indices: vec![4, 6, 9, crate::instruments::voice_modulator::MOD_PARAM_BASE + 3],
            param_node_spans: vec![1; 4],
            ir: None,
            table: None,
            sampler_slice_edits: None,
        };

        migrate_legacy_dgen_effect_slot(&mut slot);

        assert_eq!(
            slot.param_node_indices,
            vec![4, 10, 13, crate::instruments::voice_modulator::MOD_PARAM_BASE + 3]
        );
        assert_eq!(
            slot.plock_param_ids.cell(0, 1).copied(),
            Some(ParamNodeId {
                logical_id: 11,
                node_param_idx: 10,
            })
        );
        assert_eq!(
            slot.plock_param_ids.cell(0, 3).copied(),
            Some(ParamNodeId {
                logical_id: 12,
                node_param_idx: 64,
            }),
            "modulator-relative param id must not shift"
        );
        assert_eq!(
            slot.key_lock_param_ids[&60][0],
            Some(ParamNodeId {
                logical_id: 11,
                node_param_idx: 13,
            })
        );
    }

    #[test]
    fn dgen_hosted_effect_name_classification() {
        assert!(project_effect_name_is_dgen_hosted(Some("my-custom-fx")));
        assert!(project_effect_name_is_dgen_hosted(Some(
            "builtin:Convolution Reverb"
        )));
        assert!(project_effect_name_is_dgen_hosted(Some(
            "builtin:Filter Table"
        )));
        assert!(!project_effect_name_is_dgen_hosted(Some("builtin:EQ8")));
        assert!(!project_effect_name_is_dgen_hosted(Some("builtin:OTT")));
        assert!(!project_effect_name_is_dgen_hosted(None));
    }

    fn test_param(
        name: &str,
        default: f32,
        node_param_idx: u32,
    ) -> crate::effects::ParamDescriptor {
        crate::effects::ParamDescriptor {
            name: name.to_string(),
            min: 0.0,
            max: 1.0,
            default,
            kind: crate::effects::ParamKind::Continuous { unit: None },
            scaling: crate::effects::ParamScaling::Linear,
            node_param_idx,
            node_param_span: 1,
            percent_ratio: false,
            host_control: None,
            ui_metadata: None,
        }
    }

    #[test]
    fn instrument_preset_load_aliases_unique_legacy_names_and_drops_ambiguous_ones() {
        let mut descriptor = crate::effects::EffectDescriptor::builtin_filter();
        let namespaced = |name: &str, display_name: &str, node_param_idx: u32| {
            let mut param = test_param(name, 0.1, node_param_idx);
            param.ui_metadata = Some(crate::effects::ParamUiMetadata {
                group: name.split_once('.').map(|(group, _)| group.to_string()),
                env: None,
                role: None,
                tags: Vec::new(),
                asset_options: None,
                display_name: Some(display_name.to_string()),
            });
            param
        };
        descriptor.params = vec![
            namespaced("amp.attack", "attack", 0),
            namespaced("filter.cutoff", "cutoff", 1),
            namespaced("op1.index", "index", 2),
            namespaced("op2.index", "index", 3),
        ];
        let preset = crate::lisp_host::InstrumentPreset {
            id: "legacy".to_string(),
            name: "Legacy".to_string(),
            tags: Vec::new(),
            base_note_offset: 0.0,
            params: std::collections::BTreeMap::from([
                ("attack".to_string(), 0.2),
                ("cutoff".to_string(), 0.3),
                ("filter.cutoff".to_string(), 0.4),
                ("index".to_string(), 0.9),
            ]),
            key_locks: std::collections::BTreeMap::new(),
        };
        let mut slot = crate::project::ProjectEffectSlot {
            num_params: 4,
            defaults: vec![0.0; 4],
            ..crate::project::ProjectEffectSlot::default()
        };
        let mut base_note_offset = 0.0;

        apply_instrument_preset_to_container_slot(
            &mut slot, &mut base_note_offset, &descriptor, &preset,
        );

        assert_eq!(slot.defaults, vec![0.2, 0.4, 0.1, 0.1]);
    }

    #[test]
    fn instrument_preset_promotion_uses_saved_values_instead_of_captured_live_defaults() {
        let mut descriptor = crate::effects::EffectDescriptor::builtin_filter();
        descriptor.params = vec![
            test_param("cutoff", 0.25, 0),
            test_param("resonance", 0.1, 1),
        ];
        let mut params = std::collections::BTreeMap::new();
        params.insert("cutoff".to_string(), 0.8);
        let mut note_locks = std::collections::BTreeMap::new();
        note_locks.insert("resonance".to_string(), 0.65);
        let mut key_locks = std::collections::BTreeMap::new();
        key_locks.insert(60, note_locks);
        let preset = crate::lisp_host::InstrumentPreset {
            id: "saved".to_string(),
            name: "Saved".to_string(),
            tags: Vec::new(),
            base_note_offset: 7.0,
            params,
            key_locks,
        };
        let mut container_slot = crate::project::ProjectEffectSlot {
            num_params: 2,
            defaults: vec![0.05, 0.95],
            ..crate::project::ProjectEffectSlot::default()
        };
        let mut base_note_offset = -12.0;

        apply_instrument_preset_to_container_slot(
            &mut container_slot,
            &mut base_note_offset,
            &descriptor,
            &preset,
        );

        assert_eq!(container_slot.defaults, vec![0.8, 0.1]);
        assert_eq!(container_slot.key_locks[&60], vec![None, Some(0.65)]);
        assert_eq!(base_note_offset, 7.0);
    }

    #[test]
    fn missing_project_current_track_uses_first_non_empty_track() {
        let mut track_bits = vec![[0; TRACK_PATTERN_WORDS]; 3];
        track_bits[2][0] = 1;

        assert_eq!(resolve_project_current_track(None, 3, Some(&track_bits)), 2);
        assert_eq!(
            resolve_project_current_track(Some(1), 3, Some(&track_bits)),
            1
        );
        assert_eq!(
            resolve_project_current_track(Some(99), 3, Some(&track_bits)),
            2
        );
        assert_eq!(resolve_project_current_track(None, 3, None), 0);
        assert_eq!(resolve_project_current_track(None, 0, Some(&track_bits)), 0);
    }

    #[test]
    fn project_restore_syncs_midi_fx_slot_to_chain_descriptor() {
        let saved_slot = project::ProjectEffectSlot {
            num_params: 1,
            defaults: vec![5.0],
            plocks: (0..MAX_STEPS).map(|_| vec![None]).collect(),
            plock_param_ids: (0..MAX_STEPS).map(|_| vec![None]).collect(),
            key_locks: std::collections::BTreeMap::new(),
            key_lock_param_ids: std::collections::BTreeMap::new(),
            param_node_indices: vec![0],
            param_node_spans: vec![1],
            tensor_params: Vec::new(),
            ir: None,
            table: None,
            sampler_slice_edits: None,
        };

        let restored =
            project_midi_fx_slot_into_synced_snapshot(saved_slot, Some("trigger-to-track"));

        assert_eq!(restored.num_params, 2);
        assert_eq!(restored.defaults[0], 5.0);
        assert_eq!(restored.defaults[1], 1.0);
        assert_eq!(restored.param_node_indices, vec![0, 1]);
        assert_eq!(restored.param_node_spans, vec![1, 1]);
    }

    #[test]
    fn project_restore_preserves_track_effect_modulator_node_id() {
        let desc = EffectDescriptor::builtin_filter();
        let mut saved_slot = default_project_effect_slot(&desc);
        let source_idx = desc
            .params
            .iter()
            .position(|param| param.name == "mod1_source")
            .expect("filter should expose Mod 1 source");
        let depth_idx = desc
            .params
            .iter()
            .position(|param| param.name == "mod cutoff slot 1 amt")
            .expect("filter should expose Mod 1 cutoff depth");
        saved_slot.defaults[source_idx] = 5.0;
        saved_slot.defaults[depth_idx] = -2.0;

        let live_slot = crate::effects::EffectSlotState::new(&desc, 101);
        live_slot.apply_descriptor_with_modulator(&desc, 101, 202);

        let restored =
            project_track_effect_slot_into_synced_snapshot(saved_slot, &desc, &live_slot);

        assert_eq!(restored.node_id, 101);
        assert_eq!(restored.modulator_node_id, 202);
        assert_eq!(restored.defaults[source_idx], 5.0);
        assert_eq!(restored.defaults[depth_idx], -2.0);
        assert_eq!(
            ParamNodeId::from_slot_param(
                restored.node_id,
                restored.modulator_node_id,
                restored.param_node_indices[source_idx],
            ),
            Some(ParamNodeId {
                logical_id: 202,
                node_param_idx: restored.param_node_indices[source_idx]
                    - crate::instruments::voice_modulator::MOD_PARAM_BASE,
            })
        );
        assert_eq!(
            ParamNodeId::from_slot_param(
                restored.node_id,
                restored.modulator_node_id,
                restored.param_node_indices[depth_idx],
            ),
            Some(ParamNodeId {
                logical_id: 101,
                node_param_idx: restored.param_node_indices[depth_idx],
            })
        );
    }

    fn test_slot_snapshot(
        node_id: u32,
        modulator_node_id: u32,
        param_node_indices: Vec<u32>,
    ) -> crate::effects::EffectSlotSnapshot {
        let num_params = param_node_indices.len();
        crate::effects::EffectSlotSnapshot {
            node_id,
            modulator_node_id,
            num_params: num_params as u32,
            defaults: vec![0.0; num_params],
            plocks: crate::effects::StepLockRows::default(),
            plock_param_ids: crate::effects::StepLockRows::default(),
            key_locks: std::collections::BTreeMap::new(),
            key_lock_param_ids: std::collections::BTreeMap::new(),
            param_node_indices,
            param_node_spans: vec![1; num_params],
            instrument_voice_controls: None,
            transport_phase_param_idx: crate::effects::NO_TRANSPORT_PHASE_PARAM,
            tensor_params: Vec::new(),
            ir: None,
            table: None,
            sampler_slice_edits: None,
        }
    }

    #[test]
    fn project_load_refreshes_neuron_plock_ids_to_live_slot_nodes() {
        let mut snapshot = PatternSnapshot::new_default(2, &[Vec::new(), Vec::new()]);
        snapshot.instrument_slots[1] = test_slot_snapshot(200, 0, vec![6, 15]);
        snapshot.effect_slots[1] = vec![test_slot_snapshot(300, 0, vec![2])];

        let mut network = crate::neural::ProjectNeuralNetwork {
            id: 1,
            num_neurons: 1,
            neurons: vec![crate::neural::ProjectNeuron::default()],
            ..crate::neural::ProjectNeuralNetwork::default()
        };
        network.neurons[0].output_overrides.instrument =
            vec![crate::neural::ProjectParamOverride {
                target_track: 1,
                param_id: ParamNodeId {
                    logical_id: 10,
                    node_param_idx: 15,
                },
                param_index: 1,
                value: 0.75,
            }];
        network.neurons[0].output_overrides.effects =
            vec![crate::neural::ProjectEffectParamOverride {
                target_track: 1,
                slot_index: 0,
                param_id: ParamNodeId {
                    logical_id: 11,
                    node_param_idx: 2,
                },
                param_index: 0,
                value: 0.25,
            }];
        snapshot.neural_networks = vec![network];

        refresh_neural_output_override_param_ids(&mut snapshot);

        let neuron = &snapshot.neural_networks[0].neurons[0];
        assert_eq!(
            neuron.output_overrides.instrument[0].param_id,
            ParamNodeId {
                logical_id: 200,
                node_param_idx: 15,
            }
        );
        assert_eq!(
            neuron.output_overrides.effects[0].param_id,
            ParamNodeId {
                logical_id: 300,
                node_param_idx: 2,
            }
        );
    }

    #[test]
    fn project_load_remaps_neuron_plock_param_index_by_node_identity() {
        let mut snapshot = PatternSnapshot::new_default(1, &[Vec::new()]);
        snapshot.instrument_slots[0] = test_slot_snapshot(200, 0, vec![6, 7, 15]);
        let mut network = crate::neural::ProjectNeuralNetwork {
            id: 1,
            num_neurons: 1,
            neurons: vec![crate::neural::ProjectNeuron::default()],
            ..crate::neural::ProjectNeuralNetwork::default()
        };
        network.neurons[0].output_overrides.instrument =
            vec![crate::neural::ProjectParamOverride {
                target_track: 0,
                param_id: ParamNodeId {
                    logical_id: 10,
                    node_param_idx: 15,
                },
                param_index: 1,
                value: 0.75,
            }];
        snapshot.neural_networks = vec![network];

        refresh_neural_output_override_param_ids(&mut snapshot);

        let override_param = &snapshot.neural_networks[0].neurons[0]
            .output_overrides
            .instrument[0];
        assert_eq!(override_param.param_index, 2);
        assert_eq!(
            override_param.param_id,
            ParamNodeId {
                logical_id: 200,
                node_param_idx: 15,
            }
        );
    }

    #[test]
    fn bus_backed_filter_table_preset_survives_project_roundtrip() {
        let _registry = crate::effects::filter_table::tests::registry_lock();
        let node_id = 843_001;
        let reference = "fltab:vowel-drift";
        crate::effects::filter_table::record_prepared_table(
            node_id,
            reference,
            "vowel-drift",
            std::sync::Arc::new(crate::effects::filter_table::default_table()),
        );

        let mut descriptor = EffectDescriptor::builtin_filter();
        descriptor.name = crate::effects::filter_table::NAME.to_string();
        let mut bus = BusChannelState::new(BusId::DEFAULT_A, "Group / rack bus".to_string());
        bus.effect_descriptors = vec![descriptor.clone()];
        bus.effect_slots = vec![crate::effects::EffectSlotSnapshot::new_default(
            &descriptor,
            node_id as u32,
        )];
        bus.custom_effect_names[0] = Some(crate::effects::filter_table::NAME.to_string());

        // Bus, group, and drum-rack owners all serialize their effects through
        // ProjectBusChannel. The live table reference is registry-owned and is
        // intentionally absent from the long-lived bus slot snapshot here.
        assert_eq!(bus.effect_slots[0].table, None);
        let saved = ProjectBusChannel::from(bus);
        assert_eq!(saved.effect_slots[0].table.as_deref(), Some(reference));

        let json = serde_json::to_string(&saved).expect("serialize bus-backed Filter Table");
        let decoded: ProjectBusChannel =
            serde_json::from_str(&json).expect("deserialize bus-backed Filter Table");
        let restored = BusChannelState::from(decoded);
        assert_eq!(restored.effect_slots[0].table.as_deref(), Some(reference));

        crate::effects::filter_table::clear_instance(node_id);
    }

    #[test]
    fn dgen_builtin_project_names_are_treated_as_builtin() {
        for name in [
            crate::effects::conv_reverb::NAME,
            crate::effects::filter_table::NAME,
            crate::effects::es_compressor::NAME,
        ] {
            let project_name = format!(
                "{}{}",
                EffectDescriptor::BUILTIN_INSERT_PREFIX,
                name,
            );
            assert_eq!(
                project_builtin_effect_name_for_save(name),
                Some(project_name.clone()),
            );
            assert_eq!(
                project_builtin_effect_name_for_load(&project_name),
                Some(name.to_string()),
            );
        }

        let project_name = project_builtin_effect_name_for_save(
            crate::effects::conv_reverb::NAME,
        ).unwrap();
        let mut project = minimal_project_with_effect_slots(
            vec![Some(crate::effects::conv_reverb::NAME.to_string())],
            Vec::new(),
        );
        project.buses = project::default_project_buses();
        project.buses[1].custom_effects.resize(1, None);
        project.buses[1].custom_effects[0] = Some(crate::effects::conv_reverb::NAME.to_string());
        migrate_dgen_builtin_effect_names(&mut project);

        assert_eq!(project.custom_effects[0][0], Some(project_name.clone()));
        assert_eq!(project.buses[1].custom_effects[0], Some(project_name));
    }

    fn minimal_project_with_effect_slots(
        custom_effects: Vec<Option<String>>,
        effect_slots: Vec<project::ProjectEffectSlot>,
    ) -> ProjectFile {
        ProjectFile {
            scene_rack_clips: Vec::new(),
            scene_slot_enable: Vec::new(),
            scene_parked_kits: Vec::new(),
            scene_parked_instances: Vec::new(),
            instances: crate::project::ProjectInstances::default(),
            grooves: Vec::new(),
            views: String::new(),
            version: project::project_file_version(),
            name: "test".to_string(),
            bpm: 120,
            master_volume: 1.0,
            current_pattern: 0,
            current_track: Some(0),
            arrangement: None,
            reverb: ProjectReverbState {
                size: 0.2,
                brightness: 0.8,
                replace: 0.3,
            },
            buses: Vec::new(),
            groups: Vec::new(),
            scene_banks: Vec::new(),
            tracks: vec![ProjectTrack {
                id: crate::sequencer::TrackId(1),
                name: None,
                name_user_authored: false,
                color: None,
                collapsed: false,
                kind: ProjectTrackKind::Sampler {
                    sample_path: Some("samples/kick.wav".to_string()),
                },
            }],
            custom_effects: vec![custom_effects],
            device_instances: crate::project::ProjectDeviceInstances::default(),
            scratch: ProjectScratchState::default(),
            patterns: vec![ProjectPattern {
                track_bits: Vec::new(),
                neural_reset_bits: Vec::new(),
                step_data: Vec::new(),
                track_params: Vec::new(),
                effect_slots: vec![effect_slots],
                midi_fx_slots: Vec::new(),
                sequencer_slots: Vec::new(),
                instrument_slots: Vec::new(),
                instrument_base_note_offsets: Vec::new(),
                instrument_run_modes: Vec::new(),
                track_sound_states: Vec::new(),
                chord_snapshots: Vec::new(),
                chord_duration_snapshots: Vec::new(),
                chord_delay_snapshots: Vec::new(),
                timebase_plock_snapshots: Vec::new(),
                bar_transpose_snapshots: Vec::new(),
                swing_plock_snapshots: Vec::new(),
                swing_resolution_plock_snapshots: Vec::new(),
                track_send_plock_snapshots: Vec::new(),
                bus_patterns: Vec::new(),
                instrument_types: Vec::new(),
                mod_connections: Vec::new(),
                neural_networks: Vec::new(),
                graph_overrides: Vec::new(),
                scene_slots: std::collections::BTreeMap::new(),
                sample_paths: Vec::new(),
                sample_names: Vec::new(),
                rack_tracks: Vec::new(),
                process_chains: Vec::new(),
                project_process_lane_overrides: Vec::new(),
                project_process_chain: crate::process::TrackProcessChain::default(),
                plock_variant_registries: Vec::new(),
                key_lock_variant_registries: Vec::new(),
                lane_tracks: Vec::new(),
            }],
            macros: Vec::new(),
            next_macro_id: 1,
            use_arrangement: false,
            record_armed: Vec::new(),
            scene_cell_presence: Vec::new(),
            take_pools: Vec::new(),
            track_sounds: Vec::new(),
            track_lane_rosters: Vec::new(),
            track_order: Vec::new(),
            audio_inputs: Vec::new(),
            audio_clips: Vec::new(),
            pattern_clip_meta: Vec::new(),
            loose_patterns: Vec::new(),
        }
    }

    #[test]
    fn bus_effect_project_restore_preserves_live_modulator_node_id() {
        let desc = EffectDescriptor::builtin_insert("Filter").expect("filter descriptor");
        let mut live_slot =
            crate::effects::EffectSlotSnapshot::new_default_with_modulator(&desc, 101, 202);
        let mut saved_slot =
            crate::effects::EffectSlotSnapshot::new_default_with_modulator(&desc, 0, 0);
        saved_slot.defaults[0] = 0.0;
        saved_slot.defaults[1] = 1.0;
        saved_slot.plocks.set(3, 1, Some(0.0));

        restore_saved_bus_effect_slot_runtime_ids(&mut live_slot, saved_slot);

        assert_eq!(live_slot.node_id, 101);
        assert_eq!(live_slot.modulator_node_id, 202);
        assert_eq!(live_slot.defaults[0], 0.0);
        assert_eq!(live_slot.defaults[1], 1.0);
        assert_eq!(live_slot.plocks.cell(3, 1).copied(), Some(0.0));
    }

    #[test]
    fn bus_effect_project_restore_syncs_saved_slot_to_grown_descriptor() {
        // A project saved before Space Echo grew `tension` / `spring type` /
        // `stereo width` carries a slot that is three params short.
        let desc = EffectDescriptor::builtin_space_echo();
        let spring_idx = desc
            .params
            .iter()
            .position(|param| param.name == "spring type")
            .expect("space echo exposes spring type");
        let mut live_slot =
            crate::effects::EffectSlotSnapshot::new_default_with_modulator(&desc, 101, 202);
        let mut saved_slot =
            crate::effects::EffectSlotSnapshot::new_default_with_modulator(&desc, 0, 0);
        saved_slot.defaults[1] = 7.0;
        saved_slot.plocks.set(3, 2, Some(0.25));
        let saved_len = desc.params.len() - 3;
        saved_slot.num_params = saved_len as u32;
        saved_slot.defaults.truncate(saved_len);
        saved_slot.param_node_indices.truncate(saved_len);
        saved_slot.param_node_spans.truncate(saved_len);
        saved_slot.plocks.truncate_params(saved_len);
        saved_slot.plock_param_ids.truncate_params(saved_len);

        restore_saved_bus_effect_slot(&mut live_slot, saved_slot, &desc);

        assert_eq!(live_slot.node_id, 101);
        assert_eq!(live_slot.modulator_node_id, 202);
        assert_eq!(live_slot.num_params as usize, desc.params.len());
        assert_eq!(live_slot.defaults.len(), desc.params.len());
        assert_eq!(live_slot.defaults[1], 7.0);
        assert_eq!(live_slot.plocks.cell(3, 2).copied(), Some(0.25));
        assert_eq!(live_slot.defaults[spring_idx], desc.params[spring_idx].default);
        assert_eq!(live_slot.param_node_indices.len(), desc.params.len());
    }

    #[test]
    fn project_with_track_and_bus_effects_roundtrips_bit_identically() {
        let desc = EffectDescriptor::builtin_insert("Filter").expect("filter descriptor");
        let mut track_slot = default_project_effect_slot(&desc);
        track_slot.defaults[0] = 0.25;
        track_slot.plocks.set(2, 0, Some(0.75));
        let mut bus_slot = default_project_effect_slot(&desc);
        bus_slot.defaults[0] = 0.5;
        bus_slot.plocks.set(3, 0, Some(0.125));

        let project_name = EffectDescriptor::builtin_insert_project_name("Filter")
            .expect("filter should have a persisted builtin name");
        let mut project =
            minimal_project_with_effect_slots(vec![Some(project_name.clone())], vec![track_slot]);
        project.buses = project::default_project_buses();
        project.buses[1].custom_effects = vec![Some(project_name)];
        project.buses[1].effect_slots = vec![bus_slot];
        project.normalize_device_instances().unwrap();

        let before = serde_json::to_string_pretty(&project).expect("serialize project");
        let restored: ProjectFile = serde_json::from_str(&before).expect("deserialize project");
        let after = serde_json::to_string_pretty(&restored).expect("reserialize project");

        assert_eq!(after, before);
    }

    #[test]
    fn project_device_instance_records_roundtrip_stable_ids_and_sources() {
        let mut project = minimal_project_with_effect_slots(Vec::new(), Vec::new());
        project.buses = project::default_project_buses();
        project.device_instances = crate::project::ProjectDeviceInstances {
            track_effects: vec![crate::project::ProjectTrackEffectChain {
                track_id: 1,
                instances: vec![crate::project::ProjectEffectInstance {
                    id: 10,
                    source: crate::project::ProjectEffectSource::Builtin {
                        name: "Filter".to_string(),
                    },
                }],
            }],
            midi_effects: vec![crate::project::ProjectMidiEffectChain {
                track_id: 1,
                instances: vec![crate::project::ProjectMidiEffectInstance {
                    id: 11,
                    name: "arp".to_string(),
                }],
            }],
            bus_effects: vec![crate::project::ProjectBusEffectChain {
                bus_id: BusId::DEFAULT_A.0,
                instances: vec![crate::project::ProjectEffectInstance {
                    id: 12,
                    source: crate::project::ProjectEffectSource::Saved {
                        name: "stereo-tremolo".to_string(),
                    },
                }],
            }],
            rack_effects: vec![crate::project::ProjectRackEffectChain {
                track_id: 1,
                slot_index: 0,
                rack_slot_id: 13,
                instances: vec![crate::project::ProjectEffectInstance {
                    id: 14,
                    source: crate::project::ProjectEffectSource::Builtin {
                        name: "OTT".to_string(),
                    },
                }],
            }],
        };

        let json = serde_json::to_string_pretty(&project).expect("serialize instance records");
        assert!(json.contains("\"device_instances\""));
        assert!(!json.contains("\"midi_fx_chain\""));
        let restored: ProjectFile = serde_json::from_str(&json).expect("restore instance records");
        assert_eq!(restored.device_instances, project.device_instances);
        assert_eq!(restored.custom_effects[0][0].as_deref(), Some("builtin:Filter"));
        assert_eq!(
            restored.buses.iter().find(|bus| bus.id == BusId::DEFAULT_A.0)
                .unwrap().custom_effects[0].as_deref(),
            Some("stereo-tremolo")
        );
    }

    /// A persisted identity two device families share (here a track effect
    /// and a MIDI effect) loads: the first holder keeps it, the other gets a
    /// fresh one, and the registry then binds both.
    #[test]
    fn device_normalization_reallocates_an_id_two_families_share() {
        let mut project = minimal_project_with_effect_slots(Vec::new(), Vec::new());
        let source = crate::project::ProjectEffectSource::Builtin {
            name: "Filter".to_string(),
        };
        project.device_instances = crate::project::ProjectDeviceInstances {
            track_effects: vec![crate::project::ProjectTrackEffectChain {
                track_id: 1,
                instances: vec![crate::project::ProjectEffectInstance {
                    id: 10,
                    source: source.clone(),
                }],
            }],
            midi_effects: vec![crate::project::ProjectMidiEffectChain {
                track_id: 1,
                instances: vec![
                    crate::project::ProjectMidiEffectInstance {
                        id: 10,
                        name: "arp".into(),
                    },
                    crate::project::ProjectMidiEffectInstance {
                        id: 12,
                        name: "arp".into(),
                    },
                ],
            }],
            bus_effects: Vec::new(),
            rack_effects: vec![crate::project::ProjectRackEffectChain {
                track_id: 1,
                slot_index: 0,
                rack_slot_id: 12,
                instances: vec![crate::project::ProjectEffectInstance { id: 3, source }],
            }],
        };

        project.normalize_device_instances().unwrap();

        let instances = &project.device_instances;
        assert_eq!(
            instances.track_effects[0].instances[0].id, 10,
            "the first holder keeps it"
        );
        let midi: Vec<u64> = instances.midi_effects[0]
            .instances
            .iter()
            .map(|i| i.id)
            .collect();
        assert_eq!(midi, vec![13, 12], "fresh past every persisted id");
        assert_eq!(instances.rack_effects[0].rack_slot_id, 14);
        assert_eq!(instances.rack_effects[0].instances[0].id, 3);
        // Every family binds, and a cross-family collision is refused.
        let mut registry = crate::app::DeviceIdentityRegistry::default();
        let track = crate::sequencer::TrackId(1);
        registry
            .bind_audio_effect_chain(
                track,
                crate::effects::BUILTIN_SLOT_COUNT,
                &[crate::sequencer::EffectInstanceId(10)],
            )
            .unwrap();
        let midi_ids: Vec<_> = midi
            .iter()
            .map(|id| crate::sequencer::MidiFxInstanceId(*id))
            .collect();
        registry.bind_midi_effect_chain(track, &midi_ids).unwrap();
        registry
            .bind_rack_slot(track, 0, crate::sequencer::RackSlotId(14))
            .unwrap();
        let refused = registry
            .bind_midi_effect_chain(track, &[crate::sequencer::MidiFxInstanceId(10)])
            .expect_err("a track effect holds 10");
        assert!(
            refused.contains("already bound to a track effect"),
            "{refused}"
        );
        let refused = registry
            .bind_rack_slot(track, 1, crate::sequencer::RackSlotId(13))
            .expect_err("a MIDI effect holds 13");
        assert!(
            refused.contains("already bound to a MIDI effect"),
            "{refused}"
        );
    }

    #[test]
    fn device_normalization_keeps_modern_dense_custom_slots() {
        let shimmer_values = vec![
            1.6437798, 7.0884132, 53.366623, 230.13315, 0.82464963, 5579.7046, 0.85,
            0.7110942, 0.38275215, 1.0, 1.0,
        ];
        let shimmer_slot = project::ProjectEffectSlot {
            num_params: shimmer_values.len() as u32,
            defaults: shimmer_values.clone(),
            plocks: vec![vec![None; shimmer_values.len()]; MAX_STEPS].into(),
            plock_param_ids: vec![vec![None; shimmer_values.len()]; MAX_STEPS].into(),
            key_locks: std::collections::BTreeMap::new(),
            key_lock_param_ids: std::collections::BTreeMap::new(),
            param_node_indices: vec![6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 4],
            param_node_spans: vec![1; shimmer_values.len()],
            tensor_params: Vec::new(),
            ir: None,
            table: None,
            sampler_slice_edits: None,
        };
        let mut slots = vec![shimmer_slot];
        slots.resize_with(crate::lisp_host::MAX_CUSTOM_FX, Default::default);
        let mut project = minimal_project_with_effect_slots(
            vec![Some("shimmerpitch".to_string())],
            slots,
        );
        project.version = 1;

        project.normalize_device_instances().unwrap();

        assert_eq!(
            project.custom_effects[0],
            vec![Some("shimmerpitch".to_string())]
        );
        assert_eq!(
            project.patterns[0].effect_slots[0][0].defaults,
            shimmer_values
        );
        assert_eq!(
            project.patterns[0].effect_slots[0].len(),
            crate::lisp_host::MAX_CUSTOM_FX
        );
    }

    #[test]
    fn custom_instrument_project_restore_remaps_params_across_inserted_enabled() {
        let mut plocks = vec![vec![None; 4]; MAX_STEPS];
        plocks[7][2] = Some(0.33);

        let old_slot = project::ProjectEffectSlot {
            num_params: 4,
            defaults: vec![0.12, 0.34, 0.56, 0.78],
            plocks: plocks.into(),
            plock_param_ids: vec![vec![None; 4]; MAX_STEPS].into(),
            key_locks: std::collections::BTreeMap::new(),
            key_lock_param_ids: std::collections::BTreeMap::new(),
            param_node_indices: vec![
                (crate::lisp_host::HEADER_SLOTS - 1) as u32,
                crate::lisp_host::HEADER_SLOTS as u32,
                crate::instruments::voice_modulator::MOD_PARAM_BASE,
                crate::instruments::voice_modulator::MOD_PARAM_BASE + 1,
            ],
            param_node_spans: vec![1, 1, 1, 1],
            tensor_params: Vec::new(),
            ir: None,
            table: None,
            sampler_slice_edits: None,
        };

        let desc = crate::effects::EffectDescriptor::new(crate::effects::EffectDescriptorData {
            name: "test".to_string(),
            input_channels: 0,
            output_channels: 2,
            instrument_modulators: Vec::new(),
            declared_latency_samples: None,
            instrument_modulation_targets: Vec::new(),
            tensor_params: Vec::new(),
            params: vec![
                test_param("attack", 0.01, crate::lisp_host::HEADER_SLOTS as u32),
                test_param("tone", 0.02, crate::lisp_host::HEADER_SLOTS as u32 + 1),
                crate::effects::EffectDescriptor::enabled_param(
                    crate::lisp_host::DGEN_ENABLED_PARAM_IDX as u32,
                    1.0,
                ),
                test_param("lfo rate", 0.03, crate::instruments::voice_modulator::MOD_PARAM_BASE),
                test_param(
                    "lfo depth",
                    0.04,
                    crate::instruments::voice_modulator::MOD_PARAM_BASE + 1,
                ),
            ],
        });

        let restored = project_custom_instrument_slot_into_synced_snapshot(old_slot, &desc, 42, 0);

        assert_eq!(restored.node_id, 42);
        assert_eq!(restored.num_params, 5);
        assert_eq!(restored.defaults, vec![0.12, 0.34, 1.0, 0.56, 0.78]);
        assert_eq!(restored.plocks.cell(7, 3).copied(), Some(0.33));
        assert_eq!(restored.plocks.cell(7, 2).copied(), None);
        assert_eq!(
            restored.param_node_indices,
            vec![
                crate::lisp_host::HEADER_SLOTS as u32,
                crate::lisp_host::HEADER_SLOTS as u32 + 1,
                crate::lisp_host::DGEN_ENABLED_PARAM_IDX as u32,
                crate::instruments::voice_modulator::MOD_PARAM_BASE,
                crate::instruments::voice_modulator::MOD_PARAM_BASE + 1,
            ]
        );
    }

    #[test]
    fn custom_instrument_project_restore_resets_legacy_fixed_voice_mod_params() {
        let mut plocks = vec![vec![None; 4]; MAX_STEPS];
        plocks[7][2] = Some(0.33);

        let old_slot = project::ProjectEffectSlot {
            num_params: 4,
            defaults: vec![0.12, 0.34, 8.0, 9.0],
            plocks: plocks.into(),
            plock_param_ids: vec![vec![None; 4]; MAX_STEPS].into(),
            key_locks: std::collections::BTreeMap::new(),
            key_lock_param_ids: std::collections::BTreeMap::new(),
            param_node_indices: vec![
                crate::lisp_host::HEADER_SLOTS as u32,
                crate::lisp_host::HEADER_SLOTS as u32 + 1,
                crate::instruments::voice_modulator::LEGACY_FIXED_MOD_PARAM_BASE,
                crate::instruments::voice_modulator::LEGACY_FIXED_MOD_PARAM_BASE + 1,
            ],
            param_node_spans: vec![1, 1, 1, 1],
            tensor_params: Vec::new(),
            ir: None,
            table: None,
            sampler_slice_edits: None,
        };

        let desc = crate::effects::EffectDescriptor::new(crate::effects::EffectDescriptorData {
            name: "test".to_string(),
            input_channels: 0,
            output_channels: 2,
            instrument_modulators: Vec::new(),
            declared_latency_samples: None,
            instrument_modulation_targets: Vec::new(),
            tensor_params: Vec::new(),
            params: vec![
                test_param("attack", 0.01, crate::lisp_host::HEADER_SLOTS as u32),
                test_param("tone", 0.02, crate::lisp_host::HEADER_SLOTS as u32 + 1),
                test_param("mod 1 source", 1.0, crate::instruments::voice_modulator::MOD_PARAM_BASE),
                test_param(
                    "mod 1 lfo rate",
                    5.0,
                    crate::instruments::voice_modulator::MOD_PARAM_BASE + 1,
                ),
            ],
        });

        let restored = project_custom_instrument_slot_into_synced_snapshot(old_slot, &desc, 42, 0);

        assert_eq!(restored.defaults, vec![0.12, 0.34, 1.0, 5.0]);
        assert_eq!(restored.plocks.cell(7, 2).copied(), None);
        assert_eq!(restored.plocks.cell(7, 3).copied(), None);
        assert_eq!(
            restored.param_node_indices,
            vec![
                crate::lisp_host::HEADER_SLOTS as u32,
                crate::lisp_host::HEADER_SLOTS as u32 + 1,
                crate::instruments::voice_modulator::MOD_PARAM_BASE,
                crate::instruments::voice_modulator::MOD_PARAM_BASE + 1,
            ]
        );
    }

    #[test]
    fn custom_instrument_project_restore_skips_generated_host_mod_lanes() {
        let mut plocks = vec![vec![None; 4]; MAX_STEPS];
        plocks[3][2] = Some(0.91);

        let old_slot = project::ProjectEffectSlot {
            num_params: 4,
            defaults: vec![0.12, 0.34, 0.56, 0.78],
            plocks: plocks.into(),
            plock_param_ids: vec![vec![None; 4]; MAX_STEPS].into(),
            key_locks: std::collections::BTreeMap::new(),
            key_lock_param_ids: std::collections::BTreeMap::new(),
            param_node_indices: vec![10, 14, 18, 22],
            param_node_spans: vec![1, 1, 1, 1],
            tensor_params: Vec::new(),
            ir: None,
            table: None,
            sampler_slice_edits: None,
        };

        let desc = crate::effects::EffectDescriptor::new(crate::effects::EffectDescriptorData {
            name: "test".to_string(),
            input_channels: 0,
            output_channels: 2,
            instrument_modulators: Vec::new(),
            declared_latency_samples: None,
            instrument_modulation_targets: Vec::new(),
            tensor_params: Vec::new(),
            params: vec![
                test_param("attack", 0.01, 10),
                test_param("__host_mod__attack__lane2__source", 0.0, 14),
                test_param("__host_mod__attack__lane2__depth", 0.0, 18),
                test_param("tone", 0.02, 22),
                test_param("__host_mod__tone__lane2__source", 0.0, 26),
                test_param("__host_mod__tone__lane2__depth", 0.0, 30),
                test_param("cutoff", 0.03, 34),
                test_param("gain", 0.04, 38),
            ],
        });

        let restored = project_custom_instrument_slot_into_synced_snapshot(old_slot, &desc, 42, 0);

        assert_eq!(restored.node_id, 42);
        assert_eq!(restored.num_params, 8);
        assert_eq!(
            restored.defaults,
            vec![0.12, 0.0, 0.0, 0.34, 0.0, 0.0, 0.56, 0.78]
        );
        assert_eq!(restored.plocks.cell(3, 6).copied(), Some(0.91));
        assert_eq!(restored.plocks.cell(3, 1).copied(), None);
        assert_eq!(restored.plocks.cell(3, 2).copied(), None);
    }

    #[test]
    fn custom_instrument_project_restore_keeps_mod_lanes_saved_before_keytrack_settings() {
        use crate::instruments::voice_modulator as vm;
        let key_param = |slot: usize, name: &str, default: f32, offset: usize| {
            test_param(
                &format!("mod{}_key_{name}", slot + 1),
                default,
                vm::MOD_PARAM_BASE + vm::slot_keytrack_param_idx(slot, offset) as u32,
            )
        };
        let desc = crate::effects::EffectDescriptor::new(crate::effects::EffectDescriptorData {
            name: "test".to_string(),
            input_channels: 0,
            output_channels: 2,
            instrument_modulators: Vec::new(),
            declared_latency_samples: None,
            instrument_modulation_targets: Vec::new(),
            tensor_params: Vec::new(),
            params: vec![
                test_param("cutoff", 0.03, 34),
                test_param("mod1_source", 1.0, vm::MOD_PARAM_BASE + vm::slot_source_param_idx(0) as u32),
                test_param("mod cutoff slot 1 amt", 0.0, 40),
                key_param(0, "center", 60.0, vm::PARAM_KEYTRACK_CENTER),
                key_param(0, "range", 24.0, vm::PARAM_KEYTRACK_RANGE),
            ],
        });
        // Saved by a build whose modulator block had no keytrack settings.
        let saved = 3;
        let mut plocks = vec![vec![None; saved]; MAX_STEPS];
        plocks[5][2] = Some(-0.4);
        let saved_slot = project::ProjectEffectSlot {
            num_params: saved as u32,
            defaults: vec![0.5, 2.0, 0.75],
            plocks: plocks.into(),
            plock_param_ids: vec![vec![None; saved]; MAX_STEPS].into(),
            key_locks: std::collections::BTreeMap::new(),
            key_lock_param_ids: std::collections::BTreeMap::new(),
            param_node_indices: desc.params[..saved].iter().map(|param| param.node_param_idx).collect(),
            param_node_spans: vec![1; saved],
            tensor_params: Vec::new(),
            ir: None,
            table: None,
            sampler_slice_edits: None,
        };

        let restored = project_custom_instrument_slot_into_synced_snapshot(saved_slot, &desc, 42, 43);

        assert_eq!(restored.num_params, desc.params.len() as u32);
        assert_eq!(restored.defaults, vec![0.5, 2.0, 0.75, 60.0, 24.0], "the depth lane survives");
        assert_eq!(restored.plocks.cell(5, 2).copied(), Some(-0.4));
        assert_eq!(restored.plocks.cell(5, 3).copied(), None);
    }

    #[test]
    fn modulator_project_restore_matches_saved_values_by_node_cell() {
        let desc = crate::instruments::track_modulator::descriptor();
        let slot_of = |names: &[&str], values: &[f32]| {
            let saved: Vec<&crate::effects::ParamDescriptor> = names
                .iter()
                .map(|name| desc.params.iter().find(|param| param.name == *name).unwrap())
                .collect();
            project::ProjectEffectSlot {
                num_params: saved.len() as u32,
                defaults: values.to_vec(),
                plocks: vec![vec![None; saved.len()]; MAX_STEPS].into(),
                plock_param_ids: vec![vec![None; saved.len()]; MAX_STEPS].into(),
                key_locks: std::collections::BTreeMap::new(),
                key_lock_param_ids: std::collections::BTreeMap::new(),
                param_node_indices: saved.iter().map(|param| param.node_param_idx).collect(),
                param_node_spans: vec![1; saved.len()],
                tensor_params: Vec::new(),
                ir: None,
                table: None,
                sampler_slice_edits: None,
            }
        };
        let value_of = |restored: &crate::effects::EffectSlotSnapshot, name: &str| {
            restored.defaults[desc.params.iter().position(|param| param.name == name).unwrap()]
        };

        // The original three-param instrument: everything new at its default.
        let restored = project_custom_instrument_slot_into_synced_snapshot(
            slot_of(&["enabled", "rise", "fall"], &[1.0, 40.0, 900.0]),
            &desc,
            42,
            42,
        );
        assert_eq!(restored.num_params, desc.params.len() as u32);
        assert_eq!(value_of(&restored, "rise"), 40.0);
        assert_eq!(value_of(&restored, "fall"), 900.0);
        assert_eq!(value_of(&restored, "mode"), 0.0, "an old project stays in the simple mode");
        assert_eq!(value_of(&restored, "mod rise slot 1 amt"), 0.0);
        assert_eq!(value_of(&restored, "curve p2 y"), 1.0);

        // A layout with params in another order and some missing, as a later
        // build's save would look to this one: values follow their cells.
        let restored = project_custom_instrument_slot_into_synced_snapshot(
            slot_of(
                &["enabled", "mode", "mod lfo rate slot 2 amt", "fall", "mod2_source", "curve p1 y"],
                &[1.0, 3.0, 2.5, 77.0, 9.0, 0.4],
            ),
            &desc,
            42,
            42,
        );
        assert_eq!(value_of(&restored, "mode"), 3.0);
        assert_eq!(value_of(&restored, "mod lfo rate slot 2 amt"), 2.5, "depth lanes are kept, by cell");
        assert_eq!(value_of(&restored, "fall"), 77.0);
        assert_eq!(value_of(&restored, "mod2_source"), 9.0);
        assert_eq!(value_of(&restored, "curve p1 y"), 0.4);
        assert_eq!(value_of(&restored, "rise"), 1.0, "absent from the save: the default");
    }

    #[test]
    fn custom_instrument_project_restore_preserves_saved_generated_host_mod_lanes() {
        let desc = crate::effects::EffectDescriptor::new(crate::effects::EffectDescriptorData {
            name: "test".to_string(),
            input_channels: 0,
            output_channels: 2,
            instrument_modulators: Vec::new(),
            declared_latency_samples: None,
            instrument_modulation_targets: Vec::new(),
            tensor_params: Vec::new(),
            params: vec![
                test_param("attack", 0.01, 10),
                test_param("__host_mod__attack__lane2__source", 0.0, 14),
                test_param("__host_mod__attack__lane2__depth", 0.0, 18),
                test_param("tone", 0.02, 22),
                test_param("__host_mod__tone__lane2__source", 0.0, 26),
                test_param("__host_mod__tone__lane2__depth", 0.0, 30),
                test_param("cutoff", 0.03, 34),
                test_param("gain", 0.04, 38),
            ],
        });
        let mut plocks = vec![vec![None; desc.params.len()]; MAX_STEPS];
        plocks[3][2] = Some(0.91);
        plocks[4][5] = Some(-0.42);
        let key_locks = std::collections::BTreeMap::from([(
            69,
            vec![None, None, Some(0.73), None, None, Some(-0.31), None, None],
        )]);
        let key_lock_param_ids = std::collections::BTreeMap::from([(
            69,
            vec![
                None,
                None,
                Some(ParamNodeId {
                    logical_id: 7,
                    node_param_idx: 18,
                }),
                None,
                None,
                Some(ParamNodeId {
                    logical_id: 7,
                    node_param_idx: 30,
                }),
                None,
                None,
            ],
        )]);

        let saved_slot = project::ProjectEffectSlot {
            num_params: desc.params.len() as u32,
            defaults: vec![0.12, 2.0, 0.31, 0.34, 4.0, -0.27, 0.56, 0.78],
            plocks: plocks.into(),
            plock_param_ids: vec![vec![None; desc.params.len()]; MAX_STEPS].into(),
            key_locks,
            key_lock_param_ids,
            param_node_indices: desc
                .params
                .iter()
                .map(|param| param.node_param_idx)
                .collect(),
            param_node_spans: desc
                .params
                .iter()
                .map(|param| param.node_param_span.max(1))
                .collect(),
            tensor_params: Vec::new(),
            ir: None,
            table: None,
            sampler_slice_edits: None,
        };

        let restored =
            project_custom_instrument_slot_into_synced_snapshot(saved_slot, &desc, 42, 0);

        assert_eq!(restored.node_id, 42);
        assert_eq!(restored.num_params, desc.params.len() as u32);
        assert_eq!(
            restored.defaults,
            vec![0.12, 2.0, 0.31, 0.34, 4.0, -0.27, 0.56, 0.78]
        );
        assert_eq!(restored.plocks.cell(3, 2).copied(), Some(0.91));
        assert_eq!(restored.plocks.cell(4, 5).copied(), Some(-0.42));
        assert_eq!(restored.key_locks[&69][2], Some(0.73));
        assert_eq!(restored.key_locks[&69][5], Some(-0.31));
        assert_eq!(
            restored.key_lock_param_ids[&69][2],
            Some(ParamNodeId {
                logical_id: 42,
                node_param_idx: 18,
            })
        );
        assert_eq!(
            restored.key_lock_param_ids[&69][5],
            Some(ParamNodeId {
                logical_id: 42,
                node_param_idx: 30,
            })
        );
        assert_eq!(
            restored.param_node_indices,
            desc.params
                .iter()
                .map(|param| param.node_param_idx)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn custom_instrument_project_restore_keeps_generated_host_mod_lanes_across_cell_shift() {
        // Saved against a DSP whose cells started at 10; the new revision put
        // a table ahead of every param (Digi FM, markovic-2).
        let shift = 917_504;
        let desc = crate::effects::EffectDescriptor::new(crate::effects::EffectDescriptorData {
            name: "test".to_string(),
            input_channels: 0,
            output_channels: 2,
            instrument_modulators: Vec::new(),
            declared_latency_samples: None,
            instrument_modulation_targets: Vec::new(),
            tensor_params: Vec::new(),
            params: vec![
                test_param("attack", 0.01, 10 + shift),
                test_param("__host_mod__attack__lane2__source", 0.0, 14 + shift),
                test_param("__host_mod__attack__lane2__depth", 0.0, 18 + shift),
                test_param(
                    "mod1_source",
                    0.0,
                    crate::instruments::voice_modulator::MOD_PARAM_BASE,
                ),
            ],
        });
        let mut plocks = vec![vec![None; 4]; MAX_STEPS];
        plocks[3][2] = Some(0.91);
        let saved_slot = project::ProjectEffectSlot {
            num_params: 4,
            defaults: vec![0.12, 1.0, 0.31, 5.0],
            plocks: plocks.into(),
            plock_param_ids: vec![vec![None; 4]; MAX_STEPS].into(),
            key_locks: std::collections::BTreeMap::from([(66, vec![Some(0.5), None, Some(0.7), None])]),
            key_lock_param_ids: std::collections::BTreeMap::new(),
            param_node_indices: vec![10, 14, 18, crate::instruments::voice_modulator::MOD_PARAM_BASE],
            param_node_spans: vec![1, 1, 1, 1],
            tensor_params: Vec::new(),
            ir: None,
            table: None,
            sampler_slice_edits: None,
        };

        let restored =
            project_custom_instrument_slot_into_synced_snapshot(saved_slot, &desc, 42, 0);

        assert_eq!(restored.defaults, vec![0.12, 1.0, 0.31, 5.0]);
        assert_eq!(restored.plocks.cell(3, 2).copied(), Some(0.91));
        assert_eq!(restored.key_locks[&66][0], Some(0.5));
        assert_eq!(restored.key_locks[&66][2], Some(0.7));
        assert_eq!(
            restored.param_node_indices,
            desc.params.iter().map(|param| param.node_param_idx).collect::<Vec<_>>()
        );
    }

    #[test]
    fn custom_instrument_project_restore_refreshes_stale_param_spans() {
        let desc = crate::effects::EffectDescriptor::new(crate::effects::EffectDescriptorData {
            name: "test".to_string(),
            input_channels: 0,
            output_channels: 2,
            instrument_modulators: Vec::new(),
            declared_latency_samples: None,
            instrument_modulation_targets: Vec::new(),
            tensor_params: Vec::new(),
            params: vec![
                test_param("wave", 0.12, 10),
                test_param("cutoff", 7200.0, 14),
                test_param("__dgen_mod_active__cutoff", 0.0, 15),
                test_param("mod cutoff slot 1 amt", 0.0, 16),
            ],
        });
        let saved_slot = project::ProjectEffectSlot {
            num_params: desc.params.len() as u32,
            defaults: vec![0.5, 7400.0, 0.0, 0.0],
            plocks: vec![vec![None; desc.params.len()]; MAX_STEPS].into(),
            plock_param_ids: vec![vec![None; desc.params.len()]; MAX_STEPS].into(),
            key_locks: std::collections::BTreeMap::new(),
            key_lock_param_ids: std::collections::BTreeMap::new(),
            param_node_indices: desc
                .params
                .iter()
                .map(|param| param.node_param_idx)
                .collect(),
            param_node_spans: vec![1, 4, 1, 1],
            tensor_params: Vec::new(),
            ir: None,
            table: None,
            sampler_slice_edits: None,
        };

        let restored =
            project_custom_instrument_slot_into_synced_snapshot(saved_slot, &desc, 42, 0);

        assert_eq!(restored.defaults[1], 7400.0);
        assert_eq!(restored.param_node_indices, vec![10, 14, 15, 16]);
        assert_eq!(restored.param_node_spans, vec![1, 1, 1, 1]);
    }

    #[test]
    fn custom_instrument_project_restore_preserves_plocks_by_node_idx_when_lane_names_change() {
        let desc = crate::effects::EffectDescriptor::new(crate::effects::EffectDescriptorData {
            name: "test".to_string(),
            input_channels: 0,
            output_channels: 2,
            instrument_modulators: Vec::new(),
            declared_latency_samples: None,
            instrument_modulation_targets: Vec::new(),
            tensor_params: Vec::new(),
            params: vec![
                test_param("cutoff", 0.01, 10),
                test_param("mod cutoff lane 1 src", 1.0, 14),
                test_param("mod cutoff lane 1 amt", 0.25, 18),
                test_param("mod cutoff lane 2 src", 2.0, 22),
                test_param("mod cutoff lane 2 amt", -0.5, 26),
            ],
        });
        let mut plocks = vec![vec![None; desc.params.len()]; MAX_STEPS];
        plocks[3][2] = Some(0.75);
        plocks[4][4] = Some(-0.25);

        let saved_slot = project::ProjectEffectSlot {
            num_params: desc.params.len() as u32,
            defaults: vec![0.12, 1.0, 0.31, 2.0, -0.27],
            plocks: plocks.into(),
            plock_param_ids: vec![vec![None; desc.params.len()]; MAX_STEPS].into(),
            key_locks: std::collections::BTreeMap::new(),
            key_lock_param_ids: std::collections::BTreeMap::new(),
            param_node_indices: desc
                .params
                .iter()
                .map(|param| param.node_param_idx)
                .collect(),
            param_node_spans: desc
                .params
                .iter()
                .map(|param| param.node_param_span.max(1))
                .collect(),
            tensor_params: Vec::new(),
            ir: None,
            table: None,
            sampler_slice_edits: None,
        };

        let renamed_desc = crate::effects::EffectDescriptor::new(crate::effects::EffectDescriptorData {
            params: vec![
                test_param("cutoff", 0.01, 10),
                test_param("mod filter cutoff lane 1 src", 1.0, 14),
                test_param("mod filter cutoff lane 1 amt", 0.25, 18),
                test_param("mod filter cutoff lane 2 src", 2.0, 22),
                test_param("mod filter cutoff lane 2 amt", -0.5, 26),
            ],
            ..desc.into_data()
        });

        let restored =
            project_custom_instrument_slot_into_synced_snapshot(saved_slot, &renamed_desc, 42, 0);

        assert_eq!(restored.node_id, 42);
        assert_eq!(restored.defaults, vec![0.12, 1.0, 0.31, 2.0, -0.27]);
        assert_eq!(restored.plocks.cell(3, 2).copied(), Some(0.75));
        assert_eq!(restored.plocks.cell(4, 4).copied(), Some(-0.25));
        assert_eq!(
            restored.param_node_indices,
            renamed_desc
                .params
                .iter()
                .map(|param| param.node_param_idx)
                .collect::<Vec<_>>()
        );
    }
}

/// Scene-owned swap state through the App (docs/rig-spec.md §3, eseq-ka5t.12):
/// the bank-scoped slot toggle and its undo, track delete/undo, and the
/// project file — v18 round trip and the legacy migration.
#[cfg(test)]
mod scene_slot_enable_tests {
    use super::*;
    use crate::app::test_rig::{launch, new_scene, rack_with_samplers, Rig, PIANO, PLATE};
    use crate::sequencer::{SceneBankId, SlotEnable};

    fn sample_name(app: &App, track: usize, slot: usize) -> String {
        app.state.live_rack_track_snapshot(track).unwrap().slots[slot]
            .sample_id.as_ref().map(|(_, name, _)| name.clone()).unwrap()
    }

    /// The sample name of every slot scene `scene` plays on `track`, as the
    /// published scheduler snapshot (what triggers reach) has it.
    fn playing(app: &mut App, scene: usize, track: usize) -> Vec<String> {
        launch(app, scene);
        let snapshot = app.state.latest_scheduler_snapshot();
        let mut names: Vec<String> = snapshot.tracks[track]
            .rack_track
            .as_ref()
            .expect("a rack")
            .slots
            .iter()
            .filter(|slot| slot.enabled)
            .map(|slot| slot.sample_id.as_ref().map(|(_, name, _)| name.clone()).unwrap_or_default())
            .collect();
        names.sort();
        names
    }

    fn every_scene_plays(app: &mut App, track: usize) -> Vec<Vec<String>> {
        (0..app.state.scene_count()).map(|scene| playing(app, scene, track)).collect()
    }

    #[test]
    fn the_slot_toggle_writes_only_the_viewed_bank_as_one_undo_step() {
        let mut rig = Rig::new();
        let app = rig.app();
        let rack = rack_with_samplers(app, &[PLATE, PIANO]);
        for _ in 0..3 {
            new_scene(app);
        }
        let bank_b = app.state.create_scene_bank().unwrap();
        for _ in 0..2 {
            app.state.move_scene_to_scene_bank(2, bank_b).unwrap();
        }
        let bank_a = app.state.scene_banks()[0].id;
        let slot_id = app.state.live_rack_slot_id(rack, 1).unwrap();
        let undo_before = app.history.undo_len();

        assert!(app.set_rack_slot_enabled_in_bank_recorded(rack, 1, false, Some(bank_b)).unwrap());
        assert_eq!(app.history.undo_len(), undo_before + 1, "one undo step");
        assert_eq!(app.state.scenes_enabling_rack_slot(rack, slot_id), vec![0, 1]);
        assert_eq!(app.state.banks_enabling_rack_slot(rack, slot_id), vec![bank_a]);
        assert!(
            !app.set_rack_slot_enabled_in_bank_recorded(rack, 1, false, Some(bank_b)).unwrap(),
            "the same write again is a no-op"
        );
        assert_eq!(app.history.undo_len(), undo_before + 1);
        let (plate, piano) = (sample_name(app, rack, 0), sample_name(app, rack, 1));
        let mut both = vec![plate.clone(), piano.clone()];
        both.sort();
        assert_eq!(playing(app, 0, rack), both, "bank A keeps both slots");
        assert_eq!(playing(app, 3, rack), vec![plate.clone()], "bank B parked the piano");

        assert!(matches!(crate::app::edit::undo(app), crate::app::history::HistoryReplay::Applied(_)));
        assert_eq!(app.state.scenes_enabling_rack_slot(rack, slot_id), vec![0, 1, 2, 3]);
        assert!(matches!(crate::app::edit::redo(app), crate::app::history::HistoryReplay::Applied(_)));
        assert_eq!(app.state.scenes_enabling_rack_slot(rack, slot_id), vec![0, 1]);
        let _ = SceneBankId(0);
    }

    #[test]
    fn deleting_and_restoring_a_track_carries_its_scene_slot_state() {
        let mut rig = Rig::new();
        let app = rig.app();
        let rack = rack_with_samplers(app, &[PLATE, PIANO]);
        new_scene(app);
        let bank = app.state.scene_bank_containing(0).unwrap();
        // Scene state only on the rack track, which sits after track 0.
        assert!(app.set_rack_slot_enabled_in_bank_recorded(rack, 0, false, Some(bank)).unwrap());
        let parked = app.state.with_project_scenes(|scenes| scenes.scene_slot_enable(1, rack).cloned());
        assert!(parked.is_some());

        app.delete_track_recorded(0).expect("delete the track before the rack");
        let shifted = rack - 1;
        app.state.with_project_scenes(|scenes| {
            assert_eq!(scenes.scene_slot_enable(1, shifted).cloned(), parked, "the entry moved down");
            assert!(scenes.scene_slot_enable(1, rack).is_none());
        });
        assert!(matches!(crate::app::edit::undo(app), crate::app::history::HistoryReplay::Applied(_)));
        app.state.with_project_scenes(|scenes| {
            assert_eq!(scenes.scene_slot_enable(1, rack).cloned(), parked, "undo moves it back");
        });

        // Deleting the rack track itself drops its entries; undo restores them.
        app.delete_track_recorded(rack).expect("delete the rack");
        app.state.with_project_scenes(|scenes| {
            assert!(scenes.scenes.iter().all(|scene| scene.slot_enable.get(&rack).is_none()));
        });
        assert!(matches!(crate::app::edit::undo(app), crate::app::history::HistoryReplay::Applied(_)));
        app.state.with_project_scenes(|scenes| {
            assert_eq!(scenes.scene_slot_enable(1, rack).cloned(), parked);
        });
    }

    #[test]
    fn slot_ids_and_scene_slot_state_round_trip_through_a_project_file() {
        let mut rig = Rig::new();
        let app = rig.app();
        let rack = rack_with_samplers(app, &[PLATE, PIANO]);
        new_scene(app);
        let bank = app.state.scene_bank_containing(0).unwrap();
        // Scene 1 alone parks the plate.
        assert!(app.set_rack_slot_enabled_in_bank_recorded(rack, 0, false, Some(bank)).unwrap());
        app.state.with_scenes_mut(|scenes| {
            scenes.scenes[0].slot_enable.insert(rack, SlotEnable::from([1, 2]));
        });
        let before = every_scene_plays(app, rack);
        let ids_before: Vec<u64> = app.state.live_rack_track_snapshot(rack).unwrap().slots.iter().map(|s| s.id).collect();
        let saved = app.capture_project("slot-enable-roundtrip").unwrap();
        assert_eq!(saved.version, crate::project::project_file_version());
        assert_eq!(saved.scene_slot_enable[0], vec![(rack, vec![1, 2])]);
        assert_eq!(saved.scene_slot_enable[1], vec![(rack, vec![2])]);
        let slots = &saved.patterns[0].rack_tracks[rack].as_ref().unwrap().slots;
        assert_eq!(slots.iter().map(|slot| slot.id).collect::<Vec<_>>(), ids_before);

        rig.reload("slot-enable-roundtrip", saved);
        let app = rig.app();
        let ids_after: Vec<u64> = app.state.live_rack_track_snapshot(rack).unwrap().slots.iter().map(|s| s.id).collect();
        assert_eq!(ids_after, ids_before);
        app.state.with_project_scenes(|scenes| {
            assert_eq!(scenes.scene_slot_enable(0, rack), Some(&SlotEnable::from([1, 2])));
            assert_eq!(scenes.scene_slot_enable(1, rack), Some(&SlotEnable::from([2])));
        });
        assert_eq!(every_scene_plays(app, rack), before);
    }

    #[test]
    fn a_legacy_project_loads_with_every_scene_playing_what_it_played() {
        let mut rig = Rig::new();
        let app = rig.app();
        let rack = rack_with_samplers(app, &[PLATE, PLATE]);
        // Scene 1: a per-pattern replace leaves the piano wav in row 1 (one
        // sampler, two samples), and row 2 parked in that pattern only.
        new_scene(app);
        app.graph_controller()
            .replace_rack_slot_with_sampler(rack, 0, Path::new(PIANO))
            .expect("replace in the current pattern only");
        new_scene(app);
        let mut saved = app.capture_project("legacy-slots").unwrap();
        // Make it a v17 file: no slot ids, no scene state, the device set in
        // the patterns' stored flags.
        saved.version = 17;
        saved.scene_slot_enable.clear();
        let strip = |pattern: &mut crate::project::ProjectPattern| {
            for rack in pattern.rack_tracks.iter_mut().flatten() {
                for slot in &mut rack.slots {
                    slot.id = 0;
                }
            }
        };
        for pattern in &mut saved.patterns {
            strip(pattern);
        }
        for pattern in saved.carrier_patterns_mut() {
            strip(pattern);
        }
        saved.patterns[1].rack_tracks[rack].as_mut().unwrap().slots[1].enabled = false;
        let plate = saved.patterns[0].rack_tracks[rack].as_ref().unwrap().slots[0]
            .sample_name.clone().unwrap();
        let piano = saved.patterns[1].rack_tracks[rack].as_ref().unwrap().slots[0]
            .sample_name.clone().unwrap();
        assert_ne!(plate, piano, "the row held two samples");
        // Scene 3 was cloned from scene 2: piano in row 1, row 2 still on.
        let mut plate_and_piano = vec![plate.clone(), piano.clone()];
        plate_and_piano.sort();
        let expected = vec![vec![plate.clone(), plate.clone()], vec![piano.clone()], plate_and_piano];

        rig.reload("legacy-slots", saved);
        let app = rig.app();
        let rack_after = app.state.live_rack_track_snapshot(rack).unwrap();
        // A sample is pattern content: the row with two wavs stays one slot.
        assert_eq!(rack_after.slots.len(), 2, "no split");
        let ids: Vec<u64> = rack_after.slots.iter().map(|slot| slot.id).collect();
        assert_eq!(ids, vec![1, 2], "ids by position");
        assert_eq!(every_scene_plays(app, rack), expected, "every scene plays what it played");

        // Saved again (v18) and reopened: still the same.
        let resaved = app.capture_project("legacy-slots").unwrap();
        assert_eq!(resaved.scene_slot_enable.len(), 3);
        rig.reload("legacy-slots", resaved);
        let app = rig.app();
        assert_eq!(app.state.live_rack_track_snapshot(rack).unwrap().slots.len(), 2);
        assert_eq!(every_scene_plays(app, rack), expected);
    }

    /// eseq-ka5t.12 manual check on a real project: it loads through the
    /// App path, and every scene plays the same rack slots as the file's
    /// stored per-scene flags say (what HEAD plays). Read-only.
    ///
    /// ```sh
    /// ESEQ_RIG_PROJECT=/abs/project.json cargo nextest run -p sequencer --lib \
    ///   -E 'test(=app::projects::scene_slot_enable_tests::a_real_project_loads_with_every_scene_on_the_same_slots)' \
    ///   --run-ignored only --no-capture
    /// ```
    /// Default: `.local/benchmarks/park-probe-2026-10-23/gotham/fixture.json`.
    #[test]
    #[ignore = "needs a real project and its instruments/samples"]
    fn a_real_project_loads_with_every_scene_on_the_same_slots() {
        let path = std::env::var_os("ESEQ_RIG_PROJECT").map(PathBuf::from).unwrap_or_else(|| {
            PathBuf::from("../../.local/benchmarks/park-probe-2026-10-23/gotham/fixture.json")
        });
        let project = crate::project::load_project_from_path(&path).expect("read the project");
        assert!(project.version < crate::project::SCENE_SLOT_ENABLE_VERSION, "a legacy file");
        // HEAD: each scene's composed pattern carries its slots' stored flags.
        let stored: Vec<Vec<Option<Vec<bool>>>> = project
            .patterns
            .iter()
            .map(|pattern| {
                pattern
                    .rack_tracks
                    .iter()
                    .map(|rack| rack.as_ref().map(|rack| rack.slots.iter().map(|slot| slot.enabled).collect()))
                    .collect()
            })
            .collect();
        let mut rig = Rig::new();
        rig.app().sample_analysis = crate::analysis::AnalysisService::synchronous();
        let name = project.name.clone();
        rig.app().queue_bounce_project(&name, project).unwrap();
        while rig.app().has_pending_project_load() {
            rig.app().advance_pending_project_load().expect("the project loads");
            rig.render();
        }
        let app = rig.app();
        let mut checked = 0;
        for (scene, tracks) in stored.iter().enumerate() {
            launch(app, scene);
            let snapshot = app.state.latest_scheduler_snapshot();
            for (track, stored) in tracks.iter().enumerate() {
                let Some(stored) = stored else { continue };
                let Some(rack) = snapshot.tracks.get(track).and_then(|t| t.rack_track.as_ref()) else {
                    continue;
                };
                let playing: Vec<bool> = rack.slots.iter().map(|slot| slot.enabled).collect();
                assert_eq!(&playing, stored, "scene {} track {}", scene + 1, track + 1);
                checked += 1;
            }
        }
        eprintln!("checked {checked} (scene, rack track) pairs");
        assert!(checked > 0);
    }
}

/// Kits on/off per bank through the App (docs/rig-spec.md §6, eseq-ka5t.13):
/// the bank-scoped toggle and its undo, inheritance by new scenes, kit
/// deletion, and the project file — v19 round trip and older files.
#[cfg(test)]
mod kit_parking_tests {
    use super::*;
    use crate::app::test_rig::{launch, Rig};
    use crate::sequencer::{BankState, RackClipId, SceneBankId, SceneSwapInheritance};

    const KICK: &str = "../../content/impulses/lexicon-300-rich-plate.wav";

    fn new_scene_in(app: &mut App, bank: SceneBankId, inheritance: SceneSwapInheritance) -> usize {
        let names = app.tracks.clone();
        app.state
            .clone_pattern_in_scene_bank(
                bank,
                inheritance,
                names.len(),
                &app.graph.track_buffer_ids.clone(),
                &app.graph.track_sample_rates.clone(),
                &names,
                &app.graph.track_instrument_types.clone(),
            )
            .expect("a new scene")
    }

    /// A clip-bearing kit with one pad (steps on every beat) and four
    /// scenes: bank A = {0, 1}, bank B = {2, 3}. Every scene points at a
    /// clip except scene 3, which leaves the kit intentionally silent.
    /// Returns (group id, pad track, bank A, bank B).
    fn kit_rig(app: &mut App) -> (u64, usize, SceneBankId, SceneBankId) {
        app.graph_controller().add_track(Path::new(KICK)).expect("a loose track");
        let (group_id, _) = app.create_drum_rack_recorded(None).expect("a kit");
        let pad = app.graph_controller().add_blank_sampler_track().expect("a pad track");
        app.assign_rack_pad_track_recorded(group_id, 0, pad).expect("the pad");
        let mut scenes = app.capture_synchronized_scene_structure_state().expect("scenes");
        let mut data = scenes.effective_track_pattern(pad).expect("the pad's pattern");
        data.clear_step_content();
        for step in [0usize, 4, 8, 12] {
            data.track_bits[0] |= 1 << step;
        }
        assert!(scenes.save_effective_track_pattern(pad, data));
        app.restore_scene_structure_state(&scenes).expect("install the steps");
        app.convert_rack_to_clips_recorded(group_id).expect("clips");
        for _ in 0..3 {
            let bank = app.state.scene_bank_containing(app.state.current_scene_index()).unwrap();
            new_scene_in(app, bank, SceneSwapInheritance::Source(app.state.playing_scene()));
        }
        let bank_b = app.state.create_scene_bank().unwrap();
        for _ in 0..2 {
            app.state.move_scene_to_scene_bank(2, bank_b).unwrap();
        }
        let bank_a = app.state.scene_banks()[0].id;
        app.state.with_scenes_mut(|scenes| assert!(scenes.set_scene_rack_clip(3, group_id, None)));
        (group_id, pad, bank_a, bank_b)
    }

    fn pointers(app: &App, group_id: u64) -> Vec<Option<RackClipId>> {
        app.state.with_project_scenes(|scenes| {
            (0..scenes.scenes.len()).map(|scene| scenes.scene_rack_clip(scene, group_id)).collect()
        })
    }

    /// Whether the kit sounds in each scene, as the scheduler snapshot the
    /// launch publishes has it (pad triggers gated, sequencers stopped).
    fn sounding(app: &mut App, group_id: u64, pad: usize) -> Vec<bool> {
        (0..app.state.scene_count())
            .map(|scene| {
                launch(app, scene);
                let snapshot = app.state.latest_scheduler_snapshot();
                let parked = app.state.with_project_scenes(|s| s.kit_parked_in_scene(scene, group_id));
                assert_eq!(snapshot.rack_parked(group_id), parked, "scene {scene}");
                if parked {
                    assert!(snapshot.tracks[pad].scene_silenced, "scene {scene}: parked pads are silent");
                }
                !snapshot.tracks[pad].scene_silenced
            })
            .collect()
    }

    #[test]
    fn parking_a_kit_in_bank_b_leaves_bank_a_and_every_clip_pointer_alone() {
        let mut rig = Rig::new();
        let app = rig.app();
        let (group_id, pad, bank_a, bank_b) = kit_rig(app);
        let before = pointers(app, group_id);
        assert_eq!(sounding(app, group_id, pad), vec![true, true, true, false]);
        let undo_before = app.history.undo_len();

        assert!(app.set_kit_parked_in_bank_recorded(group_id, true, Some(bank_b)).unwrap());
        assert_eq!(app.history.undo_len(), undo_before + 1, "one undo step");
        assert!(!app.set_kit_parked_in_bank_recorded(group_id, true, Some(bank_b)).unwrap(), "no-op");
        assert_eq!(app.history.undo_len(), undo_before + 1);
        assert_eq!(pointers(app, group_id), before, "parking never touches a clip pointer");
        assert_eq!(app.kit_state_in_bank(group_id, Some(bank_b)).unwrap(), BankState::Off);
        assert_eq!(app.kit_state_in_bank(group_id, Some(bank_a)).unwrap(), BankState::On);
        assert_eq!(sounding(app, group_id, pad), vec![true, true, false, false]);
        launch(app, 2);
        assert!(app.state.latest_scheduler_snapshot().rack_parked(group_id));
        assert_eq!(app.kit_parked_bank_index(group_id), Some(1), "bank B is off");
        launch(app, 0);
        assert_eq!(app.kit_parked_bank_index(group_id), None);

        assert!(app.set_kit_parked_in_bank_recorded(group_id, false, Some(bank_b)).unwrap());
        assert_eq!(pointers(app, group_id), before);
        assert_eq!(
            sounding(app, group_id, pad),
            vec![true, true, true, false],
            "on again: every scene as it was, the intentional silence included"
        );

        // Undo the unpark, then the park: one step each.
        assert!(matches!(crate::app::edit::undo(app), crate::app::history::HistoryReplay::Applied(_)));
        assert_eq!(app.kit_state_in_bank(group_id, Some(bank_b)).unwrap(), BankState::Off);
        assert!(matches!(crate::app::edit::undo(app), crate::app::history::HistoryReplay::Applied(_)));
        assert_eq!(app.kit_state_in_bank(group_id, Some(bank_b)).unwrap(), BankState::On);
        assert!(matches!(crate::app::edit::redo(app), crate::app::history::HistoryReplay::Applied(_)));
        assert_eq!(app.kit_state_in_bank(group_id, Some(bank_b)).unwrap(), BankState::Off);
        assert_eq!(pointers(app, group_id), before);
    }

    #[test]
    fn a_mixed_bank_reads_mixed_and_turning_it_off_parks_every_scene() {
        let mut rig = Rig::new();
        let app = rig.app();
        let (group_id, _, _, bank_b) = kit_rig(app);
        app.state.with_scenes_mut(|scenes| scenes.set_kit_parked_in_scenes(group_id, true, 2..3));
        assert_eq!(app.kit_state_in_bank(group_id, Some(bank_b)).unwrap(), BankState::Mixed);
        assert!(app.set_kit_parked_in_bank_recorded(group_id, true, Some(bank_b)).unwrap());
        assert_eq!(app.kit_state_in_bank(group_id, Some(bank_b)).unwrap(), BankState::Off);
    }

    #[test]
    fn new_scenes_inherit_the_kits_their_source_or_bank_parks() {
        let mut rig = Rig::new();
        let app = rig.app();
        let (group_id, _, bank_a, bank_b) = kit_rig(app);
        assert!(app.set_kit_parked_in_bank_recorded(group_id, true, Some(bank_b)).unwrap());
        let parked = |app: &App, scene: usize| {
            app.state.with_project_scenes(|scenes| scenes.kit_parked_in_scene(scene, group_id))
        };
        // Clone of a parked scene (into its bank): parked.
        launch(app, 2);
        let clone = new_scene_in(app, bank_b, SceneSwapInheritance::Source(2));
        assert!(parked(app, clone), "a clone takes its source's");
        // `+` in bank B: the scene before it in the bank.
        launch(app, 0);
        let plus = new_scene_in(app, bank_b, SceneSwapInheritance::BankNeighbour);
        assert!(parked(app, plus), "+ takes the bank's");
        // `+` in bank A: unparked like bank A.
        let plus_a = new_scene_in(app, bank_a, SceneSwapInheritance::BankNeighbour);
        assert!(!parked(app, plus_a));
        // Copy a parked scene to a new bank.
        let bank_c = app.state.create_scene_bank().unwrap();
        let source = app.state.scene_bank_range(bank_b).unwrap().start;
        let copy = new_scene_in(app, bank_c, SceneSwapInheritance::Source(source));
        assert!(parked(app, copy), "copy to a new bank takes its source's");
        assert_eq!(app.kit_state_in_bank(group_id, Some(bank_c)).unwrap(), BankState::Off);
    }

    #[test]
    fn deleting_the_kit_forgets_it_in_every_scene_and_undo_brings_it_back() {
        let mut rig = Rig::new();
        let app = rig.app();
        let (group_id, _, _, bank_b) = kit_rig(app);
        assert!(app.set_kit_parked_in_bank_recorded(group_id, true, Some(bank_b)).unwrap());
        assert_eq!(app.unused_kits(), Vec::<u64>::new(), "bank A still plays it");
        app.state.with_scenes_mut(|scenes| {
            let count = scenes.scenes.len();
            scenes.set_kit_parked_in_scenes(group_id, true, 0..count)
        });
        assert_eq!(app.unused_kits(), vec![group_id], "parked everywhere: unused, not deleted");
        assert!(app.groups.iter().any(|group| group.id == group_id));

        app.delete_group_recorded(group_id).expect("delete the kit");
        app.state.with_project_scenes(|scenes| {
            assert!(scenes.scenes.iter().all(|scene| scene.parked_kits.is_empty()));
        });
        assert!(matches!(crate::app::edit::undo(app), crate::app::history::HistoryReplay::Applied(_)));
        app.state.with_project_scenes(|scenes| {
            assert!(scenes.scenes.iter().all(|scene| scene.parked_kits.contains(&group_id)));
        });
    }

    /// User repro: a clip duplicated in the mixer belongs to no scene; once
    /// the arrangement played it, the project could not be saved, and one the
    /// arrangement did not play was lost on save without a word.
    #[test]
    fn patterns_no_scene_plays_survive_a_save() {
        use crate::sequencer::{LaneSource, PatternId};
        let mut rig = Rig::new();
        let app = rig.app();
        app.graph_controller().add_blank_sampler_track().unwrap();
        app.graph_controller().add_blank_sampler_track().unwrap();
        crate::app::test_rig::new_scene(app);
        app.state.pattern.patterns[1].toggle_step(5);
        let duplicate = |app: &mut crate::app::App, source: PatternId| {
            let num_tracks = app.tracks.len();
            app.state
                .duplicate_track_pattern_to_next_slot(
                    1,
                    source,
                    num_tracks,
                    &app.graph.track_buffer_ids,
                    &app.graph.track_sample_rates,
                    &app.tracks,
                    &app.graph.track_instrument_types,
                )
                .expect("duplicates")
        };
        let scene = app.state.current_scene_index();
        let source = app.state.scene_track_pattern_id(scene, 1).unwrap();
        let arranged = duplicate(app, source);
        let unused = duplicate(app, arranged);
        app.state.with_project_scenes_mut(|scenes| {
            assert!(scenes.rename_track_pattern(1, arranged, "Fill".to_string()));
        });
        app.arr_clip_create(1, 0.0, 16.0, LaneSource::Pattern(arranged), 0.0).unwrap();
        // Per loose pattern: name, row, step 5, and whether the arrangement
        // plays it; then the row and count of everything in the pool.
        let read = |app: &crate::app::App| {
            let arrangement = app.state.committed_arrangement().unwrap();
            app.state.with_project_scenes(|scenes| {
                let slots = scenes.resolved_pattern_slots(1);
                let pool = &scenes.track_pools[1];
                let loose = scenes.loose_patterns(&arrangement, 2);
                assert!(loose[0].is_empty());
                let rows = loose[1]
                    .iter()
                    .map(|id| {
                        (
                            pool.name(*id).to_string(),
                            slots[id],
                            pool.get(*id).unwrap().track_bits[0] >> 5 & 1,
                            arrangement.track_lanes[1][0].pattern_id == Some(id.0),
                        )
                    })
                    .collect::<Vec<_>>();
                let mut all: Vec<_> = slots.into_values().collect();
                all.sort();
                (rows, all)
            })
        };
        let before = read(app);
        assert_eq!(before.0.len(), 2, "{unused:?}: {before:?}");
        assert_eq!((before.0[0].0.as_str(), before.0[0].2, before.0[0].3), ("Fill", 1, true));
        assert_eq!((before.0[1].2, before.0[1].3), (1, false));

        for pass in ["first", "second"] {
            let saved = rig.app().capture_project("loose-patterns").expect("saves");
            assert_eq!(saved.loose_patterns.len(), 2, "{pass}");
            rig.reload("loose-patterns", saved);
            assert_eq!(read(rig.app()), before, "{pass} reload");
        }
    }

    /// One scene, nothing arranged, four clips on a track: the scene plays
    /// one, and the other three are saved all the same.
    #[test]
    fn clips_beyond_the_only_scenes_survive_a_save_with_nothing_arranged() {
        let mut rig = Rig::new();
        let app = rig.app();
        app.graph_controller().add_blank_sampler_track().unwrap();
        let types = app.graph.track_instrument_types.clone();
        for step in 1..4 {
            app.state.with_project_scenes_mut(|scenes| {
                let id = scenes.insert_empty_track_pattern(0, None, types[0]).unwrap();
                let pool = &mut scenes.track_pools[0];
                std::sync::Arc::make_mut(pool.patterns.get_mut(&id).unwrap()).seq.track_bits[0] = 1 << step;
            });
        }
        let clips = |app: &App| {
            app.state.with_project_scenes(|scenes| {
                assert_eq!(scenes.scenes.len(), 1);
                let mut clips: Vec<_> = scenes
                    .track_pattern_cells(0)
                    .into_iter()
                    .map(|cell| {
                        let data = scenes.track_pools[0].get(cell.pattern_id).unwrap();
                        (cell.slot, data.track_bits[0], cell.assigned_to_current_scene)
                    })
                    .collect();
                clips.sort();
                clips
            })
        };
        let before = clips(app);
        assert_eq!(before.len(), 4);
        for pass in ["first", "second"] {
            let saved = rig.app().capture_project("one-scene-four-clips").expect("saves");
            rig.reload("one-scene-four-clips", saved);
            assert_eq!(clips(rig.app()), before, "{pass} reload");
        }
    }

    /// The same for a pad of a drum rack with rack clips: a duplicate of its
    /// pattern is in no rack clip. Saving again and again adds nothing.
    #[test]
    fn a_pad_pattern_in_no_rack_clip_survives_a_save() {
        let mut rig = Rig::new();
        let app = rig.app();
        let (group_id, pad, ..) = kit_rig(app);
        let source = app.state.with_project_scenes(|scenes| {
            assert!(scenes.rack_member_slot(pad).is_some(), "the pad plays rack clips");
            scenes.track_pattern_cells(pad)[0].pattern_id
        });
        app.state.with_project_scenes_mut(|scenes| {
            let id = scenes.duplicate_track_pattern_to_next_slot(pad, source).unwrap();
            assert!(scenes.rename_track_pattern(pad, id, "Fill".to_string()));
            let pool = &mut scenes.track_pools[pad];
            std::sync::Arc::make_mut(pool.patterns.get_mut(&id).unwrap()).seq.track_bits[0] = 0b1010;
        });
        // What the mixer shows on the pad, as (name, steps).
        let shown = |app: &App| {
            app.state.with_project_scenes(|scenes| {
                let mut shown: Vec<_> = scenes
                    .track_pattern_cells(pad)
                    .into_iter()
                    .map(|cell| {
                        let data = scenes.track_pools[pad].get(cell.pattern_id).unwrap();
                        (cell.name, data.track_bits[0])
                    })
                    .collect();
                shown.sort();
                shown
            })
        };
        let before = shown(app);
        assert!(before.contains(&("Fill".to_string(), 0b1010)), "{before:?}");
        let heard = sounding(app, group_id, pad);
        for pass in ["first", "second"] {
            let saved = rig.app().capture_project("loose-pad-pattern").expect("saves");
            rig.reload("loose-pad-pattern", saved);
            assert_eq!(shown(rig.app()), before, "{pass} reload");
            assert_eq!(sounding(rig.app(), group_id, pad), heard, "{pass} reload");
        }
    }

    #[test]
    fn parked_kits_round_trip_a_project_file_and_older_files_park_nothing() {
        let mut rig = Rig::new();
        let app = rig.app();
        let (group_id, pad, _, bank_b) = kit_rig(app);
        assert!(app.set_kit_parked_in_bank_recorded(group_id, true, Some(bank_b)).unwrap());
        let before = sounding(app, group_id, pad);
        let saved = app.capture_project("kit-parking-roundtrip").unwrap();
        assert_eq!(saved.version, crate::project::project_file_version());
        assert!(saved.version >= 19, "parked kits arrived in v19");
        assert_eq!(
            saved.scene_parked_kits,
            vec![vec![], vec![], vec![group_id], vec![group_id]]
        );
        let mut legacy = saved.clone();
        rig.reload("kit-parking-roundtrip", saved);
        let app = rig.app();
        assert_eq!(app.kit_state_in_bank(group_id, Some(bank_b)).unwrap(), BankState::Off);
        assert_eq!(sounding(app, group_id, pad), before);

        // A v18 file has no field: every kit is on.
        legacy.version = 18;
        legacy.scene_parked_kits.clear();
        let mut json = serde_json::to_value(&legacy).unwrap();
        assert!(json.get("scene_parked_kits").is_none(), "nothing parked writes nothing");
        json["version"] = serde_json::json!(18);
        let legacy: ProjectFile = serde_json::from_value(json).unwrap();
        rig.reload("kit-parking-legacy", legacy);
        let app = rig.app();
        app.state.with_project_scenes(|scenes| {
            assert!(scenes.scenes.iter().all(|scene| scene.parked_kits.is_empty()));
        });
        assert_eq!(sounding(app, group_id, pad), vec![true, true, true, false]);
    }
}

/// A rack slot's per-scene instrument values survive a reopen when the saved
/// layout is shorter than the live one (eseq: params appended to the
/// instrument since the save, e.g. the keytrack settings of b6606c216).
#[cfg(test)]
mod rack_slot_layout_restore_tests {
    use crate::app::test_rig::{new_scene, Rig};

    #[test]
    fn rack_custom_slot_keeps_each_scenes_values_saved_before_keytrack_params() {
        let mut rig = Rig::new();
        let app = rig.app();
        let rack = app.graph_controller().add_empty_layer_rack_track().unwrap();
        app.add_saved_instrument_slot_to_rack_sync(rack, "factory:Synths/Digi FM").unwrap();
        new_scene(app);
        rig.render();

        let app = rig.app();
        let live_slot = app.state.live_rack_track_snapshot(rack).unwrap().slots[0].clone();
        let desc = app.rack_slot_descriptor(&live_slot).expect("Digi FM descriptor").clone();
        let keytrack = desc
            .params
            .iter()
            .rev()
            .take_while(|param| crate::instruments::voice_modulator::is_keytrack_param_name(&param.name))
            .count();
        assert!(keytrack > 0, "Digi FM's descriptor ends in keytrack settings");
        let cutoff = desc.params.iter().position(|param| param.name == "cutoff").unwrap();

        // What a build from before the keytrack settings saved: the layout
        // without that tail, and a different cutoff in each scene.
        let mut project = app.capture_project("rack-layout-restore").unwrap();
        assert_eq!(project.patterns.len(), 2);
        for (scene, pattern) in project.patterns.iter_mut().enumerate() {
            let slot = &mut pattern.rack_tracks[rack].as_mut().unwrap().slots[0].instrument_slot;
            let saved = desc.params.len() - keytrack;
            slot.num_params = saved as u32;
            slot.defaults.truncate(saved);
            slot.param_node_indices.truncate(saved);
            slot.param_node_spans.truncate(saved);
            slot.plocks.truncate_params(saved);
            slot.plock_param_ids.truncate_params(saved);
            slot.defaults[cutoff] = 1000.0 * (scene + 1) as f32;
        }

        rig.reload("rack-layout-restore", project);
        let reopened = rig.app().capture_project("rack-layout-restore").unwrap();
        let cutoffs: Vec<f32> = reopened
            .patterns
            .iter()
            .map(|pattern| {
                let slot = &pattern.rack_tracks[rack].as_ref().unwrap().slots[0].instrument_slot;
                assert_eq!(slot.defaults.len(), desc.params.len(), "the keytrack tail is restored");
                slot.defaults[cutoff]
            })
            .collect();
        assert_eq!(cutoffs, vec![1000.0, 2000.0], "each scene keeps its own sound");
    }
}
