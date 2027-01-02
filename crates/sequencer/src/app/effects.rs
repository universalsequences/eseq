use std::sync::Arc;

use std::ffi::CString;
use std::sync::atomic::Ordering;
use std::time::Instant;

use crate::effects::{
    EffectDescriptor, EffectSlotSnapshot, HostControl, ParamDescriptor, ParamKind, ParamScaling,
    BUILTIN_SLOT_COUNT,
};
use crate::lisp_host::{self, MAX_CUSTOM_FX, MAX_MIDI_FX_SLOTS};
use crate::sequencer::{BusPatternSnapshot, CustomInstrumentRunMode, InstrumentType};
use eseqlisp::vm::{format_lisp_source, Value as LispValue};
use eseqlisp::Editor as LispEditor;

use super::graph::instrument_display_name;
use super::fx_chain::{
    push_fx_param, rewire_fx_chain, FxChainLocator, FxGraphEditBatch, FxLeaseSlotRemoval,
    RetainedEffectSource,
};
use super::{
    App, CompileTarget, EffectTab, HookCallback, HookUnit, PendingCompile, Region,
};

#[derive(Clone)]
pub(crate) struct PreparedRackInstrument {
    pub name: String,
    pub engine_id: usize,
    pub manifest: lisp_host::DGenManifest,
    pub lib_index: usize,
    pub run_mode: CustomInstrumentRunMode,
}

#[derive(Clone)]
struct CustomEffectEntry {
    desc: EffectDescriptor,
    snapshot: EffectSlotSnapshot,
}

#[derive(Clone)]
struct BusEffectEntry {
    desc: EffectDescriptor,
    snapshot: EffectSlotSnapshot,
    custom_name: Option<String>,
}

#[derive(Clone)]
pub(super) enum EffectClipboard {
    Audio {
        source: RetainedEffectSource,
        descriptor: EffectDescriptor,
        values: crate::effects::EffectSlotValuesSnapshot,
    },
    Midi {
        name: String,
        values: crate::effects::EffectSlotValuesSnapshot,
    },
}

fn without_parameter_locks(
    mut values: crate::effects::EffectSlotValuesSnapshot,
) -> crate::effects::EffectSlotValuesSnapshot {
    values.plocks.clear();
    values.key_locks.clear();
    values
}

/// Remap authoring values from `source_desc` onto `target_desc` when copying
/// or moving an effect across chain types (track <-> bus <-> rack).
/// Matches parameters by index when names agree and falls back to name lookup;
/// resets host-routed sidechain params (their source lists differ across
/// chains) and drops voice-envelope modulation sources when targeting chains
/// that do not support them (buses, rack slots).
fn remap_effect_values_for_target(
    source_desc: &EffectDescriptor,
    target_desc: &EffectDescriptor,
    values: &crate::effects::EffectSlotValuesSnapshot,
    allow_envelope_mod: bool,
) -> crate::effects::EffectSlotValuesSnapshot {
    let mut defaults = target_desc.params.iter().map(|p| p.default).collect::<Vec<_>>();
    for (param_idx, param) in target_desc.params.iter().enumerate() {
        if matches!(param.host_control, Some(HostControl::FxSidechain { .. })) {
            continue;
        }
        let source_idx = if source_desc
            .params
            .get(param_idx)
            .is_some_and(|candidate| candidate.name == param.name)
        {
            Some(param_idx)
        } else {
            source_desc
                .params
                .iter()
                .position(|candidate| candidate.name == param.name)
        };
        let Some(value) = source_idx.and_then(|idx| values.defaults.get(idx).copied()) else {
            continue;
        };
        if !allow_envelope_mod
            && crate::instruments::voice_modulator::is_envelope_source_param_value(
                param.node_param_idx,
                value,
            )
        {
            continue;
        }
        defaults[param_idx] = value.clamp(param.min, param.max);
    }
    let tensor_params = target_desc
        .tensor_params
        .iter()
        .map(|spec| {
            let mut default = spec.default.clone();
            if let Some(src) = values.tensor_params.iter().find(|candidate| {
                candidate.name == spec.name
                    && candidate.shape == spec.shape
                    && candidate.default.len() == default.len()
            }) {
                default.clone_from(&src.default);
            }
            crate::effects::TensorParamSnapshot {
                name: spec.name.clone(),
                shape: spec.shape.clone(),
                cell_offset: spec.cell_offset,
                default,
                plocks: Vec::new(),
            }
        })
        .collect();
    crate::effects::EffectSlotValuesSnapshot {
        num_params: target_desc.params.len(),
        defaults,
        plocks: crate::effects::StepLockRows::default(),
        key_locks: std::collections::BTreeMap::new(),
        tensor_params,
        ir: values.ir.clone(),
        prepared_ir: values.prepared_ir.clone(),
        table: values.table.clone(),
        prepared_table: values.prepared_table.clone(),
        sampler_slice_edits: values.sampler_slice_edits.clone(),
    }
}

fn retained_effect_name(source: &RetainedEffectSource) -> &str {
    match source {
        RetainedEffectSource::NativeBuiltin { name }
        | RetainedEffectSource::Compiled { name, .. } => name,
    }
}

/// Patch any host-routed sidechain params on a descriptor with the current
/// source-track labels. Builtin descriptors (e.g. Compressor) ship with a
/// placeholder "off"-only enum; lisp effects get theirs from
/// `build_effect_descriptor`.
fn patch_sidechain_labels(desc: &mut EffectDescriptor, labels: &[String]) {
    for param in &mut desc.params {
        if matches!(param.host_control, Some(HostControl::FxSidechain { .. })) {
            param.max = labels.len().saturating_sub(1) as f32;
            param.kind = ParamKind::Enum {
                labels: labels.to_vec(),
            };
        }
    }
}

/// Some builtin effects normal their sidechain input to an internal source
/// and need a node-state flag flipped when the host actually routes a track
/// into the port (buffer content alone can't distinguish "no selection" from
/// silence). Returns the node param index to write 1.0/0.0 into on sidechain
/// selection changes.
fn sidechain_active_state_param(effect_name: &str, input_channel: usize) -> Option<u64> {
    if effect_name != "Filterbank" {
        return None;
    }
    match input_channel {
        crate::effects::filterbank::FILTERBANK_FM_INPUT_CHANNEL => {
            Some(crate::effects::filterbank::FILTERBANK_PARAM_FM_EXT_ACTIVE)
        }
        crate::effects::filterbank::FILTERBANK_AM_INPUT_CHANNEL => {
            Some(crate::effects::filterbank::FILTERBANK_PARAM_AM_EXT_ACTIVE)
        }
        _ => None,
    }
}

impl App {
    pub fn copy_track_effect_to_clipboard(
        &mut self,
        track: usize,
        slot: usize,
    ) -> Result<String, String> {
        let state = self
            .state
            .pattern
            .effect_chains
            .get(track)
            .and_then(|chain| chain.get(slot))
            .ok_or_else(|| "Selected audio effect no longer exists".to_string())?;
        let source_node = state.node_id.load(Ordering::Relaxed) as i32;
        if source_node == 0 {
            return Err("Selected audio effect no longer exists".to_string());
        }
        let mut values =
            without_parameter_locks(EffectSlotSnapshot::capture_authoring_values(state));
        values.ir = values
            .ir
            .or_else(|| crate::effects::conv_reverb::ir_ref_for(source_node));
        values.table = values
            .table
            .or_else(|| crate::effects::filter_table::table_ref_for(source_node));
        let descriptor = self.graph.effect_descriptors[track][slot].clone();
        let name = descriptor.name.trim().to_string();
        let source = self.track_effect_source(track, slot)?;
        self.effect_clipboard = Some(EffectClipboard::Audio {
            source,
            descriptor,
            values,
        });
        Ok(name)
    }

    /// The device in `track`'s effect slot `slot`, retained so it can be
    /// loaded again.
    fn track_effect_source(
        &mut self,
        track: usize,
        slot: usize,
    ) -> Result<RetainedEffectSource, String> {
        let name = self.graph.effect_descriptors[track][slot]
            .name
            .trim()
            .to_string();
        let source = self
            .editor
            .effect_chain_leases
            .source(FxChainLocator::Track(track), slot)
            .cloned()
            .map(Ok)
            .unwrap_or_else(|| self.retained_effect_source_for_name(&name))?;
        self.retain_effect_source(FxChainLocator::Track(track), slot, source.clone())?;
        Ok(source)
    }

    /// `from`'s audio effects loaded into `to`'s same slots with their
    /// values (p-locks included), unrecorded: for a track being built, as a
    /// duplicate builds its copy before committing it.
    pub(crate) fn clone_track_effects_unrecorded(
        &mut self,
        from: usize,
        to: usize,
    ) -> Result<(), String> {
        let slots: Vec<usize> = (0..self.state.pattern.effect_chains[from].len())
            .filter(|slot| {
                self.state.pattern.effect_chains[from][*slot]
                    .node_id
                    .load(Ordering::Relaxed)
                    != 0
            })
            .collect();
        for slot in slots {
            let source = self.track_effect_source(from, slot)?;
            let values = EffectSlotSnapshot::capture_authoring_values(
                &self.state.pattern.effect_chains[from][slot],
            );
            self.load_effect_into_track_slot(to, slot, &source, &values)?;
        }
        Ok(())
    }

    /// Load `source` into `track`'s effect slot `slot` with `values`.
    fn load_effect_into_track_slot(
        &mut self,
        track: usize,
        slot: usize,
        source: &RetainedEffectSource,
        values: &crate::effects::EffectSlotValuesSnapshot,
    ) -> Result<(), String> {
        match source {
            RetainedEffectSource::NativeBuiltin { name } => {
                self.load_builtin_effect_to_slot_sync(track, slot, name)?;
            }
            RetainedEffectSource::Compiled {
                name,
                source: code,
                asset_base,
                origin,
            } => {
                let result = self.editor.dylib_cache.acquire(
                    lisp_host::DGenCompileKind::Effect,
                    *origin,
                    code,
                    self.graph.sample_rate,
                    asset_base.as_deref(),
                )?;
                self.apply_compiled_effect_to_slot_sync(result, name, slot, track)?;
            }
        }
        self.retain_effect_source(FxChainLocator::Track(track), slot, source.clone())?;
        EffectSlotSnapshot::restore_authoring_values(
            &self.state.pattern.effect_chains[track][slot],
            values,
        )?;
        self.state.save_current_track_effect_snapshot(track);
        self.push_track_effect_slot_defaults(track, slot);
        let node_id = self.state.pattern.effect_chains[track][slot]
            .node_id
            .load(Ordering::Relaxed) as i32;
        if let (Some(reference), Some(ir)) = (&values.ir, &values.prepared_ir) {
            self.restore_prepared_track_effect_ir(track, slot, reference, ir.clone())?;
        }
        if let (Some(reference), Some(table)) = (&values.table, &values.prepared_table) {
            self.apply_restored_filter_table_to_node(node_id, reference, table.clone())?;
        }
        self.state.publish_scheduler_snapshot();
        Ok(())
    }

    /// Load `source` into `track`'s effect slot `slot` with `values` remapped
    /// against `source_descriptor` when provided.
    fn load_effect_into_track_slot_with_descriptor(
        &mut self,
        track: usize,
        slot: usize,
        source: &RetainedEffectSource,
        source_descriptor: Option<&EffectDescriptor>,
        values: &crate::effects::EffectSlotValuesSnapshot,
    ) -> Result<(), String> {
        match source {
            RetainedEffectSource::NativeBuiltin { name } => {
                self.load_builtin_effect_to_slot_sync(track, slot, name)?;
            }
            RetainedEffectSource::Compiled {
                name,
                source: code,
                asset_base,
                origin,
            } => {
                let result = self.editor.dylib_cache.acquire(
                    lisp_host::DGenCompileKind::Effect,
                    *origin,
                    code,
                    self.graph.sample_rate,
                    asset_base.as_deref(),
                )?;
                self.apply_compiled_effect_to_slot_sync(result, name, slot, track)?;
            }
        }
        self.retain_effect_source(FxChainLocator::Track(track), slot, source.clone())?;
        let applied_values = match source_descriptor {
            Some(src_desc) => remap_effect_values_for_target(
                src_desc,
                &self.graph.effect_descriptors[track][slot],
                values,
                true,
            ),
            None => values.clone(),
        };
        EffectSlotSnapshot::restore_authoring_values(
            &self.state.pattern.effect_chains[track][slot],
            &applied_values,
        )?;
        self.state.save_current_track_effect_snapshot(track);
        self.push_track_effect_slot_defaults(track, slot);
        let node_id = self.state.pattern.effect_chains[track][slot]
            .node_id
            .load(Ordering::Relaxed) as i32;
        if let (Some(reference), Some(ir)) = (&applied_values.ir, &applied_values.prepared_ir) {
            self.restore_prepared_track_effect_ir(track, slot, reference, ir.clone())?;
        }
        if let (Some(reference), Some(table)) =
            (&applied_values.table, &applied_values.prepared_table)
        {
            self.apply_restored_filter_table_to_node(node_id, reference, table.clone())?;
        }
        self.state.publish_scheduler_snapshot();
        Ok(())
    }

    /// Load `source` into `bus_idx`'s effect slot `slot` with `values` remapped
    /// against `source_descriptor` (stripping p-locks, sidechain indices, and
    /// unsupported voice-envelope modulation sources).
    fn load_effect_into_bus_slot(
        &mut self,
        bus_idx: usize,
        slot: usize,
        source: &RetainedEffectSource,
        source_descriptor: &EffectDescriptor,
        values: &crate::effects::EffectSlotValuesSnapshot,
    ) -> Result<(), String> {
        match source {
            RetainedEffectSource::NativeBuiltin { name } => {
                self.load_builtin_bus_effect_to_slot_sync(bus_idx, slot, name)?;
            }
            RetainedEffectSource::Compiled {
                name,
                source: code,
                asset_base,
                origin,
            } => {
                let result = self.editor.dylib_cache.acquire(
                    lisp_host::DGenCompileKind::Effect,
                    *origin,
                    code,
                    self.graph.sample_rate,
                    asset_base.as_deref(),
                )?;
                self.apply_compiled_bus_effect_to_slot_sync(bus_idx, slot, name, result)?;
            }
        }
        let locator = self.bus_fx_locator(bus_idx)?;
        self.retain_effect_source(locator, slot, source.clone())?;
        let target_desc = self.buses[bus_idx].effect_descriptors[slot].clone();
        let remapped = remap_effect_values_for_target(source_descriptor, &target_desc, values, false);
        {
            let bus_slot = &mut self.buses[bus_idx].effect_slots[slot];
            bus_slot.defaults = remapped.defaults;
            for tensor in &mut bus_slot.tensor_params {
                if let Some(src_tensor) = remapped.tensor_params.iter().find(|candidate| {
                    candidate.name == tensor.name
                        && candidate.shape == tensor.shape
                        && candidate.default.len() == tensor.default.len()
                }) {
                    tensor.default.clone_from(&src_tensor.default);
                }
            }
            bus_slot.ir.clone_from(&remapped.ir);
            bus_slot.table.clone_from(&remapped.table);
            bus_slot
                .sampler_slice_edits
                .clone_from(&remapped.sampler_slice_edits);
        }
        self.push_bus_effect_slot_defaults(bus_idx, slot);
        self.sync_bus_effect_mod_active_defaults(bus_idx, slot);
        if let (Some(reference), Some(ir)) = (&remapped.ir, &remapped.prepared_ir) {
            self.restore_prepared_bus_effect_ir(bus_idx, slot, reference, ir.clone())?;
        }
        if let (Some(reference), Some(table)) = (&remapped.table, &remapped.prepared_table) {
            self.restore_prepared_bus_filter_table(bus_idx, slot, reference, table.clone())?;
        }
        self.initialize_other_bus_pattern_effect_slot(bus_idx, slot);
        self.publish_bus_effect_runtime();
        Ok(())
    }

    pub fn copy_bus_effect_to_clipboard(
        &mut self,
        bus: usize,
        slot: usize,
    ) -> Result<String, String> {
        let bus_id = self.bus_fx_locator(bus)?;
        let state = self
            .buses
            .get(bus)
            .and_then(|bus| bus.effect_slots.get(slot))
            .filter(|state| state.node_id != 0)
            .ok_or_else(|| "Selected bus effect no longer exists".to_string())?;
        let source_node = state.node_id as i32;
        let descriptor = self.buses[bus].effect_descriptors[slot].clone();
        let name = descriptor.name.trim().to_string();
        let source = self
            .editor
            .effect_chain_leases
            .source(bus_id, slot)
            .cloned()
            .map(Ok)
            .unwrap_or_else(|| self.retained_effect_source_for_name(&name))?;
        let mut values = without_parameter_locks(state.authoring_values());
        values.ir = values
            .ir
            .or_else(|| crate::effects::conv_reverb::ir_ref_for(source_node));
        values.table = values
            .table
            .or_else(|| crate::effects::filter_table::table_ref_for(source_node));
        self.retain_effect_source(bus_id, slot, source.clone())?;
        self.effect_clipboard = Some(EffectClipboard::Audio {
            source,
            descriptor,
            values,
        });
        Ok(name)
    }

    pub fn copy_rack_effect_to_clipboard(
        &mut self,
        track: usize,
        rack_slot: usize,
        effect_slot: usize,
    ) -> Result<String, String> {
        let rack = self.rack_slot_effect_snapshot(track, rack_slot)?;
        let state = rack
            .effect_slots
            .get(effect_slot)
            .filter(|state| state.node_id != 0)
            .ok_or_else(|| "Selected rack-slot effect no longer exists".to_string())?;
        let source_node = state.node_id as i32;
        let descriptor = rack.effect_descriptors[effect_slot].clone();
        let name = descriptor.name.trim().to_string();
        let locator = FxChainLocator::RackSlot {
            track,
            slot: rack_slot,
        };
        let source = self
            .editor
            .effect_chain_leases
            .source(locator, effect_slot)
            .cloned()
            .map(Ok)
            .unwrap_or_else(|| self.retained_effect_source_for_name(&name))?;
        let mut values = without_parameter_locks(state.authoring_values());
        values.ir = values
            .ir
            .or_else(|| crate::effects::conv_reverb::ir_ref_for(source_node));
        values.table = values
            .table
            .or_else(|| crate::effects::filter_table::table_ref_for(source_node));
        self.retain_effect_source(locator, effect_slot, source.clone())?;
        self.effect_clipboard = Some(EffectClipboard::Audio {
            source,
            descriptor,
            values,
        });
        Ok(name)
    }

    pub fn copy_midi_effect_to_clipboard(
        &mut self,
        track: usize,
        slot: usize,
    ) -> Result<String, String> {
        let name = self
            .state
            .pattern
            .track_params
            .get(track)
            .and_then(|params| params.midi_fx_chain().get(slot).cloned())
            .ok_or_else(|| "Selected MIDI FX no longer exists".to_string())?;
        let state = self
            .state
            .pattern
            .midi_fx_slots
            .get(track)
            .and_then(|slots| slots.get(slot))
            .ok_or_else(|| "Selected MIDI FX no longer exists".to_string())?;
        let values = without_parameter_locks(EffectSlotSnapshot::capture_authoring_values(state));
        self.effect_clipboard = Some(EffectClipboard::Midi {
            name: name.clone(),
            values,
        });
        Ok(name)
    }

    pub fn paste_effect_clipboard_to_track(&mut self, track: usize) -> Result<String, String> {
        if track >= self.tracks.len() {
            return Err(format!("Track {} does not exist", track + 1));
        }
        let copied = self
            .effect_clipboard
            .clone()
            .ok_or_else(|| "Effect clipboard is empty".to_string())?;
        match copied {
            EffectClipboard::Audio {
                source,
                descriptor,
                values,
            } => {
                let name = retained_effect_name(&source).to_string();
                let slot = (BUILTIN_SLOT_COUNT..BUILTIN_SLOT_COUNT + MAX_CUSTOM_FX)
                    .find(|slot| {
                        self.state.pattern.effect_chains[track]
                            .get(*slot)
                            .is_some_and(|state| {
                                state.node_id.load(Ordering::Relaxed) == 0
                            })
                    })
                    .ok_or_else(|| "No free audio effect slots available".to_string())?;
                self.apply_recorded_track_effect_chain_mutation(
                    track,
                    "Paste audio effect",
                    |app| {
                        app.load_effect_into_track_slot_with_descriptor(
                            track,
                            slot,
                            &source,
                            Some(&descriptor),
                            &values,
                        )
                    },
                )?;
                Ok(format!("Pasted audio effect '{name}' to track {}", track + 1))
            }
            EffectClipboard::Midi { name, values } => {
                let slot = self
                    .next_free_midi_fx_slot(track)
                    .ok_or_else(|| "No free MIDI FX slots available".to_string())?;
                self.apply_recorded_track_midi_fx_chain_mutation(
                    track,
                    "Paste MIDI FX",
                    |app| {
                        let pasted_slot = app.add_midi_fx_to_track_sync(track, &name)?;
                        debug_assert_eq!(pasted_slot, slot);
                        EffectSlotSnapshot::restore_authoring_values(
                            &app.state.pattern.midi_fx_slots[track][pasted_slot],
                            &values,
                        )?;
                        app.state.save_current_track_midi_fx_snapshot(track);
                        app.state.publish_scheduler_snapshot();
                        Ok(())
                    },
                )?;
                Ok(format!("Pasted MIDI FX '{name}' to track {}", track + 1))
            }
        }
    }

    pub fn paste_effect_clipboard_to_bus(&mut self, bus_idx: usize) -> Result<String, String> {
        let bus_name = self
            .buses
            .get(bus_idx)
            .map(|bus| bus.name.clone())
            .ok_or_else(|| format!("Bus {} does not exist", bus_idx + 1))?;
        let copied = self
            .effect_clipboard
            .clone()
            .ok_or_else(|| "Effect clipboard is empty".to_string())?;
        match copied {
            EffectClipboard::Audio {
                source,
                descriptor,
                values,
            } => {
                let name = retained_effect_name(&source).to_string();
                let slot = self
                    .next_free_bus_effect_slot(bus_idx)
                    .ok_or_else(|| "No free bus effect slots available".to_string())?;
                self.apply_recorded_bus_effect_chain_mutation(
                    bus_idx,
                    "Paste bus effect",
                    |app| {
                        app.load_effect_into_bus_slot(bus_idx, slot, &source, &descriptor, &values)
                    },
                )?;
                Ok(format!("Pasted audio effect '{name}' to {bus_name}"))
            }
            EffectClipboard::Midi { .. } => {
                Err("MIDI FX cannot be pasted onto a bus or group".to_string())
            }
        }
    }

    /// Move a track audio effect into a bus or group's effect chain,
    /// preserving parameters, IRs, and filter tables while dropping p-locks
    /// and chain-specific routing/envelope modulation.
    pub fn move_track_effect_to_bus_sync(
        &mut self,
        source_track: usize,
        source_slot: usize,
        target_bus: usize,
        target_slot: Option<usize>,
    ) -> Result<usize, String> {
        if source_track >= self.tracks.len() {
            return Err("Invalid source track index".to_string());
        }
        if target_bus >= self.buses.len() {
            return Err(format!("Bus {} not found", target_bus + 1));
        }
        if source_slot < BUILTIN_SLOT_COUNT {
            return Err("Cannot move a built-in effect slot".to_string());
        }
        let state = self
            .state
            .pattern
            .effect_chains
            .get(source_track)
            .and_then(|chain| chain.get(source_slot))
            .filter(|state| state.node_id.load(Ordering::Relaxed) != 0)
            .ok_or_else(|| "Source effect slot is empty".to_string())?;
        let source_node = state.node_id.load(Ordering::Relaxed) as i32;
        let mut values =
            without_parameter_locks(EffectSlotSnapshot::capture_authoring_values(state));
        values.ir = values
            .ir
            .or_else(|| crate::effects::conv_reverb::ir_ref_for(source_node));
        values.table = values
            .table
            .or_else(|| crate::effects::filter_table::table_ref_for(source_node));
        let source_descriptor = self.graph.effect_descriptors[source_track][source_slot].clone();
        let source = self.track_effect_source(source_track, source_slot)?;

        let insert_before = target_slot.filter(|slot| {
            self.buses
                .get(target_bus)
                .and_then(|bus| bus.effect_slots.get(*slot))
                .is_some_and(|effect| effect.node_id != 0)
        });
        let destination_slot = match insert_before {
            Some(slot) => self.prepare_bus_effect_insert_slot(target_bus, slot)?,
            None => self
                .next_free_bus_effect_slot(target_bus)
                .ok_or_else(|| "No free bus effect slots available".to_string())?,
        };
        self.load_effect_into_bus_slot(
            target_bus,
            destination_slot,
            &source,
            &source_descriptor,
            &values,
        )?;
        self.graph_controller()
            .delete_custom_effect_slot(source_track, source_slot)?;
        self.state.publish_scheduler_snapshot();
        Ok(destination_slot)
    }

    /// Move a bus or group audio effect into a track's effect chain,
    /// preserving parameters, IRs, and filter tables while dropping p-locks.
    pub fn move_bus_effect_to_track_sync(
        &mut self,
        source_bus: usize,
        source_slot: usize,
        target_track: usize,
        target_slot: Option<usize>,
    ) -> Result<usize, String> {
        if source_bus >= self.buses.len() {
            return Err(format!("Bus {} not found", source_bus + 1));
        }
        if target_track >= self.tracks.len() {
            return Err("Invalid target track index".to_string());
        }
        if target_slot.is_some_and(|slot| slot < BUILTIN_SLOT_COUNT) {
            return Err("Cannot move before a built-in effect slot".to_string());
        }
        let bus_locator = self.bus_fx_locator(source_bus)?;
        let state = self
            .buses
            .get(source_bus)
            .and_then(|bus| bus.effect_slots.get(source_slot))
            .filter(|state| state.node_id != 0)
            .ok_or_else(|| "Source bus effect slot is empty".to_string())?;
        let source_node = state.node_id as i32;
        let source_descriptor = self.buses[source_bus].effect_descriptors[source_slot].clone();
        let name = source_descriptor.name.trim().to_string();
        let source = self
            .editor
            .effect_chain_leases
            .source(bus_locator, source_slot)
            .cloned()
            .map(Ok)
            .unwrap_or_else(|| self.retained_effect_source_for_name(&name))?;
        let mut values = without_parameter_locks(state.authoring_values());
        values.ir = values
            .ir
            .or_else(|| crate::effects::conv_reverb::ir_ref_for(source_node));
        values.table = values
            .table
            .or_else(|| crate::effects::filter_table::table_ref_for(source_node));

        let insert_before = target_slot.filter(|slot| {
            self.state
                .pattern
                .effect_chains
                .get(target_track)
                .and_then(|chain| chain.get(*slot))
                .is_some_and(|effect| effect.node_id.load(Ordering::Relaxed) != 0)
        });
        let destination_slot = match insert_before {
            Some(slot) => self.prepare_custom_effect_insert_slot(target_track, slot)?,
            None => (BUILTIN_SLOT_COUNT..BUILTIN_SLOT_COUNT + MAX_CUSTOM_FX)
                .find(|slot| {
                    self.state.pattern.effect_chains[target_track]
                        .get(*slot)
                        .is_some_and(|state| state.node_id.load(Ordering::Relaxed) == 0)
                })
                .ok_or_else(|| "No free audio effect slots available".to_string())?,
        };
        self.load_effect_into_track_slot_with_descriptor(
            target_track,
            destination_slot,
            &source,
            Some(&source_descriptor),
            &values,
        )?;
        self.state
            .copy_current_effect_values_to_all_track_patterns(target_track, destination_slot);
        self.delete_bus_effect_slot(source_bus, source_slot)?;
        self.publish_bus_effect_runtime();
        self.state.publish_scheduler_snapshot();
        Ok(destination_slot)
    }

    /// Move a bus/group effect within the same bus or across to a different
    /// bus/group.
    pub fn move_bus_effect_between_buses_sync(
        &mut self,
        source_bus: usize,
        source_slot: usize,
        target_bus: usize,
        target_slot: Option<usize>,
    ) -> Result<usize, String> {
        if source_bus == target_bus {
            return self.move_bus_effect_slot_sync(source_bus, source_slot, target_slot);
        }
        if source_bus >= self.buses.len() {
            return Err(format!("Bus {} not found", source_bus + 1));
        }
        if target_bus >= self.buses.len() {
            return Err(format!("Bus {} not found", target_bus + 1));
        }
        let bus_locator = self.bus_fx_locator(source_bus)?;
        let state = self
            .buses
            .get(source_bus)
            .and_then(|bus| bus.effect_slots.get(source_slot))
            .filter(|state| state.node_id != 0)
            .ok_or_else(|| "Source bus effect slot is empty".to_string())?;
        let source_node = state.node_id as i32;
        let source_descriptor = self.buses[source_bus].effect_descriptors[source_slot].clone();
        let name = source_descriptor.name.trim().to_string();
        let source = self
            .editor
            .effect_chain_leases
            .source(bus_locator, source_slot)
            .cloned()
            .map(Ok)
            .unwrap_or_else(|| self.retained_effect_source_for_name(&name))?;
        let mut values = without_parameter_locks(state.authoring_values());
        values.ir = values
            .ir
            .or_else(|| crate::effects::conv_reverb::ir_ref_for(source_node));
        values.table = values
            .table
            .or_else(|| crate::effects::filter_table::table_ref_for(source_node));

        let insert_before = target_slot.filter(|slot| {
            self.buses
                .get(target_bus)
                .and_then(|bus| bus.effect_slots.get(*slot))
                .is_some_and(|effect| effect.node_id != 0)
        });
        let destination_slot = match insert_before {
            Some(slot) => self.prepare_bus_effect_insert_slot(target_bus, slot)?,
            None => self
                .next_free_bus_effect_slot(target_bus)
                .ok_or_else(|| "No free bus effect slots available".to_string())?,
        };
        self.load_effect_into_bus_slot(
            target_bus,
            destination_slot,
            &source,
            &source_descriptor,
            &values,
        )?;
        self.delete_bus_effect_slot(source_bus, source_slot)?;
        self.publish_bus_effect_runtime();
        Ok(destination_slot)
    }

    pub(super) fn reclaim_applied_effect_leases(&mut self) {
        let applied =
            unsafe { crate::audiograph::graph_edit_applied_batch_serial(self.graph.lg.0) };
        self.editor.effect_chain_leases.reclaim_applied(applied);
    }

    fn bus_fx_locator(&self, bus_idx: usize) -> Result<FxChainLocator, String> {
        self.buses
            .get(bus_idx)
            .map(|bus| FxChainLocator::Bus(bus.id))
            .ok_or_else(|| format!("Bus {} not found", bus_idx + 1))
    }

    pub(super) fn set_track_effect_lease(
        &mut self,
        track: usize,
        slot_idx: usize,
        lease: Option<lisp_host::DylibLease>,
        retire_after: u64,
    ) -> Result<(), String> {
        self.reclaim_applied_effect_leases();
        self.editor.effect_chain_leases.set(
            FxChainLocator::Track(track),
            slot_idx,
            lease,
            retire_after,
        )
    }

    pub(super) fn insert_empty_track_effect_lease_slot(
        &mut self,
        track: usize,
        slot_idx: usize,
    ) -> Result<(), String> {
        self.editor
            .effect_chain_leases
            .insert_empty_slot(FxChainLocator::Track(track), slot_idx)
    }

    pub(super) fn move_track_effect_lease_slot(
        &mut self,
        track: usize,
        source_slot: usize,
        target_slot: usize,
    ) -> Result<(), String> {
        self.editor.effect_chain_leases.move_slot(
            FxChainLocator::Track(track),
            source_slot,
            target_slot,
        )
    }

    pub(super) fn insert_empty_bus_effect_lease_slot(
        &mut self,
        bus_idx: usize,
        slot_idx: usize,
    ) -> Result<(), String> {
        let locator = self.bus_fx_locator(bus_idx)?;
        self.editor
            .effect_chain_leases
            .insert_empty_slot(locator, slot_idx)
    }

    pub(super) fn move_bus_effect_lease_slot(
        &mut self,
        bus_idx: usize,
        source_slot: usize,
        target_slot: usize,
    ) -> Result<(), String> {
        let locator = self.bus_fx_locator(bus_idx)?;
        self.editor
            .effect_chain_leases
            .move_slot(locator, source_slot, target_slot)
    }

    fn compile_saved_effect(&self, name: &str) -> Result<lisp_host::CompileResult, String> {
        let source_path = lisp_host::effect_source_path(name);
        let source = std::fs::read_to_string(&source_path).map_err(|e| {
            format!(
                "Failed to read effect source for '{name}' at {}: {e}",
                source_path.display()
            )
        })?;
        self.editor.dylib_cache.acquire(
            lisp_host::DGenCompileKind::Effect,
            lisp_host::DGenSourceOrigin::Custom,
            &source,
            self.graph.sample_rate,
            source_path.parent(),
        )
    }

    pub(super) fn retained_effect_source_for_name(
        &self,
        name: &str,
    ) -> Result<RetainedEffectSource, String> {
        if EffectDescriptor::builtin_insert(name).is_some() {
            return Ok(RetainedEffectSource::NativeBuiltin {
                name: name.to_string(),
            });
        }
        if let Some(builtin) = crate::effects::dgen_builtin::find(name) {
            return Ok(RetainedEffectSource::Compiled {
                name: name.to_string(),
                source: builtin.source.to_string(),
                asset_base: None,
                origin: builtin.origin,
            });
        }
        let source_path = lisp_host::effect_source_path(name);
        Ok(RetainedEffectSource::Compiled {
            name: name.to_string(),
            source: std::fs::read_to_string(&source_path).map_err(|error| {
                format!(
                    "Failed to read effect source for '{name}' at {}: {error}",
                    source_path.display()
                )
            })?,
            asset_base: source_path.parent().map(std::path::Path::to_path_buf),
            origin: lisp_host::DGenSourceOrigin::Custom,
        })
    }

    /// Retain a compiled effect source for a track slot without consulting the
    /// effects library on disk. Draft edit sessions (new-effect / fork drafts)
    /// live in a temp directory under a name the library does not know, so
    /// name-based retention would fail with a spurious missing-file error
    /// (eseq-u2h); the session hands over the exact source it compiled
    /// instead.
    pub fn retain_compiled_effect_source_for_track_slot(
        &mut self,
        track: usize,
        slot: usize,
        name: &str,
        source: &str,
        asset_base: Option<std::path::PathBuf>,
        origin: lisp_host::DGenSourceOrigin,
    ) -> Result<(), String> {
        self.retain_effect_source(
            FxChainLocator::Track(track),
            slot,
            RetainedEffectSource::Compiled {
                name: name.to_string(),
                source: source.to_string(),
                asset_base,
                origin,
            },
        )
    }

    pub(super) fn retain_effect_source(
        &mut self,
        locator: FxChainLocator,
        slot: usize,
        source: RetainedEffectSource,
    ) -> Result<(), String> {
        self.editor.effect_chain_leases.set_source(locator, slot, Some(source))
    }

    pub(super) fn sync_scratch_runtime_descriptors(&self) {
        self.state.set_scratch_runtime_descriptors(
            self.graph.effect_descriptors.clone(),
            self.graph.instrument_descriptors.clone(),
        );
    }

    pub(crate) fn rebuild_scratch_runtime_from_buffer(&mut self) -> Result<(), String> {
        let track = self
            .ui
            .cursor_track
            .min(self.state.active_track_count().saturating_sub(1));
        let cursor_step = self.ui.cursor_step;
        self.sync_scratch_runtime_descriptors();
        let mut runtime = lisp_host::ScratchControlRuntime::new(
            Arc::clone(&self.state),
            self.graph.effect_descriptors.clone(),
            self.graph.instrument_descriptors.clone(),
            track,
            cursor_step,
        );
        let evaluated_source = self.state.scratch_source();
        let scratch_source = lisp_host::midi_fx_library_source_with_user_source(
            &lisp_host::process_library_source_with_user_source(&evaluated_source),
        );
        if !scratch_source.trim().is_empty() {
            runtime.eval(&scratch_source)?;
        }
        self.editor.scratch_runtime = Some(runtime);
        Ok(())
    }

    fn register_hook_from_payload(
        &mut self,
        editor: &mut LispEditor,
        track: usize,
        payload: &LispValue,
    ) -> Option<String> {
        let LispValue::Map(map) = payload else {
            return Some("register-hook expects a payload map".to_string());
        };

        let unit = match map.get("unit").map(|v| v.borrow().clone()) {
            Some(LispValue::Keyword(name)) if name == "step" => HookUnit::Step,
            Some(LispValue::Keyword(name)) if name == "beat" => HookUnit::Beat,
            Some(LispValue::Keyword(name)) if name == "bar" => HookUnit::Bar,
            _ => return Some("hook unit must be :step, :beat, or :bar".to_string()),
        };

        let interval = match map.get("interval").map(|v| v.borrow().clone()) {
            Some(LispValue::Number(n)) if n >= 1.0 => n as u64,
            _ => return Some("hook interval must be >= 1".to_string()),
        };

        let callback = match map.get("callback").map(|v| v.borrow().clone()) {
            Some(LispValue::Closure(_, _)) => {
                let callback_name = format!("__scratch_hook_{}", self.editor.next_hook_callback_id);
                self.editor.next_hook_callback_id += 1;
                editor
                    .runtime_mut()
                    .set_global_value(&callback_name, map["callback"].borrow().clone());
                HookCallback::Global(callback_name)
            }
            Some(value) => HookCallback::Source(format_lisp_source(&value)),
            None => match map.get("code").map(|v| v.borrow().clone()) {
                Some(LispValue::String(code)) if !code.trim().is_empty() => {
                    HookCallback::Source(code)
                }
                _ => return Some("hook callback must be a quoted form or lambda".to_string()),
            },
        };

        Some(self.register_control_hook(unit, interval, track, callback))
    }

    pub fn add_saved_instrument_track_sync(&mut self, name: &str) -> Result<usize, String> {
        let source = lisp_host::load_instrument_source(name).map_err(|e| e.to_string())?;
        let run_mode = lisp_host::load_instrument_run_mode(name).map_err(|e| e.to_string())?;
        let asset_base = lisp_host::instrument_source_path(name)
            .ok()
            .and_then(|path| path.parent().map(|parent| parent.to_path_buf()));

        if let Some(cache_idx) = self.cached_instrument_engine_idx(name, &source) {
            let manifest = self.editor.engine_registry.engines[cache_idx]
                .manifest
                .clone();
            let lib_index = self.editor.engine_registry.engines[cache_idx].lib_index;
            let lib_ptr: *const lisp_host::LoadedDGenLib = &self.editor.instrument_libs[lib_index];
            let engine_id = if run_mode == CustomInstrumentRunMode::FreePatch {
                self.register_dedicated_instrument_engine(name, &source, &manifest, lib_index)?
            } else {
                cache_idx
            };
            return unsafe {
                self.graph_controller()
                    .add_custom_track(name, engine_id, &manifest, &*lib_ptr, run_mode)
            };
        }

        let result = lisp_host::compile_and_load_instrument_with_asset_base(
            &source,
            self.graph.sample_rate,
            asset_base.as_deref(),
        )?;
        let cache_idx =
            self.cache_instrument_engine(name, &source, &result.manifest, result.lib, result.lease);
        let manifest = self.editor.engine_registry.engines[cache_idx]
            .manifest
            .clone();
        let lib_index = self.editor.engine_registry.engines[cache_idx].lib_index;
        let lib_ptr: *const lisp_host::LoadedDGenLib = &self.editor.instrument_libs[lib_index];
        let engine_id = if run_mode == CustomInstrumentRunMode::FreePatch {
            self.register_dedicated_instrument_engine(name, &source, &manifest, lib_index)?
        } else {
            cache_idx
        };
        unsafe {
            self.graph_controller()
                .add_custom_track(name, engine_id, &manifest, &*lib_ptr, run_mode)
        }
    }

    pub(crate) fn prepare_saved_instrument_for_rack_slot_sync(
        &mut self,
        name: &str,
    ) -> Result<PreparedRackInstrument, String> {
        let source = lisp_host::load_instrument_source(name).map_err(|e| e.to_string())?;
        let run_mode = lisp_host::load_instrument_run_mode(name).map_err(|e| e.to_string())?;
        let asset_base = lisp_host::instrument_source_path(name)
            .ok()
            .and_then(|path| path.parent().map(|parent| parent.to_path_buf()));

        let cache_idx = if let Some(cache_idx) = self.cached_instrument_engine_idx(name, &source) {
            cache_idx
        } else {
            let result = lisp_host::compile_and_load_instrument_with_asset_base(
                &source,
                self.graph.sample_rate,
                asset_base.as_deref(),
            )?;
            self.cache_instrument_engine(name, &source, &result.manifest, result.lib, result.lease)
        };

        let manifest = self.editor.engine_registry.engines[cache_idx]
            .manifest
            .clone();
        let lib_index = self.editor.engine_registry.engines[cache_idx].lib_index;
        Ok(PreparedRackInstrument {
            name: name.to_string(),
            engine_id: cache_idx,
            manifest,
            lib_index,
            run_mode,
        })
    }

    /// Add saved instrument `name` as a slot of rack `track`, enabled in
    /// every scene (programmatic callers; the UI's drop is bank-scoped:
    /// `add_saved_instrument_slot_to_rack_in_bank_sync`).
    pub fn add_saved_instrument_slot_to_rack_sync(
        &mut self,
        track: usize,
        name: &str,
    ) -> Result<usize, String> {
        let prepared = self.prepare_saved_instrument_for_rack_slot_sync(name)?;
        let lib_ptr: *const lisp_host::LoadedDGenLib =
            &self.editor.instrument_libs[prepared.lib_index];
        self.apply_recorded_rack_slot_add(track, "Add rack instrument", |app| unsafe {
            app.graph_controller().add_custom_slot_to_rack(
                track,
                &prepared.name,
                prepared.engine_id,
                &prepared.manifest,
                &*lib_ptr,
                prepared.run_mode,
            )
        })
    }

    pub fn replace_rack_slot_with_saved_instrument_sync(
        &mut self,
        track: usize,
        slot: usize,
        name: &str,
    ) -> Result<(), String> {
        if self.graph.track_instrument_types.get(track) != Some(&InstrumentType::Rack) {
            return Err("Current track is not a rack".to_string());
        }
        let rack = self
            .state
            .pattern
            .rack_tracks
            .lock()
            .unwrap()
            .get(track)
            .cloned()
            .flatten()
            .ok_or_else(|| "Rack track has no rack metadata".to_string())?;
        if rack.slots.get(slot).is_none() {
            return Err("Invalid instrument rack layer".to_string());
        }

        let prepared = self.prepare_saved_instrument_for_rack_slot_sync(name)?;
        self.apply_recorded_rack_slot_source_replacement(
            track,
            slot,
            "Replace rack instrument",
            |app| {
                app.graph_controller().replace_rack_slot_with_custom(
                    track,
                    slot,
                    &prepared.name,
                    prepared.engine_id,
                    &prepared.manifest,
                    prepared.run_mode,
                )
            },
        )
    }

    pub fn try_add_cached_saved_instrument_track_sync(
        &mut self,
        name: &str,
        source: &str,
        run_mode: CustomInstrumentRunMode,
    ) -> Option<Result<usize, String>> {
        let cache_idx = self.cached_instrument_engine_idx(name, source)?;
        let manifest = self.editor.engine_registry.engines[cache_idx]
            .manifest
            .clone();
        let lib_index = self.editor.engine_registry.engines[cache_idx].lib_index;
        let lib_ptr: *const lisp_host::LoadedDGenLib = &self.editor.instrument_libs[lib_index];
        let engine_id = if run_mode == CustomInstrumentRunMode::FreePatch {
            match self.register_dedicated_instrument_engine(name, source, &manifest, lib_index) {
                Ok(engine_id) => engine_id,
                Err(error) => return Some(Err(error)),
            }
        } else {
            cache_idx
        };
        Some(unsafe {
            self.graph_controller()
                .add_custom_track(name, engine_id, &manifest, &*lib_ptr, run_mode)
        })
    }

    pub fn try_swap_track_to_cached_saved_instrument_sync(
        &mut self,
        track: usize,
        name: &str,
        source: &str,
        run_mode: CustomInstrumentRunMode,
    ) -> Option<Result<crate::sequencer::InstrumentSlotResetSummary, String>> {
        let cache_idx = self.cached_instrument_engine_idx(name, source)?;
        let manifest = self.editor.engine_registry.engines[cache_idx]
            .manifest
            .clone();
        let lib_index = self.editor.engine_registry.engines[cache_idx].lib_index;
        let lib_ptr: *const lisp_host::LoadedDGenLib =
            match self.editor.instrument_libs.get(lib_index) {
                Some(lib) => lib,
                None => {
                    return Some(Err(format!(
                        "Instrument engine {cache_idx} references missing library {lib_index}"
                    )));
                }
            };
        let engine_id = if run_mode == CustomInstrumentRunMode::FreePatch {
            match self.register_dedicated_instrument_engine(name, source, &manifest, lib_index) {
                Ok(engine_id) => engine_id,
                Err(error) => return Some(Err(error)),
            }
        } else {
            cache_idx
        };
        Some(self.apply_recorded_instrument_binding_mutation(
            track,
            "Replace instrument",
            |app| unsafe {
                app.graph_controller().replace_track_with_custom_instrument(
                    track, name, engine_id, &manifest, &*lib_ptr, run_mode,
                )
            },
        ))
    }

    pub fn add_compiled_saved_instrument_track_sync(
        &mut self,
        name: &str,
        source: &str,
        run_mode: CustomInstrumentRunMode,
        result: lisp_host::CompileResult,
    ) -> Result<usize, String> {
        let cache_idx =
            self.cache_instrument_engine(name, source, &result.manifest, result.lib, result.lease);
        let manifest = self.editor.engine_registry.engines[cache_idx]
            .manifest
            .clone();
        let lib_index = self.editor.engine_registry.engines[cache_idx].lib_index;
        let lib_ptr: *const lisp_host::LoadedDGenLib = &self.editor.instrument_libs[lib_index];
        let engine_id = if run_mode == CustomInstrumentRunMode::FreePatch {
            self.register_dedicated_instrument_engine(name, source, &manifest, lib_index)?
        } else {
            cache_idx
        };
        unsafe {
            self.graph_controller()
                .add_custom_track(name, engine_id, &manifest, &*lib_ptr, run_mode)
        }
    }

    pub fn swap_track_to_compiled_saved_instrument_sync(
        &mut self,
        track: usize,
        name: &str,
        source: &str,
        run_mode: CustomInstrumentRunMode,
        result: lisp_host::CompileResult,
    ) -> Result<crate::sequencer::InstrumentSlotResetSummary, String> {
        let cache_idx =
            self.cache_instrument_engine(name, source, &result.manifest, result.lib, result.lease);
        let manifest = self.editor.engine_registry.engines[cache_idx]
            .manifest
            .clone();
        let lib_index = self.editor.engine_registry.engines[cache_idx].lib_index;
        let lib_ptr: *const lisp_host::LoadedDGenLib =
            self.editor.instrument_libs.get(lib_index).ok_or_else(|| {
                format!("Instrument engine {cache_idx} references missing library {lib_index}")
            })?;
        let engine_id = if run_mode == CustomInstrumentRunMode::FreePatch {
            self.register_dedicated_instrument_engine(name, source, &manifest, lib_index)?
        } else {
            cache_idx
        };
        self.apply_recorded_instrument_binding_mutation(
            track,
            "Replace instrument",
            |app| unsafe {
                app.graph_controller().replace_track_with_custom_instrument(
                    track, name, engine_id, &manifest, &*lib_ptr, run_mode,
                )
            },
        )
    }

    pub fn add_transient_instrument_track_sync(
        &mut self,
        name: &str,
        source: &str,
        asset_base: Option<&std::path::Path>,
    ) -> Result<usize, String> {
        let result = lisp_host::compile_and_load_instrument_with_origin(
            source,
            self.graph.sample_rate,
            asset_base,
            lisp_host::DGenSourceOrigin::Draft,
        )?;
        let cache_idx =
            self.cache_instrument_engine(name, source, &result.manifest, result.lib, result.lease);
        let manifest = self.editor.engine_registry.engines[cache_idx]
            .manifest
            .clone();
        let lib_index = self.editor.engine_registry.engines[cache_idx].lib_index;
        let lib_ptr: *const lisp_host::LoadedDGenLib = &self.editor.instrument_libs[lib_index];
        unsafe {
            self.graph_controller().add_custom_track(
                name,
                cache_idx,
                &manifest,
                &*lib_ptr,
                crate::sequencer::CustomInstrumentRunMode::Instrument,
            )
        }
    }

    /// Point engine `engine_id` at instrument id `name` (a release Save just
    /// cut), so a project save pins the track to it.
    pub fn rename_instrument_engine(&mut self, engine_id: usize, name: &str) {
        self.editor.engine_registry.rename(engine_id, name);
    }

    pub fn replace_current_custom_instrument_sync(
        &mut self,
        name: &str,
        source: &str,
    ) -> Result<(), String> {
        if self.tracks.is_empty() {
            return Err("No current track is available.".to_string());
        }
        let track = self.ui.cursor_track;
        self.replace_custom_instrument_track_sync(track, name, source)
    }

    /// Recompile the custom instrument running on `track` from its dsp.lisp
    /// on disk, in place (eseq-63j4.4: files edited outside the app, e.g. by
    /// a coding agent). Every track sharing that engine picks it up and keeps
    /// the values of parameters whose names survived. Returns the
    /// instrument id; a compile error leaves the running engine untouched.
    pub fn reload_custom_instrument_from_disk(&mut self, track: usize) -> Result<String, String> {
        if self.graph.track_instrument_types.get(track) != Some(&InstrumentType::Custom) {
            return Err("the selected track does not play a custom instrument".to_string());
        }
        let name = self
            .graph
            .track_engine_ids
            .get(track)
            .copied()
            .flatten()
            .and_then(|engine_id| self.editor.engine_registry.get(engine_id))
            .map(|engine| engine.name.clone())
            .ok_or_else(|| "the track's instrument could not be resolved".to_string())?;
        let source = lisp_host::load_instrument_source(&name)
            .map_err(|error| format!("cannot read dsp.lisp of '{name}': {error}"))?;
        self.replace_custom_instrument_track_sync(track, &name, &source)?;
        Ok(name)
    }

    pub fn replace_custom_instrument_track_sync(
        &mut self,
        track: usize,
        name: &str,
        source: &str,
    ) -> Result<(), String> {
        if self.graph.track_instrument_types.get(track) != Some(&InstrumentType::Custom) {
            return Err("The current track is not a custom instrument track.".to_string());
        }
        let runtime_engine_id = self
            .graph
            .track_engine_ids
            .get(track)
            .and_then(|engine_id| *engine_id)
            .ok_or_else(|| {
                "The current custom instrument track has no engine binding.".to_string()
            })?;

        let asset_base = lisp_host::instrument_source_path(name)
            .ok()
            .and_then(|path| path.parent().map(|parent| parent.to_path_buf()));
        let result = lisp_host::compile_and_load_instrument_with_asset_base(
            source,
            self.graph.sample_rate,
            asset_base.as_deref(),
        )?;
        let manifest = result.manifest.clone();
        let lib_index = self.push_instrument_lib(result.lib, result.lease);
        let lib_ptr: *const lisp_host::LoadedDGenLib = &self.editor.instrument_libs[lib_index];
        unsafe {
            self.graph_controller()
                .hot_reload_instrument(track, &manifest, &*lib_ptr)
        }
        .map_err(|e| e.to_string())?;
        self.push_instrument_defaults_for_track(track);
        self.editor.engine_registry.replace_at(
            runtime_engine_id,
            super::EngineDescriptor {
                name: name.to_string(),
                source: source.to_string(),
                manifest: manifest.clone(),
                lib_index,
                shared_runtime: self
                    .editor
                    .engine_registry
                    .get(runtime_engine_id)
                    .map(|engine| engine.shared_runtime)
                    .unwrap_or(true),
            },
        );

        self.set_automatic_track_name(track, instrument_display_name(name));
        if let Some(sound) = self
            .state
            .pattern
            .track_sound_state
            .lock()
            .unwrap()
            .get_mut(track)
        {
            sound.engine_id = Some(runtime_engine_id);
        }
        Ok(())
    }

    pub fn replace_custom_instrument_engine_sync(
        &mut self,
        engine_id: usize,
        name: &str,
        source: &str,
    ) -> Result<(), String> {
        let track = self
            .graph
            .track_engine_ids
            .iter()
            .position(|track_engine_id| *track_engine_id == Some(engine_id))
            .ok_or_else(|| format!("No live track is using instrument engine id {engine_id}."))?;
        if self.graph.track_instrument_types.get(track) != Some(&InstrumentType::Custom) {
            return Err(
                "The target engine is not attached to a custom instrument track.".to_string(),
            );
        }

        let asset_base = lisp_host::instrument_source_path(name)
            .ok()
            .and_then(|path| path.parent().map(|parent| parent.to_path_buf()));
        let result = lisp_host::compile_and_load_instrument_with_asset_base(
            source,
            self.graph.sample_rate,
            asset_base.as_deref(),
        )?;
        self.apply_compiled_instrument_engine(engine_id, name, source, result)
    }

    pub fn apply_compiled_instrument_engine(
        &mut self,
        engine_id: usize,
        name: &str,
        source: &str,
        result: lisp_host::CompileResult,
    ) -> Result<(), String> {
        let track = self
            .graph
            .track_engine_ids
            .iter()
            .position(|track_engine_id| *track_engine_id == Some(engine_id))
            .ok_or_else(|| format!("No live track is using instrument engine id {engine_id}."))?;
        if self.graph.track_instrument_types.get(track) != Some(&InstrumentType::Custom) {
            return Err(
                "The target engine is not attached to a custom instrument track.".to_string(),
            );
        }

        let manifest = result.manifest.clone();
        let lib_index = self.push_instrument_lib(result.lib, result.lease);
        let lib_ptr: *const lisp_host::LoadedDGenLib = &self.editor.instrument_libs[lib_index];
        unsafe {
            self.graph_controller()
                .hot_reload_instrument(track, &manifest, &*lib_ptr)
        }
        .map_err(|e| e.to_string())?;

        for bound_track in 0..self.graph.track_engine_ids.len() {
            if self.graph.track_engine_ids[bound_track] == Some(engine_id) {
                self.push_instrument_defaults_for_track(bound_track);
                self.set_automatic_track_name(bound_track, instrument_display_name(name));
                if let Some(sound) = self
                    .state
                    .pattern
                    .track_sound_state
                    .lock()
                    .unwrap()
                    .get_mut(bound_track)
                {
                    sound.engine_id = Some(engine_id);
                }
            }
        }

        self.editor.engine_registry.replace_at(
            engine_id,
            super::EngineDescriptor {
                name: name.to_string(),
                source: source.to_string(),
                manifest,
                lib_index,
                shared_runtime: self
                    .editor
                    .engine_registry
                    .get(engine_id)
                    .map(|engine| engine.shared_runtime)
                    .unwrap_or(true),
            },
        );
        Ok(())
    }

    fn cached_instrument_engine_idx(&self, name: &str, source: &str) -> Option<usize> {
        self.editor
            .engine_registry
            .find_by_name_and_source(name, source)
    }

    fn cache_instrument_engine(
        &mut self,
        name: &str,
        source: &str,
        manifest: &lisp_host::DGenManifest,
        lib: lisp_host::LoadedDGenLib,
        lease: Option<lisp_host::DylibLease>,
    ) -> usize {
        let lib_index = self.push_instrument_lib(lib, lease);
        let entry = super::EngineDescriptor {
            name: name.to_string(),
            source: source.to_string(),
            manifest: manifest.clone(),
            lib_index,
            shared_runtime: true,
        };
        self.editor.engine_registry.upsert(entry)
    }

    fn register_dedicated_instrument_engine(
        &mut self,
        name: &str,
        source: &str,
        manifest: &lisp_host::DGenManifest,
        lib_index: usize,
    ) -> Result<usize, String> {
        if self.editor.engine_registry.engines.len() >= self.state.runtime.engine_voice_lids.len() {
            return Err(format!(
                "Instrument engine runtime slots are exhausted; maximum runtime engines is {}",
                self.state.runtime.engine_voice_lids.len()
            ));
        }
        let entry = super::EngineDescriptor {
            name: name.to_string(),
            source: source.to_string(),
            manifest: manifest.clone(),
            lib_index,
            shared_runtime: false,
        };
        Ok(self.editor.engine_registry.upsert(entry))
    }

    pub(super) fn push_instrument_lib(
        &mut self,
        lib: lisp_host::LoadedDGenLib,
        lease: Option<lisp_host::DylibLease>,
    ) -> usize {
        let lib_index = self.editor.instrument_libs.len();
        self.editor.instrument_libs.push(lib);
        self.editor.instrument_lib_leases.push(lease);
        lib_index
    }

    fn try_add_cached_instrument_track(&mut self, name: &str, source: &str) -> bool {
        let Some(cache_idx) = self.cached_instrument_engine_idx(name, source) else {
            return false;
        };
        let manifest = self.editor.engine_registry.engines[cache_idx]
            .manifest
            .clone();
        let lib_index = self.editor.engine_registry.engines[cache_idx].lib_index;
        let lib_ptr: *const lisp_host::LoadedDGenLib = &self.editor.instrument_libs[lib_index];
        match unsafe {
            self.graph_controller().add_custom_track(
                name,
                cache_idx,
                &manifest,
                &*lib_ptr,
                crate::sequencer::CustomInstrumentRunMode::Instrument,
            )
        } {
            Ok(idx) => {
                self.ui.cursor_track = idx;
                self.ui.sidebar_mode = super::SidebarMode::Presets;
                self.ui.focused_region = super::Region::Cirklon;
                self.editor.status_message = Some((
                    format!("Added synth track '{}' (cached)", name),
                    Instant::now(),
                ));
            }
            Err(e) => {
                self.editor.status_message = Some((format!("Error: {}", e), Instant::now()));
            }
        }
        true
    }

    pub fn next_free_custom_slot(&self) -> Option<usize> {
        if self.tracks.is_empty() {
            return None;
        }
        let chain = &self.state.pattern.effect_chains[self.ui.cursor_track];
        for offset in 0..MAX_CUSTOM_FX {
            let idx = BUILTIN_SLOT_COUNT + offset;
            if idx < chain.len() && chain[idx].node_id.load(Ordering::Relaxed) == 0 {
                return Some(idx);
            }
        }
        None
    }

    pub fn next_free_midi_fx_slot(&self, track: usize) -> Option<usize> {
        if track >= self.tracks.len() {
            return None;
        }
        let chain = self.state.pattern.track_params[track].midi_fx_chain();
        if chain.len() < MAX_MIDI_FX_SLOTS {
            Some(chain.len())
        } else {
            None
        }
    }

    pub fn add_midi_fx_to_track_sync(&mut self, track: usize, name: &str) -> Result<usize, String> {
        let slot_idx = self
            .next_free_midi_fx_slot(track)
            .ok_or_else(|| "No free MIDI FX slots available".to_string())?;
        let desc = lisp_host::load_midi_fx_descriptor(name)
            .ok_or_else(|| format!("Unknown MIDI FX '{name}'"))?;

        let track_id = self.track_registry.id_at(track)
            .ok_or_else(|| format!("Track {} has no stable identity", track + 1))?;
        let mut chain = self.state.pattern.track_params[track].midi_fx_chain();
        let old_len = chain.len();
        chain.push(desc.name.clone());
        self.state.pattern.track_params[track].set_midi_fx_chain(chain);
        self.state.pattern.midi_fx_slots[track][slot_idx].apply_descriptor(&desc, 0);

        self.state.save_current_track_midi_fx_snapshot(track);
        // A track's MIDI-FX chain is one chain across every pattern of the
        // track (scenes, rack clips, the track sound), exactly as the
        // before-slot insert, move and delete paths already treat it; a
        // pattern that should not run the effect bypasses it with the slot's
        // enabled toggle. Appending only to the current lane left the user
        // re-adding the effect scene by scene, and a save from another scene
        // captured a device record the reopened chain could not match.
        self.sync_other_pattern_midi_fx_insert(track, slot_idx, desc.name.clone(), &desc);
        self.device_registry
            .insert_midi_effect_identity(track_id, slot_idx, old_len)?;

        self.state.publish_scheduler_snapshot();
        Ok(slot_idx)
    }

    pub fn delete_midi_fx_slot(&mut self, track: usize, slot_idx: usize) -> Result<(), String> {
        if track >= self.tracks.len() {
            return Err("Invalid track index".to_string());
        }
        let mut chain = self.state.pattern.track_params[track].midi_fx_chain();
        if slot_idx >= chain.len() {
            return Err("Invalid MIDI FX slot".to_string());
        }
        let old_len = chain.len();
        let track_id = self.track_registry.id_at(track)
            .ok_or_else(|| format!("Track {} has no stable identity", track + 1))?;
        chain.remove(slot_idx);
        self.state.pattern.track_params[track].set_midi_fx_chain(chain);

        let slots = &self.state.pattern.midi_fx_slots[track];
        for idx in slot_idx..slots.len().saturating_sub(1) {
            let next_idx = idx + 1;
            slots[idx].copy_from(&slots[next_idx]);
        }
        if let Some(last_slot) = slots.last() {
            last_slot.clear();
        }

        self.state
            .remove_midi_fx_slot_from_track_patterns(track, slot_idx);
        self.device_registry
            .remove_midi_effect_identity(track_id, slot_idx, old_len)?;

        self.state.publish_scheduler_snapshot();
        Ok(())
    }

    pub fn replace_midi_fx_slot_sync(
        &mut self,
        track: usize,
        slot_idx: usize,
        name: &str,
    ) -> Result<(), String> {
        if track >= self.tracks.len() {
            return Err("Invalid track index".to_string());
        }
        let descriptor = lisp_host::load_midi_fx_descriptor(name)
            .ok_or_else(|| format!("Unknown MIDI FX '{name}'"))?;
        self.state.replace_midi_fx_slot_in_all_track_patterns(
            track,
            slot_idx,
            descriptor.name.clone(),
            &descriptor,
        )?;
        self.state.publish_scheduler_snapshot();
        Ok(())
    }

    fn custom_effect_entries(&self, track: usize) -> Vec<CustomEffectEntry> {
        let chain = &self.state.pattern.effect_chains[track];
        (0..MAX_CUSTOM_FX)
            .filter_map(|offset| {
                let slot_idx = BUILTIN_SLOT_COUNT + offset;
                let slot = chain.get(slot_idx)?;
                let node_id = slot.node_id.load(Ordering::Relaxed);
                if node_id == 0 {
                    return None;
                }
                Some(CustomEffectEntry {
                    desc: self.graph.effect_descriptors[track][slot_idx].clone(),
                    snapshot: EffectSlotSnapshot::capture(slot),
                })
            })
            .collect()
    }

    fn write_custom_effect_entries(&mut self, track: usize, entries: &[CustomEffectEntry]) {
        let chain = &self.state.pattern.effect_chains[track];
        for offset in 0..MAX_CUSTOM_FX {
            let slot_idx = BUILTIN_SLOT_COUNT + offset;
            if slot_idx >= chain.len() {
                break;
            }
            if let Some(entry) = entries.get(offset) {
                self.graph.effect_descriptors[track][slot_idx] = entry.desc.clone();
                entry.snapshot.restore(&chain[slot_idx]);
            } else {
                self.graph.effect_descriptors[track][slot_idx] =
                    EffectDescriptor::empty_custom_slot();
                chain[slot_idx].clear();
            }
        }
    }

    fn publish_effect_reorder(&mut self) {
        self.state.save_current_pattern_snapshot(
            self.tracks.len(),
            &self.graph.track_buffer_ids,
            &self.graph.track_sample_rates,
            &self.tracks,
            &self.graph.track_instrument_types,
        );
        self.refresh_effect_sidechain_labels();
        self.sync_scratch_runtime_descriptors();
        self.push_all_restored_defaults();
    }

    fn sync_other_pattern_effect_insert(&mut self, track: usize, slot_idx: usize) {
        self.state
            .insert_effect_slot_in_other_track_patterns(track, slot_idx);
    }

    fn sync_other_pattern_effect_move(
        &mut self,
        track: usize,
        source_slot: usize,
        target_slot: usize,
    ) {
        self.state
            .move_effect_slot_in_other_track_patterns(track, source_slot, target_slot);
    }

    fn sync_other_pattern_midi_fx_insert(
        &mut self,
        track: usize,
        slot_idx: usize,
        name: String,
        desc: &EffectDescriptor,
    ) {
        self.state
            .insert_midi_fx_slot_in_other_track_patterns(track, slot_idx, name, desc);
    }

    fn sync_other_pattern_midi_fx_move(
        &mut self,
        track: usize,
        source_slot: usize,
        target_slot: usize,
    ) {
        self.state
            .move_midi_fx_slot_in_other_track_patterns(track, source_slot, target_slot);
    }

    fn remap_other_bus_pattern_effect_slots(
        &self,
        bus_idx: usize,
        new_to_old: &[Option<usize>],
        snapshot_before_remap: &[BusPatternSnapshot],
    ) {
        self.state.remap_bus_effect_slots_in_other_scene_patterns(
            bus_idx,
            new_to_old,
            snapshot_before_remap,
        );
    }

    fn initialize_other_bus_pattern_effect_slot(&self, bus_idx: usize, slot_idx: usize) {
        let live_snapshot = self.capture_bus_pattern_snapshot();
        self.state.replace_bus_effect_slot_in_other_scene_patterns(
            bus_idx,
            slot_idx,
            &live_snapshot,
        );
    }

    pub fn copy_bus_effect_values_to_all_scenes(&self, bus_idx: usize, slot_idx: usize) -> usize {
        let live_snapshot = self.capture_bus_pattern_snapshot();
        self.state
            .copy_bus_effect_values_to_all_scene_patterns(bus_idx, slot_idx, &live_snapshot)
    }

    fn prepare_custom_effect_insert_slot(
        &mut self,
        track: usize,
        target_slot: usize,
    ) -> Result<usize, String> {
        if track >= self.tracks.len() {
            return Err("Invalid track index".to_string());
        }
        if target_slot < BUILTIN_SLOT_COUNT {
            return Err("Cannot insert before a built-in effect slot".to_string());
        }
        let mut entries = self.custom_effect_entries(track);
        if entries.len() >= MAX_CUSTOM_FX {
            return Err("No free effect slots available".to_string());
        }
        let old_host = self.fx_chain_host(FxChainLocator::Track(track))?;
        let target_offset = target_slot.saturating_sub(BUILTIN_SLOT_COUNT);
        let insert_offset = target_offset.min(entries.len());
        entries.insert(
            insert_offset,
            CustomEffectEntry {
                desc: EffectDescriptor::empty_custom_slot(),
                snapshot: EffectSlotSnapshot::new_empty(),
            },
        );
        self.write_custom_effect_entries(track, &entries);
        let new_host = self.fx_chain_host(FxChainLocator::Track(track))?;
        {
            let _batch = FxGraphEditBatch::new(self.graph.lg.0);
            rewire_fx_chain(self.graph.lg.0, &old_host, &new_host);
        }
        let slot_idx = BUILTIN_SLOT_COUNT + insert_offset;
        self.insert_empty_track_effect_lease_slot(track, slot_idx)?;
        self.sync_other_pattern_effect_insert(track, slot_idx);
        Ok(slot_idx)
    }

    pub fn insert_builtin_effect_before_slot_sync(
        &mut self,
        track: usize,
        target_slot: usize,
        name: &str,
    ) -> Result<usize, String> {
        EffectDescriptor::builtin_insert(name)
            .ok_or_else(|| format!("Unknown built-in effect '{name}'"))?;
        let slot_idx = self.prepare_custom_effect_insert_slot(track, target_slot)?;
        self.load_builtin_effect_to_slot_sync(track, slot_idx, name)?;
        Ok(slot_idx)
    }

    pub fn insert_saved_effect_before_slot_sync(
        &mut self,
        track: usize,
        target_slot: usize,
        name: &str,
    ) -> Result<usize, String> {
        let source = self.retained_effect_source_for_name(name)?;
        let result = self.compile_saved_effect(name)?;
        let slot_idx = self.prepare_custom_effect_insert_slot(track, target_slot)?;
        self.apply_compiled_effect_to_slot_sync(result, name, slot_idx, track)?;
        self.retain_effect_source(FxChainLocator::Track(track), slot_idx, source)?;
        Ok(slot_idx)
    }

    pub fn move_effect_slot_sync(
        &mut self,
        track: usize,
        source_slot: usize,
        target_slot: Option<usize>,
    ) -> Result<usize, String> {
        if track >= self.tracks.len() {
            return Err("Invalid track index".to_string());
        }
        if source_slot < BUILTIN_SLOT_COUNT {
            return Err("Cannot move a built-in effect slot".to_string());
        }
        let source_offset = source_slot - BUILTIN_SLOT_COUNT;
        let mut entries = self.custom_effect_entries(track);
        if source_offset >= entries.len() {
            return Err("Invalid source effect slot".to_string());
        }
        let entry = entries.remove(source_offset);
        let mut target_offset = target_slot
            .map(|slot| slot.saturating_sub(BUILTIN_SLOT_COUNT))
            .unwrap_or(entries.len());
        if let Some(slot) = target_slot {
            if slot < BUILTIN_SLOT_COUNT {
                return Err("Cannot move before a built-in effect slot".to_string());
            }
            if source_offset < target_offset {
                target_offset = target_offset.saturating_sub(1);
            }
        }
        target_offset = target_offset.min(entries.len());
        if target_offset == source_offset {
            entries.insert(source_offset, entry);
            return Ok(source_slot);
        }
        let old_host = self.fx_chain_host(FxChainLocator::Track(track))?;
        entries.insert(target_offset, entry);
        self.write_custom_effect_entries(track, &entries);
        let new_host = self.fx_chain_host(FxChainLocator::Track(track))?;
        {
            let _batch = FxGraphEditBatch::new(self.graph.lg.0);
            rewire_fx_chain(self.graph.lg.0, &old_host, &new_host);
        }
        let slot_idx = BUILTIN_SLOT_COUNT + target_offset;
        self.move_track_effect_lease_slot(track, source_slot, slot_idx)?;
        self.sync_other_pattern_effect_move(track, source_slot, slot_idx);
        self.publish_effect_reorder();
        Ok(slot_idx)
    }

    pub fn move_effect_slot_between_tracks_sync(
        &mut self,
        source_track: usize,
        source_slot: usize,
        target_track: usize,
        target_slot: Option<usize>,
    ) -> Result<usize, String> {
        if source_track == target_track {
            return self.move_effect_slot_sync(source_track, source_slot, target_slot);
        }
        if source_track >= self.tracks.len() || target_track >= self.tracks.len() {
            return Err("Invalid track index".to_string());
        }
        if source_slot < BUILTIN_SLOT_COUNT {
            return Err("Cannot move a built-in effect slot".to_string());
        }
        if target_slot.is_some_and(|slot| slot < BUILTIN_SLOT_COUNT) {
            return Err("Cannot move before a built-in effect slot".to_string());
        }

        let mut source_entries = self.custom_effect_entries(source_track);
        let source_offset = source_slot - BUILTIN_SLOT_COUNT;
        if source_offset >= source_entries.len() {
            return Err("Invalid source effect slot".to_string());
        }
        let mut target_entries = self.custom_effect_entries(target_track);
        if target_entries.len() >= MAX_CUSTOM_FX {
            return Err("No free effect slots available".to_string());
        }
        let target_offset = target_slot
            .map(|slot| slot - BUILTIN_SLOT_COUNT)
            .unwrap_or(target_entries.len())
            .min(target_entries.len());
        let destination_slot = BUILTIN_SLOT_COUNT + target_offset;

        let source_track_id = self.track_registry.id_at(source_track)
            .ok_or_else(|| format!("Track {} has no stable identity", source_track + 1))?;
        let target_track_id = self.track_registry.id_at(target_track)
            .ok_or_else(|| format!("Track {} has no stable identity", target_track + 1))?;
        let mut source_ids = self.device_registry.audio_effect_chain(
            source_track_id,
            BUILTIN_SLOT_COUNT..BUILTIN_SLOT_COUNT + source_entries.len(),
        );
        let moved_id = source_ids.remove(source_offset);
        let mut target_ids = self.device_registry.audio_effect_chain(
            target_track_id,
            BUILTIN_SLOT_COUNT..BUILTIN_SLOT_COUNT + target_entries.len(),
        );
        target_ids.insert(target_offset, moved_id);

        let source_host_before = self.fx_chain_host(FxChainLocator::Track(source_track))?;
        let target_host_before = self.fx_chain_host(FxChainLocator::Track(target_track))?;
        let mut moved = source_entries.remove(source_offset);
        moved.snapshot.plocks.clear();
        moved.snapshot.plock_param_ids.clear();
        moved.snapshot.key_locks.clear();
        moved.snapshot.key_lock_param_ids.clear();
        for tensor in &mut moved.snapshot.tensor_params {
            tensor.plocks.fill(None);
        }
        let target_pattern_slot = moved.snapshot.clone();
        target_entries.insert(target_offset, moved);
        self.state.insert_initialized_effect_slot_in_other_track_patterns(
            target_track, destination_slot, &target_pattern_slot,
        );
        self.write_custom_effect_entries(source_track, &source_entries);
        self.write_custom_effect_entries(target_track, &target_entries);
        self.state.copy_current_effect_values_to_all_track_patterns(
            target_track, destination_slot,
        );
        // Save the already-shifted live source chain, then scrub every other
        // source pattern. Saving before the shift would preserve stale slots
        // in the effective pattern.
        self.state.remove_effect_slot_from_track_patterns(source_track, source_slot);
        let source_host_after = self.fx_chain_host(FxChainLocator::Track(source_track))?;
        let target_host_after = self.fx_chain_host(FxChainLocator::Track(target_track))?;
        {
            let _batch = FxGraphEditBatch::new(self.graph.lg.0);
            rewire_fx_chain(self.graph.lg.0, &source_host_before, &source_host_after);
            rewire_fx_chain(self.graph.lg.0, &target_host_before, &target_host_after);
            self.editor.effect_chain_leases.transfer_slot(
                FxChainLocator::Track(source_track), source_slot,
                FxChainLocator::Track(target_track), destination_slot,
            )?;
        }
        self.device_registry.bind_audio_effect_chain(
            source_track_id, BUILTIN_SLOT_COUNT, &source_ids,
        )?;
        self.device_registry.bind_audio_effect_chain(
            target_track_id, BUILTIN_SLOT_COUNT, &target_ids,
        )?;
        self.publish_effect_reorder();
        Ok(destination_slot)
    }

    pub fn insert_midi_fx_before_slot_sync(
        &mut self,
        track: usize,
        target_slot: usize,
        name: &str,
    ) -> Result<usize, String> {
        if track >= self.tracks.len() {
            return Err("Invalid track index".to_string());
        }
        let desc = lisp_host::load_midi_fx_descriptor(name)
            .ok_or_else(|| format!("Unknown MIDI FX '{name}'"))?;
        let track_id = self.track_registry.id_at(track)
            .ok_or_else(|| format!("Track {} has no stable identity", track + 1))?;
        let mut chain = self.state.pattern.track_params[track].midi_fx_chain();
        let old_len = chain.len();
        if chain.len() >= MAX_MIDI_FX_SLOTS {
            return Err("No free MIDI FX slots available".to_string());
        }
        let slot_idx = target_slot.min(chain.len());
        chain.insert(slot_idx, desc.name.clone());
        self.state.pattern.track_params[track].set_midi_fx_chain(chain);
        let slots = &self.state.pattern.midi_fx_slots[track];
        for idx in (slot_idx + 1..slots.len()).rev() {
            slots[idx].copy_from(&slots[idx - 1]);
        }
        slots[slot_idx].apply_descriptor(&desc, 0);
        self.sync_other_pattern_midi_fx_insert(track, slot_idx, desc.name.clone(), &desc);
        self.device_registry
            .insert_midi_effect_identity(track_id, slot_idx, old_len)?;
        self.publish_effect_reorder();
        Ok(slot_idx)
    }

    pub fn move_midi_fx_slot_sync(
        &mut self,
        track: usize,
        source_slot: usize,
        target_slot: Option<usize>,
    ) -> Result<usize, String> {
        if track >= self.tracks.len() {
            return Err("Invalid track index".to_string());
        }
        let mut chain = self.state.pattern.track_params[track].midi_fx_chain();
        if source_slot >= chain.len() {
            return Err("Invalid source MIDI FX slot".to_string());
        }
        let chain_len = chain.len();
        let track_id = self.track_registry.id_at(track)
            .ok_or_else(|| format!("Track {} has no stable identity", track + 1))?;
        let name = chain.remove(source_slot);
        let source_snapshot =
            EffectSlotSnapshot::capture(&self.state.pattern.midi_fx_slots[track][source_slot]);
        let slots = &self.state.pattern.midi_fx_slots[track];
        for idx in source_slot..chain.len() {
            slots[idx].copy_from(&slots[idx + 1]);
        }
        if let Some(last_slot) = slots.last() {
            last_slot.clear();
        }
        let mut target_idx = target_slot.unwrap_or(chain.len()).min(chain.len());
        if let Some(slot) = target_slot {
            if source_slot < slot {
                target_idx = target_idx.saturating_sub(1);
            }
        }
        chain.insert(target_idx, name);
        for idx in (target_idx + 1..=chain.len()).rev() {
            if idx < slots.len() {
                slots[idx].copy_from(&slots[idx - 1]);
            }
        }
        source_snapshot.restore(&slots[target_idx]);
        self.state.pattern.track_params[track].set_midi_fx_chain(chain);
        self.sync_other_pattern_midi_fx_move(track, source_slot, target_idx);
        self.device_registry
            .move_midi_effect_identity(track_id, source_slot, target_idx, chain_len)?;
        self.publish_effect_reorder();
        Ok(target_idx)
    }

    pub fn move_midi_fx_slot_between_tracks_sync(
        &mut self,
        source_track: usize,
        source_slot: usize,
        target_track: usize,
        target_slot: Option<usize>,
    ) -> Result<usize, String> {
        if source_track == target_track {
            return self.move_midi_fx_slot_sync(source_track, source_slot, target_slot);
        }
        if source_track >= self.tracks.len() || target_track >= self.tracks.len() {
            return Err("Invalid track index".to_string());
        }
        let mut source_chain = self.state.pattern.track_params[source_track].midi_fx_chain();
        let mut target_chain = self.state.pattern.track_params[target_track].midi_fx_chain();
        if source_slot >= source_chain.len() {
            return Err("Invalid source MIDI FX slot".to_string());
        }
        if target_chain.len() >= MAX_MIDI_FX_SLOTS {
            return Err("No free MIDI FX slots available".to_string());
        }
        let destination_slot = target_slot.unwrap_or(target_chain.len()).min(target_chain.len());
        let descriptor = lisp_host::load_midi_fx_descriptor(&source_chain[source_slot])
            .ok_or_else(|| "Unknown source MIDI FX".to_string())?;
        let mut source_snapshot = EffectSlotSnapshot::capture(
            &self.state.pattern.midi_fx_slots[source_track][source_slot],
        );
        source_snapshot.plocks.clear();
        source_snapshot.plock_param_ids.clear();
        source_snapshot.key_locks.clear();
        source_snapshot.key_lock_param_ids.clear();
        for tensor in &mut source_snapshot.tensor_params {
            tensor.plocks.fill(None);
        }
        let source_track_id = self.track_registry.id_at(source_track)
            .ok_or_else(|| format!("Track {} has no stable identity", source_track + 1))?;
        let target_track_id = self.track_registry.id_at(target_track)
            .ok_or_else(|| format!("Track {} has no stable identity", target_track + 1))?;
        let mut source_ids = self.device_registry.midi_effect_chain(source_track_id, source_chain.len());
        let moved_id = source_ids.remove(source_slot);
        let mut target_ids = self.device_registry.midi_effect_chain(target_track_id, target_chain.len());
        target_ids.insert(destination_slot, moved_id);

        self.state.insert_midi_fx_slot_in_other_track_patterns(
            target_track, destination_slot, descriptor.name.clone(), &descriptor,
        );
        let name = source_chain.remove(source_slot);
        target_chain.insert(destination_slot, name);
        let source_slots = &self.state.pattern.midi_fx_slots[source_track];
        for index in source_slot..source_chain.len() {
            source_slots[index].copy_from(&source_slots[index + 1]);
        }
        if let Some(last) = source_slots.last() {
            last.clear();
        }
        let target_slots = &self.state.pattern.midi_fx_slots[target_track];
        for index in (destination_slot + 1..=target_chain.len()).rev() {
            if index < target_slots.len() {
                target_slots[index].copy_from(&target_slots[index - 1]);
            }
        }
        source_snapshot.restore(&target_slots[destination_slot]);
        self.state.copy_current_midi_fx_values_to_all_track_patterns(
            target_track, destination_slot,
        );
        self.state.pattern.track_params[source_track].set_midi_fx_chain(source_chain);
        self.state.pattern.track_params[target_track].set_midi_fx_chain(target_chain);
        self.state.remove_midi_fx_slot_from_track_patterns(source_track, source_slot);
        self.device_registry.bind_midi_effect_chain(source_track_id, &source_ids)?;
        self.device_registry.bind_midi_effect_chain(target_track_id, &target_ids)?;
        self.publish_effect_reorder();
        Ok(destination_slot)
    }

    fn resolve_custom_slot_wiring(
        &self,
        track: usize,
        slot_idx: usize,
    ) -> Result<(usize, i32, usize, i32, usize, Option<i32>), String> {
        self.resolve_fx_slot(FxChainLocator::Track(track), slot_idx)
    }

    pub(super) fn create_builtin_effect_node(
        &self,
        slot_id: usize,
        desc: &EffectDescriptor,
    ) -> Result<i32, String> {
        if desc.name == crate::effects::converb::NAME {
            let pending = crate::effects::converb::create_pending_node(self.graph.sample_rate);
            let name = CString::new(format!("builtin_fx_{}_converb", slot_id)).unwrap();
            let state_bytes = pending.initial_state.len() * std::mem::size_of::<f32>();
            let node_id = unsafe {
                crate::audiograph::add_node(
                    self.graph.lg.0,
                    crate::effects::converb::converb_vtable(),
                    state_bytes,
                    name.as_ptr(),
                    desc.input_channels as i32,
                    desc.output_channels as i32,
                    pending.initial_state.as_ptr() as *const std::os::raw::c_void,
                    state_bytes,
                )
            };
            if node_id < 0 {
                return Err(format!("Failed to create built-in effect '{}'", desc.name));
            }
            crate::effects::converb::register_node(node_id, pending);
            return Ok(node_id);
        }
        let (vtable, state_size) = match desc.name.as_str() {
            "Filter" => (
                crate::effects::filter::filter_vtable(),
                crate::effects::filter::FILTER_STATE_SIZE * std::mem::size_of::<f32>(),
            ),
            "EQ8" => (
                crate::effects::eq8::eq8_vtable(),
                crate::effects::eq8::EQ8_STATE_SIZE * std::mem::size_of::<f32>(),
            ),
            "Delay" => (
                crate::effects::delay::delay_vtable(),
                crate::effects::delay::DELAY_STATE_SIZE * std::mem::size_of::<f32>(),
            ),
            "Str8 Delay" => (
                crate::effects::str8_delay::str8_delay_vtable(),
                crate::effects::str8_delay::STR8_DELAY_STATE_SIZE * std::mem::size_of::<f32>(),
            ),
            "Space Echo" => (
                crate::effects::space_echo::space_echo_vtable(),
                crate::effects::space_echo::SPACE_ECHO_STATE_SIZE * std::mem::size_of::<f32>(),
            ),
            "Slowdown" => (
                crate::effects::slowdown::vtable(),
                crate::effects::slowdown::state_size(self.graph.sample_rate as f32),
            ),
            "Chorus" => (
                crate::effects::chorus::vtable(),
                crate::effects::chorus::state_size(self.graph.sample_rate as f32),
            ),
            "Dimension" => (
                crate::effects::dimension::dimension_vtable(),
                crate::effects::dimension::DIMENSION_STATE_SIZE * std::mem::size_of::<f32>(),
            ),
            "Phaser-Flanger" => (
                crate::effects::phaser_flanger::phaser_flanger_vtable(),
                crate::effects::phaser_flanger::PHASER_FLANGER_STATE_SIZE
                    * std::mem::size_of::<f32>(),
            ),
            "Roar" | "Saturator" => (
                crate::effects::roar::roar_vtable(),
                crate::effects::roar::ROAR_STATE_SIZE * std::mem::size_of::<f32>(),
            ),
            "DJ Mixer" => (
                crate::effects::dj_mixer::dj_mixer_vtable(),
                crate::effects::dj_mixer::DJ_MIXER_STATE_SIZE * std::mem::size_of::<f32>(),
            ),
            "Reverb" => (
                crate::effects::reverb::reverb_vtable(),
                crate::effects::reverb::REVERB_STATE_SIZE * std::mem::size_of::<f32>(),
            ),
            "Multiverb" => (
                crate::effects::multiverb::multiverb_vtable(),
                crate::effects::multiverb::MULTIVERB_STATE_SIZE * std::mem::size_of::<f32>(),
            ),
            "444 Compressor" | "Glue Compressor" => (
                crate::effects::dynamics::dynamics_vtable(),
                crate::effects::dynamics::DYNAMICS_STATE_SIZE * std::mem::size_of::<f32>(),
            ),
            "Compressor" => (
                crate::effects::compressor::compressor_vtable(),
                crate::effects::compressor::COMPRESSOR_STATE_SIZE * std::mem::size_of::<f32>(),
            ),
            "OTT" => (
                crate::effects::ott::ott_vtable(),
                crate::effects::ott::OTT_STATE_SIZE * std::mem::size_of::<f32>(),
            ),
            "Limiter" => (
                crate::effects::limiter::limiter_vtable(),
                crate::effects::limiter::LIMITER_STATE_SIZE * std::mem::size_of::<f32>(),
            ),
            "Clipper" => (
                crate::effects::clipper::clipper_vtable(),
                crate::effects::clipper::CLIPPER_STATE_SIZE * std::mem::size_of::<f32>(),
            ),
            "Loudness Meter" => (
                crate::effects::mix_meter::loudness_meter_vtable(),
                crate::effects::mix_meter::LOUDNESS_METER_STATE_SIZE * std::mem::size_of::<f32>(),
            ),
            "Band Analyzer" => (
                crate::effects::mix_meter::band_analyzer_vtable(),
                crate::effects::mix_meter::BAND_ANALYZER_STATE_SIZE * std::mem::size_of::<f32>(),
            ),
            "Tape" => (
                crate::effects::tape::tape_vtable(),
                crate::effects::tape::TAPE_STATE_SIZE * std::mem::size_of::<f32>(),
            ),
            "Filterbank" => (
                crate::effects::filterbank::filterbank_vtable(),
                crate::effects::filterbank::FILTERBANK_STATE_SIZE * std::mem::size_of::<f32>(),
            ),
            "Utility" => (
                crate::effects::utility::utility_vtable(),
                crate::effects::utility::UTILITY_STATE_SIZE * std::mem::size_of::<f32>(),
            ),
            other => return Err(format!("Unknown built-in effect '{other}'")),
        };
        let name = CString::new(format!(
            "builtin_fx_{}_{}",
            slot_id,
            desc.name.to_lowercase()
        ))
        .unwrap();
        let node_id = unsafe {
            crate::audiograph::add_node(
                self.graph.lg.0,
                vtable,
                state_size,
                name.as_ptr(),
                desc.input_channels as i32,
                desc.output_channels as i32,
                std::ptr::null(),
                0,
            )
        };
        if node_id < 0 {
            Err(format!("Failed to create built-in effect '{}'", desc.name))
        } else {
            Ok(node_id)
        }
    }

    pub(super) fn create_effect_modulator_node(
        &self,
        name: &str,
        slot_id: usize,
    ) -> Result<i32, String> {
        let mod_name = CString::new(format!("{}_{}_mod", name.to_lowercase(), slot_id)).unwrap();
        let mod_id = unsafe {
            crate::audiograph::add_node(
                self.graph.lg.0,
                crate::instruments::voice_modulator::effect_modulator_vtable(),
                crate::instruments::voice_modulator::STATE_SIZE * std::mem::size_of::<f32>(),
                mod_name.as_ptr(),
                crate::instruments::voice_modulator::INPUT_COUNT as i32,
                crate::instruments::voice_modulator::NUM_OUTPUTS as i32,
                std::ptr::null(),
                0,
            )
        };
        if mod_id < 0 {
            Err(format!("Failed to create effect modulator for '{name}'"))
        } else {
            unsafe {
                crate::audiograph::params_push_wrapper(
                    self.graph.lg.0,
                    crate::audiograph::ParamMsg {
                        idx: crate::instruments::voice_modulator::PARAM_BPM as u64,
                        logical_id: mod_id as u64,
                        fvalue: self.state.transport.bpm.load(Ordering::Relaxed) as f32,
                    },
                );
            }
            Ok(mod_id)
        }
    }

    pub(super) unsafe fn connect_effect_modulator_for_descriptor(
        &self,
        modulator_node_id: i32,
        effect_node_id: i32,
        desc: &EffectDescriptor,
        ext_mod_input_nodes: Option<&[i32; crate::sequencer::EXT_MOD_INPUT_COUNT]>,
    ) -> Result<(), String> {
        if let Some(ext_nodes) = ext_mod_input_nodes {
            for (input, &ext_node) in ext_nodes.iter().enumerate() {
                if !crate::audiograph::graph_connect(
                    self.graph.lg.0,
                    ext_node,
                    0,
                    modulator_node_id,
                    (4 + input) as i32,
                ) {
                    return Err(format!(
                        "Failed to connect Ext {} to effect modulator",
                        input + 1
                    ));
                }
            }
        }

        let mut slots = desc
            .instrument_modulation_targets
            .iter()
            .map(|target| target.modulator_slot)
            .collect::<Vec<_>>();
        slots.sort_unstable();
        slots.dedup();
        for slot in slots {
            if !(1..=crate::instruments::voice_modulator::SLOT_COUNT).contains(&slot) {
                continue;
            }
            if !crate::audiograph::graph_connect(
                self.graph.lg.0,
                modulator_node_id,
                (slot - 1) as i32,
                effect_node_id,
                (2 + slot - 1) as i32,
            ) {
                return Err(format!(
                    "Failed to connect effect Mod {} output to effect input",
                    slot
                ));
            }
        }
        Ok(())
    }

    fn push_track_effect_slot_defaults(&self, track: usize, slot_idx: usize) {
        let Some(desc) = self
            .graph
            .effect_descriptors
            .get(track)
            .and_then(|slots| slots.get(slot_idx))
        else {
            return;
        };
        for (param_idx, _) in desc.params.iter().enumerate() {
            let value = self.state.pattern.effect_chains[track][slot_idx]
                .defaults
                .get(param_idx);
            self.send_slot_param(track, slot_idx, param_idx, value);
        }
    }

    pub fn push_all_delay_bpm(&self) {
        let bpm = self.state.transport.bpm.load(Ordering::Relaxed) as f32;
        let push = |node_id: u32, idx: u64| {
            if node_id != 0 {
                unsafe {
                    crate::audiograph::params_push_wrapper(
                        self.graph.lg.0,
                        crate::audiograph::ParamMsg { logical_id: node_id as u64, idx, fvalue: bpm },
                    );
                }
            }
        };
        // Rack inserts need tempo updates on installation and tempo edits too.
        let racks = self.state.pattern.rack_tracks.lock().unwrap();
        for rack in racks.iter().flatten() {
            for slot in &rack.slots {
                for (desc, effect) in slot.effect_descriptors.iter().zip(&slot.effect_slots) {
                    if let Some(idx) = desc.bpm_param_idx() { push(effect.node_id, idx); }
                    push(effect.modulator_node_id, crate::instruments::voice_modulator::PARAM_BPM as u64);
                }
            }
        }
        drop(racks);
        for (track_idx, descs) in self.graph.effect_descriptors.iter().enumerate() {
            for (slot_idx, desc) in descs.iter().enumerate() {
                let Some(slot) = self
                    .state
                    .pattern
                    .effect_chains
                    .get(track_idx)
                    .and_then(|chain| chain.get(slot_idx))
                else {
                    continue;
                };
                let node_id = slot.node_id.load(Ordering::Relaxed);
                let modulator_node_id = slot.modulator_node_id.load(Ordering::Relaxed);
                if modulator_node_id != 0 {
                    unsafe {
                        crate::audiograph::params_push_wrapper(
                            self.graph.lg.0,
                            crate::audiograph::ParamMsg {
                                logical_id: modulator_node_id as u64,
                                idx: crate::instruments::voice_modulator::PARAM_BPM as u64,
                                fvalue: bpm,
                            },
                        );
                    }
                }
                if node_id != 0 {
                    let Some(idx) = desc.bpm_param_idx() else { continue; };
                    unsafe {
                        crate::audiograph::params_push_wrapper(
                            self.graph.lg.0,
                            crate::audiograph::ParamMsg {
                                logical_id: node_id as u64,
                                idx,
                                fvalue: bpm,
                            },
                        );
                    }
                }
            }
        }
        for bus in &self.buses {
            for (slot_idx, desc) in bus.effect_descriptors.iter().enumerate() {
                let Some(slot) = bus.effect_slots.get(slot_idx) else {
                    continue;
                };
                if slot.node_id != 0 {
                    if slot.modulator_node_id != 0 {
                        unsafe {
                            crate::audiograph::params_push_wrapper(
                                self.graph.lg.0,
                                crate::audiograph::ParamMsg {
                                    logical_id: slot.modulator_node_id as u64,
                                    idx: crate::instruments::voice_modulator::PARAM_BPM as u64,
                                    fvalue: bpm,
                                },
                            );
                        }
                    }
                    let Some(idx) = desc.bpm_param_idx() else { continue; };
                    unsafe {
                        crate::audiograph::params_push_wrapper(
                            self.graph.lg.0,
                            crate::audiograph::ParamMsg {
                                logical_id: slot.node_id as u64,
                                idx,
                                fvalue: bpm,
                            },
                        );
                    }
                }
            }
        }
    }

    fn apply_builtin_effect_to_slot(
        &mut self,
        track: usize,
        slot_idx: usize,
        node_id: i32,
        desc: EffectDescriptor,
    ) {
        self.apply_builtin_effect_to_slot_with_modulator(track, slot_idx, node_id, None, desc);
    }

    fn apply_builtin_effect_to_slot_with_modulator(
        &mut self,
        track: usize,
        slot_idx: usize,
        node_id: i32,
        modulator_node_id: Option<i32>,
        desc: EffectDescriptor,
    ) {
        self.graph.effect_descriptors[track][slot_idx] = desc.clone();
        self.state.pattern.effect_chains[track][slot_idx].apply_descriptor_with_modulator(
            &desc,
            node_id as u32,
            modulator_node_id.unwrap_or(0) as u32,
        );

        self.state
            .sync_effect_slot_with_modulator_in_track_patterns(
                track,
                slot_idx,
                &desc,
                node_id as u32,
                modulator_node_id.unwrap_or(0) as u32,
            );
        self.sync_scratch_runtime_descriptors();
    }

    pub(super) fn load_builtin_effect_to_slot_sync(
        &mut self,
        track: usize,
        slot_idx: usize,
        name: &str,
    ) -> Result<(), String> {
        // Some builtins own host-managed assets but use DGenLisp for DSP.
        if crate::effects::dgen_builtin::contains(name) {
            return self.load_dgen_builtin_to_slot_sync(track, slot_idx, name);
        }
        let mut desc = EffectDescriptor::builtin_insert(name)
            .ok_or_else(|| format!("Unknown built-in effect '{name}'"))?;
        patch_sidechain_labels(&mut desc, &self.effect_sidechain_labels(track));
        let (node_id, modulator_node_id) =
            self.install_builtin_fx_node(FxChainLocator::Track(track), slot_idx, &desc)?;
        self.apply_builtin_effect_to_slot_with_modulator(
            track,
            slot_idx,
            node_id,
            modulator_node_id,
            desc,
        );
        self.retain_effect_source(
            FxChainLocator::Track(track),
            slot_idx,
            RetainedEffectSource::NativeBuiltin { name: name.to_string() },
        )?;
        self.push_track_effect_slot_defaults(track, slot_idx);
        self.push_all_delay_bpm();
        self.ui.effect_tab = EffectTab::Slot(slot_idx);
        self.ui.effect_param_cursor = 0;
        self.ui.effect_scroll_offset = 0;
        Ok(())
    }

    /// Compile and install a host-integrated DGenLisp builtin on a track.
    pub(super) fn load_dgen_builtin_to_slot_sync(
        &mut self,
        track: usize,
        slot_idx: usize,
        name: &str,
    ) -> Result<(), String> {
        let builtin = crate::effects::dgen_builtin::find(name)
            .ok_or_else(|| format!("Unknown dgenlisp builtin '{name}'"))?;
        let result = self.editor.dylib_cache.acquire(
            lisp_host::DGenCompileKind::Effect,
            builtin.origin,
            builtin.source,
            self.graph.sample_rate,
            None,
        )?;
        let ir_slots = crate::effects::conv_reverb::StereoIrSlots::from_manifest(&result.manifest);
        let table_slot = crate::effects::filter_table::TableSlot::from_manifest(&result.manifest);
        self.apply_compiled_effect_to_slot_sync(result, name, slot_idx, track)?;
        self.retain_effect_source(
            FxChainLocator::Track(track),
            slot_idx,
            RetainedEffectSource::Compiled {
                name: name.to_string(),
                source: builtin.source.to_string(),
                asset_base: None,
                origin: builtin.origin,
            },
        )?;
        let node_id = self.state.pattern.effect_chains[track][slot_idx]
            .node_id
            .load(Ordering::Relaxed) as i32;
        self.initialize_dgen_builtin_node(name, node_id, ir_slots, table_slot)
    }

    fn initialize_dgen_builtin_node(
        &mut self,
        name: &str,
        node_id: i32,
        ir_slots: Option<crate::effects::conv_reverb::StereoIrSlots>,
        table_slot: Option<crate::effects::filter_table::TableSlot>,
    ) -> Result<(), String> {
        if name == crate::effects::conv_reverb::NAME {
            let slots = ir_slots
                .ok_or_else(|| format!("'{name}' compiled without the expected IR tensors"))?;
            crate::effects::conv_reverb::record_ir_slots(node_id, slots);
            if let Some(path) = crate::effects::conv_reverb::default_ir_path() {
                if let Err(error) = self.apply_conv_reverb_ir_to_node(
                    node_id,
                    &path,
                    crate::effects::conv_reverb::DEFAULT_IR_REF,
                ) {
                    self.editor.status_message = Some((
                        format!("Convolution Reverb: default IR not loaded ({error})"),
                        Instant::now(),
                    ));
                }
            }
        } else if name == crate::effects::filter_table::NAME {
            let slot = table_slot
                .ok_or_else(|| format!("'{name}' compiled without table_magnitudes"))?;
            crate::effects::filter_table::record_slot(node_id, slot);
            self.apply_prepared_filter_table_to_node(
                node_id,
                Arc::new(crate::effects::filter_table::default_table()),
                crate::effects::filter_table::DEFAULT_TABLE_REF,
                std::path::Path::new("Procedural Shapes"),
            )?;
        } else if name == crate::effects::es_compressor::NAME {
            // Asset-free builtin: parameters come from the manifest and the
            // source declares its own latency. Nothing to seed.
        } else {
            return Err(format!("Unknown dgenlisp builtin '{name}'"));
        }
        Ok(())
    }

    /// Load an impulse response into a live Convolution Reverb instance on a
    /// track slot. `abs_path` is the WAV to load; `reference` is the persisted
    /// id (sample hash/stem). Runs the IR prep (decode/resample/partition-FFT)
    /// synchronously — fine for a user action, never call from the audio thread.
    /// Core IR load shared by track and bus: prep the WAV and bulk-write it into
    /// the live node. Runs the IR prep (decode/resample/partition-FFT)
    /// synchronously — fine for a user action, never call from the audio thread.
    fn apply_conv_reverb_ir_to_node(
        &self,
        node_id: i32,
        abs_path: &std::path::Path,
        reference: &str,
    ) -> Result<(), String> {
        if node_id == 0 {
            return Err("Convolution reverb node not live".to_string());
        }
        if crate::effects::converb::ir_ref_for(node_id).is_some() {
            let (display, category) = Self::converb_ir_display_and_category(abs_path, reference);
            crate::effects::converb::set_ir_from_path_sync(
                node_id,
                abs_path,
                reference,
                &display,
                &category,
            )?;
            return Ok(());
        }
        let slots = crate::effects::conv_reverb::ir_slots_for(node_id)
            .ok_or_else(|| "slot is not a Convolution Reverb or ConVerb".to_string())?;
        let ir = Arc::new(crate::effects::conv_reverb::prepare_ir(
            abs_path,
            self.graph.sample_rate,
        )?);
        self.apply_prepared_conv_reverb_ir_to_node(node_id, ir, reference, abs_path)
    }

    fn converb_ir_display_and_category(
        abs_path: &std::path::Path,
        reference: &str,
    ) -> (String, String) {
        if reference == crate::effects::converb::ir::DEFAULT_IR_REF {
            return (
                crate::effects::converb::ir::DEFAULT_IR_NAME.to_string(),
                "Factory".to_string(),
            );
        }
        let impulses_dir = crate::app_paths::app_paths().impulses_dir();
        let catalog = crate::effects::converb::ir::scan_impulse_catalog(&impulses_dir);
        if let Some(entry) = catalog
            .iter()
            .find(|e| e.reference == reference || e.path == abs_path)
        {
            return (entry.name.clone(), entry.category.clone());
        }
        let display = crate::sample_db::display_title_for_sample_path(abs_path)
            .or_else(|| {
                abs_path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .map(str::to_string)
            })
            .unwrap_or_else(|| reference.to_string());
        (display, "User".to_string())
    }

    /// Synchronously apply a ConVerb slot's stored IR shape params (`ir attack`,
    /// `ir decay`, `ir size`) to its live node (used after project restore / bounce).
    pub(crate) fn sync_converb_shape_from_defaults(
        &self,
        node_id: i32,
        desc: &EffectDescriptor,
        defaults: &[f32],
    ) {
        if desc.name != crate::effects::converb::NAME || node_id == 0 {
            return;
        }
        let read = |name: &str, fallback: f32| -> f32 {
            desc.params
                .iter()
                .position(|p| p.name == name)
                .and_then(|idx| defaults.get(idx).copied())
                .unwrap_or(fallback)
        };
        let shape = crate::effects::converb::ir::IrShape {
            attack_ms: read("ir attack", 0.0),
            decay_s: read("ir decay", crate::effects::converb::ir::MAX_IR_DECAY_S),
            size: read("ir size", 1.0),
        };
        crate::effects::converb::update_shape(node_id, shape, true);
        let warp_enabled = read("warp", 0.0) >= 0.5;
        let routing = read("routing", crate::effects::converb::ROUTE_PARALLEL).round() as i32;
        crate::effects::converb::sync_latency_state(node_id, warp_enabled, routing);
    }

    /// Load a ConVerb IR by catalog reference (`"lexicon-300-rich-plate"`, `"impulse:<rel>"`),
    /// sample stem, or filesystem path on a track, bus, or rack slot.
    pub fn set_converb_ir_target(
        &mut self,
        track: Option<usize>,
        bus: Option<usize>,
        rack_slot: Option<usize>,
        slot_idx: usize,
        path_or_ref: &str,
    ) -> Result<String, String> {
        let (path, reference) = self.resolve_converb_ir_path_and_ref(path_or_ref)?;
        if let Some(bus_idx) = bus {
            self.set_conv_reverb_ir_bus(bus_idx, slot_idx, &path, &reference)?;
        } else if let (Some(track_idx), Some(r_slot)) = (track, rack_slot) {
            self.set_conv_reverb_ir_rack_slot(track_idx, r_slot, slot_idx, &path, &reference)?;
        } else if let Some(track_idx) = track {
            self.set_conv_reverb_ir(track_idx, slot_idx, &path, &reference)?;
        } else {
            return Err("ConVerb IR target requires a track or bus".to_string());
        }
        let (display, _) = Self::converb_ir_display_and_category(&path, &reference);
        Ok(display)
    }

    /// Step to the previous (`delta < 0`) or next (`delta > 0`) IR in the factory catalog.
    pub fn step_converb_ir_target(
        &mut self,
        track: Option<usize>,
        bus: Option<usize>,
        rack_slot: Option<usize>,
        slot_idx: usize,
        delta: i32,
    ) -> Result<String, String> {
        let impulses_dir = crate::app_paths::app_paths().impulses_dir();
        let catalog = crate::effects::converb::ir::scan_impulse_catalog(&impulses_dir);
        if catalog.is_empty() {
            return Err("No impulse responses found in impulses library".to_string());
        }
        let node_id = if let Some(bus_idx) = bus {
            self.buses
                .get(bus_idx)
                .and_then(|b| b.effect_slots.get(slot_idx))
                .map(|s| s.node_id as i32)
                .unwrap_or(0)
        } else if let (Some(track_idx), Some(r_slot)) = (track, rack_slot) {
            self.rack_slot_effect_snapshot(track_idx, r_slot)
                .ok()
                .and_then(|r| r.effect_slots.get(slot_idx).map(|s| s.node_id as i32))
                .unwrap_or(0)
        } else if let Some(track_idx) = track {
            self.state
                .pattern
                .effect_chains
                .get(track_idx)
                .and_then(|c| c.get(slot_idx))
                .map(|s| s.node_id.load(Ordering::Relaxed) as i32)
                .unwrap_or(0)
        } else {
            0
        };
        let cur_ref = crate::effects::converb::ir_ref_for(node_id).unwrap_or_default();
        let cur_idx = catalog
            .iter()
            .position(|e| e.reference == cur_ref)
            .unwrap_or(0);
        let len = catalog.len() as isize;
        let next_idx = (cur_idx as isize + delta as isize).rem_euclid(len) as usize;
        let target = &catalog[next_idx];
        self.set_converb_ir_target(track, bus, rack_slot, slot_idx, &target.reference)
    }

    pub fn resolve_converb_ir_path_and_ref(
        &self,
        path_or_ref: &str,
    ) -> Result<(std::path::PathBuf, String), String> {
        let trimmed = path_or_ref.trim();
        if trimmed.is_empty() {
            return Err("Empty IR reference".to_string());
        }
        if let Some(p) = crate::effects::converb::ir::resolve_catalog_ir_ref(trimmed) {
            return Ok((p, trimmed.to_string()));
        }
        // Resolve portable browser/project sample refs (`samples/<hash>.wav`)
        // against the configured sample library; absolute and other paths pass
        // through unchanged.
        let resolved = crate::app_paths::resolve_sample_ref(std::path::Path::new(trimmed));
        if resolved.exists() && resolved.is_file() {
            // 1. Inside the factory impulses dir -> store portable catalog ref.
            let impulses_dir = crate::app_paths::app_paths().impulses_dir();
            if let (Ok(canon_file), Ok(canon_dir)) =
                (resolved.canonicalize(), impulses_dir.canonicalize())
            {
                if let Ok(rel) = canon_file.strip_prefix(&canon_dir) {
                    let rel_str = rel.to_string_lossy().replace('\\', "/");
                    let reference = if rel_str == "lexicon-300-rich-plate.wav" {
                        crate::effects::converb::ir::DEFAULT_IR_REF.to_string()
                    } else {
                        format!("impulse:{rel_str}")
                    };
                    return Ok((canon_file, reference));
                }
            }
            // 2. Inside the sample library dir -> store portable stem (e.g.
            //    content hash) so saved projects resolve across machines/roots.
            let samples_dir = crate::app_paths::app_paths().samples_dir();
            if let (Ok(canon_file), Ok(canon_samples)) =
                (resolved.canonicalize(), samples_dir.canonicalize())
            {
                if canon_file.starts_with(&canon_samples) {
                    if let Some(stem) = canon_file.file_stem().and_then(|s| s.to_str()).map(str::to_string) {
                        return Ok((canon_file, stem));
                    }
                }
            }
            // 3. External file (e.g. dropped from Finder) -> store absolute path.
            let abs = resolved.canonicalize().unwrap_or(resolved);
            let reference = abs.to_string_lossy().to_string();
            return Ok((abs, reference));
        }
        if let Some(p) = self.resolve_sample_path_by_name(trimmed) {
            return Ok((p, trimmed.to_string()));
        }
        Err(format!("Impulse response '{trimmed}' not found"))
    }

    pub(crate) fn apply_prepared_conv_reverb_ir_to_node(
        &self,
        node_id: i32,
        ir: Arc<crate::effects::conv_reverb::StereoIr>,
        reference: &str,
        source_path: &std::path::Path,
    ) -> Result<(), String> {
        if node_id == 0 {
            return Err("Convolution Reverb node not live".to_string());
        }
        let slots = crate::effects::conv_reverb::ir_slots_for(node_id)
            .ok_or_else(|| "slot is not a Convolution Reverb".to_string())?;
        unsafe {
            crate::effects::conv_reverb::apply_ir_to_node(
                self.graph.lg.0,
                node_id,
                &slots,
                ir.as_ref(),
            )?;
        }
        // Friendly label: the bundled default has a fixed title; user samples
        // resolve their display title from the DB, falling back to the stem.
        let display = if reference == crate::effects::conv_reverb::DEFAULT_IR_REF {
            "Lexicon 300 Rich Plate".to_string()
        } else {
            crate::sample_db::display_title_for_sample_path(source_path)
                .unwrap_or_else(|| reference.to_string())
        };
        crate::effects::conv_reverb::record_prepared_ir(node_id, reference, &display, ir);
        Ok(())
    }

    pub(crate) fn restore_prepared_track_effect_ir(
        &self,
        track: usize,
        slot_idx: usize,
        reference: &str,
        ir: Arc<crate::effects::conv_reverb::StereoIr>,
    ) -> Result<(), String> {
        let node_id = self
            .state
            .pattern
            .effect_chains
            .get(track)
            .and_then(|chain| chain.get(slot_idx))
            .map(|slot| slot.node_id.load(Ordering::Relaxed) as i32)
            .ok_or_else(|| "Track effect slot not found".to_string())?;
        self.apply_prepared_conv_reverb_ir_to_node(
            node_id,
            ir,
            reference,
            std::path::Path::new(reference),
        )
    }

    pub(crate) fn restore_prepared_rack_effect_ir(
        &self,
        track: usize,
        rack_slot: usize,
        effect_slot: usize,
        reference: &str,
        ir: Arc<crate::effects::conv_reverb::StereoIr>,
    ) -> Result<(), String> {
        let node_id = self
            .rack_slot_effect_snapshot(track, rack_slot)?
            .effect_slots
            .get(effect_slot)
            .map(|slot| slot.node_id as i32)
            .ok_or_else(|| "Rack effect slot not found".to_string())?;
        self.apply_prepared_conv_reverb_ir_to_node(
            node_id,
            ir,
            reference,
            std::path::Path::new(reference),
        )
    }

    pub(crate) fn restore_prepared_bus_effect_ir(
        &self,
        bus_idx: usize,
        effect_slot: usize,
        reference: &str,
        ir: Arc<crate::effects::conv_reverb::StereoIr>,
    ) -> Result<(), String> {
        let node_id = self
            .buses
            .get(bus_idx)
            .and_then(|bus| bus.effect_slots.get(effect_slot))
            .map(|slot| slot.node_id as i32)
            .ok_or_else(|| "Bus effect slot not found".to_string())?;
        self.apply_prepared_conv_reverb_ir_to_node(
            node_id,
            ir,
            reference,
            std::path::Path::new(reference),
        )
    }

    /// Load an impulse response into a live Convolution Reverb on a track slot.
    pub fn set_conv_reverb_ir(
        &mut self,
        track: usize,
        slot_idx: usize,
        abs_path: &std::path::Path,
        reference: &str,
    ) -> Result<(), String> {
        if track >= self.tracks.len() {
            return Err("Invalid track index".to_string());
        }
        let node_id = self.state.pattern.effect_chains[track][slot_idx]
            .node_id
            .load(Ordering::Relaxed) as i32;
        self.apply_conv_reverb_ir_to_node(node_id, abs_path, reference)
    }

    /// Load an impulse response into a live Convolution Reverb on a bus slot.
    pub fn set_conv_reverb_ir_bus(
        &mut self,
        bus_idx: usize,
        slot_idx: usize,
        abs_path: &std::path::Path,
        reference: &str,
    ) -> Result<(), String> {
        let node_id = self
            .buses
            .get(bus_idx)
            .and_then(|bus| bus.effect_slots.get(slot_idx))
            .map(|slot| slot.node_id as i32)
            .ok_or_else(|| format!("Bus {} effect slot {} not found", bus_idx + 1, slot_idx + 1))?;
        self.apply_conv_reverb_ir_to_node(node_id, abs_path, reference)
    }

    pub fn set_conv_reverb_ir_rack_slot(
        &mut self,
        track: usize,
        rack_slot: usize,
        effect_slot: usize,
        abs_path: &std::path::Path,
        reference: &str,
    ) -> Result<(), String> {
        let node_id = self
            .rack_slot_effect_snapshot(track, rack_slot)?
            .effect_slots
            .get(effect_slot)
            .map(|slot| slot.node_id as i32)
            .ok_or_else(|| "Rack-slot effect not found".to_string())?;
        self.apply_conv_reverb_ir_to_node(node_id, abs_path, reference)
    }

    /// Analyze and install a table source. `reference` may carry an explicit
    /// analysis mode (`encode_table_ref`); otherwise the recommended mode is
    /// used. Either way the stored reference records the mode actually used so
    /// save/reload reproduces the identical analysis.
    fn apply_filter_table_to_node(
        &self,
        node_id: i32,
        source_path: &std::path::Path,
        reference: &str,
    ) -> Result<(), String> {
        use crate::effects::{filter_table, filter_table_asset};
        // A baked .fltab asset skips analysis entirely: the file already
        // carries the validated magnitude bank, and the stored reference
        // (`fltab:<stem>`) resolves back to the asset on reload.
        if filter_table_asset::is_asset_path(source_path)
            || filter_table_asset::decode_asset_ref(reference).is_some()
        {
            let asset = filter_table_asset::read_asset(source_path)?;
            let stem = source_path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .ok_or_else(|| "asset path has no file stem".to_string())?;
            let stored = filter_table_asset::encode_asset_ref(stem);
            return self.apply_prepared_filter_table_to_node(
                node_id,
                Arc::new(asset.table),
                &stored,
                source_path,
            );
        }
        let (sample_ref, requested) = filter_table::decode_table_ref(reference);
        let (table, mode) = match requested {
            Some(mode) => (
                filter_table::prepare_table_with_mode(source_path, mode)?,
                mode,
            ),
            None => filter_table::prepare_table(source_path)?,
        };
        let stored = filter_table::encode_table_ref(sample_ref, mode);
        self.apply_prepared_filter_table_to_node(node_id, Arc::new(table), &stored, source_path)
    }

    pub(crate) fn apply_prepared_filter_table_to_node(
        &self,
        node_id: i32,
        table: Arc<crate::effects::filter_table::MagnitudeTable>,
        reference: &str,
        source_path: &std::path::Path,
    ) -> Result<(), String> {
        if node_id == 0 {
            return Err("Filter Table node not live".to_string());
        }
        unsafe {
            crate::effects::filter_table::apply_table_to_node(
                self.graph.lg.0,
                node_id,
                table.as_ref(),
            )?;
        }
        // Snapshot/persisted references may carry an `#ft-engine=` suffix;
        // registries always hold the bare form (engine reconciliation is the
        // chain/compile layer's job, not the table upload's).
        let (reference, _engine) = crate::effects::filter_table::split_engine_ref(reference);
        let (sample_ref, _mode) = crate::effects::filter_table::decode_table_ref(reference);
        let display = if sample_ref == crate::effects::filter_table::DEFAULT_TABLE_REF {
            "Procedural Shapes".to_string()
        } else if let Some(stem) = crate::effects::filter_table_asset::decode_asset_ref(sample_ref)
        {
            stem.to_string()
        } else {
            crate::sample_db::display_title_for_sample_path(source_path)
                .unwrap_or_else(|| sample_ref.to_string())
        };
        crate::effects::filter_table::record_prepared_table(
            node_id,
            reference,
            &display,
            table,
        );
        Ok(())
    }

    /// Apply a persisted table reference to a node, stripping the
    /// `#ft-engine=` tag first.
    ///
    /// The engine is a property of the compiled node, not of the table, so it
    /// must not reach the table registries. Left on, it also corrupts the
    /// decode: `decode_table_ref` looks for the analysis-mode suffix with
    /// `rfind`, so on `kick#ft-mode=wavetable#ft-engine=causal` it matches the
    /// engine tag, fails to parse it as a mode, and hands back the whole
    /// string as the source path.
    fn apply_restored_filter_table_to_node(
        &self,
        node_id: i32,
        reference: &str,
        table: Arc<crate::effects::filter_table::MagnitudeTable>,
    ) -> Result<(), String> {
        let (bare, _engine) = crate::effects::filter_table::split_engine_ref(reference);
        self.apply_prepared_filter_table_to_node(
            node_id,
            table,
            bare,
            std::path::Path::new(crate::effects::filter_table::decode_table_ref(bare).0),
        )
    }

    pub(crate) fn restore_prepared_track_filter_table(
        &self,
        track: usize,
        slot_idx: usize,
        reference: &str,
        table: Arc<crate::effects::filter_table::MagnitudeTable>,
    ) -> Result<(), String> {
        let node_id = self.state.pattern.effect_chains
            .get(track)
            .and_then(|chain| chain.get(slot_idx))
            .map(|slot| slot.node_id.load(Ordering::Relaxed) as i32)
            .ok_or_else(|| "Track effect slot not found".to_string())?;
        self.apply_restored_filter_table_to_node(node_id, reference, table)
    }

    pub(crate) fn restore_prepared_bus_filter_table(
        &self,
        bus_idx: usize,
        slot_idx: usize,
        reference: &str,
        table: Arc<crate::effects::filter_table::MagnitudeTable>,
    ) -> Result<(), String> {
        let node_id = self.buses
            .get(bus_idx)
            .and_then(|bus| bus.effect_slots.get(slot_idx))
            .map(|slot| slot.node_id as i32)
            .ok_or_else(|| "Bus effect slot not found".to_string())?;
        self.apply_restored_filter_table_to_node(node_id, reference, table)
    }

    /// Load `values`' prepared impulse response and filter table (a
    /// Convolution Reverb's or Filter Table's host-managed data, decoded once
    /// and shared by `Arc`) into the live node of rack slot `rack_slot`'s
    /// effect `effect_slot`. A no-op for any other effect. Shared by device
    /// history replay and the "replace for this bank" effect copy
    /// (eseq-ka5t.9), so a copied reverb is never left with nothing loaded.
    pub(crate) fn restore_prepared_rack_effect_data(
        &self,
        track: usize,
        rack_slot: usize,
        effect_slot: usize,
        values: &crate::effects::EffectSlotValuesSnapshot,
    ) -> Result<(), String> {
        if let (Some(reference), Some(ir)) = (&values.ir, &values.prepared_ir) {
            self.restore_prepared_rack_effect_ir(
                track,
                rack_slot,
                effect_slot,
                reference,
                ir.clone(),
            )?;
        }
        if let (Some(reference), Some(table)) = (&values.table, &values.prepared_table) {
            self.restore_prepared_rack_filter_table(
                track,
                rack_slot,
                effect_slot,
                reference,
                table.clone(),
            )?;
        }
        Ok(())
    }

    pub(crate) fn restore_prepared_rack_filter_table(
        &self,
        track: usize,
        rack_slot: usize,
        effect_slot: usize,
        reference: &str,
        table: Arc<crate::effects::filter_table::MagnitudeTable>,
    ) -> Result<(), String> {
        let node_id = self.rack_slot_effect_snapshot(track, rack_slot)?
            .effect_slots
            .get(effect_slot)
            .map(|slot| slot.node_id as i32)
            .ok_or_else(|| "Rack effect slot not found".to_string())?;
        self.apply_restored_filter_table_to_node(node_id, reference, table)
    }

    /// Recompile a live track Filter Table slot for a different engine,
    /// preserving authoring values (params, p-locks, key locks) and the loaded
    /// table. Returns `false` without touching the graph when the node already
    /// runs the requested engine. Callers wrap this in a recorded chain
    /// mutation so undo/redo rebuild from the retained per-engine source.
    pub fn set_track_filter_table_engine(
        &mut self,
        track: usize,
        slot_idx: usize,
        engine: crate::effects::filter_table::TableEngine,
    ) -> Result<bool, String> {
        use crate::effects::filter_table;
        let slot_state = self
            .state
            .pattern
            .effect_chains
            .get(track)
            .and_then(|chain| chain.get(slot_idx))
            .ok_or_else(|| "Track effect slot not found".to_string())?;
        let old_node_id = slot_state.node_id.load(Ordering::Relaxed) as i32;
        if old_node_id == 0 {
            return Err("Filter Table node not live".to_string());
        }
        if filter_table::engine_for(old_node_id) == engine {
            return Ok(false);
        }
        let values = EffectSlotSnapshot::capture_authoring_values(slot_state);
        let session = self.detach_filter_table_editor_session(old_node_id);
        let source = filter_table::dsp_source_for(engine);
        let result = self.editor.dylib_cache.acquire(
            lisp_host::DGenCompileKind::Effect,
            lisp_host::DGenSourceOrigin::BuiltinFilterTable,
            source,
            self.graph.sample_rate,
            None,
        )?;
        let manifest = result.manifest.clone();
        self.apply_compiled_effect_to_slot_sync(result, filter_table::NAME, slot_idx, track)?;
        self.retain_effect_source(
            FxChainLocator::Track(track),
            slot_idx,
            RetainedEffectSource::Compiled {
                name: filter_table::NAME.to_string(),
                source: source.to_string(),
                asset_base: None,
                origin: lisp_host::DGenSourceOrigin::BuiltinFilterTable,
            },
        )?;
        let node_id = self.state.pattern.effect_chains[track][slot_idx]
            .node_id
            .load(Ordering::Relaxed) as i32;
        filter_table::record_compiled_instance(node_id, &manifest, source);
        let slot_state = &self.state.pattern.effect_chains[track][slot_idx];
        EffectSlotSnapshot::restore_authoring_values(slot_state, &values)?;
        self.push_track_effect_slot_defaults(track, slot_idx);
        self.reapply_filter_table_after_engine_change(node_id, &values)?;
        self.reattach_filter_table_editor_session(session, node_id)?;
        Ok(true)
    }

    /// Recompile a rack-slot Filter Table for a different engine while
    /// preserving the effect values stored in every rack pattern.
    pub fn set_rack_filter_table_engine(
        &mut self,
        track: usize,
        rack_slot: usize,
        effect_slot: usize,
        engine: crate::effects::filter_table::TableEngine,
    ) -> Result<bool, String> {
        use crate::effects::filter_table;
        let before = self
            .state
            .capture_rack_slot_pattern_state(track, rack_slot)?;
        let old_node_id = before
            .live
            .effect_slots
            .get(effect_slot)
            .map(|slot| slot.node_id as i32)
            .ok_or_else(|| "Rack effect slot not found".to_string())?;
        if old_node_id == 0 {
            return Err("Filter Table node not live".to_string());
        }
        if filter_table::engine_for(old_node_id) == engine {
            return Ok(false);
        }

        let source = filter_table::dsp_source_for(engine);
        let result = self.editor.dylib_cache.acquire(
            lisp_host::DGenCompileKind::Effect,
            lisp_host::DGenSourceOrigin::BuiltinFilterTable,
            source,
            self.graph.sample_rate,
            None,
        )?;
        let manifest = result.manifest.clone();
        self.apply_compiled_rack_slot_effect_to_slot_sync(
            track,
            rack_slot,
            effect_slot,
            filter_table::NAME,
            result,
        )?;
        self.retain_effect_source(
            Self::rack_slot_fx_locator(track, rack_slot),
            effect_slot,
            RetainedEffectSource::Compiled {
                name: filter_table::NAME.to_string(),
                source: source.to_string(),
                asset_base: None,
                origin: lisp_host::DGenSourceOrigin::BuiltinFilterTable,
            },
        )?;

        let compiled = self
            .state
            .capture_rack_slot_pattern_state(track, rack_slot)?;
        let compiled_slot = compiled
            .live
            .effect_slots
            .get(effect_slot)
            .cloned()
            .ok_or_else(|| "Compiled rack effect slot not found".to_string())?;
        let compiled_descriptor = compiled.live.effect_descriptors[effect_slot].clone();
        let compiled_name = compiled.live.custom_effect_names[effect_slot].clone();
        let mut restored = before;
        let restore_compiled_identity = |slot: &mut crate::sequencer::RackSlotSnapshot| {
            slot.effect_slots[effect_slot].node_id = compiled_slot.node_id;
            slot.effect_slots[effect_slot].modulator_node_id = compiled_slot.modulator_node_id;
            slot.effect_descriptors[effect_slot] = compiled_descriptor.clone();
            slot.custom_effect_names[effect_slot] = compiled_name.clone();
        };
        restore_compiled_identity(&mut restored.live);
        for (_, slot) in &mut restored.patterns {
            restore_compiled_identity(slot);
        }
        self.state
            .restore_rack_slot_effect_pattern_state(track, &restored)?;

        let node_id = compiled_slot.node_id as i32;
        filter_table::record_compiled_instance(node_id, &manifest, source);
        self.push_rack_slot_effect_defaults(track, rack_slot, effect_slot);
        self.reapply_filter_table_after_engine_change(
            node_id,
            &restored.live.effect_slots[effect_slot].authoring_values(),
        )?;
        Ok(true)
    }

    /// Bus twin of [`Self::set_track_filter_table_engine`].
    pub fn set_bus_filter_table_engine(
        &mut self,
        bus_idx: usize,
        slot_idx: usize,
        engine: crate::effects::filter_table::TableEngine,
    ) -> Result<bool, String> {
        use crate::effects::filter_table;
        let old_node_id = self
            .buses
            .get(bus_idx)
            .and_then(|bus| bus.effect_slots.get(slot_idx))
            .map(|slot| slot.node_id as i32)
            .ok_or_else(|| "Bus effect slot not found".to_string())?;
        if old_node_id == 0 {
            return Err("Filter Table node not live".to_string());
        }
        if filter_table::engine_for(old_node_id) == engine {
            return Ok(false);
        }
        let values = self.buses[bus_idx].effect_slots[slot_idx].authoring_values();
        let session = self.detach_filter_table_editor_session(old_node_id);
        let locator = self.bus_fx_locator(bus_idx)?;
        let source = filter_table::dsp_source_for(engine);
        let result = self.editor.dylib_cache.acquire(
            lisp_host::DGenCompileKind::Effect,
            lisp_host::DGenSourceOrigin::BuiltinFilterTable,
            source,
            self.graph.sample_rate,
            None,
        )?;
        let manifest = result.manifest.clone();
        self.apply_compiled_bus_effect_to_slot_sync(
            bus_idx,
            slot_idx,
            filter_table::NAME,
            result,
        )?;
        self.retain_effect_source(
            locator,
            slot_idx,
            RetainedEffectSource::Compiled {
                name: filter_table::NAME.to_string(),
                source: source.to_string(),
                asset_base: None,
                origin: lisp_host::DGenSourceOrigin::BuiltinFilterTable,
            },
        )?;
        let node_id = self.buses[bus_idx].effect_slots[slot_idx].node_id as i32;
        filter_table::record_compiled_instance(node_id, &manifest, source);
        self.buses[bus_idx].effect_slots[slot_idx]
            .apply_authoring_values(&values)
            .map_err(|error| format!("reapplying bus effect values: {error}"))?;
        self.push_bus_effect_slot_defaults(bus_idx, slot_idx);
        self.reapply_filter_table_after_engine_change(node_id, &values)?;
        self.reattach_filter_table_editor_session(session, node_id)?;
        Ok(true)
    }

    /// After an engine swap replaced the node, re-upload the table the slot
    /// was using (or re-seed the procedural default for untouched slots).
    fn reapply_filter_table_after_engine_change(
        &mut self,
        node_id: i32,
        values: &crate::effects::EffectSlotValuesSnapshot,
    ) -> Result<(), String> {
        if let (Some(reference), Some(table)) = (&values.table, &values.prepared_table) {
            self.apply_restored_filter_table_to_node(node_id, reference, table.clone())
        } else {
            self.apply_prepared_filter_table_to_node(
                node_id,
                Arc::new(crate::effects::filter_table::default_table()),
                crate::effects::filter_table::DEFAULT_TABLE_REF,
                std::path::Path::new("Procedural Shapes"),
            )
        }
    }

    /// Current Filter Table source for a track or bus effect slot: the decoded
    /// sample name and the analysis mode recorded at import. `None` when the
    /// slot has no user-loaded table (the procedural default included).
    pub fn filter_table_source_info(
        &self,
        track: Option<usize>,
        bus: Option<usize>,
        slot_idx: usize,
    ) -> Option<(String, Option<crate::effects::filter_table::AnalysisMode>)> {
        let node_id = if let Some(bus_idx) = bus {
            self.buses.get(bus_idx)?.effect_slots.get(slot_idx)?.node_id as i32
        } else {
            self.state
                .pattern
                .effect_chains
                .get(track?)?
                .get(slot_idx)?
                .node_id
                .load(Ordering::Relaxed) as i32
        };
        let reference = crate::effects::filter_table::table_ref_for(node_id)?;
        let (sample_ref, mode) = crate::effects::filter_table::decode_table_ref(&reference);
        if sample_ref == crate::effects::filter_table::DEFAULT_TABLE_REF {
            return None;
        }
        Some((sample_ref.to_string(), mode))
    }

    pub fn set_filter_table_source(
        &mut self,
        track: usize,
        slot_idx: usize,
        source_path: &std::path::Path,
        reference: &str,
    ) -> Result<(), String> {
        let node_id = self
            .state
            .pattern
            .effect_chains
            .get(track)
            .and_then(|chain| chain.get(slot_idx))
            .map(|slot| slot.node_id.load(Ordering::Relaxed) as i32)
            .ok_or_else(|| "Track effect slot not found".to_string())?;
        self.apply_filter_table_to_node(node_id, source_path, reference)
    }

    /// Rack-slot twin of [`Self::set_filter_table_source`].
    pub fn set_filter_table_source_rack_slot(
        &mut self,
        track: usize,
        rack_slot: usize,
        effect_slot: usize,
        source_path: &std::path::Path,
        reference: &str,
    ) -> Result<(), String> {
        let node_id = self
            .rack_slot_effect_snapshot(track, rack_slot)?
            .effect_slots
            .get(effect_slot)
            .map(|slot| slot.node_id as i32)
            .ok_or_else(|| "Rack-slot effect not found".to_string())?;
        self.apply_filter_table_to_node(node_id, source_path, reference)
    }

    pub fn set_filter_table_source_bus(
        &mut self,
        bus_idx: usize,
        slot_idx: usize,
        source_path: &std::path::Path,
        reference: &str,
    ) -> Result<(), String> {
        let node_id = self
            .buses
            .get(bus_idx)
            .and_then(|bus| bus.effect_slots.get(slot_idx))
            .map(|slot| slot.node_id as i32)
            .ok_or_else(|| format!("Bus {} effect slot {} not found", bus_idx + 1, slot_idx + 1))?;
        self.apply_filter_table_to_node(node_id, source_path, reference)
    }

    // ---- Filter Table response editor sessions (eseq-dtx.8) ----------
    //
    // The document/command model lives in effects::filter_table_editor;
    // these methods bind the single active session to a live device node.
    // Previews write the baked table straight to the node tensor and the
    // published visualization bank WITHOUT touching the prepared-table
    // registries, so app-level undo/persistence keep seeing the table the
    // device actually owns until the user saves (recorded mutation) or the
    // session closes (original re-applied).

    fn filter_table_editor_target_node(
        &self,
        target: crate::effects::filter_table_editor::EditorTarget,
    ) -> Result<i32, String> {
        use crate::effects::filter_table_editor::EditorTarget;
        let node_id = match target {
            EditorTarget::Track { track, slot } => self
                .state
                .pattern
                .effect_chains
                .get(track)
                .and_then(|chain| chain.get(slot))
                .map(|slot| slot.node_id.load(Ordering::Relaxed) as i32),
            EditorTarget::Bus { bus, slot } => self
                .buses
                .get(bus)
                .and_then(|bus| bus.effect_slots.get(slot))
                .map(|slot| slot.node_id as i32),
        }
        .ok_or_else(|| "Filter Table effect slot not found".to_string())?;
        if node_id == 0 {
            return Err("Filter Table node not live".to_string());
        }
        Ok(node_id)
    }

    /// Open an editor session on a track/bus Filter Table slot. When the
    /// device's current table is a saved editor asset, its nondestructive
    /// document (base + ops) is restored; otherwise the loaded table
    /// becomes the base of a fresh document.
    pub fn open_filter_table_editor(
        &mut self,
        target: crate::effects::filter_table_editor::EditorTarget,
    ) -> Result<(), String> {
        use crate::effects::{filter_table, filter_table_asset, filter_table_editor};
        let node_id = self.filter_table_editor_target_node(target)?;
        let original_table = filter_table::prepared_table_for(node_id)
            .ok_or_else(|| "Filter Table has no prepared table yet".to_string())?;
        let original_ref = filter_table::table_ref_for(node_id)
            .unwrap_or_else(|| filter_table::DEFAULT_TABLE_REF.to_string());
        let original_name =
            filter_table::table_name_for(node_id).unwrap_or_else(|| "table".to_string());
        let doc = filter_table_asset::decode_asset_ref(&original_ref)
            .and_then(filter_table_asset::resolve_asset_path)
            .and_then(|path| filter_table_asset::read_asset(&path).ok())
            .and_then(|asset| asset.meta.recipe)
            .and_then(|recipe| filter_table_editor::EditorDoc::from_snapshot(&recipe).ok())
            .unwrap_or_else(|| filter_table_editor::EditorDoc::from_table(&original_table));
        let replaced = filter_table_editor::set_session(Some(filter_table_editor::EditorSession {
            target,
            node_id,
            doc,
            selected_frame: 0,
            original_table,
            original_ref,
            original_name,
            dirty: false,
        }));
        // Only one session can be live, so a session left open on another
        // device must be rolled back — otherwise that device keeps auditioning
        // edits forever while save/snapshot persist its original table.
        if let Some(previous) = replaced.filter(|previous| previous.dirty) {
            self.rollback_filter_table_editor_session(&previous)?;
        }
        Ok(())
    }

    /// Write a baked editor table to the session's node for live audition:
    /// tensor + published bank only, never the prepared-table registries.
    fn preview_filter_table_editor_table(
        &self,
        node_id: i32,
        table: &crate::effects::filter_table::MagnitudeTable,
    ) -> Result<(), String> {
        unsafe {
            crate::effects::filter_table::apply_table_to_node(self.graph.lg.0, node_id, table)?;
        }
        eseqlisp::widget_render::wavetable_viewer::publish_bank(
            crate::effects::filter_table::visualization_key(node_id),
            crate::effects::filter_table::NBINS,
            table.data.clone(),
        );
        Ok(())
    }

    /// Apply an op to the active session (optionally coalescing with the
    /// newest history entry, for drag gestures) and audition the result.
    pub fn filter_table_editor_apply_op(
        &mut self,
        op: crate::effects::filter_table_editor::EditOp,
        coalesce: bool,
    ) -> Result<(), String> {
        use crate::effects::filter_table_editor::with_session;
        let (node_id, baked) = with_session(|session| {
            let session = session.ok_or_else(|| "no Filter Table editor open".to_string())?;
            if coalesce {
                session.doc.replace_last(op)?;
            } else {
                session.doc.apply(op)?;
            }
            session.dirty = true;
            session.selected_frame = session.selected_frame.min(session.doc.frame_count() - 1);
            Ok::<_, String>((session.node_id, session.doc.bake()?))
        })?;
        self.preview_filter_table_editor_table(node_id, &baked)
    }

    /// Audition an uncommitted op (mid-drag preview): nothing enters the
    /// document history. `replacing_last` must match the `coalesce` flag the
    /// gesture will commit with, so preview and commit bake the same result.
    pub fn filter_table_editor_preview_op(
        &mut self,
        op: crate::effects::filter_table_editor::EditOp,
        replacing_last: bool,
    ) -> Result<(), String> {
        // A read: the preview changes nothing the session shows.
        use crate::effects::filter_table_editor::read_session;
        let (node_id, baked) = read_session(|session| {
            let session = session.ok_or_else(|| "no Filter Table editor open".to_string())?;
            Ok::<_, String>((
                session.node_id,
                session.doc.bake_with_preview(&op, replacing_last)?,
            ))
        })?;
        self.preview_filter_table_editor_table(node_id, &baked)
    }

    /// Editor-document undo/redo (independent of app history). Returns
    /// whether anything changed.
    pub fn filter_table_editor_history(&mut self, redo: bool) -> Result<bool, String> {
        use crate::effects::filter_table_editor::with_session;
        let stepped = with_session(|session| {
            let session = session.ok_or_else(|| "no Filter Table editor open".to_string())?;
            let stepped = if redo {
                session.doc.redo()
            } else {
                session.doc.undo()
            };
            if stepped {
                session.dirty = true;
                session.selected_frame =
                    session.selected_frame.min(session.doc.frame_count() - 1);
                Ok(Some((session.node_id, session.doc.bake()?)))
            } else {
                Ok::<_, String>(None)
            }
        })?;
        match stepped {
            Some((node_id, baked)) => {
                self.preview_filter_table_editor_table(node_id, &baked)?;
                Ok(true)
            }
            None => Ok(false),
        }
    }

    pub fn filter_table_editor_select_frame(&mut self, frame: usize) -> Result<(), String> {
        crate::effects::filter_table_editor::with_session(|session| {
            let session = session.ok_or_else(|| "no Filter Table editor open".to_string())?;
            if frame >= session.doc.frame_count() {
                return Err(format!(
                    "frame {frame} is out of range for a {}-frame document",
                    session.doc.frame_count()
                ));
            }
            session.selected_frame = frame;
            Ok(())
        })
    }

    /// Save the session document as a user `.fltab` asset (baked payload +
    /// full nondestructive document in the recipe) and load it into the
    /// device through the recorded-mutation path so app-level undo/redo
    /// and persistence treat it like any other table load. Returns the
    /// asset stem.
    pub fn filter_table_editor_save(&mut self, name: Option<&str>) -> Result<String, String> {
        let dir = (self.filter_table_save_dir.clone())
            .unwrap_or_else(crate::effects::filter_table_asset::user_asset_dir);
        self.filter_table_editor_save_in(name, &dir)
    }

    /// [`filter_table_editor_save`] with an explicit destination directory
    /// (tests save into scratch space instead of the user library).
    pub fn filter_table_editor_save_in(
        &mut self,
        name: Option<&str>,
        dir: &std::path::Path,
    ) -> Result<String, String> {
        use crate::effects::filter_table_editor::{read_session, with_session, EditorTarget};
        let (target, doc, baked, fallback_name) = read_session(|session| {
            let session = session.ok_or_else(|| "no Filter Table editor open".to_string())?;
            Ok::<_, String>((
                session.target,
                session.doc.clone(),
                session.doc.bake()?,
                session.original_name.clone(),
            ))
        })?;
        let stem = sanitize_asset_stem(name.unwrap_or(&fallback_name));
        std::fs::create_dir_all(&dir)
            .map_err(|error| format!("failed to create '{}': {error}", dir.display()))?;
        let path = dir.join(format!(
            "{stem}.{}",
            crate::effects::filter_table_asset::EXTENSION
        ));
        let meta = crate::effects::filter_table_editor::save_meta(&stem, &doc);
        crate::effects::filter_table_asset::write_asset(&path, &meta, &baked)?;
        match target {
            EditorTarget::Track { track, slot } => {
                crate::app::edit::apply_recorded_track_filter_table_mutation(
                    self, track, slot, &path, &stem,
                )
                .map(|_| ())
                .map_err(|error| format!("{error:?}"))?;
            }
            EditorTarget::Bus { bus, slot } => {
                self.apply_recorded_bus_effect_value_mutation(
                    bus,
                    slot,
                    "Save Filter Table edit",
                    "filter-table-source",
                    |app| app.set_filter_table_source_bus(bus, slot, &path, &stem),
                )?;
            }
        }
        with_session(|session| {
            if let Some(session) = session {
                session.dirty = false;
                // The saved asset is now the device's table; closing must
                // not roll back to the pre-edit original.
                session.original_ref =
                    crate::effects::filter_table_asset::encode_asset_ref(&stem);
                session.original_name = stem.clone();
                if let Some(table) =
                    crate::effects::filter_table::prepared_table_for(session.node_id)
                {
                    session.original_table = table;
                }
            }
        });
        Ok(stem)
    }

    /// Re-apply the table a session's device had when the editor opened,
    /// discarding whatever the live preview left on the node.
    fn rollback_filter_table_editor_session(
        &self,
        session: &crate::effects::filter_table_editor::EditorSession,
    ) -> Result<(), String> {
        self.apply_restored_filter_table_to_node(
            session.node_id,
            &session.original_ref,
            session.original_table.clone(),
        )
    }

    /// Close the session. Unsaved edits are rolled back by re-applying the
    /// table the device had when the editor opened.
    pub fn close_filter_table_editor(&mut self) -> Result<(), String> {
        let Some(session) = crate::effects::filter_table_editor::set_session(None) else {
            return Ok(());
        };
        if session.dirty {
            self.rollback_filter_table_editor_session(&session)?;
        }
        Ok(())
    }

    /// Lift an open editor session off a node that is about to be rebuilt.
    /// Tearing the old node down runs `clear_instance`, which abandons any
    /// session still bound to it, so a swap that means to keep the session
    /// must detach it first and [`Self::reattach_filter_table_editor_session`]
    /// it onto the replacement.
    fn detach_filter_table_editor_session(
        &self,
        node_id: i32,
    ) -> Option<crate::effects::filter_table_editor::EditorSession> {
        crate::effects::filter_table_editor::take_session_for_node(node_id)
    }

    /// Re-bind a detached session to the rebuilt node and re-audition its
    /// document, so an engine swap under the editor keeps unsaved edits and
    /// keeps the panel's editor section pointed at a live node.
    fn reattach_filter_table_editor_session(
        &mut self,
        session: Option<crate::effects::filter_table_editor::EditorSession>,
        new_node_id: i32,
    ) -> Result<(), String> {
        let Some(mut session) = session else {
            return Ok(());
        };
        session.node_id = new_node_id;
        // The rebuild re-applied the committed table; unsaved edits have to be
        // re-auditioned on top of it.
        let baked = if session.dirty {
            Some(session.doc.bake()?)
        } else {
            None
        };
        crate::effects::filter_table_editor::set_session(Some(session));
        match baked {
            Some(table) => self.preview_filter_table_editor_table(new_node_id, &table),
            None => Ok(()),
        }
    }

    /// Install an authored effect through the same compile/load/retain path
    /// used by project loading, with normal free-slot allocation.
    pub fn add_saved_effect_sync(&mut self, track: usize, name: &str) -> Result<usize, String> {
        if track >= self.tracks.len() {
            return Err("Invalid track index".to_string());
        }
        let chain = &self.state.pattern.effect_chains[track];
        let slot_idx = (0..MAX_CUSTOM_FX)
            .map(|offset| BUILTIN_SLOT_COUNT + offset)
            .find(|idx| *idx < chain.len() && chain[*idx].node_id.load(Ordering::Relaxed) == 0)
            .ok_or_else(|| "No free effect slots available".to_string())?;
        self.load_saved_effect_to_slot_sync(track, slot_idx, name)?;
        Ok(slot_idx)
    }

    pub fn add_builtin_effect_sync(&mut self, track: usize, name: &str) -> Result<usize, String> {
        if track >= self.tracks.len() {
            return Err("Invalid track index".to_string());
        }
        let chain = &self.state.pattern.effect_chains[track];
        let slot_idx = (0..MAX_CUSTOM_FX)
            .map(|offset| BUILTIN_SLOT_COUNT + offset)
            .find(|idx| *idx < chain.len() && chain[*idx].node_id.load(Ordering::Relaxed) == 0)
            .ok_or_else(|| "No free effect slots available".to_string())?;
        self.load_builtin_effect_to_slot_sync(track, slot_idx, name)?;
        Ok(slot_idx)
    }

    pub(super) fn effect_sidechain_labels(&self, track: usize) -> Vec<String> {
        let mut labels = vec!["off".to_string()];
        for (source_track, name) in self.tracks.iter().enumerate() {
            if source_track != track {
                labels.push(name.clone());
            }
        }
        labels
    }

    pub(super) fn effect_sidechain_source_track(
        &self,
        track: usize,
        selection_idx: usize,
    ) -> Option<usize> {
        if selection_idx == 0 {
            return None;
        }
        let mut current_idx = 0usize;
        for source_track in 0..self.tracks.len() {
            if source_track == track {
                continue;
            }
            current_idx += 1;
            if current_idx == selection_idx {
                return Some(source_track);
            }
        }
        None
    }

    fn build_effect_descriptor(
        &self,
        track: usize,
        name: &str,
        manifest: &lisp_host::DGenManifest,
    ) -> EffectDescriptor {
        let mut desc = EffectDescriptor::from_lisp_manifest_with_asset_base(
            name,
            &manifest.params,
            manifest.asset_base.as_deref(),
            manifest.n_inputs,
            manifest.audio_output_count(),
            manifest.effect_latency_samples,
        );
        desc.tensor_params = crate::effects::tensor_param_descriptors_from_manifest(
            &manifest.tensors,
            &manifest.tensor_init_data,
        );

        lisp_host::append_effect_host_modulation_controls(&mut desc, manifest);

        let sidechain_labels = self.effect_sidechain_labels(track);
        desc.params.extend(
            lisp_host::effect_sidechain_inputs(manifest)
                .into_iter()
                .map(|input| ParamDescriptor {
                    name: input.name,
                    min: 0.0,
                    max: sidechain_labels.len().saturating_sub(1) as f32,
                    default: 0.0,
                    kind: ParamKind::Enum {
                        labels: sidechain_labels.clone(),
                    },
                    scaling: ParamScaling::Linear,
                    node_param_idx: u32::MAX,
                    node_param_span: 1,
                    percent_ratio: false,
                    host_control: Some(HostControl::FxSidechain {
                        input_channel: input.input_channel,
                    }),
                    ui_metadata: None,
                }),
        );
        desc
    }

    fn build_bus_effect_descriptor(
        &self,
        name: &str,
        manifest: &lisp_host::DGenManifest,
    ) -> EffectDescriptor {
        let mut desc = EffectDescriptor::from_lisp_manifest_with_asset_base(
            name,
            &manifest.params,
            manifest.asset_base.as_deref(),
            manifest.n_inputs,
            manifest.audio_output_count(),
            manifest.effect_latency_samples,
        );
        desc.tensor_params = crate::effects::tensor_param_descriptors_from_manifest(
            &manifest.tensors,
            &manifest.tensor_init_data,
        );
        lisp_host::append_effect_host_modulation_controls(&mut desc, manifest);

        let sidechain_labels = self.bus_effect_sidechain_labels();
        desc.params.extend(
            lisp_host::effect_sidechain_inputs(manifest)
                .into_iter()
                .map(|input| ParamDescriptor {
                    name: input.name,
                    min: 0.0,
                    max: sidechain_labels.len().saturating_sub(1) as f32,
                    default: 0.0,
                    kind: ParamKind::Enum {
                        labels: sidechain_labels.clone(),
                    },
                    scaling: ParamScaling::Linear,
                    node_param_idx: u32::MAX,
                    node_param_span: 1,
                    percent_ratio: false,
                    host_control: Some(HostControl::FxSidechain {
                        input_channel: input.input_channel,
                    }),
                    ui_metadata: None,
                }),
        );
        desc
    }

    fn track_effect_ext_mod_input_nodes(
        &self,
        track: usize,
    ) -> Option<[i32; crate::sequencer::EXT_MOD_INPUT_COUNT]> {
        self.graph
            .track_node_ids
            .get(track)
            .map(|nodes| nodes.mod_in_clip_ids)
    }

    fn current_effect_modulator_node(&self, track: usize, slot_idx: usize) -> Option<i32> {
        self.state
            .pattern
            .effect_chains
            .get(track)
            .and_then(|chain| chain.get(slot_idx))
            .map(|slot| slot.modulator_node_id.load(Ordering::Relaxed) as i32)
            .filter(|node_id| *node_id > 0)
    }

    fn bus_effect_sidechain_labels(&self) -> Vec<String> {
        let mut labels = vec!["off".to_string()];
        labels.extend(self.tracks.iter().cloned());
        labels
    }

    fn bus_effect_sidechain_source_track(&self, selection_idx: usize) -> Option<usize> {
        if selection_idx == 0 {
            None
        } else {
            Some(selection_idx - 1).filter(|idx| *idx < self.tracks.len())
        }
    }

    pub(super) fn refresh_effect_sidechain_labels(&mut self) {
        for track in 0..self.graph.effect_descriptors.len() {
            let labels = self.effect_sidechain_labels(track);
            for desc in &mut self.graph.effect_descriptors[track] {
                for param in &mut desc.params {
                    if matches!(param.host_control, Some(HostControl::FxSidechain { .. })) {
                        param.max = labels.len().saturating_sub(1) as f32;
                        param.kind = ParamKind::Enum {
                            labels: labels.clone(),
                        };
                    }
                }
            }
        }

        let bus_labels = self.bus_effect_sidechain_labels();
        for bus in &mut self.buses {
            for desc in &mut bus.effect_descriptors {
                for param in &mut desc.params {
                    if matches!(param.host_control, Some(HostControl::FxSidechain { .. })) {
                        param.max = bus_labels.len().saturating_sub(1) as f32;
                        param.kind = ParamKind::Enum {
                            labels: bus_labels.clone(),
                        };
                    }
                }
            }
        }
    }

    pub fn apply_effect_sidechain_selection(
        &self,
        track: usize,
        slot_idx: usize,
        param_idx: usize,
        selection: usize,
    ) {
        let Some(desc) = self
            .graph
            .effect_descriptors
            .get(track)
            .and_then(|d| d.get(slot_idx))
        else {
            return;
        };
        let Some(param_desc) = desc.params.get(param_idx) else {
            return;
        };
        let Some(HostControl::FxSidechain { input_channel }) = param_desc.host_control.as_ref()
        else {
            return;
        };
        let Some(slot) = self
            .state
            .pattern
            .effect_chains
            .get(track)
            .and_then(|chain| chain.get(slot_idx))
        else {
            return;
        };
        let node_id = slot.node_id.load(Ordering::Relaxed) as i32;
        if node_id == 0 {
            return;
        }

        let old_selection = slot.defaults.get(param_idx).round().max(0.0) as usize;
        if let Some(old_track) = self.effect_sidechain_source_track(track, old_selection) {
            let source_port = (*input_channel).min(1) as i32;
            let disconnected = unsafe {
                crate::audiograph::graph_disconnect(
                    self.graph.lg.0,
                    self.graph.track_node_ids[old_track].pdc_id,
                    source_port,
                    node_id,
                    *input_channel as i32,
                )
            };
            if !disconnected {
                eprintln!(
                    "sidechain: disconnect failed effect_node={} track={} slot={} old_track={} src_port={} dst_port={}",
                    node_id, track, slot_idx, old_track, source_port, *input_channel as i32,
                );
            }
        }

        let mut ext_connected = false;
        if let Some(new_track) = self.effect_sidechain_source_track(track, selection) {
            let source_port = (*input_channel).min(1) as i32;
            let connected = unsafe {
                crate::audiograph::graph_connect(
                    self.graph.lg.0,
                    self.graph.track_node_ids[new_track].pdc_id,
                    source_port,
                    node_id,
                    *input_channel as i32,
                )
            };
            if !connected {
                eprintln!(
                    "sidechain: connect failed effect_node={} track={} slot={} new_track={} src_port={} dst_port={}",
                    node_id, track, slot_idx, new_track, source_port, *input_channel as i32,
                );
            }
            ext_connected = connected;
        }

        // Tell effects with a normalled internal source (e.g. Filterbank
        // FM/AM) whether an external sidechain is now routed in. Keyed to the
        // actual connect result: on a failed connect the DSP must keep its
        // normalled source rather than read a silent, never-connected port.
        if let Some(active_idx) = sidechain_active_state_param(desc.name.as_str(), *input_channel)
        {
            let active = ext_connected;
            unsafe {
                crate::audiograph::params_push_wrapper(
                    self.graph.lg.0,
                    crate::audiograph::ParamMsg {
                        logical_id: node_id as u64,
                        idx: active_idx,
                        fvalue: if active { 1.0 } else { 0.0 },
                    },
                );
            }
        }
    }

    pub fn apply_bus_effect_sidechain_selection(
        &self,
        bus_idx: usize,
        slot_idx: usize,
        param_idx: usize,
        selection: usize,
    ) {
        let Some(bus) = self.buses.get(bus_idx) else {
            return;
        };
        let Some(desc) = bus.effect_descriptors.get(slot_idx) else {
            return;
        };
        let Some(param_desc) = desc.params.get(param_idx) else {
            return;
        };
        let Some(HostControl::FxSidechain { input_channel }) = param_desc.host_control.as_ref()
        else {
            return;
        };
        let Some(slot) = bus.effect_slots.get(slot_idx) else {
            return;
        };
        let node_id = slot.node_id as i32;
        if node_id == 0 {
            return;
        }

        let old_selection = slot
            .defaults
            .get(param_idx)
            .copied()
            .unwrap_or_default()
            .round()
            .max(0.0) as usize;
        if let Some(old_track) = self.bus_effect_sidechain_source_track(old_selection) {
            if let Some(nodes) = self.graph.track_node_ids.get(old_track) {
                let source_port = (*input_channel).min(1) as i32;
                unsafe {
                    crate::audiograph::graph_disconnect(
                        self.graph.lg.0,
                        nodes.pdc_id,
                        source_port,
                        node_id,
                        *input_channel as i32,
                    );
                }
            }
        }

        let mut ext_connected = false;
        if let Some(new_track) = self.bus_effect_sidechain_source_track(selection) {
            if let Some(nodes) = self.graph.track_node_ids.get(new_track) {
                let source_port = (*input_channel).min(1) as i32;
                ext_connected = unsafe {
                    crate::audiograph::graph_connect(
                        self.graph.lg.0,
                        nodes.pdc_id,
                        source_port,
                        node_id,
                        *input_channel as i32,
                    )
                };
            }
        }

        // Tell effects with a normalled internal source (e.g. Filterbank
        // FM/AM) whether an external sidechain is now routed in. Keyed to the
        // actual connect result so a failed connect keeps the normalled
        // source instead of a silent, never-connected port.
        if let Some(active_idx) = sidechain_active_state_param(desc.name.as_str(), *input_channel)
        {
            let active = ext_connected;
            unsafe {
                crate::audiograph::params_push_wrapper(
                    self.graph.lg.0,
                    crate::audiograph::ParamMsg {
                        logical_id: node_id as u64,
                        idx: active_idx,
                        fvalue: if active { 1.0 } else { 0.0 },
                    },
                );
            }
        }
    }

    fn apply_effect_to_slot(
        &mut self,
        track: usize,
        slot_idx: usize,
        node_ids: lisp_host::EffectGraphNodeIds,
        name: &str,
        manifest: &lisp_host::DGenManifest,
    ) {
        let old_desc = self.graph.effect_descriptors[track][slot_idx].clone();
        let preserve_by_param_name = old_desc.name == name
            && self.state.pattern.effect_chains[track][slot_idx]
                .node_id
                .load(Ordering::Relaxed)
                != 0;
        let desc = self.build_effect_descriptor(track, name, manifest);
        self.graph.effect_descriptors[track][slot_idx] = desc.clone();

        let slot = &self.state.pattern.effect_chains[track][slot_idx];
        if preserve_by_param_name {
            slot.sync_descriptor_by_param_name(&old_desc, &desc, node_ids.effect_node_id as u32);
            slot.modulator_node_id.store(
                node_ids.modulator_node_id.unwrap_or(0) as u32,
                Ordering::Relaxed,
            );
        } else {
            slot.apply_descriptor_with_modulator(
                &desc,
                node_ids.effect_node_id as u32,
                node_ids.modulator_node_id.unwrap_or(0) as u32,
            );
        }

        let desc = self.graph.effect_descriptors[track][slot_idx].clone();
        self.state
            .sync_effect_slot_with_modulator_in_track_patterns(
                track,
                slot_idx,
                &desc,
                node_ids.effect_node_id as u32,
                node_ids.modulator_node_id.unwrap_or(0) as u32,
            );

        self.push_track_effect_slot_defaults(track, slot_idx);
        self.push_all_delay_bpm();
        self.sync_scratch_runtime_descriptors();
    }

    fn descriptor_has_sidechain_control(desc: &EffectDescriptor) -> bool {
        desc.params
            .iter()
            .any(|param| matches!(param.host_control, Some(HostControl::FxSidechain { .. })))
    }

    fn is_sidechain_effect_name(name: &str) -> bool {
        name.trim().trim_end_matches('/') == "sidechain"
    }

    pub fn repair_stale_sidechain_effect_slots(&mut self) -> Result<usize, String> {
        let mut targets = Vec::new();
        for (track, descs) in self.graph.effect_descriptors.iter().enumerate() {
            for slot_idx in BUILTIN_SLOT_COUNT..descs.len() {
                let desc = &descs[slot_idx];
                if !Self::is_sidechain_effect_name(&desc.name)
                    || Self::descriptor_has_sidechain_control(desc)
                {
                    continue;
                }
                let node_id = self
                    .state
                    .pattern
                    .effect_chains
                    .get(track)
                    .and_then(|chain| chain.get(slot_idx))
                    .map(|slot| slot.node_id.load(Ordering::Relaxed))
                    .unwrap_or(0);
                if node_id != 0 {
                    targets.push((track, slot_idx, desc.name.clone()));
                }
            }
        }

        let saved_effect_tab = self.ui.effect_tab;
        let saved_effect_tab_cursor = self.ui.effect_tab_cursor;
        let saved_effect_param_cursor = self.ui.effect_param_cursor;
        let saved_effect_scroll_offset = self.ui.effect_scroll_offset;
        let mut repaired = 0;
        for (track, slot_idx, name) in targets {
            let result = self.compile_saved_effect(&name)?;
            if lisp_host::effect_sidechain_inputs(&result.manifest).is_empty() {
                continue;
            }
            self.apply_compiled_effect_to_slot_sync(result, &name, slot_idx, track)?;
            repaired += 1;
        }
        if repaired > 0 {
            self.ui.effect_tab = saved_effect_tab;
            self.ui.effect_tab_cursor = saved_effect_tab_cursor;
            self.ui.effect_param_cursor = saved_effect_param_cursor;
            self.ui.effect_scroll_offset = saved_effect_scroll_offset;
        }
        Ok(repaired)
    }


    pub fn start_effect_compile(&mut self, name: &str, slot_idx: usize) {
        let track = match self.track_registry.id_at(self.ui.cursor_track) {
            Some(track) => track,
            None => {
                self.editor.status_message = Some(("Error: effect target track is missing".to_string(), Instant::now()));
                return;
            }
        };
        let expected_node_id = self
            .state
            .pattern
            .effect_chains
            .get(self.ui.cursor_track)
            .and_then(|chain| chain.get(slot_idx))
            .map(|slot| slot.node_id.load(Ordering::Relaxed))
            .unwrap_or(0);
        let source_path = lisp_host::effect_source_path(name);
        let source = match std::fs::read_to_string(&source_path) {
            Ok(source) => source,
            Err(e) => {
                self.editor.status_message = Some((format!("Error: {e}"), Instant::now()));
                return;
            }
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let sample_rate = self.graph.sample_rate;
        let asset_base = source_path.parent().map(|path| path.to_path_buf());
        let cache = self.editor.dylib_cache.clone();
        std::thread::spawn(move || {
            let result = cache.acquire(
                lisp_host::DGenCompileKind::Effect,
                lisp_host::DGenSourceOrigin::Custom,
                &source,
                sample_rate,
                asset_base.as_deref(),
            );
            let _ = tx.send(result);
        });
        self.editor.pending_compile = Some(PendingCompile {
            receiver: rx,
            target: CompileTarget::Effect {
                name: name.to_string(),
                slot_idx,
                track,
                expected_node_id,
            },
            tick: 0,
        });
    }

    /// Whether an effect or instrument compile is running.
    pub fn compile_pending(&self) -> bool {
        self.editor.pending_compile.is_some()
    }

    /// Poll for async compile completion. Returns a status message if something finished.
    pub fn poll_pending_compile(&mut self) -> Option<String> {
        self.reclaim_applied_effect_leases();
        let pending = self.editor.pending_compile.as_ref()?;
        match pending.receiver.try_recv() {
            Ok(Ok(compile_result)) => {
                let target = match &pending.target {
                    CompileTarget::Effect {
                        name,
                        slot_idx,
                        track,
                        expected_node_id,
                    } => CompileTarget::Effect {
                        name: name.clone(),
                        slot_idx: *slot_idx,
                        track: *track,
                        expected_node_id: *expected_node_id,
                    },
                    CompileTarget::Instrument { name } => {
                        CompileTarget::Instrument { name: name.clone() }
                    }
                };
                self.editor.pending_compile = None;
                match target {
                    CompileTarget::Effect {
                        name,
                        slot_idx,
                        track,
                        expected_node_id,
                    } => {
                        let Some(track) = self.track_registry.index_of(track) else {
                            return Some(format!("Effect load canceled: target track no longer exists"));
                        };
                        let current_node_id = self
                            .state
                            .pattern
                            .effect_chains
                            .get(track)
                            .and_then(|chain| chain.get(slot_idx))
                            .map(|slot| slot.node_id.load(Ordering::Relaxed));
                        if current_node_id != Some(expected_node_id) {
                            return Some("Effect load canceled: target slot changed while compiling".to_string());
                        }
                        match self.apply_compiled_effect_to_slot_recorded(
                            compile_result,
                            &name,
                            slot_idx,
                            track,
                        ) {
                            Ok(()) => Some(format!("Loaded effect: {name}")),
                            Err(error) => Some(format!("Effect load failed: {error}")),
                        }
                    }
                    CompileTarget::Instrument { name } => {
                        self.apply_compiled_instrument(compile_result, &name);
                        Some(format!("Loaded instrument: {name}"))
                    }
                }
            }
            Ok(Err(e)) => {
                self.editor.pending_compile = None;
                Some(format!("Compile error: {e}"))
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                self.editor.pending_compile.as_mut().unwrap().tick += 1;
                None
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.editor.pending_compile = None;
                Some("Compile thread crashed".to_string())
            }
        }
    }

    pub fn apply_compiled_effect_to_slot_sync(
        &mut self,
        result: lisp_host::CompileResult,
        name: &str,
        slot_idx: usize,
        track: usize,
    ) -> Result<(), String> {
        if track >= self.tracks.len() {
            return Err("Invalid track index".to_string());
        }
        if slot_idx >= self.graph.effect_descriptors[track].len() {
            return Err("Invalid effect slot".to_string());
        }
        let (manifest, node_ids) =
            self.install_compiled_fx_node(FxChainLocator::Track(track), slot_idx, result)?;
        self.apply_effect_to_slot(track, slot_idx, node_ids, name, &manifest);
        self.ui.effect_tab = EffectTab::Slot(slot_idx);
        self.ui.effect_param_cursor = 0;
        self.ui.effect_scroll_offset = 0;
        self.ui.focused_region = Region::Params;
        self.ui.params_column = 1;
        Ok(())
    }

    pub fn apply_compiled_effect(
        &mut self,
        result: lisp_host::CompileResult,
        name: &str,
        slot_idx: usize,
        track: usize,
    ) {
        match self.apply_compiled_effect_to_slot_sync(result, name, slot_idx, track) {
            Ok(()) => {
                self.editor.status_message = Some((format!("Loaded '{}'", name), Instant::now()));
            }
            Err(error) => {
                self.editor.status_message = Some((format!("Error: {error}"), Instant::now()));
            }
        }
    }

    pub fn load_saved_effect_to_slot_sync(
        &mut self,
        track: usize,
        slot_idx: usize,
        name: &str,
    ) -> Result<(), String> {
        let source = self.retained_effect_source_for_name(name)?;
        let result = self.compile_saved_effect(name)?;
        self.apply_compiled_effect_to_slot_sync(result, name, slot_idx, track)?;
        self.retain_effect_source(FxChainLocator::Track(track), slot_idx, source)?;
        Ok(())
    }

    pub fn next_free_bus_effect_slot(&self, bus_idx: usize) -> Option<usize> {
        self.buses.get(bus_idx).and_then(|bus| {
            bus.effect_descriptors
                .iter()
                .position(|desc| desc.params.is_empty())
        })
    }

    pub fn add_bus_effect_sync(&mut self, bus_idx: usize, name: &str) -> Result<usize, String> {
        let slot_idx = self
            .next_free_bus_effect_slot(bus_idx)
            .ok_or_else(|| "No free bus effect slots available".to_string())?;
        self.load_bus_effect_to_slot_sync(bus_idx, slot_idx, name)?;
        self.initialize_other_bus_pattern_effect_slot(bus_idx, slot_idx);
        Ok(slot_idx)
    }

    pub fn add_builtin_bus_effect_sync(
        &mut self,
        bus_idx: usize,
        name: &str,
    ) -> Result<usize, String> {
        let slot_idx = self
            .next_free_bus_effect_slot(bus_idx)
            .ok_or_else(|| "No free bus effect slots available".to_string())?;
        self.load_builtin_bus_effect_to_slot_sync(bus_idx, slot_idx, name)?;
        self.initialize_other_bus_pattern_effect_slot(bus_idx, slot_idx);
        Ok(slot_idx)
    }

    fn bus_effect_entries(&self, bus_idx: usize) -> Result<Vec<BusEffectEntry>, String> {
        let bus = self
            .buses
            .get(bus_idx)
            .ok_or_else(|| format!("Bus {} not found", bus_idx + 1))?;
        Ok((0..MAX_CUSTOM_FX)
            .filter_map(|slot_idx| {
                let slot = bus.effect_slots.get(slot_idx)?;
                if slot.node_id == 0 {
                    return None;
                }
                Some(BusEffectEntry {
                    desc: bus.effect_descriptors[slot_idx].clone(),
                    snapshot: slot.clone(),
                    custom_name: bus.custom_effect_names.get(slot_idx).cloned().flatten(),
                })
            })
            .collect())
    }

    fn active_bus_effect_slots(&self, bus_idx: usize) -> Result<Vec<usize>, String> {
        let bus = self
            .buses
            .get(bus_idx)
            .ok_or_else(|| format!("Bus {} not found", bus_idx + 1))?;
        Ok(bus
            .effect_slots
            .iter()
            .enumerate()
            .take(MAX_CUSTOM_FX)
            .filter_map(|(slot_idx, slot)| (slot.node_id != 0).then_some(slot_idx))
            .collect())
    }

    fn write_bus_effect_entries(
        &mut self,
        bus_idx: usize,
        entries: &[BusEffectEntry],
    ) -> Result<(), String> {
        let bus = self
            .buses
            .get_mut(bus_idx)
            .ok_or_else(|| format!("Bus {} not found", bus_idx + 1))?;
        for slot_idx in 0..MAX_CUSTOM_FX {
            if slot_idx >= bus.effect_descriptors.len() || slot_idx >= bus.effect_slots.len() {
                break;
            }
            if let Some(entry) = entries.get(slot_idx) {
                bus.effect_descriptors[slot_idx] = entry.desc.clone();
                bus.effect_slots[slot_idx] = entry.snapshot.clone();
                if slot_idx < bus.custom_effect_names.len() {
                    bus.custom_effect_names[slot_idx] = entry.custom_name.clone();
                }
            } else {
                bus.effect_descriptors[slot_idx] = EffectDescriptor::empty_custom_slot();
                bus.effect_slots[slot_idx] = EffectSlotSnapshot::new_empty();
                if slot_idx < bus.custom_effect_names.len() {
                    bus.custom_effect_names[slot_idx] = None;
                }
            }
        }
        Ok(())
    }

    fn prepare_bus_effect_insert_slot(
        &mut self,
        bus_idx: usize,
        target_slot: usize,
    ) -> Result<usize, String> {
        let snapshot_before_remap = self.capture_bus_pattern_snapshot();
        let mut entries = self.bus_effect_entries(bus_idx)?;
        let mut new_to_old = self
            .active_bus_effect_slots(bus_idx)?
            .into_iter()
            .map(Some)
            .collect::<Vec<_>>();
        if entries.len() >= MAX_CUSTOM_FX {
            return Err("No free bus effect slots available".to_string());
        }
        let bus = self
            .buses
            .get(bus_idx)
            .ok_or_else(|| format!("Bus {} not found", bus_idx + 1))?;
        let insert_offset = bus
            .effect_slots
            .iter()
            .enumerate()
            .take(target_slot.min(MAX_CUSTOM_FX))
            .filter(|(_, slot)| slot.node_id != 0)
            .count()
            .min(entries.len());
        entries.insert(
            insert_offset,
            BusEffectEntry {
                desc: EffectDescriptor::empty_custom_slot(),
                snapshot: EffectSlotSnapshot::new_empty(),
                custom_name: None,
            },
        );
        new_to_old.insert(insert_offset, None);
        new_to_old.resize(MAX_CUSTOM_FX, None);
        new_to_old.truncate(MAX_CUSTOM_FX);
        let locator = self.bus_fx_locator(bus_idx)?;
        let old_host = self.fx_chain_host(locator)?;
        self.write_bus_effect_entries(bus_idx, &entries)?;
        let new_host = self.fx_chain_host(locator)?;
        {
            let _batch = FxGraphEditBatch::new(self.graph.lg.0);
            rewire_fx_chain(self.graph.lg.0, &old_host, &new_host);
        }
        self.insert_empty_bus_effect_lease_slot(bus_idx, insert_offset)?;
        self.remap_other_bus_pattern_effect_slots(bus_idx, &new_to_old, &snapshot_before_remap);
        Ok(insert_offset)
    }

    pub fn insert_builtin_bus_effect_before_slot_sync(
        &mut self,
        bus_idx: usize,
        target_slot: usize,
        name: &str,
    ) -> Result<usize, String> {
        EffectDescriptor::builtin_insert(name)
            .ok_or_else(|| format!("Unknown built-in effect '{name}'"))?;
        let slot_idx = self.prepare_bus_effect_insert_slot(bus_idx, target_slot)?;
        self.load_builtin_bus_effect_to_slot_sync(bus_idx, slot_idx, name)?;
        self.initialize_other_bus_pattern_effect_slot(bus_idx, slot_idx);
        Ok(slot_idx)
    }

    pub fn insert_bus_effect_before_slot_sync(
        &mut self,
        bus_idx: usize,
        target_slot: usize,
        name: &str,
    ) -> Result<usize, String> {
        let result = self.compile_saved_effect(name)?;
        let slot_idx = self.prepare_bus_effect_insert_slot(bus_idx, target_slot)?;
        self.apply_compiled_bus_effect_to_slot_sync(bus_idx, slot_idx, name, result)?;
        self.initialize_other_bus_pattern_effect_slot(bus_idx, slot_idx);
        Ok(slot_idx)
    }

    pub fn move_bus_effect_slot_sync(
        &mut self,
        bus_idx: usize,
        source_slot: usize,
        target_slot: Option<usize>,
    ) -> Result<usize, String> {
        let snapshot_before_remap = self.capture_bus_pattern_snapshot();
        let mut entries = self.bus_effect_entries(bus_idx)?;
        let active_slots = self.active_bus_effect_slots(bus_idx)?;
        let source_offset = self
            .buses
            .get(bus_idx)
            .ok_or_else(|| format!("Bus {} not found", bus_idx + 1))?
            .effect_slots
            .iter()
            .enumerate()
            .take(source_slot.min(MAX_CUSTOM_FX))
            .filter(|(_, slot)| slot.node_id != 0)
            .count();
        if source_offset >= entries.len() {
            return Err("Invalid source bus effect slot".to_string());
        }
        let entry = entries.remove(source_offset);
        let mut target_offset = match target_slot {
            Some(slot) => self
                .buses
                .get(bus_idx)
                .ok_or_else(|| format!("Bus {} not found", bus_idx + 1))?
                .effect_slots
                .iter()
                .enumerate()
                .take(slot.min(MAX_CUSTOM_FX))
                .filter(|(_, slot)| slot.node_id != 0)
                .count(),
            None => entries.len(),
        };
        if source_offset < target_offset {
            target_offset = target_offset.saturating_sub(1);
        }
        target_offset = target_offset.min(entries.len());
        if target_offset == source_offset {
            entries.insert(source_offset, entry);
            return Ok(source_slot);
        }
        let mut new_to_old = active_slots.into_iter().map(Some).collect::<Vec<_>>();
        let source_physical_slot = new_to_old.remove(source_offset);
        new_to_old.insert(target_offset, source_physical_slot);
        new_to_old.resize(MAX_CUSTOM_FX, None);
        new_to_old.truncate(MAX_CUSTOM_FX);
        let locator = self.bus_fx_locator(bus_idx)?;
        let old_host = self.fx_chain_host(locator)?;
        entries.insert(target_offset, entry);
        self.write_bus_effect_entries(bus_idx, &entries)?;
        let new_host = self.fx_chain_host(locator)?;
        {
            let _batch = FxGraphEditBatch::new(self.graph.lg.0);
            rewire_fx_chain(self.graph.lg.0, &old_host, &new_host);
        }
        self.move_bus_effect_lease_slot(bus_idx, source_offset, target_offset)?;
        self.remap_other_bus_pattern_effect_slots(bus_idx, &new_to_old, &snapshot_before_remap);
        self.push_all_delay_bpm();
        Ok(target_offset)
    }

    /// Bus counterpart of `load_dgen_builtin_to_slot_sync`.
    pub(super) fn load_dgen_builtin_bus_to_slot_sync(
        &mut self,
        bus_idx: usize,
        slot_idx: usize,
        name: &str,
    ) -> Result<(), String> {
        let builtin = crate::effects::dgen_builtin::find(name)
            .ok_or_else(|| format!("Unknown dgenlisp builtin '{name}'"))?;
        let result = self.editor.dylib_cache.acquire(
            lisp_host::DGenCompileKind::Effect,
            builtin.origin,
            builtin.source,
            self.graph.sample_rate,
            None,
        )?;
        let ir_slots = crate::effects::conv_reverb::StereoIrSlots::from_manifest(&result.manifest);
        let table_slot = crate::effects::filter_table::TableSlot::from_manifest(&result.manifest);
        self.apply_compiled_bus_effect_to_slot_sync(bus_idx, slot_idx, name, result)?;
        let node_id = self
            .buses
            .get(bus_idx)
            .and_then(|bus| bus.effect_slots.get(slot_idx))
            .map(|slot| slot.node_id as i32)
            .unwrap_or(0);
        self.initialize_dgen_builtin_node(name, node_id, ir_slots, table_slot)
    }

    pub fn load_builtin_bus_effect_to_slot_sync(
        &mut self,
        bus_idx: usize,
        slot_idx: usize,
        name: &str,
    ) -> Result<(), String> {
        if crate::effects::dgen_builtin::contains(name) {
            return self.load_dgen_builtin_bus_to_slot_sync(bus_idx, slot_idx, name);
        }
        let mut desc = EffectDescriptor::builtin_insert(name)
            .ok_or_else(|| format!("Unknown built-in effect '{name}'"))?;
        patch_sidechain_labels(&mut desc, &self.bus_effect_sidechain_labels());
        let locator = self.bus_fx_locator(bus_idx)?;
        let (node_id, modulator_node_id) =
            self.install_builtin_fx_node(locator, slot_idx, &desc)?;
        let bus = self
            .buses
            .get_mut(bus_idx)
            .ok_or_else(|| format!("Bus {} not found", bus_idx + 1))?;
        bus.effect_descriptors[slot_idx] = desc.clone();
        bus.effect_slots[slot_idx] = crate::effects::EffectSlotSnapshot::new_default_with_modulator(
            &desc,
            node_id as u32,
            modulator_node_id.unwrap_or(0) as u32,
        );
        if slot_idx < bus.custom_effect_names.len() {
            bus.custom_effect_names[slot_idx] =
                EffectDescriptor::builtin_insert_project_name(&desc.name);
        }
        self.push_bus_effect_slot_defaults(bus_idx, slot_idx);
        self.push_all_delay_bpm();
        self.ui.effect_param_cursor = 0;
        self.ui.effect_scroll_offset = 0;
        Ok(())
    }

    pub fn load_bus_effect_to_slot_sync(
        &mut self,
        bus_idx: usize,
        slot_idx: usize,
        name: &str,
    ) -> Result<(), String> {
        if bus_idx >= lisp_host::MAX_BUS_FX_CHAINS {
            return Err(format!(
                "Bus {} is outside the current bus FX registry limit",
                bus_idx + 1
            ));
        }
        let result = self.compile_saved_effect(name)?;
        self.apply_compiled_bus_effect_to_slot_sync(bus_idx, slot_idx, name, result)
    }

    pub fn apply_compiled_bus_effect_to_slot_sync(
        &mut self,
        bus_idx: usize,
        slot_idx: usize,
        name: &str,
        result: lisp_host::CompileResult,
    ) -> Result<(), String> {
        if bus_idx >= lisp_host::MAX_BUS_FX_CHAINS {
            return Err(format!(
                "Bus {} is outside the current bus FX registry limit",
                bus_idx + 1
            ));
        }
        let locator = self.bus_fx_locator(bus_idx)?;
        let (manifest, node_ids) = self.install_compiled_fx_node(locator, slot_idx, result)?;
        let desc = self.build_bus_effect_descriptor(name, &manifest);
        let bus = self
            .buses
            .get_mut(bus_idx)
            .ok_or_else(|| format!("Bus {} not found", bus_idx + 1))?;
        bus.effect_descriptors[slot_idx] = desc;
        let slot = &mut bus.effect_slots[slot_idx];
        *slot = crate::effects::EffectSlotSnapshot::new_default_with_modulator(
            &bus.effect_descriptors[slot_idx],
            node_ids.effect_node_id as u32,
            node_ids.modulator_node_id.unwrap_or(0) as u32,
        );
        if slot_idx < bus.custom_effect_names.len() {
            bus.custom_effect_names[slot_idx] = Some(name.to_string());
        }
        self.push_bus_effect_slot_defaults(bus_idx, slot_idx);
        self.push_all_delay_bpm();
        Ok(())
    }

    pub fn delete_bus_effect_slot(
        &mut self,
        bus_idx: usize,
        slot_idx: usize,
    ) -> Result<(), String> {
        let snapshot_before_remap = self.capture_bus_pattern_snapshot();
        let active_slots = self.active_bus_effect_slots(bus_idx)?;
        let source_offset = active_slots.iter().position(|slot| *slot == slot_idx)
            .ok_or_else(|| format!("Bus effect slot {} is empty", slot_idx + 1))?;
        let mut entries = self.bus_effect_entries(bus_idx)?;
        entries.remove(source_offset);
        let mut new_to_old = active_slots.into_iter().map(Some).collect::<Vec<_>>();
        new_to_old.remove(source_offset);
        new_to_old.resize(MAX_CUSTOM_FX, None);
        let locator = self.bus_fx_locator(bus_idx)?;
        self.remove_fx_slot_node(locator, slot_idx, FxLeaseSlotRemoval::Shift)?;
        self.write_bus_effect_entries(bus_idx, &entries)?;
        self.remap_other_bus_pattern_effect_slots(
            bus_idx,
            &new_to_old,
            &snapshot_before_remap,
        );
        Ok(())
    }

    pub fn set_bus_effect_param(
        &mut self,
        bus_idx: usize,
        slot_idx: usize,
        param_idx: usize,
        value: f32,
    ) -> Result<(), String> {
        let (node_id, modulator_node_id, node_param_idx, node_param_span, stored_value) = {
            let bus = self
                .buses
                .get_mut(bus_idx)
                .ok_or_else(|| format!("Bus {} not found", bus_idx + 1))?;
            let desc = bus
                .effect_descriptors
                .get(slot_idx)
                .ok_or_else(|| format!("Bus effect slot {} out of range", slot_idx + 1))?;
            let param = desc
                .params
                .get(param_idx)
                .ok_or_else(|| format!("Bus effect param {} out of range", param_idx + 1))?;
            if crate::instruments::voice_modulator::is_envelope_source_param_value(param.node_param_idx, value) {
                return Err(
                    "Group/bus effect modulation does not support envelope sources".to_string(),
                );
            }
            let slot = bus
                .effect_slots
                .get_mut(slot_idx)
                .ok_or_else(|| format!("Bus effect slot {} out of range", slot_idx + 1))?;
            let stored_value = value.clamp(param.min, param.max);
            let Some(default) = slot.defaults.get_mut(param_idx) else {
                // The slot lags its descriptor (a saved layout that was never
                // synced): refuse loudly rather than push a value the state
                // will not remember.
                return Err(format!(
                    "Bus effect param {} is not stored in slot {} ({} of {} params)",
                    param_idx + 1,
                    slot_idx + 1,
                    slot.defaults.len(),
                    desc.params.len()
                ));
            };
            *default = stored_value;
            (
                slot.node_id,
                slot.modulator_node_id,
                param.node_param_idx,
                param.node_param_span.max(1),
                stored_value,
            )
        };
        push_fx_param(
            self.graph.lg.0,
            node_id,
            modulator_node_id,
            node_param_idx,
            node_param_span,
            self.effective_bus_slot_param_value(bus_idx, slot_idx, param_idx).unwrap_or(stored_value),
        );
        self.sync_bus_effect_mod_active_defaults(bus_idx, slot_idx);
        Ok(())
    }

    pub fn set_bus_effect_plock(
        &mut self,
        bus_idx: usize,
        slot_idx: usize,
        step: usize,
        param_idx: usize,
        value: f32,
    ) -> Result<(), String> {
        let bus = self
            .buses
            .get_mut(bus_idx)
            .ok_or_else(|| format!("Bus {} not found", bus_idx + 1))?;
        let desc = bus
            .effect_descriptors
            .get(slot_idx)
            .ok_or_else(|| format!("Bus effect slot {} out of range", slot_idx + 1))?;
        let param = desc
            .params
            .get(param_idx)
            .ok_or_else(|| format!("Bus effect param {} out of range", param_idx + 1))?;
        if crate::instruments::voice_modulator::is_envelope_source_param_value(param.node_param_idx, value) {
            return Err(
                "Group/bus effect modulation does not support envelope sources".to_string(),
            );
        }
        let slot = bus
            .effect_slots
            .get_mut(slot_idx)
            .ok_or_else(|| format!("Bus effect slot {} out of range", slot_idx + 1))?;
        slot.set_plock(step, param_idx, value.clamp(param.min, param.max));
        self.sync_bus_effect_mod_active_plocks(bus_idx, step, slot_idx);
        Ok(())
    }

    fn sync_bus_effect_mod_active_defaults(&mut self, bus_idx: usize, slot_idx: usize) {
        let Some(updates) = self.buses.get(bus_idx).and_then(|bus| {
            let desc = bus.effect_descriptors.get(slot_idx)?;
            let slot = bus.effect_slots.get(slot_idx)?;
            let mut active_indices = desc
                .instrument_modulation_targets
                .iter()
                .filter_map(|target| target.active_param_idx)
                .collect::<Vec<_>>();
            active_indices.sort_unstable();
            active_indices.dedup();
            Some(
                active_indices
                    .into_iter()
                    .filter_map(|active_param_idx| {
                        let param = desc.params.get(active_param_idx)?;
                        let active = desc
                            .instrument_modulation_targets
                            .iter()
                            .filter(|target| target.active_param_idx == Some(active_param_idx))
                            .any(|target| {
                                slot.defaults
                                    .get(target.depth_param_idx)
                                    .copied()
                                    .unwrap_or(0.0)
                                    .abs()
                                    > f32::EPSILON
                            });
                        Some((
                            active_param_idx,
                            param.node_param_idx,
                            param.node_param_span.max(1),
                            active,
                        ))
                    })
                    .collect::<Vec<_>>(),
            )
        }) else {
            return;
        };
        let Some((node_id, modulator_node_id)) = self.buses.get_mut(bus_idx).and_then(|bus| {
            let slot = bus.effect_slots.get_mut(slot_idx)?;
            for (active_param_idx, _, _, active) in &updates {
                if *active_param_idx < slot.defaults.len() {
                    slot.defaults[*active_param_idx] = if *active { 1.0 } else { 0.0 };
                }
            }
            Some((slot.node_id, slot.modulator_node_id))
        }) else {
            return;
        };
        for (_, node_param_idx, node_param_span, active) in updates {
            push_fx_param(
                self.graph.lg.0,
                node_id,
                modulator_node_id,
                node_param_idx,
                node_param_span,
                if active { 1.0 } else { 0.0 },
            );
        }
    }

    fn sync_bus_effect_mod_active_plocks(&mut self, bus_idx: usize, step: usize, slot_idx: usize) {
        let Some(updates) = self.buses.get(bus_idx).and_then(|bus| {
            let desc = bus.effect_descriptors.get(slot_idx)?;
            let slot = bus.effect_slots.get(slot_idx)?;
            let mut active_indices = desc
                .instrument_modulation_targets
                .iter()
                .filter_map(|target| target.active_param_idx)
                .collect::<Vec<_>>();
            active_indices.sort_unstable();
            active_indices.dedup();
            Some(
                active_indices
                    .into_iter()
                    .map(|active_param_idx| {
                        let active = desc
                            .instrument_modulation_targets
                            .iter()
                            .filter(|target| target.active_param_idx == Some(active_param_idx))
                            .any(|target| {
                                slot.plocks
                                    .get(step)
                                    .and_then(|step_plocks| step_plocks.get(target.depth_param_idx))
                                    .copied()
                                    .flatten()
                                    .unwrap_or_else(|| {
                                        slot.defaults
                                            .get(target.depth_param_idx)
                                            .copied()
                                            .unwrap_or(0.0)
                                    })
                                    .abs()
                                    > f32::EPSILON
                            });
                        (active_param_idx, active)
                    })
                    .collect::<Vec<_>>(),
            )
        }) else {
            return;
        };
        let Some(slot) = self
            .buses
            .get_mut(bus_idx)
            .and_then(|bus| bus.effect_slots.get_mut(slot_idx))
        else {
            return;
        };
        for (active_param_idx, active) in updates {
            slot.set_plock(step, active_param_idx, if active { 1.0 } else { 0.0 });
        }
    }

    fn resolve_bus_effect_slot_wiring(
        &self,
        bus_idx: usize,
        slot_idx: usize,
    ) -> Result<(usize, i32, usize, i32, usize, Option<i32>), String> {
        let bus = self
            .buses
            .get(bus_idx)
            .ok_or_else(|| format!("Bus {} not found", bus_idx + 1))?;
        if slot_idx >= bus.effect_descriptors.len() || slot_idx >= bus.effect_slots.len() {
            return Err(format!("Bus effect slot {} out of range", slot_idx + 1));
        }

        // Resolve by BusId rather than vector position: bus ordering is project
        // state, while graph nodes may survive project reconstruction.
        self.resolve_fx_slot(FxChainLocator::Bus(bus.id), slot_idx)
    }

    pub fn bus_effect_param_option_index(
        &self,
        bus_idx: usize,
        slot_idx: usize,
        param_idx: usize,
        label: &str,
    ) -> Option<usize> {
        self.buses
            .get(bus_idx)?
            .effect_descriptors
            .get(slot_idx)?
            .params
            .get(param_idx)
            .and_then(|p| match &p.kind {
                ParamKind::Enum { labels } => {
                    if crate::instruments::voice_modulator::is_source_param(p.node_param_idx) && label == "env" {
                        None
                    } else {
                        labels.iter().position(|item| item == label)
                    }
                }
                _ => None,
            })
    }

    pub fn push_bus_effect_slot_defaults(&self, bus_idx: usize, slot_idx: usize) {
        let Some(bus) = self.buses.get(bus_idx) else {
            return;
        };
        let Some(slot) = bus.effect_slots.get(slot_idx) else {
            return;
        };
        let Some(desc) = bus.effect_descriptors.get(slot_idx) else {
            return;
        };
        if slot.node_id == 0 {
            return;
        }
        for (param_idx, param) in desc.params.iter().enumerate() {
            if param.node_param_idx == u32::MAX || param_idx >= slot.defaults.len() {
                if matches!(param.host_control, Some(HostControl::FxSidechain { .. }))
                    && param_idx < slot.defaults.len()
                {
                    self.apply_bus_effect_sidechain_selection(
                        bus_idx,
                        slot_idx,
                        param_idx,
                        slot.defaults[param_idx].round().max(0.0) as usize,
                    );
                }
                continue;
            }
            if crate::instruments::voice_modulator::is_envelope_source_param_value(
                param.node_param_idx,
                slot.defaults[param_idx],
            ) {
                continue;
            }
            push_fx_param(
                self.graph.lg.0,
                slot.node_id,
                slot.modulator_node_id,
                param.node_param_idx,
                param.node_param_span,
                // Automation or a macro keeps what it drives.
                self.effective_bus_slot_param_value(bus_idx, slot_idx, param_idx)
                    .unwrap_or(slot.defaults[param_idx]),
            );
        }
    }

    pub(super) fn rack_slot_fx_locator(track: usize, rack_slot: usize) -> FxChainLocator {
        FxChainLocator::RackSlot {
            track,
            slot: rack_slot,
        }
    }

    pub fn rack_slot_effect_snapshot(
        &self,
        track: usize,
        rack_slot: usize,
    ) -> Result<crate::sequencer::RackSlotSnapshot, String> {
        // `enabled` is the playing scene's (docs/rig-spec.md §3.2), so a
        // default push on load, recompile or undo replay keeps a parked
        // slot's FX bypassed and a playing slot's running.
        self.state
            .resolved_live_rack_slot(track, rack_slot)
            .ok_or_else(|| format!("Track {} rack slot {} not found", track + 1, rack_slot + 1))
    }

    fn write_rack_slot_effect(
        &mut self,
        track: usize,
        rack_slot: usize,
        effect_slot: usize,
        descriptor: EffectDescriptor,
        snapshot: EffectSlotSnapshot,
        custom_name: Option<String>,
    ) -> Result<(), String> {
        if effect_slot >= MAX_CUSTOM_FX {
            return Err(format!(
                "Rack-slot effect slot {} is out of range",
                effect_slot + 1
            ));
        }
        let updated =
            self.state
                .update_rack_slot_in_all_pattern_snapshots(track, rack_slot, |slot| {
                    slot.normalize_effect_chain();
                    slot.effect_descriptors[effect_slot] = descriptor.clone();
                    slot.effect_slots[effect_slot] = snapshot.clone();
                    slot.custom_effect_names[effect_slot] = custom_name.clone();
                });
        if !updated {
            return Err("Failed to update rack-slot FX state".to_string());
        }
        self.graph_controller()
            .refresh_rack_signature_from_live_state(track);
        Ok(())
    }

    pub fn next_free_rack_slot_effect_slot(&self, track: usize, rack_slot: usize) -> Option<usize> {
        self.rack_slot_effect_snapshot(track, rack_slot)
            .ok()?
            .effect_slots
            .iter()
            .position(|slot| slot.node_id == 0)
    }

    pub fn add_builtin_rack_slot_effect_sync(
        &mut self,
        track: usize,
        rack_slot: usize,
        name: &str,
    ) -> Result<usize, String> {
        let effect_slot = self
            .next_free_rack_slot_effect_slot(track, rack_slot)
            .ok_or_else(|| "No free rack-slot effect slots available".to_string())?;
        self.load_builtin_rack_slot_effect_to_slot_sync(track, rack_slot, effect_slot, name)?;
        Ok(effect_slot)
    }

    pub fn add_rack_slot_effect_sync(
        &mut self,
        track: usize,
        rack_slot: usize,
        name: &str,
    ) -> Result<usize, String> {
        let effect_slot = self
            .next_free_rack_slot_effect_slot(track, rack_slot)
            .ok_or_else(|| "No free rack-slot effect slots available".to_string())?;
        self.load_rack_slot_effect_to_slot_sync(track, rack_slot, effect_slot, name)?;
        Ok(effect_slot)
    }

    fn prepare_rack_slot_effect_insert_slot(
        &mut self,
        track: usize,
        rack_slot: usize,
        target_slot: usize,
    ) -> Result<usize, String> {
        if target_slot >= MAX_CUSTOM_FX {
            return Err("Rack-slot FX insert target is out of range".to_string());
        }
        let locator = Self::rack_slot_fx_locator(track, rack_slot);
        let old_host = self.fx_chain_host(locator)?;
        if old_host.slots[target_slot].node_id == 0 {
            return Err("Rack-slot FX insert target is empty".to_string());
        }
        if old_host.slots.iter().all(|slot| slot.node_id != 0) {
            return Err("No free rack-slot effect slots available".to_string());
        }
        let updated =
            self.state
                .update_rack_slot_in_all_pattern_snapshots(track, rack_slot, |slot| {
                    slot.normalize_effect_chain();
                    slot.effect_slots
                        .insert(target_slot, EffectSlotSnapshot::new_empty());
                    slot.effect_slots.truncate(MAX_CUSTOM_FX);
                    slot.effect_descriptors
                        .insert(target_slot, EffectDescriptor::empty_custom_slot());
                    slot.effect_descriptors.truncate(MAX_CUSTOM_FX);
                    slot.custom_effect_names.insert(target_slot, None);
                    slot.custom_effect_names.truncate(MAX_CUSTOM_FX);
                });
        if !updated {
            return Err("Failed to update rack-slot FX state".to_string());
        }
        self.graph_controller()
            .refresh_rack_signature_from_live_state(track);
        self.state
            .update_rack_macros_for_all_pattern_snapshots(track, |macros| {
                for mapping in macros
                    .iter_mut()
                    .flat_map(|rack_macro| &mut rack_macro.mappings)
                {
                    if let crate::sequencer::RackMacroTarget::SlotEffectParam {
                        slot,
                        effect_slot,
                        ..
                    } = &mut mapping.target
                    {
                        if *slot == rack_slot && *effect_slot >= target_slot {
                            *effect_slot += 1;
                        }
                    }
                }
            });
        let new_host = self.fx_chain_host(locator)?;
        {
            let _batch = FxGraphEditBatch::new(self.graph.lg.0);
            rewire_fx_chain(self.graph.lg.0, &old_host, &new_host);
        }
        self.editor
            .effect_chain_leases
            .insert_empty_slot(locator, target_slot)?;
        Ok(target_slot)
    }

    pub fn insert_builtin_rack_slot_effect_before_slot_sync(
        &mut self,
        track: usize,
        rack_slot: usize,
        target_slot: usize,
        name: &str,
    ) -> Result<usize, String> {
        if !crate::effects::is_builtin_effect(name) {
            return Err(format!("Unknown built-in effect '{name}'"));
        }
        let effect_slot =
            self.prepare_rack_slot_effect_insert_slot(track, rack_slot, target_slot)?;
        self.load_builtin_rack_slot_effect_to_slot_sync(track, rack_slot, effect_slot, name)?;
        Ok(effect_slot)
    }

    pub fn insert_rack_slot_effect_before_slot_sync(
        &mut self,
        track: usize,
        rack_slot: usize,
        target_slot: usize,
        name: &str,
    ) -> Result<usize, String> {
        let result = self.compile_saved_effect(name)?;
        let effect_slot =
            self.prepare_rack_slot_effect_insert_slot(track, rack_slot, target_slot)?;
        self.apply_compiled_rack_slot_effect_to_slot_sync(
            track,
            rack_slot,
            effect_slot,
            name,
            result,
        )?;
        Ok(effect_slot)
    }

    /// Rebuild an effect in a rack slot's chain from its retained source (a
    /// native or DGen builtin by name, anything else compiled from its
    /// code) and keep that source with the slot.
    pub(crate) fn load_retained_rack_slot_effect_sync(
        &mut self,
        track: usize,
        rack_slot: usize,
        effect_slot: usize,
        source: RetainedEffectSource,
    ) -> Result<(), String> {
        match &source {
            RetainedEffectSource::Compiled {
                name,
                source: code,
                asset_base,
                origin,
            } if crate::effects::dgen_builtin::find(name).is_none() => {
                let result = self.editor.dylib_cache.acquire(
                    lisp_host::DGenCompileKind::Effect,
                    *origin,
                    code,
                    self.graph.sample_rate,
                    asset_base.as_deref(),
                )?;
                self.apply_compiled_rack_slot_effect_to_slot_sync(
                    track,
                    rack_slot,
                    effect_slot,
                    name,
                    result,
                )?;
            }
            RetainedEffectSource::NativeBuiltin { name }
            | RetainedEffectSource::Compiled { name, .. } => {
                self.load_builtin_rack_slot_effect_to_slot_sync(
                    track,
                    rack_slot,
                    effect_slot,
                    name,
                )?;
            }
        }
        self.retain_effect_source(
            Self::rack_slot_fx_locator(track, rack_slot),
            effect_slot,
            source,
        )
    }

    pub fn load_builtin_rack_slot_effect_to_slot_sync(
        &mut self,
        track: usize,
        rack_slot: usize,
        effect_slot: usize,
        name: &str,
    ) -> Result<(), String> {
        if let Some(builtin) = crate::effects::dgen_builtin::find(name) {
            let result = self.editor.dylib_cache.acquire(
                lisp_host::DGenCompileKind::Effect,
                builtin.origin,
                builtin.source,
                self.graph.sample_rate,
                None,
            )?;
            let ir_slots =
                crate::effects::conv_reverb::StereoIrSlots::from_manifest(&result.manifest);
            let table_slot =
                crate::effects::filter_table::TableSlot::from_manifest(&result.manifest);
            self.apply_compiled_rack_slot_effect_to_slot_sync(
                track,
                rack_slot,
                effect_slot,
                name,
                result,
            )?;
            let node_id = self
                .rack_slot_effect_snapshot(track, rack_slot)?
                .effect_slots[effect_slot]
                .node_id as i32;
            return self.initialize_dgen_builtin_node(name, node_id, ir_slots, table_slot);
        }
        let mut descriptor = EffectDescriptor::builtin_insert(name)
            .ok_or_else(|| format!("Unknown built-in effect '{name}'"))?;
        patch_sidechain_labels(&mut descriptor, &self.effect_sidechain_labels(track));
        let locator = Self::rack_slot_fx_locator(track, rack_slot);
        let (node_id, modulator_node_id) =
            self.install_builtin_fx_node(locator, effect_slot, &descriptor)?;
        let snapshot = EffectSlotSnapshot::new_default_with_modulator(
            &descriptor,
            node_id as u32,
            modulator_node_id.unwrap_or(0) as u32,
        );
        let project_name = EffectDescriptor::builtin_insert_project_name(&descriptor.name);
        self.write_rack_slot_effect(
            track,
            rack_slot,
            effect_slot,
            descriptor,
            snapshot,
            project_name,
        )?;
        self.push_rack_slot_effect_defaults(track, rack_slot, effect_slot);
        self.push_all_delay_bpm();
        Ok(())
    }

    pub fn load_rack_slot_effect_to_slot_sync(
        &mut self,
        track: usize,
        rack_slot: usize,
        effect_slot: usize,
        name: &str,
    ) -> Result<(), String> {
        let result = self.compile_saved_effect(name)?;
        self.apply_compiled_rack_slot_effect_to_slot_sync(
            track,
            rack_slot,
            effect_slot,
            name,
            result,
        )
    }

    pub(super) fn apply_compiled_rack_slot_effect_to_slot_sync(
        &mut self,
        track: usize,
        rack_slot: usize,
        effect_slot: usize,
        name: &str,
        result: lisp_host::CompileResult,
    ) -> Result<(), String> {
        let locator = Self::rack_slot_fx_locator(track, rack_slot);
        let (manifest, node_ids) = self.install_compiled_fx_node(locator, effect_slot, result)?;
        let mut descriptor = EffectDescriptor::from_lisp_manifest_with_asset_base(
            name,
            &manifest.params,
            manifest.asset_base.as_deref(),
            manifest.n_inputs,
            manifest.audio_output_count(),
            manifest.effect_latency_samples,
        );
        descriptor.tensor_params = crate::effects::tensor_param_descriptors_from_manifest(
            &manifest.tensors,
            &manifest.tensor_init_data,
        );
        lisp_host::append_effect_host_modulation_controls(&mut descriptor, &manifest);
        let snapshot = EffectSlotSnapshot::new_default_with_modulator(
            &descriptor,
            node_ids.effect_node_id as u32,
            node_ids.modulator_node_id.unwrap_or(0) as u32,
        );
        // DGenLisp-hosted builtins (Filter Table, Convolution Reverb) compile
        // through here too. Rack-slot names are saved verbatim, so store the
        // qualified `builtin:` form or the slot reloads as a missing custom
        // effect (eseq-zck). Saved custom effects keep their bare name.
        let stored_name =
            crate::effects::builtin_effect_project_name(name).unwrap_or_else(|| name.to_string());
        self.write_rack_slot_effect(
            track,
            rack_slot,
            effect_slot,
            descriptor,
            snapshot,
            Some(stored_name),
        )?;
        self.push_rack_slot_effect_defaults(track, rack_slot, effect_slot);
        self.push_all_delay_bpm();
        Ok(())
    }

    pub fn delete_rack_slot_effect_slot(
        &mut self,
        track: usize,
        rack_slot: usize,
        effect_slot: usize,
    ) -> Result<(), String> {
        let locator = Self::rack_slot_fx_locator(track, rack_slot);
        self.remove_fx_slot_node(locator, effect_slot, FxLeaseSlotRemoval::Shift)?;
        let updated =
            self.state
                .update_rack_slot_in_all_pattern_snapshots(track, rack_slot, |slot| {
                    slot.normalize_effect_chain();
                    slot.effect_slots.remove(effect_slot);
                    slot.effect_slots.push(EffectSlotSnapshot::new_empty());
                    slot.effect_descriptors.remove(effect_slot);
                    slot.effect_descriptors
                        .push(EffectDescriptor::empty_custom_slot());
                    slot.custom_effect_names.remove(effect_slot);
                    slot.custom_effect_names.push(None);
                });
        if updated {
            self.state.update_rack_macros_for_all_pattern_snapshots(track, |macros| {
                for rack_macro in macros {
                    rack_macro.mappings.retain(|mapping| !matches!(mapping.target,
                        crate::sequencer::RackMacroTarget::SlotEffectParam { slot, effect_slot: mapped, .. }
                        if slot == rack_slot && mapped == effect_slot));
                    for mapping in &mut rack_macro.mappings {
                        if let crate::sequencer::RackMacroTarget::SlotEffectParam { slot, effect_slot: mapped, .. } = &mut mapping.target {
                            if *slot == rack_slot && *mapped > effect_slot { *mapped -= 1; }
                        }
                    }
                }
            });
            self.graph_controller()
                .refresh_rack_signature_from_live_state(track);
        }
        updated
            .then_some(())
            .ok_or_else(|| "Failed to update rack-slot FX state".to_string())
    }

    pub fn move_rack_slot_effect_slot_sync(
        &mut self,
        track: usize,
        rack_slot: usize,
        source_slot: usize,
        target_slot: usize,
    ) -> Result<(), String> {
        if source_slot >= MAX_CUSTOM_FX || target_slot >= MAX_CUSTOM_FX {
            return Err("Rack-slot FX move is out of range".to_string());
        }
        if source_slot == target_slot {
            return Ok(());
        }
        let locator = Self::rack_slot_fx_locator(track, rack_slot);
        let old_host = self.fx_chain_host(locator)?;
        if old_host.slots[source_slot].node_id == 0 {
            return Err("Source rack-slot effect is empty".to_string());
        }
        let updated =
            self.state
                .update_rack_slot_in_all_pattern_snapshots(track, rack_slot, |slot| {
                    slot.normalize_effect_chain();
                    let effect = slot.effect_slots.remove(source_slot);
                    slot.effect_slots.insert(target_slot, effect);
                    let descriptor = slot.effect_descriptors.remove(source_slot);
                    slot.effect_descriptors.insert(target_slot, descriptor);
                    let name = slot.custom_effect_names.remove(source_slot);
                    slot.custom_effect_names.insert(target_slot, name);
                });
        if !updated {
            return Err("Failed to move rack-slot effect state".to_string());
        }
        self.graph_controller()
            .refresh_rack_signature_from_live_state(track);
        self.state
            .update_rack_macros_for_all_pattern_snapshots(track, |macros| {
                for mapping in macros
                    .iter_mut()
                    .flat_map(|rack_macro| &mut rack_macro.mappings)
                {
                    if let crate::sequencer::RackMacroTarget::SlotEffectParam {
                        slot,
                        effect_slot,
                        ..
                    } = &mut mapping.target
                    {
                        if *slot != rack_slot {
                            continue;
                        }
                        *effect_slot = if *effect_slot == source_slot {
                            target_slot
                        } else if source_slot < target_slot
                            && *effect_slot > source_slot
                            && *effect_slot <= target_slot
                        {
                            *effect_slot - 1
                        } else if target_slot < source_slot
                            && *effect_slot >= target_slot
                            && *effect_slot < source_slot
                        {
                            *effect_slot + 1
                        } else {
                            *effect_slot
                        };
                    }
                }
            });
        let new_host = self.fx_chain_host(locator)?;
        {
            let _batch = FxGraphEditBatch::new(self.graph.lg.0);
            rewire_fx_chain(self.graph.lg.0, &old_host, &new_host);
        }
        self.editor
            .effect_chain_leases
            .move_slot(locator, source_slot, target_slot)?;
        Ok(())
    }

    /// Move a track-chain effect into the chain of one of the same track's
    /// rack slots, before `target_slot` when that slot holds an effect and at
    /// the end otherwise. The effect is rebuilt in the rack slot from its
    /// retained source and takes the track effect's current values (scalars,
    /// tensors, loaded IR / filter table); the track effect is then deleted.
    /// Step and key locks are dropped, as on a cross-track move. Sidechain
    /// routing and envelope modulation sources, which rack-slot effects do
    /// not support, keep the rack slot's defaults.
    pub fn move_track_effect_to_rack_slot_sync(
        &mut self,
        track: usize,
        source_slot: usize,
        rack_slot: usize,
        target_slot: Option<usize>,
    ) -> Result<usize, String> {
        if source_slot < BUILTIN_SLOT_COUNT {
            return Err("Cannot move a built-in effect slot".to_string());
        }
        let state = self
            .state
            .pattern
            .effect_chains
            .get(track)
            .and_then(|chain| chain.get(source_slot))
            .filter(|state| state.node_id.load(Ordering::Relaxed) != 0)
            .ok_or_else(|| "Source effect slot is empty".to_string())?;
        let source_node = state.node_id.load(Ordering::Relaxed) as i32;
        let mut values =
            without_parameter_locks(EffectSlotSnapshot::capture_authoring_values(state));
        // The loaded reference lives with the node when the snapshot has not
        // recorded it yet.
        values.ir = values
            .ir
            .or_else(|| crate::effects::conv_reverb::ir_ref_for(source_node));
        values.table = values
            .table
            .or_else(|| crate::effects::filter_table::table_ref_for(source_node));
        let source_descriptor = self.graph.effect_descriptors[track][source_slot].clone();
        let name = source_descriptor.name.trim().to_string();
        let source = self
            .editor
            .effect_chain_leases
            .source(FxChainLocator::Track(track), source_slot)
            .cloned()
            .map(Ok)
            .unwrap_or_else(|| self.retained_effect_source_for_name(&name))?;

        let rack = self.rack_slot_effect_snapshot(track, rack_slot)?;
        if rack.effect_slots.iter().all(|slot| slot.node_id != 0) {
            return Err("No free rack-slot effect slots available".to_string());
        }
        let insert_before = target_slot.filter(|slot| {
            rack.effect_slots
                .get(*slot)
                .is_some_and(|effect| effect.node_id != 0)
        });
        let effect_slot = match insert_before {
            Some(slot) => self.prepare_rack_slot_effect_insert_slot(track, rack_slot, slot)?,
            None => self
                .next_free_rack_slot_effect_slot(track, rack_slot)
                .ok_or_else(|| "No free rack-slot effect slots available".to_string())?,
        };
        self.load_retained_rack_slot_effect_sync(track, rack_slot, effect_slot, source)?;

        let rack = self.rack_slot_effect_snapshot(track, rack_slot)?;
        let target_descriptor = &rack.effect_descriptors[effect_slot];
        let mut moved = rack.effect_slots[effect_slot].clone();
        for (param_idx, param) in target_descriptor.params.iter().enumerate() {
            if matches!(param.host_control, Some(HostControl::FxSidechain { .. })) {
                continue;
            }
            // The two descriptors are built by different hosts and may not
            // line up index for index: trust the index only when the names
            // agree, and look the name up otherwise.
            let source_idx = if source_descriptor
                .params
                .get(param_idx)
                .is_some_and(|candidate| candidate.name == param.name)
            {
                Some(param_idx)
            } else {
                source_descriptor
                    .params
                    .iter()
                    .position(|candidate| candidate.name == param.name)
            };
            let Some(value) = source_idx.and_then(|idx| values.defaults.get(idx).copied()) else {
                continue;
            };
            if crate::instruments::voice_modulator::is_envelope_source_param_value(
                param.node_param_idx,
                value,
            ) {
                continue;
            }
            if let Some(default) = moved.defaults.get_mut(param_idx) {
                *default = value;
            }
        }
        for tensor in &mut moved.tensor_params {
            if let Some(source_tensor) = values.tensor_params.iter().find(|candidate| {
                candidate.name == tensor.name
                    && candidate.shape == tensor.shape
                    && candidate.default.len() == tensor.default.len()
            }) {
                tensor.default.clone_from(&source_tensor.default);
            }
        }
        moved.ir.clone_from(&values.ir);
        moved.table.clone_from(&values.table);
        moved
            .sampler_slice_edits
            .clone_from(&values.sampler_slice_edits);
        if !self
            .state
            .update_rack_slot_in_all_pattern_snapshots(track, rack_slot, |slot| {
                if let Some(effect) = slot.effect_slots.get_mut(effect_slot) {
                    *effect = moved.clone();
                }
            })
        {
            return Err("Failed to copy effect values into the rack slot".to_string());
        }
        self.push_rack_slot_effect_defaults(track, rack_slot, effect_slot);
        // The source node's decoded IR / filter table, before it is deleted.
        self.restore_prepared_rack_effect_data(track, rack_slot, effect_slot, &values)?;
        self.graph_controller()
            .delete_custom_effect_slot(track, source_slot)?;
        self.graph_controller()
            .refresh_rack_signature_from_live_state(track);
        Ok(effect_slot)
    }

    pub fn set_rack_slot_effect_param(
        &mut self,
        track: usize,
        rack_slot: usize,
        effect_slot: usize,
        param_idx: usize,
        value: f32,
    ) -> Result<(), String> {
        let rack = self.rack_slot_effect_snapshot(track, rack_slot)?;
        let descriptor = rack
            .effect_descriptors
            .get(effect_slot)
            .ok_or_else(|| "Rack-slot effect slot is out of range".to_string())?;
        let param = descriptor
            .params
            .get(param_idx)
            .ok_or_else(|| "Rack-slot effect parameter is out of range".to_string())?;
        if matches!(param.host_control, Some(HostControl::FxSidechain { .. })) {
            return Err("Sidechain routing into rack-slot effects is not supported".to_string());
        }
        if crate::instruments::voice_modulator::is_envelope_source_param_value(param.node_param_idx, value) {
            return Err(
                "Rack-slot effect modulation does not support envelope sources".to_string(),
            );
        }
        let stored_value = value.clamp(param.min, param.max);
        let node_id = rack.effect_slots[effect_slot].node_id;
        let modulator_node_id = rack.effect_slots[effect_slot].modulator_node_id;
        let node_param_idx = param.node_param_idx;
        let node_param_span = param.node_param_span.max(1);
        if !self
            .state
            .update_rack_slot_in_current_pattern(track, rack_slot, |slot| {
                if let Some(value) = slot
                    .effect_slots
                    .get_mut(effect_slot)
                    .and_then(|effect| effect.defaults.get_mut(param_idx))
                {
                    *value = stored_value;
                }
            })
        {
            return Err("Failed to update rack-slot effect parameter".to_string());
        }
        push_fx_param(
            self.graph.lg.0,
            node_id,
            modulator_node_id,
            node_param_idx,
            node_param_span,
            stored_value,
        );
        Ok(())
    }

    pub fn send_rack_slot_effect_param(
        &self,
        track: usize,
        rack_slot: usize,
        effect_slot: usize,
        param_idx: usize,
        value: f32,
    ) -> Result<(), String> {
        let rack = self.rack_slot_effect_snapshot(track, rack_slot)?;
        let descriptor = rack
            .effect_descriptors
            .get(effect_slot)
            .ok_or_else(|| "Rack-slot effect slot is out of range".to_string())?;
        let param = descriptor
            .params
            .get(param_idx)
            .ok_or_else(|| "Rack-slot effect parameter is out of range".to_string())?;
        let effect = rack
            .effect_slots
            .get(effect_slot)
            .ok_or_else(|| "Rack-slot effect state is out of range".to_string())?;
        push_fx_param(
            self.graph.lg.0,
            effect.node_id,
            effect.modulator_node_id,
            param.node_param_idx,
            param.node_param_span.max(1),
            value.clamp(param.min, param.max),
        );
        Ok(())
    }

    pub fn send_effect_tensor_param(
        &self,
        track: usize,
        slot_idx: usize,
        tensor_idx: usize,
        values: &[f32],
    ) {
        let Some(slot) = self
            .state
            .pattern
            .effect_chains
            .get(track)
            .and_then(|chain| chain.get(slot_idx))
        else {
            return;
        };
        let Some(cell_offset) = slot.tensor_params.tensor_cell_offset(tensor_idx) else {
            return;
        };
        let node_id = slot.node_id.load(Ordering::Relaxed) as i32;
        if node_id == 0 {
            return;
        }
        unsafe {
            crate::lisp_host::queue_tensor_write(self.graph.lg.0, node_id, cell_offset, values);
        }
    }

    pub fn set_rack_slot_effect_plocks(
        &mut self,
        track: usize,
        rack_slot: usize,
        effect_slot: usize,
        steps: &[usize],
        param_idx: usize,
        value: f32,
    ) -> Result<(), String> {
        self.set_rack_slot_effect_plocks_no_publish(
            track,
            rack_slot,
            effect_slot,
            steps,
            param_idx,
            value,
        )?;
        self.state.publish_scheduler_snapshot();
        Ok(())
    }

    pub(crate) fn set_rack_slot_effect_plocks_no_publish(
        &mut self,
        track: usize,
        rack_slot: usize,
        effect_slot: usize,
        steps: &[usize],
        param_idx: usize,
        value: f32,
    ) -> Result<(), String> {
        if steps.is_empty() {
            return Err("No steps are selected for rack-slot effect parameter locks".to_string());
        }
        let rack = self.rack_slot_effect_snapshot(track, rack_slot)?;
        let descriptor = rack
            .effect_descriptors
            .get(effect_slot)
            .ok_or_else(|| "Rack-slot effect slot is out of range".to_string())?;
        let param = descriptor
            .params
            .get(param_idx)
            .ok_or_else(|| "Rack-slot effect parameter is out of range".to_string())?;
        if matches!(param.host_control, Some(HostControl::FxSidechain { .. })) {
            return Err("Sidechain routing into rack-slot effects is not supported".to_string());
        }
        if crate::instruments::voice_modulator::is_envelope_source_param_value(param.node_param_idx, value) {
            return Err(
                "Rack-slot effect modulation does not support envelope sources".to_string(),
            );
        }
        let effect = rack
            .effect_slots
            .get(effect_slot)
            .ok_or_else(|| "Rack-slot effect slot is out of range".to_string())?;
        if param_idx >= effect.num_params as usize
            || steps
                .iter()
                .any(|step| *step >= crate::sequencer::MAX_STEPS)
        {
            return Err("Rack-slot effect parameter-lock target is out of range".to_string());
        }
        let stored_value = value.clamp(param.min, param.max);
        let updated = self.state.update_rack_slot_in_current_pattern(
            track,
            rack_slot,
            |rack_slot_snapshot| {
                let effect = &mut rack_slot_snapshot.effect_slots[effect_slot];
                for &step in steps {
                    let wrote = effect.set_plock(step, param_idx, stored_value);
                    debug_assert!(wrote, "validated rack-slot effect p-lock target");
                }
            },
        );
        if !updated {
            return Err("Failed to set rack-slot effect parameter locks".to_string());
        }
        Ok(())
    }

    pub fn rack_slot_effect_option_value(
        &self,
        track: usize,
        rack_slot: usize,
        effect_slot: usize,
        param_idx: usize,
        label: &str,
    ) -> Result<f32, String> {
        let rack = self.rack_slot_effect_snapshot(track, rack_slot)?;
        let param = rack
            .effect_descriptors
            .get(effect_slot)
            .and_then(|descriptor| descriptor.params.get(param_idx))
            .ok_or_else(|| "Rack-slot effect parameter is out of range".to_string())?;
        match &param.kind {
            ParamKind::Enum { labels } => labels
                .iter()
                .position(|item| item.eq_ignore_ascii_case(label))
                .map(|idx| idx as f32)
                .ok_or_else(|| format!("Unknown rack-slot effect option '{label}'")),
            ParamKind::Boolean => match label.to_ascii_lowercase().as_str() {
                "on" => Ok(1.0),
                "off" => Ok(0.0),
                _ => Err(format!("Unknown rack-slot effect option '{label}'")),
            },
            ParamKind::Continuous { .. } => Err(format!(
                "Rack-slot effect parameter '{}' is not an option",
                param.name
            )),
        }
    }

    pub fn set_rack_slot_effect_param_option(
        &mut self,
        track: usize,
        rack_slot: usize,
        effect_slot: usize,
        param_idx: usize,
        label: &str,
    ) -> Result<(), String> {
        let value =
            self.rack_slot_effect_option_value(track, rack_slot, effect_slot, param_idx, label)?;
        self.set_rack_slot_effect_param(track, rack_slot, effect_slot, param_idx, value)
    }

    pub fn set_rack_slot_effect_plock_option(
        &mut self,
        track: usize,
        rack_slot: usize,
        effect_slot: usize,
        steps: &[usize],
        param_idx: usize,
        label: &str,
    ) -> Result<(), String> {
        let value =
            self.rack_slot_effect_option_value(track, rack_slot, effect_slot, param_idx, label)?;
        self.set_rack_slot_effect_plocks(track, rack_slot, effect_slot, steps, param_idx, value)
    }

    pub fn push_rack_slot_effect_defaults(
        &self,
        track: usize,
        rack_slot: usize,
        effect_slot: usize,
    ) {
        let Ok(rack) = self.rack_slot_effect_snapshot(track, rack_slot) else {
            return;
        };
        let Some(slot) = rack.effect_slots.get(effect_slot) else {
            return;
        };
        let Some(descriptor) = rack.effect_descriptors.get(effect_slot) else {
            return;
        };
        // A parked slot keeps its FX bypassed (eseq-bw9v): load, recompile
        // and undo replay all funnel through here and must not un-bypass it.
        let bypassed_param = (!rack.enabled)
            .then(|| descriptor.enabled_param_idx())
            .flatten();
        for (param_idx, param) in descriptor.params.iter().enumerate() {
            if param.node_param_idx == u32::MAX || param_idx >= slot.defaults.len() {
                continue;
            }
            let value = if bypassed_param == Some(param_idx) {
                0.0
            } else {
                slot.defaults[param_idx]
            };
            push_fx_param(
                self.graph.lg.0,
                slot.node_id,
                slot.modulator_node_id,
                param.node_param_idx,
                param.node_param_span,
                value,
            );
        }
    }

    pub(super) fn replace_current_effect_sync(
        &mut self,
        name: &str,
        source: &str,
    ) -> Result<(), String> {
        if self.tracks.is_empty() {
            return Err("No current track is available.".to_string());
        }
        let track = self.ui.cursor_track;
        let slot_idx = self
            .selected_effect_slot()
            .ok_or_else(|| "No current custom effect slot is selected.".to_string())?;
        if slot_idx < BUILTIN_SLOT_COUNT {
            return Err("The selected effect slot is not a custom effect slot.".to_string());
        }
        crate::lisp_host::save_effect(name, source).map_err(|e| e.to_string())?;
        self.load_saved_effect_to_slot_recorded(track, slot_idx, name)?;
        self.ui.effect_tab = EffectTab::Slot(slot_idx);
        Ok(())
    }

    pub(super) fn apply_compiled_instrument(
        &mut self,
        result: lisp_host::CompileResult,
        name: &str,
    ) {
        let source = lisp_host::load_instrument_source(name).unwrap_or_default();
        let lisp_host::CompileResult {
            manifest,
            lib,
            lease,
        } = result;
        let cache_idx = self.cache_instrument_engine(name, &source, &manifest, lib, lease);
        let manifest = self.editor.engine_registry.engines[cache_idx]
            .manifest
            .clone();
        let lib_index = self.editor.engine_registry.engines[cache_idx].lib_index;
        let lib_ptr: *const lisp_host::LoadedDGenLib = &self.editor.instrument_libs[lib_index];
        match unsafe {
            self.graph_controller().add_custom_track(
                name,
                cache_idx,
                &manifest,
                &*lib_ptr,
                crate::sequencer::CustomInstrumentRunMode::Instrument,
            )
        } {
            Ok(idx) => {
                self.ui.cursor_track = idx;
                self.ui.sidebar_mode = super::SidebarMode::Presets;
                self.ui.focused_region = super::Region::Cirklon;
                self.editor.status_message =
                    Some((format!("Added synth track '{}'", name), Instant::now()));
            }
            Err(e) => {
                self.editor.status_message = Some((format!("Error: {}", e), Instant::now()));
            }
        }
    }










    pub(super) fn instrument_usage_count(&self, instrument_name: &str) -> usize {
        self.graph
            .track_engine_ids
            .iter()
            .filter_map(|engine_id| {
                engine_id.and_then(|id| self.editor.engine_registry.engines.get(id))
            })
            .filter(|engine| engine.name == instrument_name)
            .count()
    }

    pub(super) fn instrument_picker_label(&self, instrument_name: &str) -> String {
        let usage_count = self.instrument_usage_count(instrument_name);
        if usage_count == 0 {
            instrument_name.to_string()
        } else {
            format!("{instrument_name}  [in use x{usage_count}]")
        }
    }

    fn start_instrument_compile(&mut self, name: &str) {
        let source = match lisp_host::load_instrument_source(name) {
            Ok(s) => s,
            Err(e) => {
                self.editor.status_message = Some((format!("Error: {e}"), Instant::now()));
                return;
            }
        };
        if self.try_add_cached_instrument_track(name, &source) {
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let sample_rate = self.graph.sample_rate;
        let asset_base = lisp_host::instrument_source_path(name)
            .ok()
            .and_then(|path| path.parent().map(|parent| parent.to_path_buf()));
        std::thread::spawn(move || {
            let result = lisp_host::compile_and_load_instrument_with_asset_base(
                &source,
                sample_rate,
                asset_base.as_deref(),
            );
            let _ = tx.send(result);
        });
        self.editor.pending_compile = Some(PendingCompile {
            receiver: rx,
            target: CompileTarget::Instrument {
                name: name.to_string(),
            },
            tick: 0,
        });
    }
}

/// Filter Table editor saves name their asset after the edited table; keep
/// stems filesystem- and reference-safe (`fltab:<stem>` must round-trip).
fn sanitize_asset_stem(name: &str) -> String {
    let mut stem: String = name
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    while stem.contains("--") {
        stem = stem.replace("--", "-");
    }
    let stem = stem.trim_matches('-').to_string();
    if stem.is_empty() {
        "edited-table".to_string()
    } else {
        stem
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audiograph::LiveGraphPtr;
    use crate::recorder::MasterRecorder;
    use crate::sequencer::{default_empty_effect_chain, SequencerState, DRUM_RACK_FIRST_PAD_NOTE};
    use crate::app::AudioBuses;
    use std::sync::{mpsc, Mutex};
    use std::time::Duration;

    fn test_app_with_track_count(track_count: usize) -> App {
        let state = Arc::new(SequencerState::new(
            track_count,
            (0..track_count)
                .map(|_| default_empty_effect_chain())
                .collect(),
        ));
        let (keyboard_tx, _keyboard_rx) = mpsc::channel();
        let mut app = App::new(
            state,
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
        app.tracks = (0..track_count)
            .map(|idx| format!("Track {}", idx + 1))
            .collect();
        app.track_registry =
            crate::sequencer::TrackRegistry::for_legacy_track_count(track_count).unwrap();
        app
    }

    fn test_app_with_track() -> App {
        test_app_with_track_count(1)
    }

    struct TestLiveGraph {
        ptr: LiveGraphPtr,
        block_size: i32,
        channels: usize,
    }

    impl TestLiveGraph {
        fn new(label: &str, block_size: i32, sample_rate: i32, channels: usize) -> Self {
            crate::audiograph::initialize_engine_for_test(block_size, sample_rate);

            let label = CString::new(label).expect("test graph label should not contain nul");
            let ptr = unsafe {
                crate::audiograph::create_live_graph(
                    32,
                    block_size,
                    label.as_ptr(),
                    channels as i32,
                )
            };
            assert!(!ptr.is_null(), "test live graph should be created");
            Self {
                ptr: LiveGraphPtr(ptr),
                block_size,
                channels,
            }
        }

        fn add_gain(&self, gain: f32, name: &str) -> i32 {
            let name = CString::new(name).expect("test gain name should not contain nul");
            let node_id =
                unsafe { crate::audiograph::add_gain_node(self.ptr.0, gain, name.as_ptr()) };
            assert!(node_id > 0, "test gain node should be allocated");
            node_id
        }

        fn process_block(&self) {
            let mut output = vec![0.0_f32; self.block_size as usize * self.channels];
            unsafe {
                self.ptr
                    .process_next_block(output.as_mut_ptr(), self.block_size);
            }
        }
    }

    impl Drop for TestLiveGraph {
        fn drop(&mut self) {
            unsafe {
                crate::audiograph::destroy_live_graph(self.ptr.0);
            }
        }
    }

    fn test_app_for_live_graph(graph: &TestLiveGraph, track_count: usize) -> App {
        let state = Arc::new(SequencerState::new(
            track_count,
            (0..track_count)
                .map(|_| default_empty_effect_chain())
                .collect(),
        ));
        let (keyboard_tx, _keyboard_rx) = mpsc::channel();
        let bus_l_id = graph.add_gain(1.0, "test_bus_l");
        let bus_r_id = graph.add_gain(1.0, "test_bus_r");
        App::new(
            state,
            graph.ptr,
            44_100,
            AudioBuses {
                bus_l_id,
                bus_r_id,
                default_bus_nodes: Vec::new(),
                bus_effect_runtime: Arc::new(Mutex::new(Arc::new(Vec::new()))),
                reverb_bus_id: bus_l_id,
                reverb_node_id: bus_r_id,
            },
            Arc::new(MasterRecorder::new(44_100, 2)),
            keyboard_tx,
        )
    }

    fn test_instrument_manifest() -> lisp_host::DGenManifest {
        lisp_host::DGenManifest {
            effect_latency_samples: None, tail_sleep: None,
            dylib_path: std::path::PathBuf::new(),
            asset_base: None,
            version: 1,
            process_abi: String::new(),
            total_memory_slots: 1,
            params: Vec::new(),
            groups: Vec::new(),
            envelopes: Vec::new(),
            inputs: ["gate", "pitch", "velocity", "trigger"]
                .into_iter()
                .enumerate()
                .map(|(channel, name)| lisp_host::DGenInput {
                    channel,
                    name: name.to_string(),
                })
                .collect(),
            modulators: Vec::new(),
            mod_outputs: Vec::new(),
            amp_output_channel: None,
            probes: Vec::new(),
            mod_destinations: Vec::new(),
            n_inputs: 4,
            n_outputs: 1,
            tensors: Vec::new(),
            tensor_init_data: Vec::new(),
            voice_cell_id: None,
            binding_shapes: Default::default(),
        }
    }

    #[test]
    fn saved_instrument_swap_supports_cached_and_compiled_results() {
        let graph = TestLiveGraph::new("saved-instrument-swap-test", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        let manifest = test_instrument_manifest();
        let initial_track = app
            .add_compiled_saved_instrument_track_sync(
                "old",
                "old source",
                CustomInstrumentRunMode::Instrument,
                lisp_host::CompileResult {
                    manifest: manifest.clone(),
                    lib: lisp_host::test_loaded_dgen_lib(),
                    lease: None,
                },
            )
            .expect("initial saved instrument track should load");
        assert_eq!(initial_track, 0);
        assert_eq!(app.graph.track_engine_ids, vec![Some(0)]);
        graph.process_block();

        let cached_engine_id = app.cache_instrument_engine(
            "bank/cached",
            "cached source",
            &manifest,
            lisp_host::test_loaded_dgen_lib(),
            None,
        );
        let cached_summary = app
            .try_swap_track_to_cached_saved_instrument_sync(
                0,
                "bank/cached",
                "cached source",
                CustomInstrumentRunMode::Instrument,
            )
            .expect("cached instrument should be found")
            .expect("cached swap should succeed");
        // Scene pattern + track-sound carrier.
        assert_eq!(cached_summary.patterns_reset, 2);
        assert_eq!(app.graph.track_engine_ids, vec![Some(cached_engine_id)]);
        assert_eq!(app.tracks, vec!["cached"]);
        assert!(app.graph.engine_node_ids[0].is_none());
        graph.process_block();

        let compiled_summary = app
            .swap_track_to_compiled_saved_instrument_sync(
                0,
                "bank/compiled",
                "compiled source",
                CustomInstrumentRunMode::Instrument,
                lisp_host::CompileResult {
                    manifest,
                    lib: lisp_host::test_loaded_dgen_lib(),
                    lease: None,
                },
            )
            .expect("compiled swap should succeed");
        assert_eq!(compiled_summary.patterns_reset, 2);
        assert_eq!(app.graph.track_engine_ids, vec![Some(2)]);
        assert!(app.graph.engine_node_ids[cached_engine_id].is_none());
        assert_eq!(app.tracks, vec!["compiled"]);
        graph.process_block();

        assert!(matches!(
            crate::app::edit::undo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(app.graph.track_engine_ids, vec![Some(cached_engine_id)]);
        assert_eq!(app.tracks, vec!["cached"]);
        graph.process_block();
        assert!(matches!(
            crate::app::edit::undo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(app.graph.track_engine_ids, vec![Some(0)]);
        assert_eq!(app.tracks, vec!["old"]);
        graph.process_block();
        for _ in 0..3 {
            assert!(matches!(
                crate::app::edit::redo(&mut app),
                crate::app::history::HistoryReplay::Applied(_)
            ));
            graph.process_block();
            assert!(matches!(
                crate::app::edit::undo(&mut app),
                crate::app::history::HistoryReplay::Applied(_)
            ));
            graph.process_block();
        }
        assert!(matches!(
            crate::app::edit::redo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        graph.process_block();
        assert!(matches!(
            crate::app::edit::redo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(app.graph.track_engine_ids, vec![Some(2)]);
        assert_eq!(app.tracks, vec!["compiled"]);
        graph.process_block();
    }

    #[test]
    fn saved_instrument_swap_while_playing_publishes_current_scheduler_epochs() {
        let graph = TestLiveGraph::new("playing-saved-instrument-swap-test", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        let manifest = test_instrument_manifest();
        app.add_compiled_saved_instrument_track_sync(
            "old",
            "old source",
            CustomInstrumentRunMode::Instrument,
            lisp_host::CompileResult {
                manifest: manifest.clone(),
                lib: lisp_host::test_loaded_dgen_lib(),
                lease: None,
            },
        )
        .expect("initial saved instrument track should load");
        app.state.start_playback();

        let pattern_epoch_before = app.state.transport.pattern_epoch.load(Ordering::Acquire);
        let topology_epoch_before = app.state.transport.topology_epoch.load(Ordering::Acquire);
        let snapshot_version_before = app.state.scheduler_snapshot_version();
        let new_engine_id = app.cache_instrument_engine(
            "new",
            "new source",
            &manifest,
            lisp_host::test_loaded_dgen_lib(),
            None,
        );

        app.try_swap_track_to_cached_saved_instrument_sync(
            0,
            "new",
            "new source",
            CustomInstrumentRunMode::Instrument,
        )
        .expect("cached instrument should be found")
        .expect("playing track swap should succeed");

        let live_pattern_epoch = app.state.transport.pattern_epoch.load(Ordering::Acquire);
        let live_topology_epoch = app.state.transport.topology_epoch.load(Ordering::Acquire);
        let snapshot = app.state.latest_scheduler_snapshot();
        assert!(snapshot.transport.playing);
        assert_eq!(snapshot.tracks[0].engine_id, Some(new_engine_id));
        assert!(live_pattern_epoch > pattern_epoch_before);
        assert!(live_topology_epoch > topology_epoch_before);
        assert_eq!(
            snapshot.transport.pattern_epoch, live_pattern_epoch,
            "scheduled events must carry the live epoch accepted by the audio callback"
        );
        assert_eq!(snapshot.transport.topology_epoch, live_topology_epoch);
        assert!(app.state.scheduler_snapshot_version() > snapshot_version_before);
        graph.process_block();
    }

    #[test]
    fn instrument_history_replays_custom_sampler_conversion() {
        let graph = TestLiveGraph::new("instrument-history-conversion-test", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        let manifest = test_instrument_manifest();
        app.add_compiled_saved_instrument_track_sync(
            "old",
            "old source",
            CustomInstrumentRunMode::Instrument,
            lisp_host::CompileResult {
                manifest,
                lib: lisp_host::test_loaded_dgen_lib(),
                lease: None,
            },
        )
        .expect("initial custom track should load");
        let buffer_id = crate::instruments::sampler::create_silent_buffer(graph.ptr.0)
            .expect("silent sampler buffer should allocate");

        app.apply_recorded_instrument_binding_mutation(
            0,
            "Replace instrument",
            |app| {
                app.graph_controller().convert_custom_track_to_sampler(
                    0,
                    buffer_id,
                    44_100,
                    "silent",
                )
            },
        )
        .expect("custom track should convert to sampler");
        assert_eq!(app.graph.track_instrument_types[0], InstrumentType::Sampler);
        assert_eq!(app.tracks[0], "silent");

        assert!(matches!(
            crate::app::edit::undo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(app.graph.track_instrument_types[0], InstrumentType::Custom);
        assert_eq!(app.graph.track_engine_ids[0], Some(0));
        assert_eq!(app.tracks[0], "old");
        assert!(matches!(
            crate::app::edit::redo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(app.graph.track_instrument_types[0], InstrumentType::Sampler);
        assert_eq!(app.graph.track_buffer_ids[0], buffer_id);
        assert_eq!(app.tracks[0], "silent");
        graph.process_block();
    }

    #[test]
    fn instrument_history_retains_free_patch_dedicated_engine() {
        let graph = TestLiveGraph::new("instrument-history-free-patch-test", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        let manifest = test_instrument_manifest();
        app.add_compiled_saved_instrument_track_sync(
            "old",
            "old source",
            CustomInstrumentRunMode::Instrument,
            lisp_host::CompileResult {
                manifest: manifest.clone(),
                lib: lisp_host::test_loaded_dgen_lib(),
                lease: None,
            },
        )
        .unwrap();
        app.cache_instrument_engine(
            "free",
            "free source",
            &manifest,
            lisp_host::test_loaded_dgen_lib(),
            None,
        );
        app.try_swap_track_to_cached_saved_instrument_sync(
            0,
            "free",
            "free source",
            CustomInstrumentRunMode::FreePatch,
        )
        .unwrap()
        .unwrap();
        let dedicated_engine = app.graph.track_engine_ids[0].unwrap();
        assert_eq!(
            app.graph.track_instrument_run_modes[0],
            CustomInstrumentRunMode::FreePatch
        );

        assert!(matches!(
            crate::app::edit::undo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(app.graph.track_engine_ids[0], Some(0));
        assert!(matches!(
            crate::app::edit::redo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(app.graph.track_engine_ids[0], Some(dedicated_engine));
        assert_eq!(
            app.graph.track_instrument_run_modes[0],
            CustomInstrumentRunMode::FreePatch
        );
        graph.process_block();
    }

    #[test]
    fn bus_effect_wiring_resolves_graph_nodes_by_bus_id_after_reordering() {
        let mut app = test_app_with_track_count(0);
        let first_id = crate::sequencer::BusId(41);
        let target_id = crate::sequencer::BusId(73);
        app.buses = vec![
            crate::app::BusChannelState::new(target_id, "Loaded project group"),
            crate::app::BusChannelState::new(first_id, "Previous project group"),
        ];
        app.graph.bus_node_ids = vec![
            crate::app::BusNodeIds {
                id: first_id,
                pdc_id: 0,
                meter_id: 0,
                left_id: 101,
                right_id: 102,
                merge_id: 103,
                gate_id: 104,
                volume_id: 105,
                mod_in_clip_ids: [0; crate::sequencer::EXT_MOD_INPUT_COUNT],
            },
            crate::app::BusNodeIds {
                id: target_id,
                pdc_id: 0,
                meter_id: 0,
                left_id: 201,
                right_id: 202,
                merge_id: 203,
                gate_id: 204,
                volume_id: 205,
                mod_in_clip_ids: [0; crate::sequencer::EXT_MOD_INPUT_COUNT],
            },
        ];

        let (slot_id, predecessor, _, successor, _, existing) = app
            .resolve_bus_effect_slot_wiring(0, 0)
            .expect("loaded project's group bus should resolve by stable id");

        assert_eq!(predecessor, 204, "effect must follow the target bus gate");
        assert_eq!(successor, 205, "effect must precede the target bus volume");
        assert_eq!(existing, None);

        app.buses.swap(0, 1);
        app.graph.bus_node_ids.swap(0, 1);
        let (
            reordered_slot_id,
            reordered_predecessor,
            _,
            reordered_successor,
            _,
            reordered_existing,
        ) = app
            .resolve_bus_effect_slot_wiring(1, 0)
            .expect("the same stable bus id should resolve after both collections reorder");

        assert_eq!(
            reordered_slot_id, slot_id,
            "effect instance identity must be stable across bus reordering"
        );
        assert_eq!(reordered_predecessor, 204);
        assert_eq!(reordered_successor, 205);
        assert_eq!(reordered_existing, None);
    }

    #[test]
    fn project_bus_reconciliation_restores_indexed_mixer_invariant() {
        let mut app = test_app_with_track_count(0);
        let first_id = crate::sequencer::BusId(41);
        let target_id = crate::sequencer::BusId(73);
        app.buses = vec![
            crate::app::BusChannelState::new(target_id, "Loaded project group"),
            crate::app::BusChannelState::new(first_id, "Previous project group"),
        ];
        app.graph.bus_node_ids = vec![
            crate::app::BusNodeIds {
                id: first_id,
                pdc_id: 0,
                meter_id: 0,
                left_id: 101,
                right_id: 102,
                merge_id: 103,
                gate_id: 104,
                volume_id: 105,
                mod_in_clip_ids: [0; crate::sequencer::EXT_MOD_INPUT_COUNT],
            },
            crate::app::BusNodeIds {
                id: target_id,
                pdc_id: 0,
                meter_id: 0,
                left_id: 201,
                right_id: 202,
                merge_id: 203,
                gate_id: 204,
                volume_id: 205,
                mod_in_clip_ids: [0; crate::sequencer::EXT_MOD_INPUT_COUNT],
            },
        ];

        app.graph_controller()
            .reconcile_bus_graph_nodes()
            .expect("project bus graph should reconcile");

        assert_eq!(app.graph.bus_node_ids[0].id, target_id);
        assert_eq!(app.graph.bus_node_ids[0].volume_id, 205);
        assert_eq!(app.graph.bus_node_ids[1].id, first_id);
        assert_eq!(app.graph.bus_node_ids[1].volume_id, 105);
    }

    /// The builtin Reverb carries the four-slot voice modulator like
    /// Multiverb did, so a Reverb on a group/bus can be modulated too: every
    /// host gets a real modulator node, and a bus slot's source + depth edits
    /// reach the modulator and the reverb node state.
    #[test]
    fn reverb_installs_a_modulator_on_all_hosts_and_bus_routings_reach_the_node() {
        let graph = TestLiveGraph::new("reverb-host-modulation", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        app.graph_controller().add_sampler_rack_track(&[
            std::path::PathBuf::from("../../content/impulses/lexicon-300-rich-plate.wav"),
        ]).expect("sampler rack");
        let track_slot = app.add_builtin_effect_sync(0, "Reverb").unwrap();
        let rack_slot = app.add_builtin_rack_slot_effect_sync(0, 0, "Reverb").unwrap();
        let bus_id = app.add_bus_channel("Reverb mod test");
        let bus = app.buses.iter().position(|b| b.id == bus_id).unwrap();
        let bus_slot = app.add_builtin_bus_effect_sync(bus, "Reverb").unwrap();
        let source_nodes = [
            app.state.pattern.effect_chains[0][track_slot].modulator_node_id.load(Ordering::Relaxed),
            app.rack_slot_effect_snapshot(0, 0).unwrap().effect_slots[rack_slot].modulator_node_id,
            app.buses[bus].effect_slots[bus_slot].modulator_node_id,
        ];
        assert!(source_nodes.iter().all(|node| *node > 0), "all hosts need a real effect modulator node: {source_nodes:?}");

        let desc = EffectDescriptor::builtin_insert("Reverb").unwrap();
        let bus_node = app.buses[bus].effect_slots[bus_slot].node_id;
        assert!(bus_node > 0);
        assert!(unsafe { crate::audiograph::add_node_to_watchlist(graph.ptr.0, bus_node as i32) });
        assert!(unsafe { crate::audiograph::add_node_to_watchlist(graph.ptr.0, source_nodes[2] as i32) });
        let decay_idx = desc.params.iter().position(|p| p.name == "decay").unwrap();
        for slot in 1..=4 {
            let source_idx = desc.params.iter().position(|p| p.name == format!("mod{slot}_source")).unwrap();
            app.set_bus_effect_param(bus, bus_slot, source_idx, 1.0).unwrap();
            let target = desc.instrument_modulation_targets.iter()
                .find(|t| t.base_param_idx == decay_idx && t.modulator_slot == slot).unwrap();
            app.set_bus_effect_param(bus, bus_slot, target.depth_param_idx, 0.25).unwrap();
        }

        let size = crate::effects::reverb::REVERB_STATE_SIZE * 4;
        let mut memory = vec![0.0f32; crate::effects::reverb::REVERB_STATE_SIZE];
        let mut source_memory = vec![0.0f32; crate::instruments::voice_modulator::STATE_SIZE];
        let mut routed = false;
        for _ in 0..16 {
            graph.process_block();
            let mut written = 0;
            let copied = unsafe { crate::audiograph::get_node_state_into(
                graph.ptr.0, bus_node as i32, memory.as_mut_ptr().cast(), size, &mut written,
            ) };
            if !copied { continue; }
            assert_eq!(written, size);
            let mut written = 0;
            let copied = unsafe { crate::audiograph::get_node_state_into(
                graph.ptr.0, source_nodes[2] as i32, source_memory.as_mut_ptr().cast(),
                source_memory.len() * 4, &mut written,
            ) };
            if !copied { continue; }
            let sources_on = (0..4).all(|slot| {
                source_memory[crate::instruments::voice_modulator::slot_source_param_idx(slot)] == 1.0
            });
            let depths_on = desc.instrument_modulation_targets.iter()
                .filter(|t| t.base_param_idx == decay_idx)
                .all(|t| memory[desc.params[t.depth_param_idx].node_param_idx as usize] == 0.25);
            if sources_on && depths_on { routed = true; break; }
        }
        assert!(routed, "bus Reverb source + depth edits must reach the modulator and reverb nodes");
        assert!(memory.iter().all(|x| x.is_finite()));
    }

    #[test]
    fn slowdown_installs_on_all_hosts_and_receives_tempo_and_macro_values() {
        let graph = TestLiveGraph::new("slowdown-host-routing", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        app.graph_controller().add_sampler_rack_track(&[
            std::path::PathBuf::from("../../content/impulses/lexicon-300-rich-plate.wav"),
        ]).expect("sampler rack");
        let track_slot = app.add_builtin_effect_sync(0, "Slowdown").unwrap();
        let rack_slot = app.add_builtin_rack_slot_effect_sync(0, 0, "Slowdown").unwrap();
        let bus_id = app.add_bus_channel("Slowdown test");
        let bus = app.buses.iter().position(|b| b.id == bus_id).unwrap();
        let bus_slot = app.add_builtin_bus_effect_sync(bus, "Slowdown").unwrap();
        let nodes = [
            app.state.pattern.effect_chains[0][track_slot].node_id.load(Ordering::Relaxed),
            app.rack_slot_effect_snapshot(0, 0).unwrap().effect_slots[rack_slot].node_id,
            app.buses[bus].effect_slots[bus_slot].node_id,
        ];
        for node in nodes {
            assert!(node > 0);
            assert!(unsafe { crate::audiograph::add_node_to_watchlist(graph.ptr.0, node as i32) });
        }
        let source_nodes = [
            app.state.pattern.effect_chains[0][track_slot].modulator_node_id.load(Ordering::Relaxed),
            app.rack_slot_effect_snapshot(0, 0).unwrap().effect_slots[rack_slot].modulator_node_id,
            app.buses[bus].effect_slots[bus_slot].modulator_node_id,
        ];
        assert!(source_nodes.iter().all(|node| *node > 0), "all hosts need a real effect modulator node");
        let desc = EffectDescriptor::builtin_insert("Slowdown").unwrap();
        assert!(unsafe { crate::audiograph::add_node_to_watchlist(graph.ptr.0, source_nodes[0] as i32) });
        for slot in 1..=4 {
            let source_idx = desc.params.iter().position(|p| p.name == format!("mod{slot}_source")).unwrap();
            app.send_slot_param(0, track_slot, source_idx, 1.0);
            let target = desc.instrument_modulation_targets.iter()
                .find(|t| t.base_param_idx == 1 && t.modulator_slot == slot).unwrap();
            app.send_slot_param(0, track_slot, target.depth_param_idx, 0.1);
        }
        let macro_id = app.macro_engine.create_macro("slowdown test", crate::macro_engine::MacroKind::Mapped).unwrap();
        for param in desc.params.iter().filter(|p| p.is_host_modulatable()) {
            // Use the production mapper: live slots have stable parameter IDs,
            // so an index-only synthetic mapping does not identify this node.
            app.map_macro_param(macro_id, crate::macro_engine::ParamScope::Track(0), crate::process::ParamTarget::EffectParam {
                slot: track_slot, effect: desc.name.clone(), param: param.name.clone(), param_id: None,
            }).unwrap();
        }
        let size = crate::effects::slowdown::state_size(44_100.0);
        let mut memory = vec![0.0f32; size.div_ceil(4)];
        let mut source_memory = vec![0.0f32; crate::instruments::voice_modulator::STATE_SIZE];
        for (tempo, position) in [(83, 0.0), (137, 0.5), (201, 1.0)] {
            app.state.transport.bpm.store(tempo, Ordering::Relaxed);
            app.push_all_delay_bpm();
            app.set_macro_value(macro_id, position);
            let mut seen = [false; 3];
            for _ in 0..16 {
                graph.process_block();
                for (host, node) in nodes.iter().enumerate() {
                    let mut written = 0;
                    if !unsafe { crate::audiograph::get_node_state_into(
                        graph.ptr.0, *node as i32, memory.as_mut_ptr().cast(), size, &mut written,
                    ) } { continue; }
                    assert_eq!(written, size);
                    let tempo_matches = memory[crate::effects::slowdown::PARAM_BPM as usize] == tempo as f32;
                    let macro_matches = host != 0 || desc.params.iter().filter(|p| p.is_host_modulatable()).all(|p| {
                        let expected = p.min + position * (p.max - p.min);
                        (memory[p.node_param_idx as usize] - expected).abs() <= 1e-4
                    });
                    let routing_matches = host != 0 || {
                        let mut written = 0;
                        let copied = unsafe { crate::audiograph::get_node_state_into(
                            graph.ptr.0, source_nodes[0] as i32, source_memory.as_mut_ptr().cast(),
                            source_memory.len() * 4, &mut written,
                        ) };
                        copied && (0..4).all(|slot| source_memory[crate::instruments::voice_modulator::slot_source_param_idx(slot)] == 1.0)
                            && desc.instrument_modulation_targets.iter().filter(|t| t.base_param_idx == 1)
                                .all(|t| memory[desc.params[t.depth_param_idx].node_param_idx as usize] == 0.1)
                    };
                    seen[host] = tempo_matches && macro_matches && routing_matches;
                }
                if seen.iter().all(|v| *v) { break; }
            }
            assert_eq!(seen, [true; 3], "tempo={tempo}, macro={position}");
        }
        assert_eq!(app.rack_slot_effect_snapshot(0, 0).unwrap().custom_effect_names[rack_slot].as_deref(), Some("builtin:Slowdown"));
        assert_eq!(app.state.latest_scheduler_snapshot().tracks[0].effect_descriptors[track_slot].name, "Slowdown");
    }

    #[test]
    fn push_all_delay_bpm_updates_str8_delay_node_state() {
        let graph = TestLiveGraph::new("str8-delay-bpm-test", 64, 44_100, 2);
        let name = CString::new("str8_delay_bpm_probe").unwrap();
        let node_id = unsafe {
            crate::audiograph::add_node(
                graph.ptr.0,
                crate::effects::str8_delay::str8_delay_vtable(),
                crate::effects::str8_delay::STR8_DELAY_STATE_SIZE * std::mem::size_of::<f32>(),
                name.as_ptr(),
                2 + crate::instruments::voice_modulator::NUM_OUTPUTS as i32,
                2,
                std::ptr::null(),
                0,
            )
        };
        assert!(node_id > 0, "Str8 Delay node should be allocated");
        assert!(unsafe { crate::audiograph::add_node_to_watchlist(graph.ptr.0, node_id) });
        graph.process_block();

        let desc = EffectDescriptor::builtin_str8_delay();
        let state = Arc::new(SequencerState::new(
            1,
            vec![vec![crate::effects::EffectSlotState::new(
                &desc,
                node_id as u32,
            )]],
        ));
        state.transport.bpm.store(137, Ordering::Relaxed);

        let (keyboard_tx, _keyboard_rx) = mpsc::channel();
        let mut app = App::new(
            state,
            graph.ptr,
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
        app.tracks = vec!["Track 1".to_string()];
        app.track_registry = crate::sequencer::TrackRegistry::for_legacy_track_count(1).unwrap();
        app.graph.effect_descriptors = vec![vec![desc]];

        app.push_all_delay_bpm();

        const MAX_WATCH_REFRESH_BLOCKS: usize = 16;
        let mut observed_bpm = None;
        for _ in 0..MAX_WATCH_REFRESH_BLOCKS {
            graph.process_block();

            let mut state_buf = vec![0.0_f32; crate::effects::str8_delay::STR8_DELAY_STATE_SIZE];
            let mut state_size = 0usize;
            let copied = unsafe {
                crate::audiograph::get_node_state_into(
                    graph.ptr.0,
                    node_id,
                    state_buf.as_mut_ptr().cast(),
                    state_buf.len() * std::mem::size_of::<f32>(),
                    &mut state_size,
                )
            };
            assert!(copied, "watched Str8 Delay state should be copied");
            assert_eq!(
                state_size,
                crate::effects::str8_delay::STR8_DELAY_STATE_SIZE * std::mem::size_of::<f32>()
            );
            let bpm = state_buf[crate::effects::str8_delay::STR8_DELAY_PARAM_BPM as usize];
            if (bpm - 137.0).abs() <= f32::EPSILON {
                observed_bpm = Some(bpm);
                break;
            }
        }
        assert_eq!(
            observed_bpm,
            Some(137.0),
            "Str8 Delay BPM should reach watched node state within {MAX_WATCH_REFRESH_BLOCKS} blocks"
        );
    }

    #[test]
    fn add_builtin_effect_publishes_scheduler_descriptor_snapshot() {
        let graph = TestLiveGraph::new("builtin-effect-scheduler-descriptor-test", 64, 44_100, 2);
        let state = Arc::new(SequencerState::new(1, vec![default_empty_effect_chain()]));
        let (keyboard_tx, _keyboard_rx) = mpsc::channel();
        let mut app = App::new(
            Arc::clone(&state),
            graph.ptr,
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
        app.tracks = vec!["Track 1".to_string()];
        app.track_registry = crate::sequencer::TrackRegistry::for_legacy_track_count(1).unwrap();
        app.graph.track_node_ids = vec![crate::app::TrackNodeIds {
            sampler_ids: Vec::new(),
            pdc_id: 0,
            sampler_gatepitch_ids: Vec::new(),
            sampler_modulator_ids: Vec::new(),
            voice_sum_id: 0,
            voice_sum_r_id: 0,
            pan_id: 0,
            filter_id: 0,
            delay_id: 0,
            send_id: 0,
            mod_out_ids: [0; crate::sequencer::MAX_TRACK_MOD_OUTPUTS],
            mod_in_clip_ids: [0; crate::sequencer::EXT_MOD_INPUT_COUNT],
            mod_env_id: 0,
            bus_send_ids: Vec::new(),
            rack_slots: Vec::new(),
            rack_signature: None,
            applied_output: None,
            audio_player: None,
        }];
        app.graph.effect_descriptors = vec![EffectDescriptor::default_full_chain()];
        app.graph.instrument_descriptors = vec![EffectDescriptor::builtin_sampler()];

        let slot_idx = app
            .add_builtin_effect_sync(0, "Filter")
            .expect("add built-in filter");
        let snapshot = state.latest_scheduler_snapshot();
        assert_eq!(
            snapshot.tracks[0].effect_descriptors[slot_idx].name, "Filter",
            "scheduler snapshot should publish the same descriptor name used by the live graph"
        );
        assert!(
            snapshot.tracks[0].effect_slots[slot_idx].node_id != 0,
            "scheduler snapshot should publish the loaded effect slot state"
        );
    }

    // End-to-end eseq-dtx.2: swapping a live Filter Table to the causal
    // min-phase engine recompiles the node, preserves the loaded table and
    // authoring values, flips the reported latency for PDC, and persists the
    // engine as an `#ft-engine=` suffix on the snapshot table reference.
    #[test]
    fn filter_table_engine_toggle_recompiles_and_preserves_state() {
        use crate::effects::filter_table::{self, TableEngine};

        let _render = filter_table::tests::render_lock();
        let _registry = filter_table::tests::registry_lock();
        let graph = TestLiveGraph::new("filter-table-engine-e2e", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 1);
        app.tracks = vec!["Track 1".to_string()];
        app.track_registry = crate::sequencer::TrackRegistry::for_legacy_track_count(1).unwrap();
        app.graph.track_node_ids = vec![crate::app::TrackNodeIds {
            sampler_ids: Vec::new(),
            pdc_id: 0,
            sampler_gatepitch_ids: Vec::new(),
            sampler_modulator_ids: Vec::new(),
            voice_sum_id: 0,
            voice_sum_r_id: 0,
            pan_id: 0,
            filter_id: 0,
            delay_id: 0,
            send_id: 0,
            mod_out_ids: [0; crate::sequencer::MAX_TRACK_MOD_OUTPUTS],
            mod_in_clip_ids: [0; crate::sequencer::EXT_MOD_INPUT_COUNT],
            mod_env_id: 0,
            bus_send_ids: Vec::new(),
            rack_slots: Vec::new(),
            rack_signature: None,
            applied_output: None,
            audio_player: None,
        }];
        app.graph.effect_descriptors = vec![EffectDescriptor::default_full_chain()];
        app.graph.instrument_descriptors = vec![EffectDescriptor::builtin_sampler()];
        let slot_idx = app
            .add_builtin_effect_sync(0, filter_table::NAME)
            .expect("add Filter Table");
        let node_id = app.state.pattern.effect_chains[0][slot_idx]
            .node_id
            .load(Ordering::Relaxed) as i32;
        assert!(node_id > 0, "Filter Table node should be live");
        assert_eq!(filter_table::engine_for(node_id), TableEngine::Spectral);

        // Load a distinctive table and set a distinctive param default so the
        // toggle has real state to preserve.
        let data = (0..filter_table::TABLE_LEN)
            .map(|index| ((index % 11) as f32 / 11.0).max(0.05))
            .collect::<Vec<_>>();
        let table =
            std::sync::Arc::new(filter_table::MagnitudeTable::new(data.clone()).expect("valid"));
        app.apply_prepared_filter_table_to_node(
            node_id,
            table,
            "engine-e2e-table",
            std::path::Path::new("engine-e2e-table"),
        )
        .expect("table applies");
        let cutoff_idx = app.graph.effect_descriptors[0][slot_idx]
            .params
            .iter()
            .position(|param| param.name == filter_table::PARAM_CUTOFF)
            .expect("cutoff param");
        app.state.pattern.effect_chains[0][slot_idx]
            .defaults
            .set(cutoff_idx, 4321.0);

        let changed = app
            .set_track_filter_table_engine(0, slot_idx, TableEngine::Causal)
            .expect("engine swap");
        assert!(changed, "swap to a different engine must recompile");
        let causal_node = app.state.pattern.effect_chains[0][slot_idx]
            .node_id
            .load(Ordering::Relaxed) as i32;
        assert!(causal_node > 0, "recompiled node should be live");
        assert_eq!(filter_table::engine_for(causal_node), TableEngine::Causal);
        assert_eq!(
            app.graph.effect_descriptors[0][slot_idx].latency_samples(causal_node),
            0,
            "causal engine reports zero latency for PDC"
        );
        assert_eq!(
            filter_table::persisted_table_ref_for(causal_node).as_deref(),
            Some("engine-e2e-table#ft-engine=causal"),
            "persisted reference carries the engine suffix"
        );
        let preserved = filter_table::prepared_table_for(causal_node).expect("table survives");
        assert_eq!(preserved.data.as_slice(), data.as_slice());
        let restored_cutoff =
            app.state.pattern.effect_chains[0][slot_idx].defaults.get(cutoff_idx);
        assert_eq!(restored_cutoff, 4321.0, "authoring values survive the swap");

        // Same engine again is a no-op; toggling back restores the spectral
        // latency and drops the persisted suffix.
        assert!(!app
            .set_track_filter_table_engine(0, slot_idx, TableEngine::Causal)
            .expect("no-op swap"));
        assert!(app
            .set_track_filter_table_engine(0, slot_idx, TableEngine::Spectral)
            .expect("swap back"));
        let spectral_node = app.state.pattern.effect_chains[0][slot_idx]
            .node_id
            .load(Ordering::Relaxed) as i32;
        assert_eq!(filter_table::engine_for(spectral_node), TableEngine::Spectral);
        assert_eq!(
            app.graph.effect_descriptors[0][slot_idx].latency_samples(spectral_node),
            filter_table::N as u32
        );
        assert_eq!(
            filter_table::persisted_table_ref_for(spectral_node).as_deref(),
            Some("engine-e2e-table"),
            "default engine persists without a suffix"
        );

        // The per-node registries are global and keyed by graph node id;
        // TestLiveGraphs reuse ids across tests, so leaving entries behind
        // makes later tests' snapshot captures see this test's table.
        filter_table::clear_instance(spectral_node);
        filter_table::clear_instance(causal_node);
        filter_table::clear_instance(node_id);
    }

    // End-to-end eseq-dtx.6: a baked .fltab asset used as a Filter Table
    // source on a live graph — no analysis runs, the recorded reference is the
    // deterministic `fltab:<stem>` form, and the undo memento retains the
    // prepared bank for fileless redo.
    #[test]
    fn filter_table_asset_loads_as_source_with_deterministic_reference() {
        use crate::effects::{filter_table, filter_table_asset};

        // The live graph runs the same cached effect dylib as the offline
        // render tests; the compiled code is not reentrant (eseq-dtx.9), so
        // hold the shared render lock for the whole live-graph session.
        let _render = filter_table::tests::render_lock();
        let _registry = filter_table::tests::registry_lock();
        let graph = TestLiveGraph::new("filter-table-asset-e2e", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 1);
        app.tracks = vec!["Track 1".to_string()];
        app.track_registry = crate::sequencer::TrackRegistry::for_legacy_track_count(1).unwrap();
        app.graph.track_node_ids = vec![crate::app::TrackNodeIds {
            sampler_ids: Vec::new(),
            pdc_id: 0,
            sampler_gatepitch_ids: Vec::new(),
            sampler_modulator_ids: Vec::new(),
            voice_sum_id: 0,
            voice_sum_r_id: 0,
            pan_id: 0,
            filter_id: 0,
            delay_id: 0,
            send_id: 0,
            mod_out_ids: [0; crate::sequencer::MAX_TRACK_MOD_OUTPUTS],
            mod_in_clip_ids: [0; crate::sequencer::EXT_MOD_INPUT_COUNT],
            mod_env_id: 0,
            bus_send_ids: Vec::new(),
            rack_slots: Vec::new(),
            rack_signature: None,
            applied_output: None,
            audio_player: None,
        }];
        app.graph.effect_descriptors = vec![EffectDescriptor::default_full_chain()];
        app.graph.instrument_descriptors = vec![EffectDescriptor::builtin_sampler()];
        let slot_idx = app
            .add_builtin_effect_sync(0, filter_table::NAME)
            .expect("add Filter Table");
        let node_id = app.state.pattern.effect_chains[0][slot_idx]
            .node_id
            .load(Ordering::Relaxed) as i32;
        assert!(node_id > 0, "Filter Table node should be live");

        let data = (0..filter_table::TABLE_LEN)
            .map(|index| (index % 7) as f32 / 7.0)
            .collect::<Vec<_>>();
        let table = filter_table::MagnitudeTable::new(data.clone()).expect("valid magnitudes");
        let dir = std::env::temp_dir().join(format!("fltab-e2e-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("asset dir");
        let asset_path = dir.join("morph-pack.fltab");
        let mut meta = filter_table_asset::FilterTableAssetMeta::new("Morph Pack");
        meta.source_name = Some("synthetic".to_string());
        filter_table_asset::write_asset(&asset_path, &meta, &table).expect("write asset");

        app.set_filter_table_source(0, slot_idx, &asset_path, "morph-pack")
            .expect("asset loads as table source");

        assert_eq!(
            filter_table::table_ref_for(node_id).as_deref(),
            Some("fltab:morph-pack"),
            "asset loads persist the deterministic fltab reference"
        );
        assert_eq!(
            filter_table::table_name_for(node_id).as_deref(),
            Some("morph-pack")
        );
        let prepared = filter_table::prepared_table_for(node_id).expect("prepared bank");
        assert_eq!(
            prepared.data.as_slice(),
            data.as_slice(),
            "the baked payload must reach the device without re-analysis"
        );
        assert_eq!(
            app.filter_table_source_info(Some(0), None, slot_idx),
            Some(("fltab:morph-pack".to_string(), None)),
            "asset sources report no analysis mode"
        );

        let snapshot = crate::effects::EffectSlotSnapshot::capture_authoring_values(
            &app.state.pattern.effect_chains[0][slot_idx],
        );
        assert_eq!(snapshot.table.as_deref(), Some("fltab:morph-pack"));
        assert!(Arc::ptr_eq(
            snapshot.prepared_table.as_ref().expect("prepared memento"),
            &prepared,
        ));

        filter_table::clear_instance(node_id);
    }

    // End-to-end eseq-dtx.8: a live editor session on a real graph node —
    // create, edit with live audition, undo/redo, save as an asset that
    // round-trips the nondestructive document, and close-with-rollback.
    #[test]
    fn filter_table_editor_session_edits_audition_save_and_restore() {
        use crate::effects::filter_table_editor::{EditOp, EditorTarget};
        use crate::effects::{filter_table, filter_table_asset, filter_table_editor};

        // Hold the shared render lock too: the live graph executes the same
        // non-reentrant cached effect dylib as the offline render tests
        // (eseq-dtx.9).
        let _render = filter_table::tests::render_lock();
        let _registry = filter_table::tests::registry_lock();
        let graph = TestLiveGraph::new("filter-table-editor-e2e", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 1);
        app.tracks = vec!["Track 1".to_string()];
        app.track_registry = crate::sequencer::TrackRegistry::for_legacy_track_count(1).unwrap();
        app.graph.track_node_ids = vec![crate::app::TrackNodeIds {
            sampler_ids: Vec::new(),
            pdc_id: 0,
            sampler_gatepitch_ids: Vec::new(),
            sampler_modulator_ids: Vec::new(),
            voice_sum_id: 0,
            voice_sum_r_id: 0,
            pan_id: 0,
            filter_id: 0,
            delay_id: 0,
            send_id: 0,
            mod_out_ids: [0; crate::sequencer::MAX_TRACK_MOD_OUTPUTS],
            mod_in_clip_ids: [0; crate::sequencer::EXT_MOD_INPUT_COUNT],
            mod_env_id: 0,
            bus_send_ids: Vec::new(),
            rack_slots: Vec::new(),
            rack_signature: None,
            applied_output: None,
            audio_player: None,
        }];
        app.graph.effect_descriptors = vec![EffectDescriptor::default_full_chain()];
        app.graph.instrument_descriptors = vec![EffectDescriptor::builtin_sampler()];
        let slot_idx = app
            .add_builtin_effect_sync(0, filter_table::NAME)
            .expect("add Filter Table");
        let node_id = app.state.pattern.effect_chains[0][slot_idx]
            .node_id
            .load(Ordering::Relaxed) as i32;
        assert!(node_id > 0, "Filter Table node should be live");
        let original = filter_table::prepared_table_for(node_id).expect("default table");
        let original_ref = filter_table::table_ref_for(node_id).expect("default ref");

        let target = EditorTarget::Track {
            track: 0,
            slot: slot_idx,
        };
        app.open_filter_table_editor(target).expect("open editor");
        let ui = filter_table_editor::session_ui_state().expect("session state");
        assert_eq!(ui.frames, filter_table::FRAMES);
        assert!(!ui.can_undo && !ui.can_redo && !ui.dirty);

        // Edit + live audition: the published visualization bank must be
        // bit-identical to the document's baked runtime table (displayed
        // response == runtime response, zero tolerance).
        app.filter_table_editor_apply_op(
            EditOp::Tilt {
                frame_start: 0,
                frame_end: 63,
                db_per_octave: -6.0,
            },
            false,
        )
        .expect("apply tilt");
        let baked = filter_table_editor::with_session(|session| {
            session.expect("session").doc.bake().expect("bake")
        });
        let bank = eseqlisp::widget_render::wavetable_viewer::published_bank(
            &filter_table::visualization_key(node_id),
        )
        .expect("published editor bank");
        assert_eq!(
            bank.data.as_slice(),
            baked.data.as_slice(),
            "displayed bank must match the baked runtime table bit-exactly"
        );
        assert_ne!(
            bank.data.as_slice(),
            original.data.as_slice(),
            "the tilt must actually change the table"
        );
        // Previews must not touch the prepared-table registry (app undo and
        // persistence keep seeing the device's real table until save).
        assert!(Arc::ptr_eq(
            &filter_table::prepared_table_for(node_id).expect("prepared"),
            &original,
        ));

        // Editor-document undo restores the pre-edit audition; redo re-applies.
        assert!(app.filter_table_editor_history(false).expect("undo"));
        let bank = eseqlisp::widget_render::wavetable_viewer::published_bank(
            &filter_table::visualization_key(node_id),
        )
        .expect("bank after undo");
        let unedited_bake = filter_table_editor::with_session(|session| {
            session.expect("session").doc.bake().expect("bake")
        });
        assert_eq!(bank.data.as_slice(), unedited_bake.data.as_slice());
        assert!(app.filter_table_editor_history(true).expect("redo"));

        // Save: writes a .fltab whose recipe restores the document, and
        // loads it into the device through the recorded-mutation path.
        let dir = std::env::temp_dir().join(format!("fltab-editor-e2e-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("save dir");
        let stem = app
            .filter_table_editor_save_in(Some("My Edited Table"), &dir)
            .expect("save");
        assert_eq!(stem, "my-edited-table", "names sanitize to safe stems");
        assert_eq!(
            filter_table::table_ref_for(node_id).as_deref(),
            Some("fltab:my-edited-table"),
            "save rebinds the device to the asset reference"
        );
        let prepared = filter_table::prepared_table_for(node_id).expect("prepared after save");
        assert_eq!(
            prepared.data.as_slice(),
            baked.data.as_slice(),
            "the device now owns the baked edit"
        );
        let asset =
            filter_table_asset::read_asset(&dir.join("my-edited-table.fltab")).expect("read back");
        let restored_doc = crate::effects::filter_table_editor::EditorDoc::from_snapshot(
            asset.meta.recipe.as_ref().expect("editor recipe"),
        )
        .expect("document restores from the asset recipe");
        assert_eq!(restored_doc.op_count(), 1, "the tilt survives the save");
        assert_eq!(
            restored_doc.bake().expect("restored bake").data.as_slice(),
            baked.data.as_slice(),
            "restored document bakes bit-exactly"
        );

        // Closing after save keeps the saved table (session is clean).
        app.close_filter_table_editor().expect("close clean");
        assert!(filter_table_editor::session_ui_state().is_none());
        assert_eq!(
            filter_table::table_ref_for(node_id).as_deref(),
            Some("fltab:my-edited-table"),
        );

        // Reopen, dirty the session, close without saving: the device rolls
        // back to what it had when the editor opened.
        app.open_filter_table_editor(target).expect("reopen");
        app.filter_table_editor_apply_op(
            EditOp::Normalize {
                frame_start: 0,
                frame_end: 63,
            },
            false,
        )
        .expect("dirty edit");
        app.close_filter_table_editor().expect("close dirty");
        assert_eq!(
            filter_table::table_ref_for(node_id).as_deref(),
            Some("fltab:my-edited-table"),
            "rollback restores the table the session opened with"
        );
        assert_eq!(
            filter_table::prepared_table_for(node_id)
                .expect("prepared after rollback")
                .data
                .as_slice(),
            prepared.data.as_slice(),
        );

        // App-level undo of the save returns the pre-save table (the save
        // rode the recorded-mutation path).
        assert!(matches!(
            crate::app::edit::undo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(
            filter_table::table_ref_for(node_id).as_deref(),
            Some(original_ref.as_str()),
            "app undo rolls the device back to the pre-save reference"
        );

        filter_table::clear_instance(node_id);
        filter_table_editor::set_session(None);
    }

    #[test]
    fn bus_builtin_effects_add_move_and_delete_through_shared_host() {
        let graph = TestLiveGraph::new("bus-fx-chain-host-lifecycle-test", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        let bus_id = app.add_bus_channel("FX Test");
        let bus_idx = app
            .buses
            .iter()
            .position(|bus| bus.id == bus_id)
            .expect("new bus should exist");

        let filter_slot = app
            .add_builtin_bus_effect_sync(bus_idx, "Filter")
            .expect("filter should install on bus host");
        let ott_slot = app
            .add_builtin_bus_effect_sync(bus_idx, "OTT")
            .expect("OTT should install after filter");
        assert!(app.buses[bus_idx].effect_slots[filter_slot].node_id > 0);
        assert!(app.buses[bus_idx].effect_slots[ott_slot].node_id > 0);

        let moved_slot = app
            .move_bus_effect_slot_sync(bus_idx, ott_slot, Some(filter_slot))
            .expect("bus effect move should rewire through the shared host");
        assert_eq!(moved_slot, filter_slot);
        assert_eq!(
            app.buses[bus_idx].effect_descriptors[moved_slot].name,
            "OTT"
        );

        app.delete_bus_effect_slot(bus_idx, moved_slot)
            .expect("bus effect delete should rewire through the shared host");
        assert_eq!(app.buses[bus_idx].effect_descriptors[moved_slot].name, "Filter");
        assert!(app.buses[bus_idx].effect_slots[moved_slot].node_id > 0);
        assert_eq!(app.buses[bus_idx].effect_slots[moved_slot + 1].node_id, 0);
        graph.process_block();
    }

    #[test]
    fn recorded_bus_effect_insert_places_new_effect_before_target_without_duplication() {
        let graph = TestLiveGraph::new("bus-fx-recorded-insert-test", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        let bus_id = app.add_bus_channel("Insert Test");
        let bus_idx = app.buses.iter().position(|bus| bus.id == bus_id).unwrap();
        let filter_slot = app
            .add_builtin_bus_effect_sync(bus_idx, "Filter")
            .expect("filter should install first");
        let ott_slot = app
            .add_builtin_bus_effect_sync(bus_idx, "OTT")
            .expect("OTT should install second");
        let filter_node = app.buses[bus_idx].effect_slots[filter_slot].node_id;
        let ott_node = app.buses[bus_idx].effect_slots[ott_slot].node_id;

        let inserted = app
            .apply_recorded_bus_effect_chain_mutation(bus_idx, "Insert bus effect", |app| {
                app.insert_builtin_bus_effect_before_slot_sync(bus_idx, ott_slot, "Phaser-Flanger")
            })
            .expect("recorded insert should succeed");

        assert_eq!(inserted, 1);
        assert_eq!(app.buses[bus_idx].effect_descriptors[0].name, "Filter");
        assert_eq!(app.buses[bus_idx].effect_descriptors[1].name, "Phaser-Flanger");
        assert_eq!(app.buses[bus_idx].effect_descriptors[2].name, "OTT");
        assert_eq!(app.buses[bus_idx].effect_slots[0].node_id, filter_node);
        assert_eq!(app.buses[bus_idx].effect_slots[2].node_id, ott_node);
        assert_eq!(
            app.buses[bus_idx]
                .effect_slots
                .iter()
                .take(3)
                .map(|slot| slot.node_id)
                .collect::<std::collections::HashSet<_>>()
                .len(),
            3,
            "every effect in the inserted chain must retain a distinct live node",
        );

        assert!(matches!(
            crate::app::edit::undo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(app.buses[bus_idx].effect_descriptors[0].name, "Filter");
        assert_eq!(app.buses[bus_idx].effect_descriptors[1].name, "OTT");
        assert_eq!(app.buses[bus_idx].effect_slots[0].node_id, filter_node);
        assert_eq!(app.buses[bus_idx].effect_slots[1].node_id, ott_node);

        assert!(matches!(
            crate::app::edit::redo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(app.buses[bus_idx].effect_descriptors[0].name, "Filter");
        assert_eq!(app.buses[bus_idx].effect_descriptors[1].name, "Phaser-Flanger");
        assert_eq!(app.buses[bus_idx].effect_descriptors[2].name, "OTT");
        graph.process_block();
    }

    #[test]
    fn recorded_track_effect_insert_places_new_effect_before_target() {
        let graph = TestLiveGraph::new("track-fx-recorded-insert-test", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        app.graph_controller()
            .add_blank_sampler_track()
            .expect("sampler track should be created");
        let filter_slot = app
            .add_builtin_effect_sync(0, "Filter")
            .expect("filter should install first");
        let ott_slot = app
            .add_builtin_effect_sync(0, "OTT")
            .expect("OTT should install second");
        let track_id = app.track_registry.id_at(0).unwrap();
        let filter_id = app.device_registry.audio_effect(track_id, filter_slot);
        let ott_id = app.device_registry.audio_effect(track_id, ott_slot);

        let inserted = app
            .apply_recorded_track_effect_chain_mutation(0, "Insert audio effect", |app| {
                app.insert_builtin_effect_before_slot_sync(0, ott_slot, "Phaser-Flanger")
            })
            .expect("recorded insert should succeed");

        assert_eq!(inserted, ott_slot);
        assert_eq!(app.graph.effect_descriptors[0][filter_slot].name, "Filter");
        assert_eq!(app.graph.effect_descriptors[0][inserted].name, "Phaser-Flanger");
        assert_eq!(app.graph.effect_descriptors[0][inserted + 1].name, "OTT");
        assert_eq!(app.device_registry.audio_effect_location(filter_id), Some((track_id, filter_slot)));
        assert_eq!(app.device_registry.audio_effect_location(ott_id), Some((track_id, inserted + 1)));
        graph.process_block();
    }

    #[test]
    fn recorded_rack_slot_effect_insert_places_new_effect_before_target() {
        let graph = TestLiveGraph::new("rack-fx-recorded-insert-test", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        app.graph_controller()
            .add_sampler_rack_track(&[std::path::Path::new(
                "../../content/impulses/lexicon-300-rich-plate.wav",
            )
            .to_path_buf()])
            .expect("sampler rack should be created");
        let filter_slot = app
            .add_builtin_rack_slot_effect_sync(0, 0, "Filter")
            .expect("filter should install first");
        let ott_slot = app
            .add_builtin_rack_slot_effect_sync(0, 0, "OTT")
            .expect("OTT should install second");
        let track_id = app.track_registry.id_at(0).unwrap();
        let rack_slot_id = app.device_registry.rack_slot(track_id, 0);
        let filter_id = app.device_registry.rack_audio_effect(rack_slot_id, filter_slot);
        let ott_id = app.device_registry.rack_audio_effect(rack_slot_id, ott_slot);

        let inserted = app
            .apply_recorded_rack_effect_chain_mutation(0, 0, "Insert rack-slot effect", |app| {
                app.insert_builtin_rack_slot_effect_before_slot_sync(
                    0,
                    0,
                    ott_slot,
                    "Phaser-Flanger",
                )
            })
            .expect("recorded insert should succeed");

        let rack = app.state.pattern.rack_tracks.lock().unwrap()[0]
            .clone()
            .expect("rack should remain live");
        assert_eq!(inserted, ott_slot);
        assert_eq!(rack.slots[0].effect_descriptors[filter_slot].name, "Filter");
        assert_eq!(rack.slots[0].effect_descriptors[inserted].name, "Phaser-Flanger");
        assert_eq!(rack.slots[0].effect_descriptors[inserted + 1].name, "OTT");
        assert_eq!(
            app.device_registry.rack_audio_effect_location(filter_id),
            Some((rack_slot_id, filter_slot)),
        );
        assert_eq!(
            app.device_registry.rack_audio_effect_location(ott_id),
            Some((rack_slot_id, inserted + 1)),
        );
        graph.process_block();
    }

    /// Drum rack v2 slice 1: a rack is a track group carrying a pad map. It is
    /// born empty — pads claim tracks lazily, when a sound lands on them.
    #[test]
    fn drum_rack_starts_empty_and_pads_claim_member_tracks_routed_to_the_rack_bus() {
        let graph = TestLiveGraph::new("drum-rack-create-test", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        let (group_id, bus_id) = app
            .create_drum_rack_recorded(Some("Kit".to_string()))
            .expect("drum rack should be created");
        assert!(app.buses.iter().any(|bus| bus.id == bus_id));
        assert!(app.groups[0].is_rack());
        assert!(app.groups[0].members.is_empty(), "pads are lazy");
        assert!(app.groups[0].rack.as_ref().expect("rack config").pads.is_empty());

        let kick = app.graph_controller().add_blank_sampler_track().expect("kick track");
        app.assign_rack_pad_track_recorded(group_id, 36, kick)
            .expect("empty pad should claim the new track");

        let group = &app.groups[0];
        assert_eq!(group.members, vec![kick]);
        let rack = group.rack.as_ref().expect("rack config");
        assert_eq!(rack.pads.len(), 1);
        assert_eq!(rack.pads[0].pad_note, 36);
        assert_eq!(group.members[rack.pads[0].member], kick);
        assert_eq!(
            app.state.with_scene_track_pattern(0, kick, |pattern| {
                pattern.track_params.output.clone()
            }),
            Some(crate::sequencer::TrackOutput::Bus(bus_id)),
        );
        // Members are ordinary tracks — no rack container, so sequenced
        // playback needs no transpose->slot matching.
        assert!(!matches!(
            app.graph.track_instrument_types[kick],
            crate::sequencer::InstrumentType::Rack
        ));

        // Deleting the group takes the rack config and its bus with it.
        app.delete_group_recorded(group_id).expect("rack deletion should record");
        assert!(app.groups.is_empty());
        assert!(app.buses.iter().all(|bus| bus.id != bus_id));
        graph.process_block();
    }

    #[test]
    fn converting_plain_group_to_drum_rack_maps_members_and_undoes_in_place() {
        let graph = TestLiveGraph::new("group-to-drum-rack-test", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        let kick = app.graph_controller().add_blank_sampler_track().expect("kick track");
        let snare = app.graph_controller().add_blank_sampler_track().expect("snare track");
        app.tracks[kick] = "Acoustic Kick".to_string();
        app.tracks[snare] = "Bright Snare".to_string();
        let bus = app.group_tracks_recorded(vec![kick, snare]).expect("plain group");
        let group_index = app.groups.iter().position(|group| group.bus_id == bus.0)
            .expect("plain group exists");
        app.groups[group_index].name = "Live Drums".to_string();
        app.groups[group_index].collapsed = true;
        let group_id = app.groups[group_index].id;
        let plain_group = app.groups[group_index].clone();
        let names = app.tracks.clone();
        let history_before = app.history.undo_len();

        app.convert_group_to_drum_rack_recorded(group_id)
            .expect("plain group should convert");

        assert_eq!(app.history.undo_len(), history_before + 1);
        assert_eq!(app.tracks, names, "conversion preserves member track names and lanes");
        let converted = &app.groups[group_index];
        assert_eq!(converted.id, plain_group.id);
        assert_eq!(converted.name, plain_group.name);
        assert_eq!(converted.color, plain_group.color);
        assert_eq!(converted.collapsed, plain_group.collapsed);
        assert_eq!(converted.members, plain_group.members);
        assert_eq!(converted.bus_id, plain_group.bus_id);
        let rack = converted.rack.as_ref().expect("converted rack config");
        assert_eq!(rack.pads.len(), 2);
        assert_eq!(rack.pads[0].pad_note, 0, "the first member lands on C4");
        assert_eq!(rack.pads[1].pad_note, 1);
        assert_eq!(converted.rack_pad_track(0), Some(kick));
        assert_eq!(converted.rack_pad_track(1), Some(snare));

        let serialized = serde_json::to_string(converted).expect("serialize converted group");
        let loaded: crate::project::ProjectTrackGroup =
            serde_json::from_str(&serialized).expect("load converted group");
        assert_eq!(loaded, *converted, "converted rack metadata round-trips");

        assert!(matches!(
            crate::app::edit::undo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(app.groups[group_index], plain_group, "undo restores the plain group");
        assert_eq!(app.tracks, names);
        assert!(matches!(
            crate::app::edit::redo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert!(app.groups[group_index].is_rack());
        assert_eq!(app.groups[group_index].members, vec![kick, snare]);
        assert_eq!(app.tracks, names);
        graph.process_block();
    }

    #[test]
    fn ungroup_tracks_releases_plain_members_and_undo_restores_the_group() {
        let graph = TestLiveGraph::new("ungroup-plain-tracks-test", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        let bass = app.graph_controller().add_blank_sampler_track().expect("bass track");
        let lead = app.graph_controller().add_blank_sampler_track().expect("lead track");
        app.tracks[bass] = "Bass".to_string();
        app.tracks[lead] = "Lead".to_string();
        let bus = app.group_tracks_recorded(vec![bass, lead]).expect("plain group");
        let group = app.groups.iter().find(|group| group.bus_id == bus.0)
            .expect("plain group exists").clone();
        let history_before = app.history.undo_len();

        app.ungroup_tracks_recorded(group.id).expect("plain group should dissolve");

        assert_eq!(app.history.undo_len(), history_before + 1, "ungroup is one edit");
        assert!(app.groups.iter().all(|candidate| candidate.id != group.id));
        assert!(app.buses.iter().all(|candidate| candidate.id != bus));
        assert_eq!(app.tracks[bass], "Bass");
        assert_eq!(app.tracks[lead], "Lead");
        for track in [bass, lead] {
            assert_eq!(
                app.state.with_scene_track_pattern(0, track, |pattern| {
                    pattern.track_params.output.clone()
                }),
                Some(crate::sequencer::TrackOutput::Mix),
            );
        }

        assert!(matches!(
            crate::app::edit::undo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(
            app.groups.iter().find(|candidate| candidate.id == group.id),
            Some(&group),
            "undo restores group identity, name, collapse state and membership",
        );
        assert!(app.buses.iter().any(|candidate| candidate.id == bus));
        for track in [bass, lead] {
            assert_eq!(
                app.state.with_scene_track_pattern(0, track, |pattern| {
                    pattern.track_params.output.clone()
                }),
                Some(crate::sequencer::TrackOutput::Bus(bus)),
            );
        }
        graph.process_block();
    }

    // ── Track display order (eseq-ssd6) ──────────────────────────────────

    /// An app with `count` blank sampler tracks on a live graph.
    fn reorder_app(graph: &TestLiveGraph, count: usize) -> App {
        let mut app = test_app_for_live_graph(graph, 0);
        for _ in 0..count {
            app.graph_controller().add_blank_sampler_track().expect("track");
        }
        app
    }

    fn group_id_of(app: &App, bus: crate::sequencer::BusId) -> u64 {
        app.groups.iter().find(|group| group.bus_id == bus.0).expect("group").id
    }

    #[test]
    fn moving_a_track_reorders_display_only_and_undoes() {
        let graph = TestLiveGraph::new("track-order-move-test", 64, 44_100, 2);
        let mut app = reorder_app(&graph, 4);
        let names = app.tracks.clone();
        assert_eq!(app.display_track_order(), vec![0, 1, 2, 3]);
        assert!(app.saved_track_order().is_empty(), "never reordered: nothing to save");

        // Down: lands after the target. Up: lands before it.
        app.move_track_recorded(0, 2).expect("move down");
        assert_eq!(app.display_track_order(), vec![1, 2, 0, 3]);
        app.move_track_recorded(3, 1).expect("move up");
        assert_eq!(app.display_track_order(), vec![3, 1, 2, 0]);
        assert_eq!(app.tracks, names, "indices never move");
        assert_eq!(app.saved_track_order().len(), 4);

        let _ = crate::app::edit::undo(&mut app);
        assert_eq!(app.display_track_order(), vec![1, 2, 0, 3]);
        let _ = crate::app::edit::undo(&mut app);
        assert_eq!(app.display_track_order(), vec![0, 1, 2, 3]);
        let _ = crate::app::edit::redo(&mut app);
        assert_eq!(app.display_track_order(), vec![1, 2, 0, 3]);

        // Dropping a track on itself records nothing.
        let depth = app.history.undo_len();
        app.move_track_recorded(2, 2).expect("no-op");
        assert_eq!(app.history.undo_len(), depth);
    }

    #[test]
    fn dropping_on_a_grouped_track_joins_its_group_and_on_a_loose_one_leaves() {
        let graph = TestLiveGraph::new("track-order-group-test", 64, 44_100, 2);
        let mut app = reorder_app(&graph, 5);
        let bus = app.group_tracks_recorded(vec![1, 2, 3]).expect("group");
        let group = group_id_of(&app, bus);
        assert_eq!(app.display_track_order(), vec![0, 1, 2, 3, 4]);

        // Track 4 dropped on member 1 (moving up): joins, lands before it.
        app.move_track_recorded(4, 1).expect("join");
        let members = &app.groups.iter().find(|g| g.id == group).unwrap().members;
        assert!(members.contains(&4));
        assert_eq!(app.display_track_order(), vec![0, 4, 1, 2, 3]);
        assert_eq!(
            app.state.with_scene_track_pattern(0, 4, |p| p.track_params.output.clone()),
            Some(crate::sequencer::TrackOutput::Bus(bus)),
            "a joining track routes to the group bus",
        );

        // Reorder within the group.
        app.move_track_recorded(4, 3).expect("within");
        assert_eq!(app.display_track_order(), vec![0, 1, 2, 3, 4]);

        // Member 2 dropped on loose track 0 (moving up): leaves, lands first.
        app.move_track_recorded(2, 0).expect("leave");
        assert!(!app.groups.iter().any(|g| g.members.contains(&2)));
        assert_eq!(app.display_track_order(), vec![2, 0, 1, 3, 4]);
        assert_eq!(
            app.state.with_scene_track_pattern(0, 2, |p| p.track_params.output.clone()),
            Some(crate::sequencer::TrackOutput::Mix),
        );

        // One undo restores both membership and order.
        let _ = crate::app::edit::undo(&mut app);
        assert!(app.groups.iter().find(|g| g.id == group).unwrap().members.contains(&2));
        assert_eq!(app.display_track_order(), vec![0, 1, 2, 3, 4]);
    }

    #[test]
    fn a_group_moves_as_a_block_and_stays_contiguous() {
        let graph = TestLiveGraph::new("track-order-block-test", 64, 44_100, 2);
        let mut app = reorder_app(&graph, 5);
        let bus = app.group_tracks_recorded(vec![0, 1]).expect("group");
        let group = group_id_of(&app, bus);

        app.move_group_recorded(group, 3).expect("down");
        assert_eq!(app.display_track_order(), vec![2, 3, 0, 1, 4]);
        app.move_group_recorded(group, 2).expect("up");
        assert_eq!(app.display_track_order(), vec![0, 1, 2, 3, 4]);
        // Onto one of its own tracks: nothing.
        let depth = app.history.undo_len();
        app.move_group_recorded(group, 1).expect("no-op");
        assert_eq!(app.history.undo_len(), depth);

        // A loose track moved between the group's members' indices still
        // draws outside the block: the group stays one contiguous run.
        app.move_track_recorded(4, 0).expect("loose to top");
        assert_eq!(app.display_track_order(), vec![4, 0, 1, 2, 3]);
    }

    #[test]
    fn dropping_on_a_group_header_puts_the_track_last_in_the_group() {
        let graph = TestLiveGraph::new("track-order-header-test", 64, 44_100, 2);
        let mut app = reorder_app(&graph, 4);
        let bus = app.group_tracks_recorded(vec![1, 2]).expect("group");
        let group = group_id_of(&app, bus);
        let gidx = app.groups.iter().position(|g| g.id == group).unwrap();
        app.move_track_to_group_recorded(0, gidx).expect("join via header");
        assert_eq!(app.display_track_order(), vec![1, 2, 0, 3]);
    }

    #[test]
    fn new_and_restored_tracks_take_sensible_places_in_a_reordered_project() {
        let graph = TestLiveGraph::new("track-order-heal-test", 64, 44_100, 2);
        let mut app = reorder_app(&graph, 3);
        app.move_track_recorded(2, 0).expect("reorder");
        assert_eq!(app.display_track_order(), vec![2, 0, 1]);

        // An appended track goes last.
        let added = app.graph_controller().add_blank_sampler_track().expect("track");
        assert_eq!(app.display_track_order(), vec![2, 0, 1, added]);

        // A deleted track leaves; undoing the delete brings it back in place.
        app.delete_track_recorded(0).expect("delete");
        assert_eq!(app.display_track_order(), vec![1, 0, 2]);
        let _ = crate::app::edit::undo(&mut app);
        assert_eq!(app.display_track_order(), vec![2, 0, 1, 3]);
    }

    // ── Instance document routes (a jaki's rows) follow a delete ───────────

    const ROUTED_KIND: &str = "test/routed:routed";

    fn register_routed_kind() {
        crate::lisp_host::register_kind(crate::lisp_host::KindDefinition {
            routes: vec![vec!["rows".to_string(), "*".to_string(), "route".to_string()]],
            tags: Vec::new(),
            id: ROUTED_KIND.to_string(),
            name: "routed".to_string(),
            package: Some("test/routed".to_string()),
            module: None,
            sequencer: None,
            generator: None,
            document: Vec::new(),
            state_fields: Vec::new(),
            has_view: false,
            keymap: None,
        });
    }

    fn rows_literal(routes: &[f64]) -> crate::process::ProcessLiteral {
        use crate::process::ProcessLiteral;
        ProcessLiteral::List(
            routes
                .iter()
                .map(|route| {
                    let mut row = std::collections::BTreeMap::new();
                    row.insert("route".to_string(), ProcessLiteral::Number(*route));
                    ProcessLiteral::Map(row)
                })
                .collect(),
        )
    }

    fn add_routed_instance(
        app: &mut App,
        id: u64,
        owner: crate::project::ProjectInstanceOwner,
        routes: &[f64],
    ) {
        app.instances.list.push(crate::project::ProjectInstance {
            id,
            kind: ROUTED_KIND.to_string(),
            owner,
            label: format!("routed {id}"),
        });
        let name = crate::lisp_host::instance_document_slot(id, "rows");
        let rows = rows_literal(routes);
        app.state.with_scenes_mut(|scenes| {
            for scene in &mut scenes.scenes {
                scene.scene_slots.write_literal(name.clone(), rows.clone()).unwrap();
            }
        });
    }

    fn routed_rows(app: &App, id: u64, scene: usize) -> crate::process::ProcessLiteral {
        let name = crate::lisp_host::instance_document_slot(id, "rows");
        app.state.with_scenes_mut(|scenes| {
            scenes.scenes[scene].scene_slots.get(&name).cloned().expect("rows slot")
        })
    }

    #[test]
    fn deleting_tracks_shifts_instance_document_routes_and_undo_restores_them() {
        let graph = TestLiveGraph::new("instance-routes-delete-test", 64, 44_100, 2);
        let mut app = reorder_app(&graph, 5);
        register_routed_kind();
        // A rack over tracks 3 and 4 (member positions 0 and 1).
        let (rack, _) = app.create_drum_rack_recorded(Some("Kit".to_string())).expect("rack");
        app.assign_rack_pad_track_recorded(rack, 36, 3).expect("pad 0");
        app.assign_rack_pad_track_recorded(rack, 38, 4).expect("pad 1");
        app.state.with_scenes_mut(|scenes| { scenes.new_scene(); });
        add_routed_instance(&mut app, 901, crate::project::ProjectInstanceOwner::Project,
            &[0.0, 1.0, 2.0, 4.0, -1.0, -2.0]);
        add_routed_instance(&mut app, 902, crate::project::ProjectInstanceOwner::Rack(rack),
            &[0.0, 1.0, 1.0]);

        // Track 1: project rows past it move down, its own turn Off; the
        // rack's member positions do not move.
        app.delete_track_recorded(1).expect("delete track 1");
        for scene in 0..2 {
            assert_eq!(routed_rows(&app, 901, scene), rows_literal(&[0.0, -1.0, 1.0, 3.0, -1.0, -2.0]),
                "project-owned, scene {scene}");
            assert_eq!(routed_rows(&app, 902, scene), rows_literal(&[0.0, 1.0, 1.0]),
                "rack-owned, scene {scene}");
        }

        // Track 2 is now the rack's first member (was 3): its rows turn Off
        // and the second member's move to position 0.
        app.delete_track_recorded(2).expect("delete rack member");
        assert_eq!(routed_rows(&app, 902, 1), rows_literal(&[-1.0, 0.0, 0.0]));
        assert_eq!(routed_rows(&app, 901, 1), rows_literal(&[0.0, -1.0, 1.0, 2.0, -1.0, -2.0]));

        let _ = crate::app::edit::undo(&mut app);
        let _ = crate::app::edit::undo(&mut app);
        for scene in 0..2 {
            assert_eq!(routed_rows(&app, 901, scene), rows_literal(&[0.0, 1.0, 2.0, 4.0, -1.0, -2.0]));
            assert_eq!(routed_rows(&app, 902, scene), rows_literal(&[0.0, 1.0, 1.0]));
        }
        let _ = crate::app::edit::redo(&mut app);
        assert_eq!(routed_rows(&app, 901, 0), rows_literal(&[0.0, -1.0, 1.0, 3.0, -1.0, -2.0]));
    }

    #[test]
    fn remove_track_from_nested_rack_keeps_it_in_the_enclosing_group() {
        let graph = TestLiveGraph::new("remove-nested-rack-pad-test", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        let (rack_id, rack_bus) = app.create_drum_rack_recorded(Some("Kit".to_string()))
            .expect("drum rack");
        let kick = app.graph_controller().add_blank_sampler_track().expect("kick track");
        let snare = app.graph_controller().add_blank_sampler_track().expect("snare track");
        app.assign_rack_pad_track_recorded(rack_id, 36, kick).expect("kick pad");
        app.assign_rack_pad_track_recorded(rack_id, 38, snare).expect("snare pad");
        let loose = app.graph_controller().add_blank_sampler_track().expect("loose track");
        let parent_bus = app.group_tracks_and_racks_recorded(vec![loose], vec![rack_id])
            .expect("rack should nest in a plain group");
        let parent_id = app.groups.iter().find(|group| group.bus_id == parent_bus.0)
            .expect("parent group exists").id;

        app.remove_track_from_group_recorded(kick).expect("kick leaves the rack");

        let rack = app.groups.iter().find(|group| group.id == rack_id).expect("rack stays");
        assert_eq!(rack.members, vec![snare]);
        let parent = app.groups.iter().find(|group| group.id == parent_id)
            .expect("parent survives");
        assert_eq!(parent.members, vec![loose, kick]);
        assert_eq!(parent.rack_members, vec![rack_id]);
        assert_eq!(
            app.state.with_scene_track_pattern(0, kick, |pattern| {
                pattern.track_params.output.clone()
            }),
            Some(crate::sequencer::TrackOutput::Bus(parent_bus)),
        );

        assert!(matches!(
            crate::app::edit::undo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        let parent = app.groups.iter().find(|group| group.id == parent_id)
            .expect("parent restored");
        assert_eq!(parent.members, vec![loose]);
        assert_eq!(
            app.state.with_scene_track_pattern(0, kick, |pattern| {
                pattern.track_params.output.clone()
            }),
            Some(crate::sequencer::TrackOutput::Bus(rack_bus)),
        );
        graph.process_block();
    }

    #[test]
    fn ungroup_tracks_reparents_nested_rack_members_and_undo_restores_rack_identity() {
        let graph = TestLiveGraph::new("ungroup-nested-rack-test", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        let (rack_id, rack_bus) = app.create_drum_rack_recorded(Some("Kit".to_string()))
            .expect("drum rack");
        let kick = app.graph_controller().add_blank_sampler_track().expect("kick track");
        let snare = app.graph_controller().add_blank_sampler_track().expect("snare track");
        app.assign_rack_pad_track_recorded(rack_id, 36, kick).expect("kick pad");
        app.assign_rack_pad_track_recorded(rack_id, 38, snare).expect("snare pad");
        let rack_before = app.groups.iter().find(|group| group.id == rack_id)
            .expect("rack exists").clone();
        let loose = app.graph_controller().add_blank_sampler_track().expect("loose track");
        let parent_bus = app.group_tracks_and_racks_recorded(vec![loose], vec![rack_id])
            .expect("rack should nest in a plain group");
        let parent_id = app.groups.iter().find(|group| group.bus_id == parent_bus.0)
            .expect("parent group exists").id;
        let history_before = app.history.undo_len();

        app.ungroup_tracks_recorded(rack_id).expect("nested rack should dissolve");

        assert_eq!(app.history.undo_len(), history_before + 1, "ungroup is one edit");
        assert!(app.groups.iter().all(|group| group.id != rack_id));
        assert!(app.buses.iter().all(|bus| bus.id != rack_bus));
        let parent = app.groups.iter().find(|group| group.id == parent_id)
            .expect("parent survives");
        assert!(parent.rack_members.is_empty());
        assert_eq!(parent.members, vec![loose, kick, snare]);
        for track in [kick, snare] {
            assert_eq!(
                app.state.with_scene_track_pattern(0, track, |pattern| {
                    pattern.track_params.output.clone()
                }),
                Some(crate::sequencer::TrackOutput::Bus(parent_bus)),
            );
        }

        assert!(matches!(
            crate::app::edit::undo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(
            app.groups.iter().find(|group| group.id == rack_id),
            Some(&rack_before),
            "undo restores pad assignments and rack identity",
        );
        let parent = app.groups.iter().find(|group| group.id == parent_id)
            .expect("parent restored");
        assert_eq!(parent.members, vec![loose]);
        assert_eq!(parent.rack_members, vec![rack_id]);
        assert!(app.buses.iter().any(|bus| bus.id == rack_bus));
        for track in [kick, snare] {
            assert_eq!(
                app.state.with_scene_track_pattern(0, track, |pattern| {
                    pattern.track_params.output.clone()
                }),
                Some(crate::sequencer::TrackOutput::Bus(rack_bus)),
            );
        }
        graph.process_block();
    }

    /// eseq-4b5.8: a track can reach a rack without anyone naming a pad note —
    /// the mixer group-header drop, the track-badge drag and move-to-group all
    /// do. Those members used to land padless, which means invisible in the pad
    /// grid and unreachable by pad click, armed key or choke, so joining a rack
    /// claims the next free pad note instead.
    #[test]
    fn joining_a_rack_without_a_pad_note_claims_the_next_free_pad() {
        let graph = TestLiveGraph::new("drum-rack-auto-pad-test", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        let (group_id, _) = app
            .create_drum_rack_recorded(Some("Kit".to_string()))
            .expect("drum rack should be created");

        // The mixer group-header sample drop: a fresh track attached with no
        // `pad-note` payload.
        let kick = app.graph_controller().add_blank_sampler_track().expect("kick track");
        app.attach_track_to_group(kick, group_id, None)
            .expect("a padless join should still map a pad");
        let rack = app.groups[0].rack.as_ref().expect("rack config");
        assert_eq!(rack.pads.len(), 1);
        assert_eq!(rack.pads[0].pad_note, DRUM_RACK_FIRST_PAD_NOTE);
        assert_eq!(app.groups[0].rack_pad_track(DRUM_RACK_FIRST_PAD_NOTE), Some(kick));

        // An explicit note still wins, and the next auto-assign skips it.
        let snare = app.graph_controller().add_blank_sampler_track().expect("snare track");
        app.attach_track_to_group(snare, group_id, Some(DRUM_RACK_FIRST_PAD_NOTE + 1))
            .expect("explicit pad note");
        let hat = app.graph_controller().add_blank_sampler_track().expect("hat track");
        app.attach_track_to_group(hat, group_id, None).expect("third join");
        assert_eq!(
            app.groups[0].rack_pad_track(DRUM_RACK_FIRST_PAD_NOTE + 2),
            Some(hat),
            "auto-assign takes the lowest note no pad answers to yet",
        );
        assert_eq!(app.groups[0].rack_pad_track(DRUM_RACK_FIRST_PAD_NOTE + 1), Some(snare));

        // Every member is reachable: no member sits outside the pad map.
        let rack = app.groups[0].rack.as_ref().expect("rack config");
        assert_eq!(rack.pads.len(), app.groups[0].members.len());

        // A plain group still takes members without inventing pads.
        let a = app.graph_controller().add_blank_sampler_track().expect("plain track a");
        let b = app.graph_controller().add_blank_sampler_track().expect("plain track b");
        let plain_bus = app.group_tracks_recorded(vec![a, b]).expect("plain group");
        let plain = app
            .groups
            .iter()
            .find(|group| group.bus_id == plain_bus.0)
            .expect("plain group exists");
        assert!(plain.rack.is_none(), "a plain group has no pad map to fill");
        assert_eq!(plain.members, vec![a, b]);
        graph.process_block();
    }

    /// Pads, rack clips and rack-owned sequencer routes address members by
    /// position, so a lower-numbered track joining a rack must land after the
    /// existing members instead of shifting them (which silently re-pointed a
    /// graph sequencer's routes at the wrong tracks).
    #[test]
    fn joining_a_rack_appends_without_shifting_existing_members() {
        let graph = TestLiveGraph::new("drum-rack-append-join-test", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        let loose = app.graph_controller().add_blank_sampler_track().expect("loose track");
        let (group_id, _) = app
            .create_drum_rack_recorded(Some("Kit".to_string()))
            .expect("drum rack should be created");
        let kick = app.graph_controller().add_blank_sampler_track().expect("kick track");
        let snare = app.graph_controller().add_blank_sampler_track().expect("snare track");
        app.attach_track_to_group(kick, group_id, None).expect("kick joins");
        app.attach_track_to_group(snare, group_id, None).expect("snare joins");
        assert!(loose < kick, "the joining track must sort before the members");

        app.attach_track_to_group(loose, group_id, None).expect("loose track joins");

        let rack_group = &app.groups[0];
        assert_eq!(rack_group.members, vec![kick, snare, loose]);
        let rack = rack_group.rack.as_ref().expect("rack config");
        let member_of = |note| rack.pads[rack.pad_index_for_note(note).expect("pad")].member;
        assert_eq!(member_of(DRUM_RACK_FIRST_PAD_NOTE), 0, "kick keeps position 0");
        assert_eq!(member_of(DRUM_RACK_FIRST_PAD_NOTE + 1), 1, "snare keeps position 1");
        assert_eq!(member_of(DRUM_RACK_FIRST_PAD_NOTE + 2), 2, "the joiner takes the end");
        assert_eq!(rack_group.rack_pad_track(DRUM_RACK_FIRST_PAD_NOTE + 2), Some(loose));
        graph.process_block();
    }

    /// eseq-4b5.8: dragging a track badge onto a rack (move-track-to-group)
    /// maps a pad too, and undoing the move takes that pad back off the grid.
    #[test]
    fn moving_a_track_into_a_rack_maps_a_pad_and_undo_removes_it() {
        let graph = TestLiveGraph::new("drum-rack-move-pad-test", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        let (group_id, _) = app
            .create_drum_rack_recorded(Some("Kit".to_string()))
            .expect("drum rack should be created");
        let kick = app.graph_controller().add_blank_sampler_track().expect("kick track");
        app.assign_rack_pad_track_recorded(group_id, 36, kick).expect("kick pad");

        let clap = app.graph_controller().add_blank_sampler_track().expect("clap track");
        let rack_index = app.groups.iter().position(|group| group.id == group_id).expect("rack");
        app.move_track_to_group_recorded(clap, rack_index)
            .expect("moving a track into a rack should record");
        assert_eq!(
            app.groups[rack_index].rack_pad_track(DRUM_RACK_FIRST_PAD_NOTE),
            Some(clap),
            "a moved-in track is playable from the grid",
        );
        assert_eq!(app.groups[rack_index].rack_pad_track(36), Some(kick));

        assert!(matches!(
            crate::app::edit::undo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        let rack = app.groups[rack_index].rack.as_ref().expect("rack config");
        assert_eq!(
            rack.pads.len(),
            1,
            "undoing the move takes the auto-created pad with it",
        );
        assert_eq!(app.groups[rack_index].rack_pad_track(36), Some(kick));
        graph.process_block();
    }

    /// docs/rack-pad-variants-spec.md: a variant pad is one more pad on a
    /// member; its value drag on one param is one undo entry; undo/redo
    /// replays the pad map and the runtime follows it.
    #[test]
    fn pad_variant_edits_record_coalesce_and_publish_the_runtime() {
        let graph = TestLiveGraph::new("drum-rack-pad-variant-test", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        let (group_id, _) = app
            .create_drum_rack_recorded(Some("Kit".to_string()))
            .expect("drum rack should be created");
        let kick = app.graph_controller().add_blank_sampler_track().expect("kick track");
        app.assign_rack_pad_track_recorded(group_id, 36, kick).expect("kick pad");
        let rack_index = app.groups.iter().position(|group| group.id == group_id).expect("rack");

        let variant = app.add_rack_pad_variant(group_id, kick, 38).expect("variant pad");
        assert_eq!(variant, 1);
        assert_eq!(app.groups[rack_index].rack_pad_target(38), Some((kick, 1)));
        assert_eq!(app.groups[rack_index].rack_pad_target(36), Some((kick, 0)));
        assert!(
            app.add_rack_pad_variant(group_id, kick, 36).is_err(),
            "an occupied note is refused"
        );
        assert!(app.set_rack_pad_variant_value(group_id, 36, "gain", Some(0.5)).is_err(),
            "the plain pad plays the patch");

        let undo_before = app.history.undo_len();
        for value in [0.2, 0.4, 0.6] {
            app.set_rack_pad_variant_value(group_id, 38, "gain", Some(value)).expect("value");
        }
        crate::app::edit::finish_active_gesture(&mut app);
        assert_eq!(app.history.undo_len(), undo_before + 1, "one drag, one entry");
        let published = app.state.rack_pad_variants();
        assert_eq!(published.len(), 1);
        assert_eq!(published[0].track, kick);
        assert_eq!(published[0].variant, 1);
        assert_eq!(published[0].values, vec![("gain".to_string(), 0.6)]);

        app.rename_rack_pad_variant(group_id, 38, Some(" tight ".to_string())).expect("rename");
        let pad = |app: &App| {
            let rack = app.groups[rack_index].rack.as_ref().unwrap();
            rack.pads[rack.pad_index_for_note(38).unwrap()].clone()
        };
        assert_eq!(pad(&app).name.as_deref(), Some("tight"));

        // Undo the rename, then the drag: the variant is back to no values.
        crate::app::edit::undo(&mut app);
        assert_eq!(pad(&app).name, None);
        crate::app::edit::undo(&mut app);
        assert!(pad(&app).values.is_empty());
        assert_eq!(app.state.rack_pad_variants()[0].values, Vec::new());
        crate::app::edit::redo(&mut app);
        assert_eq!(pad(&app).values.get("gain"), Some(&0.6));

        app.remove_rack_pad_variant(group_id, 38).expect("remove");
        assert_eq!(app.groups[rack_index].rack_pad_target(38), None);
        assert!(app.state.rack_pad_variants().is_empty());
        assert!(app.remove_rack_pad_variant(group_id, 36).is_err(), "plain pads stay");
        crate::app::edit::undo(&mut app);
        assert_eq!(app.groups[rack_index].rack_pad_target(38), Some((kick, 1)));
        graph.process_block();
    }

    /// docs/rack-pad-variants-spec.md §11: laying chops creates one variant
    /// pad per chop and makes the member mono, as one undo entry; laying
    /// again re-chops the same pads instead of adding more.
    #[test]
    fn chop_to_pads_lays_rechops_and_undoes_as_one_entry() {
        let graph = TestLiveGraph::new("drum-rack-chop-to-pads-test", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        let (group_id, _) = app
            .create_drum_rack_recorded(Some("Kit".to_string()))
            .expect("drum rack should be created");
        let brk = app.graph_controller().add_blank_sampler_track().expect("break track");
        app.assign_rack_pad_track_recorded(group_id, 36, brk).expect("break pad");
        let rack_index = app.groups.iter().position(|group| group.id == group_id).expect("rack");
        let chop_notes = |app: &App| -> Vec<(i32, u32, f32, f32)> {
            let rack = app.groups[rack_index].rack.as_ref().unwrap();
            (rack.chop_pads_of(0).iter())
                .map(|pad| (pad.pad_note, pad.variant, pad.values["start"], pad.values["end"]))
                .collect()
        };
        let poly = |app: &App| app.state.pattern.track_params[brk].is_polyphonic();
        if !poly(&app) {
            crate::app::edit::try_apply_command(
                &mut app,
                crate::app::AppCommand::ToggleTrackPolyphonic { track: brk },
            )
            .expect("start polyphonic");
        }

        let undo_before = app.history.undo_len();
        let summary = app
            .chop_rack_member_to_pads(group_id, brk, &[(0.0, 40.0), (40.0, 100.0)], 36, true)
            .expect("lay");
        assert_eq!(summary.notes, vec![37, 38], "the occupied start pad is skipped");
        assert_eq!(app.history.undo_len(), undo_before + 1, "pads and mono are one entry");
        assert_eq!(chop_notes(&app), vec![(37, 1, 0.0, 40.0), (38, 2, 40.0, 100.0)]);
        assert!(!poly(&app), "chops cut each other");
        assert_eq!(app.groups[rack_index].rack_pad_target(38), Some((brk, 2)));
        assert_eq!(app.state.rack_pad_variants().len(), 2);

        let summary = app
            .chop_rack_member_to_pads(group_id, brk, &[(0.0, 10.0), (10.0, 20.0), (20.0, 30.0)], 36, true)
            .expect("re-chop");
        assert_eq!((summary.created, summary.removed.len()), (1, 0));
        assert_eq!(
            chop_notes(&app),
            vec![(37, 1, 0.0, 10.0), (38, 2, 10.0, 20.0), (39, 3, 20.0, 30.0)],
        );
        assert_eq!(app.history.undo_len(), undo_before + 2);

        app.unlink_rack_pad_chop(group_id, 38).expect("unlink");
        assert_eq!(chop_notes(&app).len(), 2, "an unlinked pad is a hand-made variant");
        crate::app::edit::undo(&mut app);

        crate::app::edit::undo(&mut app);
        assert_eq!(chop_notes(&app), vec![(37, 1, 0.0, 40.0), (38, 2, 40.0, 100.0)]);
        crate::app::edit::undo(&mut app);
        assert!(chop_notes(&app).is_empty(), "one undo takes the whole lay back");
        assert!(poly(&app), "and the member is polyphonic again");
        assert_eq!(app.groups[rack_index].rack_pad_target(37), None);
        crate::app::edit::redo(&mut app);
        assert_eq!(chop_notes(&app).len(), 2);
        assert!(!poly(&app));
        graph.process_block();
    }

    #[test]
    fn drum_rack_rejects_duplicate_pad_notes_and_double_booked_members() {
        let graph = TestLiveGraph::new("drum-rack-invariant-test", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        let (group_id, _) = app
            .create_drum_rack_recorded(None)
            .expect("drum rack should be created");
        let kick = app.graph_controller().add_blank_sampler_track().expect("kick track");
        let snare = app.graph_controller().add_blank_sampler_track().expect("snare track");
        app.assign_rack_pad_track_recorded(group_id, 36, kick).expect("first pad");

        assert!(
            app.assign_rack_pad_track_recorded(group_id, 36, snare).is_err(),
            "pad notes are unique within a rack",
        );
        assert!(
            app.assign_rack_pad_track_recorded(group_id, 38, kick).is_err(),
            "a member backs at most one pad",
        );
        assert!(
            app.assign_rack_pad_track_recorded(group_id, 200, snare).is_err(),
            "pad notes outside the drum rack range are rejected",
        );
        let rack = app.groups[0].rack.as_ref().expect("rack config");
        assert_eq!(rack.pads.len(), 1);
        assert_eq!(app.groups[0].members, vec![kick]);
        graph.process_block();
    }

    /// eseq-4b5.12: the browser's "create drum rack" is one transaction. A
    /// sample that cannot be loaded must take the rack group and its bus down
    /// with it — a recorded rack the UI never shows and the status message
    /// denies is worse than no rack at all.
    #[test]
    fn add_drum_rack_rolls_back_when_the_sample_half_fails() {
        let graph = TestLiveGraph::new("drum-rack-add-rollback-test", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        let groups_before = app.groups.len();
        let buses_before = app.buses.len();
        let tracks_before = app.tracks.len();
        let history_before = app.history.undo_len();

        let error = app
            .create_drum_rack_with_pad_recorded(Some(std::path::Path::new(
                "assets/ir/this-sample-does-not-exist.wav",
            )))
            .expect_err("a sample that cannot be loaded fails the whole add");

        assert!(!error.contains("rolling it back also failed"), "{error}");
        assert_eq!(app.groups.len(), groups_before, "no phantom rack group survives");
        assert_eq!(app.buses.len(), buses_before, "its backing bus goes too");
        assert_eq!(app.tracks.len(), tracks_before);
        assert_eq!(
            app.history.undo_len(),
            history_before,
            "a failed add leaves nothing to undo",
        );
        graph.process_block();
    }

    /// The same transaction on the happy path: rack + first pad land together,
    /// as a single undo entry, and undoing takes both halves back.
    #[test]
    fn add_drum_rack_with_a_sample_is_one_undo_entry() {
        let graph = TestLiveGraph::new("drum-rack-add-transaction-test", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        // Undo refuses to delete the last remaining track, so the rack's pad
        // track must not be the project's only one.
        app.graph_controller().add_blank_sampler_track().expect("existing track");
        let groups_before = app.groups.len();
        let tracks_before = app.tracks.len();
        let history_before = app.history.undo_len();

        let (group_id, track) = app
            .create_drum_rack_with_pad_recorded(Some(std::path::Path::new(
                "../../content/impulses/lexicon-300-rich-plate.wav",
            )))
            .expect("drum rack with a sample");
        let track = track.expect("the sample claims the rack's first pad");

        let rack_index = app.groups.iter().position(|group| group.id == group_id)
            .expect("the rack group exists");
        assert_eq!(app.groups[rack_index].members, vec![track]);
        assert_eq!(
            app.groups[rack_index].rack_pad_track(DRUM_RACK_FIRST_PAD_NOTE),
            Some(track),
        );
        assert_eq!(
            app.history.undo_len(),
            history_before + 1,
            "the rack and its pad squash into one 'Add drum rack' entry",
        );

        let replay = crate::app::edit::undo(&mut app);
        assert!(matches!(replay, crate::app::history::HistoryReplay::Applied(_)), "{replay:?}");
        assert_eq!(app.groups.len(), groups_before, "undo takes the rack back");
        assert_eq!(app.tracks.len(), tracks_before, "and its pad track with it");
        graph.process_block();
    }

    /// An empty rack creates no member track, so there is no track for the UI
    /// sync to focus — the caller must be told that, not left guessing that the
    /// last track is the new one.
    #[test]
    fn an_empty_drum_rack_reports_no_new_track_to_focus() {
        let graph = TestLiveGraph::new("drum-rack-empty-focus-test", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        let unrelated = app.graph_controller().add_blank_sampler_track().expect("other track");
        let tracks_before = app.tracks.len();

        let (group_id, track) = app
            .create_drum_rack_with_pad_recorded(None)
            .expect("empty drum rack");

        assert_eq!(track, None, "an empty rack claims no track");
        assert_eq!(app.tracks.len(), tracks_before);
        let rack_index = app.groups.iter().position(|group| group.id == group_id)
            .expect("the rack group exists");
        assert!(app.groups[rack_index].members.is_empty());
        assert!(!app.groups[rack_index].members.contains(&unrelated));
        graph.process_block();
    }

    #[test]
    fn rack_pad_choke_groups_publish_per_member_track_keys() {
        let graph = TestLiveGraph::new("drum-rack-choke-publish-test", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        let (group_id, _) = app
            .create_drum_rack_recorded(None)
            .expect("drum rack should be created");
        let kick = app.graph_controller().add_blank_sampler_track().expect("kick track");
        let hat_closed = app.graph_controller().add_blank_sampler_track().expect("closed hat");
        let hat_open = app.graph_controller().add_blank_sampler_track().expect("open hat");
        app.assign_rack_pad_track_recorded(group_id, 36, kick).expect("kick pad");
        app.assign_rack_pad_track_recorded(group_id, 42, hat_closed).expect("closed hat pad");
        app.assign_rack_pad_track_recorded(group_id, 46, hat_open).expect("open hat pad");

        let choke_key = |app: &App, track: usize| {
            app.state.runtime.rack_choke_keys[track].load(std::sync::atomic::Ordering::Acquire)
        };
        assert_eq!(choke_key(&app, hat_closed), 0, "pads start unassigned");

        app.set_rack_pad_choke_group_recorded(group_id, 42, Some(1))
            .expect("closed hat choke");
        app.set_rack_pad_choke_group_recorded(group_id, 46, Some(1))
            .expect("open hat choke");

        let expected = crate::sequencer::rack_choke_key(group_id, 1);
        assert_eq!(choke_key(&app, hat_closed), expected);
        assert_eq!(choke_key(&app, hat_open), expected);
        assert_eq!(choke_key(&app, kick), 0, "a pad with no choke never chokes");

        // Undo restores the pad map, and with it the published table.
        assert!(matches!(
            crate::app::edit::undo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(choke_key(&app, hat_open), 0);
        assert!(matches!(
            crate::app::edit::redo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(choke_key(&app, hat_open), expected);

        // Deleting a member drops its pad, so it stops choking anything.
        app.delete_track_recorded(hat_closed).expect("delete the closed hat");
        let shifted_hat_open = app.groups[0].members[app.groups[0]
            .rack
            .as_ref()
            .expect("rack config")
            .pad_index_for_note(46)
            .expect("open hat pad survives")];
        assert_eq!(choke_key(&app, shifted_hat_open), expected);

        // Undoing the delete restores the pad map at the original indices, and
        // the runtime table must follow it (not keep the post-delete keys).
        assert!(matches!(
            crate::app::edit::undo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(choke_key(&app, hat_closed), expected);
        assert_eq!(choke_key(&app, hat_open), expected);
        assert_eq!(choke_key(&app, kick), 0);

        // Choke group 0 is the packed "unassigned" value; storing it would
        // create a pad that looks assigned but never chokes.
        assert!(app.set_rack_pad_choke_group_recorded(group_id, 36, Some(0)).is_err());
        graph.process_block();
    }

    /// Rack grooves (docs/rack-groove-spec.md, eseq-groove.1/.9): "Extract
    /// Groove" with "Quantize source" straightens every source member (step
    /// Delay, chord delays, swing), adds the groove to the PROJECT POOL and
    /// activates it on the rack, and ONE undo restores all of it; redo
    /// re-applies all of it.
    #[test]
    fn extract_groove_with_quantize_source_is_one_undo_step() {
        use crate::app::rack_grooves::RackGrooveExtractRequest;
        use crate::groove::{GrooveExtractOptions, GrooveSlotSource};
        use crate::sequencer::StepParam;

        let graph = TestLiveGraph::new("drum-rack-groove-extract-test", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        let (group_id, _) = app
            .create_drum_rack_recorded(None)
            .expect("drum rack should be created");
        let kick = app.graph_controller().add_blank_sampler_track().expect("kick track");
        let hat = app.graph_controller().add_blank_sampler_track().expect("hat track");
        app.assign_rack_pad_track_recorded(group_id, 36, kick).expect("kick pad");
        app.assign_rack_pad_track_recorded(group_id, 42, hat).expect("hat pad");
        // Pad roles (eseq-groove.10): the hat is tagged, the kick's note (36)
        // is outside the standard layout, so only the hat row records a role.
        app.set_rack_pad_role_recorded(group_id, 42, Some(crate::project::PadRole::OpenHat))
            .expect("tag the hat");

        // Author the played take directly in the scenes (setup, unrecorded):
        // a kick pushed early (captured chord delay, late on step 3) and on
        // the downbeat, and swung hats nudged by a step Delay.
        let mut scenes = app.capture_synchronized_scene_structure_state().expect("scenes");
        let mut kick_data = scenes.effective_track_pattern(kick).expect("kick pattern");
        kick_data.clear_step_content();
        for (step, delay) in [(0usize, 0.05f32), (3, 0.9)] {
            kick_data.track_bits[0] |= 1 << step;
            kick_data.chord_snapshot.steps[step].push(0.0);
            kick_data.chord_snapshot.durations[step].push(1.0);
            kick_data.chord_snapshot.delays[step].push(delay);
        }
        let mut hat_data = scenes.effective_track_pattern(hat).expect("hat pattern");
        hat_data.clear_step_content();
        hat_data.track_params.swing = 60.0;
        for step in [0usize, 1, 2, 3] {
            hat_data.track_bits[0] |= 1 << step;
            hat_data.step_data[step][StepParam::Delay.index()] = 0.1;
        }
        assert!(scenes.save_effective_track_pattern(kick, kick_data));
        assert!(scenes.save_effective_track_pattern(hat, hat_data));
        app.restore_scene_structure_state(&scenes).expect("install the take");

        let read = |app: &mut App, track: usize| {
            app.capture_synchronized_scene_structure_state()
                .expect("scenes")
                .effective_track_pattern(track)
                .expect("pattern")
        };
        let rack = |app: &App| app.groups[0].rack.clone().expect("rack config");
        let undo_len = app.history.undo_len();

        let groove_id = app
            .extract_rack_groove_recorded(group_id, &RackGrooveExtractRequest {
                options: GrooveExtractOptions {
                    name: "Take".to_string(),
                    ..Default::default()
                },
                ..Default::default()
            })
            .expect("groove extracts");
        assert_eq!(app.history.undo_len(), undo_len + 1, "exactly one history entry");

        let quantized = |app: &mut App| {
            let kick_data = read(app, kick);
            let hat_data = read(app, hat);
            let rack = rack(app);
            assert_eq!(app.grooves.len(), 1, "the groove is in the project pool");
            assert_eq!(rack.groove.active, Some(groove_id));
            let groove = rack.active_groove(&app.grooves).expect("active groove");
            assert_eq!(groove.name, "Take");
            let kick_row = groove.pad_row(36).expect("kick row");
            assert_eq!(kick_row.slots[4].source, GrooveSlotSource::Measured);
            assert!((kick_row.slots[4].offset + 0.1).abs() < 1e-5, "early kick");
            assert!(groove.pad_row(42).is_some(), "hat row");
            let roles = groove.pad_rows.iter().map(|row| (row.pad_note, row.role)).collect::<Vec<_>>();
            assert_eq!(roles, vec![(36, None), (42, Some(crate::project::PadRole::OpenHat))]);
            // Source straightened: the early kick sits on step 4, no delays,
            // no swing.
            assert_eq!(kick_data.track_bits[0] & 0b1_1111, 0b1_0001);
            assert!(kick_data.chord_snapshot.delays.iter().flatten().all(|d| *d == 0.0));
            assert_eq!(hat_data.track_params.swing, 50.0);
            assert!(hat_data
                .step_data
                .iter()
                .all(|params| params[StepParam::Delay.index()] == 0.0));
        };
        quantized(&mut app);

        assert!(matches!(
            crate::app::edit::undo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(app.history.undo_len(), undo_len);
        let rack_after_undo = rack(&app);
        assert!(app.grooves.is_empty(), "the groove is gone from the pool");
        assert_eq!(rack_after_undo.groove.active, None);
        let kick_data = read(&mut app, kick);
        assert_eq!(kick_data.track_bits[0] & 0b1_1111, 0b0_1001, "kick back on step 3");
        assert_eq!(kick_data.chord_snapshot.delays[3], vec![0.9]);
        assert_eq!(kick_data.chord_snapshot.delays[0], vec![0.05]);
        let hat_data = read(&mut app, hat);
        assert_eq!(hat_data.track_params.swing, 60.0, "swing restored");
        assert_eq!(hat_data.step_data[1][StepParam::Delay.index()], 0.1, "Delay restored");

        assert!(matches!(
            crate::app::edit::redo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        quantized(&mut app);

        // Without quantizing, the groove is only added: activating it over
        // its own unquantized source would double the feel.
        let second = app
            .extract_rack_groove_recorded(group_id, &RackGrooveExtractRequest {
                quantize_source: false,
                ..Default::default()
            })
            .expect("second groove");
        assert_ne!(second, groove_id);
        assert_eq!(app.grooves.len(), 2);
        assert_eq!(rack(&app).groove.active, Some(groove_id));
        app.set_rack_active_groove_recorded(group_id, None, Some(second))
            .expect("pick the second groove");
        assert!(app.set_rack_active_groove_recorded(group_id, None, Some(99)).is_err());
        assert!(matches!(
            crate::app::edit::undo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(rack(&app).groove.active, Some(groove_id));
        graph.process_block();
    }

    /// Re-extracting from a rack that already plays a groove reads the
    /// groove's pocket, not the (straightened) pattern: the quantized source
    /// re-extracts to the same feel instead of a flat groove. Extract with
    /// Quantize also activates the new groove at neutral settings, so a
    /// bypassed or rescaled rack does not end up playing straight.
    #[test]
    fn extract_groove_reads_the_playing_groove_and_activates_it_neutral() {
        use crate::app::rack_grooves::RackGrooveExtractRequest;
        use crate::groove::RackGrooveSettings;
        use crate::sequencer::StepParam;

        let graph = TestLiveGraph::new("drum-rack-groove-reextract-test", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        let (group_id, _) = app.create_drum_rack_recorded(None).expect("rack");
        let hat = app.graph_controller().add_blank_sampler_track().expect("hat track");
        app.assign_rack_pad_track_recorded(group_id, 42, hat).expect("hat pad");
        let mut scenes = app.capture_synchronized_scene_structure_state().expect("scenes");
        let mut hat_data = scenes.effective_track_pattern(hat).expect("hat pattern");
        hat_data.clear_step_content();
        for step in 0..16usize {
            hat_data.track_bits[0] |= 1 << step;
            if step % 2 == 1 {
                hat_data.step_data[step][StepParam::Delay.index()] = 0.3;
            }
        }
        assert!(scenes.save_effective_track_pattern(hat, hat_data));
        app.restore_scene_structure_state(&scenes).expect("install the take");
        let hat_row = |app: &App, id| {
            crate::groove::pool_groove(&app.grooves, id)
                .and_then(|groove| groove.pad_row(42))
                .map(|row| row.slots.iter().map(|slot| slot.offset).collect::<Vec<_>>())
                .expect("hat row")
        };

        let first = app
            .extract_rack_groove_recorded(group_id, &RackGrooveExtractRequest::default())
            .expect("first groove");
        assert!((hat_row(&app, first)[1] - 0.3).abs() < 1e-5, "late off-beats");
        // Swing a grooved member never plays: it must not leak into the
        // re-extraction below.
        let mut scenes = app.capture_synchronized_scene_structure_state().expect("scenes");
        let mut hat_data = scenes.effective_track_pattern(hat).expect("hat pattern");
        hat_data.track_params.swing = 66.0;
        assert!(scenes.save_effective_track_pattern(hat, hat_data));
        app.restore_scene_structure_state(&scenes).expect("stray swing");

        let second = app
            .extract_rack_groove_recorded(group_id, &RackGrooveExtractRequest::default())
            .expect("second groove");
        let (a, b) = (hat_row(&app, first), hat_row(&app, second));
        assert!(
            a.iter().zip(&b).all(|(a, b)| (a - b).abs() < 1e-5),
            "the quantized source re-extracts to the same pocket: {a:?} vs {b:?}"
        );

        // A bypassed, rescaled rack: Quantize still leaves it audible, as
        // extracted.
        app.set_rack_groove_scale_recorded(group_id, None, 2.0).expect("scale");
        app.set_rack_groove_pad_enabled_recorded(group_id, None, 42, false)
            .expect("exclude the hat");
        app.set_rack_groove_enabled_recorded(group_id, None, false).expect("bypass");
        let third = app
            .extract_rack_groove_recorded(group_id, &RackGrooveExtractRequest::default())
            .expect("third groove");
        let rack = app.groups[0].rack.clone().expect("rack config");
        assert_eq!(
            rack.groove,
            RackGrooveSettings {
                active: Some(third),
                ..RackGrooveSettings::default()
            }
        );
        graph.process_block();
    }

    /// Extracting from a clip that is not playing straightens THAT clip and
    /// gives it the new groove; the playing clip keeps the rack's.
    #[test]
    fn extract_groove_from_a_clip_grooves_that_clip() {
        use crate::app::rack_grooves::{GrooveExtractSource, RackGrooveExtractRequest};
        use crate::sequencer::StepParam;

        let graph = TestLiveGraph::new("drum-rack-clip-groove-extract-test", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        let (group_id, _) = app.create_drum_rack_recorded(None).expect("rack");
        let hat = app.graph_controller().add_blank_sampler_track().expect("hat track");
        app.assign_rack_pad_track_recorded(group_id, 42, hat).expect("hat pad");
        let mut scenes = app.capture_synchronized_scene_structure_state().expect("scenes");
        let mut hat_data = scenes.effective_track_pattern(hat).expect("hat pattern");
        hat_data.clear_step_content();
        for step in [0usize, 1, 2, 3] {
            hat_data.track_bits[0] |= 1 << step;
            hat_data.step_data[step][StepParam::Delay.index()] = 0.2;
        }
        assert!(scenes.save_effective_track_pattern(hat, hat_data));
        app.restore_scene_structure_state(&scenes).expect("install the take");
        app.convert_rack_to_clips_recorded(group_id).expect("clips");
        let first = app.current_rack_clip(group_id).expect("the scene's clip");
        let second = app.save_rack_clip_as_recorded(group_id, "Chorus").expect("second clip");
        app.set_current_rack_clip_recorded(group_id, Some(second)).expect("play the chorus");

        let groove = app
            .extract_rack_groove_recorded(group_id, &RackGrooveExtractRequest {
                source: GrooveExtractSource::Clip(first),
                ..Default::default()
            })
            .expect("groove");
        let rack = app.groups[0].rack.clone().expect("rack config");
        assert_eq!(rack.clip_groove(first).and_then(|own| own.active), Some(groove));
        assert!(rack.clip_groove(second).is_none(), "the playing clip keeps the rack's");
        assert_eq!(rack.groove.active, None);
        graph.process_block();
    }

    /// eseq-vum0: a scene push performed during an arrangement take lands on
    /// the push lane as one region (target scene + curve); a later take's
    /// push replaces only the span it covers, trimming what straddles it.
    #[test]
    fn capture_records_scene_pushes_onto_the_push_lane() {
        use crate::app::song_capture::ScenePushStep::{Begin, End, Value};
        let graph = TestLiveGraph::new("scene-push-capture", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        app.graph_controller().add_blank_sampler_track().unwrap();
        let second = app
            .apply_recorded_scene_structure_mutation("Create scene", |app| {
                Ok(crate::app::test_rig::new_scene(app))
            })
            .unwrap();

        app.begin_song_capture_take(0.0);
        app.record_scene_push_at(Begin { target_scene: second, value: 0.0 }, 4.0);
        app.record_scene_push_at(Value(0.5), 5.0);
        app.record_scene_push_at(Value(1.0), 6.0);
        app.record_scene_push_at(End, 8.0);
        app.finish_song_capture_take(16.0).expect("commit");

        let arrangement = app.state.committed_arrangement().expect("arrangement");
        assert_eq!(arrangement.push_lane.len(), 1);
        let push = &arrangement.push_lane[0];
        assert_eq!((push.start_beat, push.end_beat, push.target_scene), (4.0, 8.0, second));
        assert!((push.value_at(5.0) - 0.5).abs() < 1.0e-6);
        assert_eq!(push.value_at(7.5), 1.0);

        // Overdub inside the first push: it splits around the new one, and
        // the tail keeps its curve.
        app.begin_song_capture_take(0.0);
        app.record_scene_push_at(Begin { target_scene: 0, value: 1.0 }, 5.0);
        app.record_scene_push_at(End, 6.0);
        app.finish_song_capture_take(10.0).expect("commit 2");
        let arrangement = app.state.committed_arrangement().expect("arrangement");
        let lane: Vec<(f64, f64, usize)> = (arrangement.push_lane.iter())
            .map(|push| (push.start_beat, push.end_beat, push.target_scene))
            .collect();
        assert_eq!(lane, vec![(4.0, 5.0, second), (5.0, 6.0, 0), (6.0, 8.0, second)]);
        assert_eq!(arrangement.push_lane[2].value_at(7.0), 1.0, "the tail keeps its curve");

        // A push held through Stop ends at Stop.
        app.begin_song_capture_take(0.0);
        app.record_scene_push_at(Begin { target_scene: 0, value: 0.5 }, 12.0);
        app.finish_song_capture_take(14.0).expect("commit 3");
        let arrangement = app.state.committed_arrangement().expect("arrangement");
        let last = arrangement.push_lane.last().expect("the held push");
        assert_eq!((last.start_beat, last.end_beat), (12.0, 14.0));
        graph.process_block();
    }

    /// The record clock is re-anchored by every audio callback, so a push
    /// step can be stamped slightly before the one it follows. The recording
    /// must survive that: Stop used to reject the whole pass.
    #[test]
    fn a_push_stamped_backwards_by_the_clock_does_not_lose_the_recording() {
        use crate::app::song_capture::ScenePushStep::{Begin, End, Value};
        let graph = TestLiveGraph::new("scene-push-backwards", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        app.graph_controller().add_blank_sampler_track().unwrap();
        let second = app
            .apply_recorded_scene_structure_mutation("Create scene", |app| {
                Ok(crate::app::test_rig::new_scene(app))
            })
            .unwrap();
        app.begin_song_capture_take(0.0);
        app.record_scene_push_at(Begin { target_scene: second, value: 0.0 }, 4.0);
        app.record_scene_push_at(Value(0.5), 5.0);
        app.record_scene_push_at(Value(0.1), 4.99);
        app.record_scene_push_at(Value(1.0), 6.0);
        app.record_scene_push_at(End, 5.995);
        app.finish_song_capture_take(16.0).expect("commit");
        let arrangement = app.state.committed_arrangement().expect("arrangement");
        assert_eq!(arrangement.push_lane.len(), 1);
        assert_eq!(arrangement.push_lane[0].end_beat, 6.0);
        graph.process_block();
    }

    /// eseq-vum0: a recorded push replays through the live push path — the
    /// effect morphs toward the target scene by the curve, lets go after the
    /// region, and a held live gesture wins over the recording.
    #[test]
    fn arrangement_replays_recorded_scene_pushes() {
        use crate::app::song_capture::ScenePushStep::{Begin, End, Value};
        use crate::quantized_launch::PatternLaunchTarget;
        let graph = TestLiveGraph::new("scene-push-replay", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        let track = app.graph_controller().add_blank_sampler_track().unwrap();
        app.add_builtin_effect_sync(track, "Filter").unwrap();
        let desc = app.graph.effect_descriptors[track][0].params[0].clone();
        let lo = desc.min + (desc.max - desc.min) * 0.2;
        let hi = desc.min + (desc.max - desc.min) * 0.8;
        let set = |app: &mut App, value: f32| {
            crate::app::command::apply_command(app, crate::app::command::AppCommand::SetEffectParam {
                track, slot_idx: 0, param_idx: 0, value,
            });
        };
        set(&mut app, lo);
        let second = app
            .apply_recorded_scene_structure_mutation("Create scene", |app| {
                Ok(crate::app::test_rig::new_scene(app))
            })
            .unwrap();
        app.apply_pattern_launch(&PatternLaunchTarget::Scene { scene: second }).unwrap();
        set(&mut app, hi);
        app.apply_pattern_launch(&PatternLaunchTarget::Scene { scene: 0 }).unwrap();

        app.begin_song_capture_take(0.0);
        app.record_scene_push_at(Begin { target_scene: second, value: 0.0 }, 4.0);
        app.record_scene_push_at(Value(1.0), 6.0);
        app.record_scene_push_at(End, 8.0);
        app.finish_song_capture_take(16.0).expect("commit");
        // Capture stop / punch-out clears the scene latch taken during setup so
        // the committed arrangement owns playback (song_transport.rs).
        app.state.clear_song_manual_latch();

        let value = |app: &App| app.effective_slot_param_value(track, 0, 0).unwrap();
        app.drive_arrangement_scene_push(Some(2.0));
        assert!((value(&app) - lo).abs() < 1.0e-4, "before the push");
        app.drive_arrangement_scene_push(Some(5.0));
        let mid = value(&app);
        assert!(mid > lo + 1.0e-3 && mid < hi - 1.0e-3, "half way: {mid}");
        app.drive_arrangement_scene_push(Some(7.0));
        assert!((value(&app) - hi).abs() < 1.0e-3, "fully pushed");
        app.drive_arrangement_scene_push(Some(9.0));
        assert!((value(&app) - lo).abs() < 1.0e-4, "released after the region");

        app.drive_arrangement_scene_push(Some(7.0));
        app.begin_scene_push(second, 0.0);
        app.drive_arrangement_scene_push(Some(7.5));
        assert!((value(&app) - lo).abs() < 1.0e-4, "the live gesture wins");
        app.end_scene_push();
        app.drive_arrangement_scene_push(None);
        assert!((value(&app) - lo).abs() < 1.0e-4, "stopped: nothing pushed");
        graph.process_block();
    }

    /// docs/arrangement-automation-spec.md §2: automation plays only inside
    /// its span and only while the arrangement has the track, never writes
    /// the pattern's own value, and a held push outranks it.
    #[test]
    fn automation_plays_inside_its_span_and_leaves_the_pattern_alone() {
        use crate::quantized_launch::PatternLaunchTarget;
        use crate::sequencer::ScenePushPoint;
        const CUTOFF: usize = 2;
        let graph = TestLiveGraph::new("automation-replay", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        let track = app.graph_controller().add_blank_sampler_track().unwrap();
        app.add_builtin_effect_sync(track, "Filter").unwrap();
        let desc = app.graph.effect_descriptors[track][0].params[CUTOFF].clone();
        let at = |fraction: f32| desc.min + (desc.max - desc.min) * fraction;
        // Along the ramp, in even steps on the knob's own scale.
        let ramp = |t: f32| at(0.4) * (at(0.8) / at(0.4)).powf(t);
        let near = |a: f32, b: f32| (a - b).abs() < (desc.max - desc.min) * 1.0e-4;
        let set = |app: &mut App, value: f32| {
            crate::app::command::apply_command(app, crate::app::command::AppCommand::SetEffectParam {
                track, slot_idx: 0, param_idx: CUTOFF, value,
            });
        };
        set(&mut app, at(0.2));
        let second = app
            .apply_recorded_scene_structure_mutation("Create scene", |app| {
                Ok(crate::app::test_rig::new_scene(app))
            })
            .unwrap();
        app.apply_pattern_launch(&PatternLaunchTarget::Scene { scene: second }).unwrap();
        set(&mut app, at(0.9));
        app.apply_pattern_launch(&PatternLaunchTarget::Scene { scene: 0 }).unwrap();
        app.state.clear_song_manual_latch();

        // Named with a slot it is not in: found on the track by its name.
        let target = crate::process::ParamTarget::EffectParam {
            slot: 3,
            effect: "filter".into(),
            param: desc.name.clone(),
            param_id: None,
        };
        let points = vec![
            ScenePushPoint { beat: 0.0, value: at(0.4) },
            ScenePushPoint { beat: 4.0, value: at(0.8) },
        ];
        app.automation_write(track, &target, (4.0, 8.0), points).unwrap();

        let value = |app: &App| app.effective_slot_param_value(track, 0, CUTOFF).unwrap();
        let stored = |app: &App| app.state.pattern.effect_chains[track][0].defaults.get(CUTOFF);
        app.drive_arrangement_automation(Some(3.9));
        assert!(near(value(&app), at(0.2)), "before the span the pattern plays");
        app.drive_arrangement_automation(Some(6.0));
        assert!(near(value(&app), ramp(0.5)), "half way along the ramp");
        assert!(near(stored(&app), at(0.2)), "the pattern's own value is untouched");

        // Editing the pattern under automation is not heard until it ends.
        set(&mut app, at(0.3));
        assert!(near(value(&app), ramp(0.5)));
        app.drive_arrangement_automation(Some(8.0));
        assert!(near(value(&app), at(0.3)), "then the edited pattern takes over");

        // A held push outranks it, and it comes back after.
        app.drive_arrangement_automation(Some(6.0));
        app.begin_scene_push(second, 1.0);
        app.drive_arrangement_automation(Some(6.5));
        assert!(near(value(&app), at(0.9)), "the push wins");
        app.end_scene_push();
        assert!(near(value(&app), ramp(0.625)), "automation again");

        // A pattern launched by hand takes the track off the arrangement.
        app.state.latch_song_manual_override([track]);
        app.drive_arrangement_automation(Some(6.0));
        assert!(near(value(&app), at(0.3)), "launched: the pattern's own value");
        app.state.clear_song_manual_latch();
        app.drive_arrangement_automation(Some(6.0));
        assert!(near(value(&app), ramp(0.5)));
        app.drive_arrangement_automation(None);
        assert!(near(value(&app), at(0.3)), "stopped");

        for _ in 0..2 {
            assert!(matches!(
                crate::app::edit::undo(&mut app),
                crate::app::history::HistoryReplay::Applied(_)
            ));
        }
        app.drive_arrangement_automation(Some(6.0));
        assert!(near(value(&app), at(0.2)), "undo takes the automation away");
        graph.process_block();
    }

    /// A knob moved during a take is automation from there on, over the copies
    /// of the clip it is let go under and until it is moved again, in what is
    /// heard and in what Stop writes; the pattern keeps its value and one undo
    /// takes it all back.
    #[test]
    fn a_recorded_knob_holds_over_copies_of_its_clip_and_spares_the_pattern() {
        use crate::sequencer::{ArrClip, ClipId};
        use std::time::Instant;
        const CUTOFF: usize = 2;
        let graph = TestLiveGraph::new("automation-record", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        let track = app.graph_controller().add_blank_sampler_track().unwrap();
        app.add_builtin_effect_sync(track, "Filter").unwrap();
        let pattern = app.state.effective_track_pattern_id(track).unwrap().0;
        app.edit_arrangement("Clips", |arrangement, _| {
            arrangement.track_lanes[track] = [(0.0, 8.0), (8.0, 16.0)]
                .map(|(start, end)| ArrClip::new(ClipId(start as u64 + 100), start, end, Some(pattern)))
                .to_vec();
            arrangement.next_clip_id = 200;
            Ok(())
        })
        .unwrap();
        let target = app.effect_automation_target(track, 0, CUTOFF).unwrap();
        let before = app.state.pattern.effect_chains[track][0].defaults.get(CUTOFF);
        let heard = |app: &mut App, beat: f64| {
            app.drive_arrangement_automation(Some(beat));
            app.effective_slot_param_value(track, 0, CUTOFF).unwrap()
        };
        let now = Instant::now();
        assert!(!app.record_automation(track, &target, 500.0, now), "no take is recording");

        app.begin_song_capture_take(0.0);
        app.song_transport_mode = crate::app::song_transport::SongTransportMode::ArrangementCapture;
        for (beat, value) in [(2.0, 200.0), (2.05, 400.0), (4.0, 3_000.0)] {
            assert!(app.record_automation_at(track, &target, value, beat, now));
        }
        assert_eq!(heard(&mut app, 4.0), 3_000.0);
        app.release_automation_at(true, 4.0);
        assert_eq!(heard(&mut app, 7.9), 3_000.0, "let go, it holds");
        let schedule = app.automation_heard(Vec::new(), app.held_automation());
        assert_eq!((schedule[0].2[0].start_beat, schedule[0].2[0].end_beat), (2.0, 16.0));
        assert_eq!(heard(&mut app, 8.0), 3_000.0, "on into the clip's copy");

        // Grabbed again in the next clip, still held at Stop.
        assert!(app.record_automation_at(track, &target, 80.0, 9.0, now));
        assert_eq!(heard(&mut app, 9.0), 80.0);
        app.song_transport_mode = crate::app::song_transport::SongTransportMode::SongPlayback;
        let undo_len = app.history.undo_len();
        app.finish_song_capture_take(10.0).unwrap();
        assert_eq!(app.history.undo_len(), undo_len + 1);

        let arrangement = app.state.committed_arrangement().unwrap();
        let lane = arrangement.automation_lane(track, &target).unwrap();
        let spans: Vec<_> = lane.spans.iter().map(|span| (span.start_beat, span.end_beat)).collect();
        assert_eq!(spans, [(2.0, 9.0), (9.0, 16.0)]);
        for (beat, value) in [(2.0, 200.0), (3.0, 400.0), (3.98, 400.0), (4.0, 3_000.0), (7.0, 3_000.0), (15.0, 80.0)] {
            let played = lane.value_at(beat).unwrap();
            assert!((played / value - 1.0).abs() < 0.02, "beat {beat}: {played}");
        }
        assert_eq!(app.state.pattern.effect_chains[track][0].defaults.get(CUTOFF), before);
        assert!(!app.state.pattern.effect_chains[track][0].plocks.has_any_plock());

        // By hand over the automation: held until Back to Arrangement.
        assert_eq!(heard(&mut app, 1.0), before);
        assert!(!app.override_automation(track, &target, 50.0), "nothing plays there");
        assert_eq!(heard(&mut app, 5.0), 3_000.0);
        assert!(app.override_automation(track, &target, 50.0));
        assert_eq!(heard(&mut app, 5.5), 50.0);
        assert_eq!(heard(&mut app, 1.5), before, "only where automation plays");
        assert_eq!(app.arrangement_overrides()[track], -2);
        app.back_to_song().unwrap();
        assert_eq!(heard(&mut app, 6.0), 3_000.0);

        crate::app::edit::undo(&mut app);
        assert!(app.state.committed_arrangement().unwrap().automation.is_empty());
        app.drive_arrangement_automation(None);
        graph.process_block();
    }

    /// Let go, a recorded knob holds from clip to clip while their own value
    /// for it stays the same, whatever the automation has made of it; a
    /// pattern set otherwise gets its value back, and automation further on
    /// is kept.
    #[test]
    fn a_recorded_knob_holds_until_a_clip_sets_it_otherwise() {
        use crate::sequencer::{ArrClip, ClipId, ScenePushPoint};
        use std::time::Instant;
        const CUTOFF: usize = 2;
        let graph = TestLiveGraph::new("automation-hold", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        let track = app.graph_controller().add_blank_sampler_track().unwrap();
        app.add_builtin_effect_sync(track, "Filter").unwrap();
        let set = |app: &mut App, value: f32| {
            crate::app::command::apply_command(app, crate::app::command::AppCommand::SetEffectParam {
                track, slot_idx: 0, param_idx: CUTOFF, value,
            });
        };
        set(&mut app, 200.0);
        let first = app.state.effective_track_pattern_id(track).unwrap().0;
        let scene = app
            .apply_recorded_scene_structure_mutation("Create scene", |app| Ok(crate::app::test_rig::new_scene(app)))
            .unwrap();
        app.apply_pattern_launch(&crate::quantized_launch::PatternLaunchTarget::Scene { scene }).unwrap();
        set(&mut app, 900.0);
        let second = app.state.effective_track_pattern_id(track).unwrap().0;
        let clips = |app: &mut App, patterns: &[u64]| {
            let patterns = patterns.to_vec();
            app.edit_arrangement("Clips", move |arrangement, _| {
                arrangement.track_lanes[track] = (patterns.iter().enumerate())
                    .map(|(at, id)| {
                        let start = at as f64 * 4.0;
                        ArrClip::new(ClipId(100 + at as u64), start, start + 4.0, Some(*id))
                    })
                    .collect();
                arrangement.next_clip_id = 200;
                arrangement.automation.clear();
                Ok(())
            })
            .unwrap();
        };
        let target = app.effect_automation_target(track, 0, CUTOFF).unwrap();
        // Move the knob at beat 5, let go at 6 and stop at 7.
        let recorded = |app: &mut App| -> Vec<(f64, f64)> {
            app.begin_song_capture_take(0.0);
            app.song_transport_mode = crate::app::song_transport::SongTransportMode::ArrangementCapture;
            assert!(app.record_automation_at(track, &target, 3_000.0, 5.0, Instant::now()));
            app.release_automation_at(true, 6.0);
            app.song_transport_mode = crate::app::song_transport::SongTransportMode::SongPlayback;
            app.finish_song_capture_take(7.0).unwrap();
            let arrangement = app.state.committed_arrangement().unwrap();
            let lane = arrangement.automation_lane(track, &target).unwrap();
            lane.spans.iter().map(|span| (span.start_beat, span.end_beat)).collect()
        };
        clips(&mut app, &[first; 5]);
        assert_eq!(recorded(&mut app), [(5.0, 20.0)], "over every copy, past Stop");
        clips(&mut app, &[first, first, first, second, first]);
        assert_eq!(recorded(&mut app), [(5.0, 12.0)], "to the clip that sets it otherwise");

        clips(&mut app, &[first; 5]);
        let points = vec![ScenePushPoint { beat: 0.0, value: 80.0 }];
        app.automation_write(track, &target, (14.0, 18.0), points).unwrap();
        assert_eq!(recorded(&mut app), [(5.0, 14.0), (14.0, 18.0)], "automation further on is kept");
        graph.process_block();
    }

    /// A group is automated through its bus: a knob recorded on it holds to
    /// the end of the last clip on its tracks, plays over what the scenes
    /// set (a scene change does not knock it out), and one undo takes it back.
    #[test]
    fn a_groups_bus_effect_is_recorded_and_played_over_the_scenes() {
        use crate::sequencer::{ArrClip, ClipId};
        use std::time::Instant;
        const CUTOFF: usize = 2;
        let graph = TestLiveGraph::new("group-automation", 64, 44_100, 3);
        let mut app = test_app_for_live_graph(&graph, 0);
        for _ in 0..2 {
            app.graph_controller().add_blank_sampler_track().unwrap();
        }
        let loose = app.add_bus_channel("Loose");
        let bus = app.group_tracks_recorded(vec![0, 1]).unwrap();
        let index = app.buses.iter().position(|entry| entry.id == bus).unwrap();
        app.add_builtin_bus_effect_sync(index, "Filter").unwrap();
        app.set_bus_effect_param(index, 0, CUTOFF, 500.0).unwrap();
        let clip = |app: &App, track: usize, end: f64| {
            let pattern = app.state.effective_track_pattern_id(track).unwrap().0;
            vec![ArrClip::new(ClipId(track as u64 + 100), 0.0, end, Some(pattern))]
        };
        let lanes = [clip(&app, 0, 4.0), clip(&app, 1, 8.0)];
        app.edit_arrangement("Clips", |arrangement, _| {
            for (track, clips) in lanes.into_iter().enumerate() {
                arrangement.track_lanes[track] = clips;
            }
            arrangement.next_clip_id = 200;
            Ok(())
        })
        .unwrap();
        let target = app.effect_automation_target(bus, 0, CUTOFF).unwrap();
        let volume = crate::process::ParamTarget::TrackVolume;
        assert!(!app.record_automation_at(loose, &volume, 0.5, 2.0, Instant::now()));
        assert!(app.automation_write(loose, &volume, (0.0, 1.0), vec![]).is_err(), "no group has it");
        let heard = |app: &mut App, beat: f64| {
            app.drive_arrangement_automation(Some(beat));
            app.effective_bus_slot_param_value(index, 0, CUTOFF).unwrap()
        };

        app.begin_song_capture_take(0.0);
        app.song_transport_mode = crate::app::song_transport::SongTransportMode::ArrangementCapture;
        assert!(app.record_automation_at(bus, &target, 3_000.0, 2.0, Instant::now()));
        app.release_automation_at(true, 2.5);
        assert_eq!(heard(&mut app, 6.0), 3_000.0, "past the first track's clip");
        app.song_transport_mode = crate::app::song_transport::SongTransportMode::SongPlayback;
        app.finish_song_capture_take(10.0).unwrap();
        let arrangement = app.state.committed_arrangement().unwrap();
        let spans: Vec<_> = (arrangement.automation_lane(bus, &target).unwrap().spans.iter())
            .map(|span| (span.start_beat, span.end_beat))
            .collect();
        assert_eq!(spans, [(2.0, 8.0)]);
        assert_eq!(heard(&mut app, 1.0), 500.0);
        assert_eq!(heard(&mut app, 3.0), 3_000.0);

        // What a scene change sets is stored, and heard once the span ends.
        app.set_bus_effect_param(index, 0, CUTOFF, 900.0).unwrap();
        assert_eq!(app.effective_bus_slot_param_value(index, 0, CUTOFF), Some(3_000.0));
        assert_eq!(heard(&mut app, 8.0), 900.0);

        // One member taken off the arrangement leaves the group on it.
        app.state.latch_song_manual_override([0]);
        assert_eq!(heard(&mut app, 3.0), 3_000.0);
        app.state.clear_song_manual_latch();

        // By hand over it, handed back for this group alone.
        assert!(app.override_automation(bus, &target, 50.0));
        assert_eq!(heard(&mut app, 4.0), 50.0);
        assert!(app.automation_overridden(bus));
        app.release_automation_overrides(Some(bus.into()));
        assert_eq!(heard(&mut app, 4.0), 3_000.0);

        crate::app::edit::undo(&mut app);
        assert!(app.state.committed_arrangement().unwrap().automation.is_empty());
        app.drive_arrangement_automation(None);
        graph.process_block();
    }

    /// The cost of 32 curves moving at once, per control tick:
    /// `cargo nextest run -p sequencer --lib --release --run-ignored only -E 'test(moving_automation_cost)' --no-capture`
    #[test]
    #[ignore = "a measurement, not a check"]
    fn moving_automation_cost() {
        use crate::sequencer::ScenePushPoint;
        let graph = TestLiveGraph::new("automation-cost", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        for _ in 0..16 {
            let track = app.graph_controller().add_blank_sampler_track().unwrap();
            for name in ["Filter", "Filter"] {
                app.add_builtin_effect_sync(track, name).unwrap();
            }
            for slot in 0..2 {
                let target = app.effect_automation_target(track, slot, 2).unwrap();
                let points = [(0.0, 200.0), (64.0, 8_000.0)]
                    .map(|(beat, value)| ScenePushPoint { beat, value });
                app.automation_write(track, &target, (0.0, 64.0), points.to_vec()).unwrap();
            }
        }
        let time = |label: &str, run: &mut dyn FnMut(usize)| {
            let mut took: Vec<_> = (0..600)
                .map(|tick| {
                    let start = std::time::Instant::now();
                    run(tick);
                    start.elapsed()
                })
                .collect();
            took.sort();
            println!("{label}: median {:?}, p99 {:?}", took[300], took[594]);
        };
        time("moving", &mut |tick| {
            app.drive_arrangement_automation(Some(tick as f64 * 0.03));
            graph.process_block();
        });
        time("still", &mut |_| {
            app.drive_arrangement_automation(Some(20.0));
            graph.process_block();
        });
        time("stopped", &mut |_| {
            app.drive_arrangement_automation(None);
            graph.process_block();
        });
        time("knob dots", &mut |_| {
            assert_eq!(app.automated_params().len(), 32);
        });
    }

    /// The lane draws the patterns' values wherever nothing is automated, so
    /// editing a pattern moves the line at every clip of it; its edits write
    /// automation and leave the patterns alone.
    #[test]
    fn the_automation_lane_shows_the_patterns_and_edits_over_them() {
        use crate::app::automation_lane::CurveEdit;
        use crate::sequencer::{ArrClip, ClipId};
        const CUTOFF: usize = 2;
        let graph = TestLiveGraph::new("automation-lane", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        let track = app.graph_controller().add_blank_sampler_track().unwrap();
        app.add_builtin_effect_sync(track, "Filter").unwrap();
        let set = |app: &mut App, value: f32| {
            crate::app::command::apply_command(app, crate::app::command::AppCommand::SetEffectParam {
                track, slot_idx: 0, param_idx: CUTOFF, value,
            });
        };
        set(&mut app, 200.0);
        let first = app.state.effective_track_pattern_id(track).unwrap().0;
        let scene = app
            .apply_recorded_scene_structure_mutation("Create scene", |app| Ok(crate::app::test_rig::new_scene(app)))
            .unwrap();
        app.apply_pattern_launch(&crate::quantized_launch::PatternLaunchTarget::Scene { scene }).unwrap();
        set(&mut app, 900.0);
        let second = app.state.effective_track_pattern_id(track).unwrap().0;
        assert_ne!(first, second);
        app.edit_arrangement("Clips", |arrangement, _| {
            arrangement.track_lanes[track] = [first, second, first]
                .iter()
                .enumerate()
                .map(|(at, id)| {
                    let start = at as f64 * 8.0;
                    ArrClip::new(ClipId(100 + at as u64), start, start + 8.0, Some(*id))
                })
                .collect();
            arrangement.next_clip_id = 200;
            arrangement.end_beat = 24.0;
            Ok(())
        })
        .unwrap();

        let target = app.effect_automation_target(track, 0, CUTOFF).unwrap();
        assert!(app.automation_options(track).iter().any(|option| option.target == target));
        app.show_automation(track, &target);
        let line = |app: &App| -> Vec<(f64, f64, f32)> {
            let view = app.automation_lane_view(track, None).unwrap();
            view.base.iter().map(|base| (base.start_beat, base.end_beat, base.value)).collect()
        };
        assert_eq!(line(&app), [(0.0, 8.0, 200.0), (8.0, 16.0, 900.0), (16.0, 24.0, 200.0)]);
        set(&mut app, 700.0);
        assert_eq!(line(&app)[1], (8.0, 16.0, 700.0), "the pattern being edited");
        app.apply_pattern_launch(&crate::quantized_launch::PatternLaunchTarget::Scene { scene: 0 }).unwrap();
        set(&mut app, 300.0);
        assert_eq!(line(&app), [(0.0, 8.0, 300.0), (8.0, 16.0, 700.0), (16.0, 24.0, 300.0)]);

        // Dragging the line automates that clip, from the pattern's value.
        app.edit_shown_automation(track, CurveEdit::AddPoint { beat: 12.0, value: 1_400.0 }).unwrap();
        let spans = |app: &App| app.automation_lane_view(track, None).unwrap().spans;
        let points = |app: &App| -> Vec<(f64, f32)> {
            spans(app)[0].points.iter().map(|point| (point.beat, point.value)).collect()
        };
        assert_eq!(line(&app), [(0.0, 8.0, 300.0), (16.0, 24.0, 300.0)]);
        assert_eq!(points(&app), [(0.0, 700.0), (4.0, 1_400.0)]);
        app.edit_shown_automation(track, CurveEdit::AddPoint { beat: 14.0, value: 500.0 }).unwrap();
        let span = spans(&app)[0].id;
        // A point stays between its neighbours, and inside the range.
        app.edit_shown_automation(track, CurveEdit::MovePoint { span, index: 1, beat: 30.0, value: 1.0e9 }).unwrap();
        let top = app.graph.effect_descriptors[track][0].params[CUTOFF].max;
        assert_eq!(points(&app), [(0.0, 700.0), (6.0, top), (6.0, 500.0)]);
        app.edit_shown_automation(track, CurveEdit::DeletePoint { span, index: 1 }).unwrap();
        assert_eq!(points(&app), [(0.0, 700.0), (6.0, 500.0)]);
        app.edit_shown_automation(track, CurveEdit::Clear { start: 8.0, end: 12.0 }).unwrap();
        assert_eq!(line(&app)[1], (8.0, 12.0, 700.0), "a cleared stretch is the pattern's again");
        while let Some(span) = spans(&app).first().cloned() {
            app.edit_shown_automation(track, CurveEdit::DeletePoint { span: span.id, index: 0 }).unwrap();
        }
        assert_eq!(line(&app)[1], (8.0, 16.0, 700.0), "the last point takes the span along");
        assert_eq!(app.state.pattern.effect_chains[track][0].defaults.get(CUTOFF), 300.0);
        graph.process_block();
    }

    /// A pattern launched while recording ends the held value, and a value
    /// set before a take's first note carries through that take.
    #[test]
    fn a_recorded_knob_follows_the_takes_own_clips() {
        use crate::record_quantize::RecordQuantize;
        use std::time::Instant;
        const CUTOFF: usize = 2;
        let graph = TestLiveGraph::new("automation-record-take", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        let track = app.graph_controller().add_blank_sampler_track().unwrap();
        app.add_builtin_effect_sync(track, "Filter").unwrap();
        app.edit_arrangement("Length", |arrangement, _| {
            arrangement.end_beat = 32.0;
            Ok(())
        })
        .unwrap();
        let target = app.effect_automation_target(track, 0, CUTOFF).unwrap();
        app.begin_song_capture_take(0.0);
        app.song_transport_mode = crate::app::song_transport::SongTransportMode::ArrangementCapture;
        assert!(app.record_automation_at(track, &target, 90.0, 1.0, Instant::now()));
        app.release_automation_at(true, 1.5);
        assert!(app.take_record_note_at_beats(track, 2.0, 0.0, 8.0, RecordQuantize::Off));
        app.song_transport_mode = crate::app::song_transport::SongTransportMode::SongPlayback;
        app.finish_song_capture_take(6.0).unwrap();
        let arrangement = app.state.committed_arrangement().unwrap();
        let clip = &arrangement.track_lanes[track][0];
        assert!(clip.take_id.is_some());
        let span = &arrangement.automation_lane(track, &target).unwrap().spans[0];
        assert_eq!((span.start_beat, span.end_beat), (1.0, clip.end_beat));

        app.begin_song_capture_take(0.0);
        app.song_transport_mode = crate::app::song_transport::SongTransportMode::ArrangementCapture;
        app.state.latch_song_manual_override([track]);
        assert!(app.record_automation_at(track, &target, 700.0, 12.0, Instant::now()));
        app.release_automation_at(true, 13.0);
        let event = |beat| crate::app::song_capture::CaptureLaunchEvent {
            beat,
            kind: crate::app::song_capture::CaptureLaunchKind::Release {
                tracks: vec![track], racks: Vec::new(), scene: false,
            },
        };
        app.drive_arrangement_automation(Some(20.0));
        assert_eq!(app.effective_slot_param_value(track, 0, CUTOFF), Some(700.0));
        app.song_capture_take.as_mut().unwrap().push_event(event(21.0));
        app.drive_arrangement_automation(Some(21.0));
        assert_ne!(app.effective_slot_param_value(track, 0, CUTOFF), Some(700.0));
        app.discard_song_capture_take();
        app.drive_arrangement_automation(None);
        graph.process_block();
    }

    /// The replay must not write over a p-lock that is in force: it holds
    /// from its step until the next trigger.
    #[test]
    fn automation_stays_quiet_while_a_plock_holds() {
        const CUTOFF: usize = 2;
        let graph = TestLiveGraph::new("automation-plock", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        let track = app.graph_controller().add_blank_sampler_track().unwrap();
        app.add_builtin_effect_sync(track, "Filter").unwrap();
        app.state.pattern.patterns[track].set_step_active(0, true);
        app.state.pattern.patterns[track].set_step_active(8, true);
        app.state.pattern.effect_chains[track][0].plocks.set(4, CUTOFF, 300.0);
        let cutoff = (
            crate::macro_engine::ParamScope::Track(track),
            crate::process::ParamTarget::EffectParam {
                slot: 0,
                effect: "Filter".into(),
                param: "cutoff".into(),
                param_id: None,
            },
        );
        for (step, holds) in [(0, false), (3, false), (4, true), (7, true), (8, false), (15, false)] {
            app.state.transport.track_playheads[track].store(step, Ordering::Relaxed);
            assert_eq!(app.plock_holds(&cutoff), holds, "step {step}");
        }
        graph.process_block();
    }

    /// Manual scene launch (`song_scene_latch`, Back to Arrangement lit)
    /// suspends the arrangement's scene lane and must suspend its recorded
    /// push lane too — including on group/bus effects — while keeping live
    /// scene pushes working and resuming replay once the latch clears.
    #[test]
    fn scene_latch_suspends_arrangement_scene_push_replay() {
        use crate::app::song_capture::ScenePushStep::{Begin, End, Value};
        use crate::quantized_launch::PatternLaunchTarget;
        let graph = TestLiveGraph::new("scene-push-latch", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        let track = app.graph_controller().add_blank_sampler_track().unwrap();
        app.graph_controller().add_blank_sampler_track().unwrap();
        let bus_id = app.group_tracks_recorded(vec![0, 1]).unwrap();
        let bus_idx = app.buses.iter().position(|bus| bus.id == bus_id).unwrap();
        app.add_builtin_effect_sync(track, "Filter").unwrap();
        app.add_builtin_bus_effect_sync(bus_idx, "OTT").unwrap();

        let track_desc = app.graph.effect_descriptors[track][0].params[0].clone();
        let track_lo = track_desc.min + (track_desc.max - track_desc.min) * 0.2;
        let track_hi = track_desc.min + (track_desc.max - track_desc.min) * 0.8;
        let bus_desc = app.buses[bus_idx].effect_descriptors[0].params[0].clone();
        let bus_lo = bus_desc.min + (bus_desc.max - bus_desc.min) * 0.2;
        let bus_hi = bus_desc.min + (bus_desc.max - bus_desc.min) * 0.8;

        let set_track = |app: &mut App, value: f32| {
            crate::app::command::apply_command(app, crate::app::command::AppCommand::SetEffectParam {
                track, slot_idx: 0, param_idx: 0, value,
            });
        };
        set_track(&mut app, track_lo);
        app.set_bus_effect_param(bus_idx, 0, 0, bus_lo).unwrap();
        let second = app
            .apply_recorded_scene_structure_mutation("Create scene", |app| {
                Ok(crate::app::test_rig::new_scene(app))
            })
            .unwrap();
        app.apply_pattern_launch(&PatternLaunchTarget::Scene { scene: second }).unwrap();
        set_track(&mut app, track_hi);
        app.set_bus_effect_param(bus_idx, 0, 0, bus_hi).unwrap();
        app.apply_pattern_launch(&PatternLaunchTarget::Scene { scene: 0 }).unwrap();

        app.begin_song_capture_take(0.0);
        app.record_scene_push_at(Begin { target_scene: second, value: 0.0 }, 4.0);
        app.record_scene_push_at(Value(1.0), 6.0);
        app.record_scene_push_at(End, 8.0);
        app.finish_song_capture_take(16.0).expect("commit");
        app.state.clear_song_manual_latch();
        assert!(!app.state.song_scene_latch(), "arrangement playback is unlatched");

        let track_val = |app: &App| app.effective_slot_param_value(track, 0, 0).unwrap();
        let bus_val = |app: &App| app.effective_bus_slot_param_value(bus_idx, 0, 0).unwrap();

        // Unlatched: arrangement push replays on both track and group bus FX.
        app.drive_arrangement_scene_push(Some(7.0));
        assert!((track_val(&app) - track_hi).abs() < 1.0e-3, "unlatched track pushed");
        assert!((bus_val(&app) - bus_hi).abs() < 1.0e-3, "unlatched bus pushed");

        // Manually launching a scene latches `song_scene_latch`, ending the
        // active replayed push and keeping subsequent ticks inside the push
        // region from morphing either FX.
        app.apply_pattern_launch(&PatternLaunchTarget::Scene { scene: 0 }).unwrap();
        assert!(app.state.song_scene_latch(), "manual scene launch sets scene latch");
        app.drive_arrangement_scene_push(Some(7.0));
        assert!((track_val(&app) - track_lo).abs() < 1.0e-4, "latched track restored to base");
        assert!((bus_val(&app) - bus_lo).abs() < 1.0e-4, "latched bus restored to base");
        app.drive_arrangement_scene_push(Some(6.5));
        assert!((track_val(&app) - track_lo).abs() < 1.0e-4, "latched track stays at base");
        assert!((bus_val(&app) - bus_lo).abs() < 1.0e-4, "latched bus stays at base");

        // A live scene push still works while scene-latched.
        app.begin_scene_push(second, 1.0);
        app.drive_arrangement_scene_push(Some(6.5));
        assert!((track_val(&app) - track_hi).abs() < 1.0e-3, "live push still morphs track");
        assert!((bus_val(&app) - bus_hi).abs() < 1.0e-3, "live push still morphs bus");
        app.end_scene_push();
        assert!((track_val(&app) - track_lo).abs() < 1.0e-4, "live push released track");
        assert!((bus_val(&app) - bus_lo).abs() < 1.0e-4, "live push released bus");

        // Back to Arrangement clears the latch and resumes recorded push replay.
        app.state.clear_song_manual_latch();
        app.drive_arrangement_scene_push(Some(7.0));
        assert!((track_val(&app) - track_hi).abs() < 1.0e-3, "unlatched again: track replays");
        assert!((bus_val(&app) - bus_hi).abs() < 1.0e-3, "unlatched again: bus replays");

        // Latching directly while a replayed push is already active ends it
        // on the next drive tick and restores base values.
        app.state.latch_song_scene_override();
        app.drive_arrangement_scene_push(Some(7.0));
        assert!((track_val(&app) - track_lo).abs() < 1.0e-4, "direct latch ends track replay");
        assert!((bus_val(&app) - bus_lo).abs() < 1.0e-4, "direct latch ends bus replay");

        app.drive_arrangement_scene_push(None);
        graph.process_block();
    }

    /// docs/arrangement-rack-lanes-spec.md §4: recording scene launches on a
    /// clip-bearing rack writes its rack lane with the rack clip each launch
    /// actually played, resolved at launch time, not at Stop. A rack clip
    /// launch (repoint + scene relaunch) mid-take therefore lands as its own
    /// span, and the member track lanes stay empty for the rack lane to fill.
    #[test]
    fn capture_writes_the_rack_clip_each_scene_launch_played() {
        use crate::quantized_launch::PatternLaunchTarget;

        let graph = TestLiveGraph::new("drum-rack-capture-lane-test", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        let (group_id, _) = app.create_drum_rack_recorded(None).expect("rack");
        let hat = app.graph_controller().add_blank_sampler_track().expect("hat track");
        app.assign_rack_pad_track_recorded(group_id, 42, hat).expect("hat pad");
        app.convert_rack_to_clips_recorded(group_id).expect("clips");
        let verse = app.current_rack_clip(group_id).expect("the scene's clip");
        let chorus = app.save_rack_clip_as_recorded(group_id, "Chorus").expect("second clip");
        app.set_current_rack_clip_recorded(group_id, Some(verse)).expect("play the verse");
        let scene = app.state.current_scene_index();

        app.begin_song_capture_take(0.0);
        app.record_song_capture_launch(&PatternLaunchTarget::Scene { scene }, 0.0);
        app.set_current_rack_clip_recorded(group_id, Some(chorus)).expect("launch the chorus");
        app.record_song_capture_launch(&PatternLaunchTarget::Scene { scene }, 8.0);
        app.finish_song_capture_take(16.0).expect("commit");

        let arrangement = app.state.committed_arrangement().expect("arrangement");
        let lane: Vec<(f64, f64, u64, f64)> = arrangement.rack_lanes[&group_id]
            .iter()
            .map(|clip| (clip.start_beat, clip.end_beat, clip.rack_clip, clip.anchor_beat))
            .collect();
        assert_eq!(lane, vec![(0.0, 8.0, verse, 0.0), (8.0, 16.0, chorus, 0.0)]);
        assert!(
            arrangement.track_lanes[hat].is_empty(),
            "the rack lane carries its members: {:?}",
            arrangement.track_lanes[hat]
        );
        let song = app.state.committed_song().expect("song");
        let row = |beat: f64| {
            crate::sequencer::state_at_beat(&song, beat).expect("row").clone()
        };
        assert_eq!(row(0.0).rack_clips, vec![(group_id, Some(verse))]);
        assert_eq!(row(8.0).rack_clips, vec![(group_id, Some(chorus))]);
        let hat_pattern = |beat: f64| {
            row(beat)
                .overrides
                .iter()
                .find(|over| over.track == hat)
                .and_then(|over| over.pattern_id)
        };
        assert!(hat_pattern(0.0).is_some(), "the verse plays the hat");
        assert!(hat_pattern(8.0).is_some(), "the chorus plays the hat");
        assert_ne!(hat_pattern(0.0), hat_pattern(8.0), "each clip plays its own lane");
        app.state.preflight_runtime_song().expect("the recording plays");
    }

    /// Per-clip grooves (eseq-d12o): a clip with its own groove plays it
    /// while the current scene points at that clip, every other clip plays
    /// the rack's; the per-scene tables the scheduler switches on launch
    /// agree with the current one; "Apply to All Clips" makes the clip's
    /// groove the rack's for every clip; and each step undoes.
    #[test]
    fn rack_clips_play_their_own_groove_or_the_racks() {
        use crate::groove::mpc_swing_groove;

        let graph = TestLiveGraph::new("drum-rack-clip-groove-test", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        let (group_id, _) = app.create_drum_rack_recorded(None).expect("rack");
        let hat = app.graph_controller().add_blank_sampler_track().expect("hat track");
        app.assign_rack_pad_track_recorded(group_id, 42, hat).expect("hat pad");
        app.apply_library_groove_recorded(group_id, None, &mpc_swing_groove(54, 0.25))
            .expect("rack groove");
        app.convert_rack_to_clips_recorded(group_id).expect("clips");
        let first = app.current_rack_clip(group_id).expect("the scene's clip");
        let second = app.save_rack_clip_as_recorded(group_id, "Chorus").expect("second clip");
        app.set_current_rack_clip_recorded(group_id, Some(second)).expect("play the chorus");

        // The hat's off-beat 16th, in beats, as the scheduler would play it.
        let hat_push = |app: &App| {
            app.state.track_grooves()[hat]
                .as_ref()
                .map(|groove| groove.offset_beats(0.25))
                .unwrap_or(0.0)
        };
        let rack = |app: &App| {
            app.groups
                .iter()
                .find(|group| group.id == group_id)
                .and_then(|group| group.rack.clone())
                .unwrap()
        };
        let swing54 = 0.08 * 0.25;
        let swing66 = 0.32 * 0.25;
        assert!((hat_push(&app) - swing54).abs() < 1e-6, "the chorus follows the rack");

        app.set_rack_clip_own_groove_recorded(group_id, second, true).expect("own groove");
        app.apply_library_groove_recorded(group_id, Some(second), &mpc_swing_groove(66, 0.25))
            .expect("the chorus's groove");
        assert!((hat_push(&app) - swing66).abs() < 1e-6, "the chorus plays its own");
        assert_eq!(
            rack(&app).groove.active.and_then(|id| crate::groove::pool_groove(&app.grooves, id))
                .map(|groove| groove.name.clone()).as_deref(),
            Some("MPC 16 Swing 54%"),
            "the rack's own groove is untouched"
        );
        // The table the scheduler switches to on a launch of this scene is
        // the one it plays now.
        let scenes = app.state.scene_track_grooves();
        let current = app.state.with_scenes(|scenes| scenes.current_scene);
        assert_eq!(*scenes[current], *app.state.track_grooves());

        app.set_current_rack_clip_recorded(group_id, Some(first)).expect("back to the verse");
        assert!((hat_push(&app) - swing54).abs() < 1e-6, "the verse still follows the rack");

        app.apply_rack_groove_to_all_clips_recorded(group_id, Some(second))
            .expect("apply to all");
        assert!(rack(&app).clip_grooves.is_empty());
        assert!((hat_push(&app) - swing66).abs() < 1e-6, "every clip plays it now");
        assert!(matches!(
            crate::app::edit::undo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(rack(&app).clip_grooves.len(), 1, "undo gives the chorus its own back");
        assert!((hat_push(&app) - swing54).abs() < 1e-6);

        // Extract + quantize from the verse (the playing clip): the verse,
        // whose patterns were just straightened, owns the new groove; the
        // rack's own groove stays for every other clip.
        for (step, delay) in [(2usize, 0.3f32), (6, 0.3), (10, 0.3), (14, 0.3)] {
            app.state.pattern.patterns[hat].set_step_active(step, true);
            crate::app::try_apply_command(
                &mut app,
                crate::app::AppCommand::SetStepParam {
                    track: hat,
                    step,
                    param: crate::sequencer::StepParam::Delay,
                    value: delay,
                },
            )
            .expect("take delay");
        }
        let extracted = app
            .extract_rack_groove_recorded(group_id, &crate::app::rack_grooves::RackGrooveExtractRequest {
                quantize_source: true,
                ..Default::default()
            })
            .expect("extract from the verse");
        let after = rack(&app);
        assert_eq!(after.clip_groove(first).and_then(|own| own.active), Some(extracted));
        assert_ne!(after.groove.active, Some(extracted), "the rack's own groove is kept");
        graph.process_block();
    }

    /// Rack grooves reach the scheduler (eseq-groove.2/.9): picking a pool
    /// groove on a rack publishes a per-member groove table into the
    /// scheduler snapshot (pad row by pad note, else the shared row), an
    /// applied factory MPC swing resolves to its shared row, pad-note edits
    /// move the rows, and turning the groove off (or undoing the pick) clears
    /// every entry.
    #[test]
    fn rack_groove_selection_publishes_the_scheduler_groove_table() {
        use crate::groove::{mpc_swing_groove, GroovePadRow, GrooveRow, GrooveSlot};

        let graph = TestLiveGraph::new("drum-rack-groove-publish-test", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        let (group_id, _) = app
            .create_drum_rack_recorded(None)
            .expect("drum rack should be created");
        let kick = app.graph_controller().add_blank_sampler_track().expect("kick track");
        let hat = app.graph_controller().add_blank_sampler_track().expect("hat track");
        app.assign_rack_pad_track_recorded(group_id, 36, kick).expect("kick pad");
        app.assign_rack_pad_track_recorded(group_id, 42, hat).expect("hat pad");
        let table = |app: &App| app.state.latest_scheduler_snapshot().track_grooves.clone();
        assert!(table(&app).iter().all(Option::is_none), "no active groove: no entries");

        let hat_row = GrooveRow {
            slots: vec![
                GrooveSlot { offset: 0.1, ..GrooveSlot::default() },
                GrooveSlot { offset: 0.3, ..GrooveSlot::default() },
            ],
        };
        let mut groove = mpc_swing_groove(58, 0.25);
        groove.id = 1;
        groove.name = "Pocket".to_string();
        groove.pad_rows = vec![GroovePadRow { pad_note: 42, role: None, row: hat_row.clone() }];
        app.grooves.push(groove.clone());

        app.set_rack_active_groove_recorded(group_id, None, Some(1))
            .expect("pick the rack groove");
        let grooves = table(&app);
        let kick_groove = grooves[kick].as_ref().expect("kick member grooved");
        let hat_groove = grooves[hat].as_ref().expect("hat member grooved");
        assert_eq!(*kick_groove.row, groove.shared_row, "kick has no row: shared");
        assert_eq!(*hat_groove.row, hat_row, "hat plays its own row");
        assert_eq!(hat_groove.period_beats, 0.5);
        assert_eq!(hat_groove.timing_amount, 1.0);
        for (track, entry) in grooves.iter().enumerate() {
            if track != kick && track != hat {
                assert!(entry.is_none(), "track {track} is outside the rack");
            }
        }

        // Swapping the pad notes moves the hat row to the kick member.
        app.set_rack_pad_note_recorded(group_id, 36, 42).expect("swap pad notes");
        let grooves = table(&app);
        assert_eq!(*grooves[kick].as_ref().unwrap().row, hat_row);
        assert_eq!(*grooves[hat].as_ref().unwrap().row, groove.shared_row);
        assert!(matches!(
            crate::app::edit::undo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(*table(&app)[hat].as_ref().unwrap().row, hat_row);

        let swing = mpc_swing_groove(66, 0.25);
        let swing_id = app
            .apply_library_groove_recorded(group_id, None, &swing)
            .expect("apply a factory swing");
        assert_eq!(swing_id, 2, "copied into the pool");
        let expected = &swing.shared_row;
        let grooves = table(&app);
        assert_eq!(&*grooves[kick].as_ref().unwrap().row, expected);
        assert_eq!(&*grooves[hat].as_ref().unwrap().row, expected);

        app.set_rack_active_groove_recorded(group_id, None, None).expect("groove off");
        assert!(table(&app).iter().all(Option::is_none));
        assert!(matches!(
            crate::app::edit::undo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert!(table(&app)[hat].is_some(), "undo restores the swing");
        assert!(matches!(
            crate::app::edit::undo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(*table(&app)[hat].as_ref().unwrap().row, hat_row, "back to the rack groove");
        graph.process_block();
    }

    /// Regression: rack groove edits made WHILE THE TRANSPORT PLAYS must
    /// reach the trigs scheduled after them. Play always runs the song
    /// runtime, whose row snapshots (and the auto-latched launch merged over
    /// them) were preflighted at Play with the groove table of that moment;
    /// the scheduler kept reading that frozen table, so a pick, a Timing
    /// drag or Off only sounded after a stop and restart. Driven like the
    /// app: `song_transport_play` (empty arrangement → auto-latched scene,
    /// and an authored scene row), the real `SchedulerDriver`, and the same
    /// App entry points the groove commands call. Trigs already inside the
    /// lookahead when an edit lands may keep their old time; every later
    /// hat 16th follows the edit.
    #[test]
    fn rack_groove_edits_apply_while_the_transport_plays() {
        use crate::scheduler::scheduled_event::{ScheduledEventKind, ScheduledEventQueue};
        use crate::scheduler::{SchedulerDriver, SchedulerInput};

        const BLOCK: usize = 256;
        const LOOKAHEAD: u64 = 2_048;
        const SAMPLE_RATE: u32 = 44_100;

        for authored_scene_row in [false, true] {
            let graph = TestLiveGraph::new("drum-rack-groove-live-edit-test", 64, 44_100, 2);
            let mut app = test_app_for_live_graph(&graph, 0);
            let (group_id, _) = app
                .create_drum_rack_recorded(None)
                .expect("drum rack should be created");
            let hat = app.graph_controller().add_blank_sampler_track().expect("hat track");
            app.assign_rack_pad_track_recorded(group_id, 42, hat).expect("hat pad");
            for step in 0..16 {
                app.state.toggle_step_and_clear_plocks(hat, step);
            }
            // Odd 16ths late by 0.4 of a step at full Timing.
            app.grooves.push(two_slot_test_groove(1, "Late", 0.4, &[]));
            if authored_scene_row {
                app.arr_replace_rows(
                    vec![crate::app::song_edit::SongRowSpec {
                        start_beat: 0.0,
                        scene: 0,
                        overrides: Vec::new(),
                    }],
                    64.0,
                    false,
                )
                .expect("arrangement row");
            }
            app.song_transport_play(false).expect("song playback starts");

            let bpm = app.state.latest_scheduler_snapshot().transport.bpm.max(1) as f64;
            let spq = SAMPLE_RATE as f64 * 60.0 / bpm;
            let step_samples = spq / 4.0;
            let queue = Arc::new(ScheduledEventQueue::<4096>::new());
            let mut driver =
                SchedulerDriver::new(Arc::clone(&app.state), SAMPLE_RATE, BLOCK, queue.clone());
            let mut hits: Vec<u64> = Vec::new();
            let mut rendered = 0_u64;
            let run_until = |driver: &mut SchedulerDriver,
                             rendered: &mut u64,
                             until: u64,
                             hits: &mut Vec<u64>| {
                while *rendered < until {
                    driver.advance(*rendered, *rendered + LOOKAHEAD, SchedulerInput::Offline);
                    while let Some(event) = queue.pop_owned() {
                        if let ScheduledEventKind::ResolvedTrigger { track, .. } = event.kind {
                            if track == hat {
                                hits.push(event.sample_time);
                            }
                        }
                    }
                    *rendered += BLOCK as u64;
                }
            };
            let beats = |b: f64| ((b * spq) as u64 / BLOCK as u64) * BLOCK as u64;
            // Groove off for two beats, then pick it, then Timing 50%, then Off.
            let (pick_at, timing_at, off_at, end) = (beats(2.0), beats(4.0), beats(6.0), beats(8.0));
            run_until(&mut driver, &mut rendered, pick_at, &mut hits);
            app.set_rack_active_groove_recorded(group_id, None, Some(1)).expect("pick groove");
            run_until(&mut driver, &mut rendered, timing_at, &mut hits);
            crate::app::edit::apply_rack_groove_amount_drag(&mut app, group_id, None, |settings| {
                settings.timing_amount = 0.5;
            })
            .expect("timing drag");
            run_until(&mut driver, &mut rendered, off_at, &mut hits);
            app.set_rack_active_groove_recorded(group_id, None, None).expect("groove off");
            run_until(&mut driver, &mut rendered, end, &mut hits);

            let label = if authored_scene_row { "scene row" } else { "auto-latched scene" };
            let settled = |edit_at: u64, straight: f64| {
                straight >= (edit_at + LOOKAHEAD) as f64 + step_samples
            };
            let mut checked = 0;
            for &hit in &hits {
                let step = (hit as f64 / step_samples).round();
                let straight = step * step_samples;
                let offset = (hit as f64 - straight) / step_samples;
                let odd = step as u64 % 2 == 1;
                let expected = if straight < pick_at as f64 {
                    Some(0.0)
                } else if straight < timing_at as f64 {
                    settled(pick_at, straight).then_some(0.4)
                } else if straight < off_at as f64 {
                    settled(timing_at, straight).then_some(0.2)
                } else if straight < end as f64 {
                    settled(off_at, straight).then_some(0.0)
                } else {
                    None
                };
                let Some(expected) = expected else { continue };
                let expected = if odd { expected } else { 0.0 };
                assert!(
                    (offset - expected).abs() < 0.01,
                    "{label}: hat 16th {step} at {hit} sits {offset:.3} of a step late, \
                     expected {expected} (hits {hits:?})"
                );
                checked += 1;
            }
            assert!(checked >= 20, "{label}: enough settled hat 16ths checked: {checked} of {hits:?}");
            app.song_transport_stop().expect("stop");
            graph.process_block();
        }
    }


    /// A rack-owned generator (a jaki instance on a rack: its routes are
    /// member indices) routed to a pad track created while the transport
    /// plays must reach it on the next boundary, not after a stop and
    /// restart. Play preflights song-row snapshots that froze the rack's
    /// member list, so the new member resolved to nothing.
    #[test]
    fn rack_generator_hits_reach_a_member_added_while_playing() {
        use crate::scheduler::scheduled_event::{ScheduledEventKind, ScheduledEventQueue};
        use crate::scheduler::{SchedulerDriver, SchedulerInput};

        const BLOCK: usize = 256;
        const LOOKAHEAD: u64 = 2_048;
        const SAMPLE_RATE: u32 = 44_100;

        for authored_scene_row in [false, true] {
            let graph = TestLiveGraph::new("rack-generator-added-member-test", 64, 44_100, 2);
            let mut app = test_app_for_live_graph(&graph, 0);
            let (group_id, _) = app
                .create_drum_rack_recorded(None)
                .expect("drum rack should be created");
            let kick = app.graph_controller().add_blank_sampler_track().expect("kick track");
            app.assign_rack_pad_track_recorded(group_id, 0, kick).expect("kick pad");
            // Route 1 = the rack's second member, which does not exist yet.
            app.state.publish_sequencer(crate::sequencer::PublishedSequencer {
                id: 7,
                name: "to-member-1".to_string(),
                resolution: crate::sequencer::Timebase::Sixteenth as u8,
                tick_source: "(seq-emit :track 1 :at :now :vel 0.5)".to_string(),
                requires: Vec::new(),
                graph: None,
                owner_rack: Some(group_id),
                trigger_source: None,
                before_steps: false,
            });
            if authored_scene_row {
                app.arr_replace_rows(
                    vec![crate::app::song_edit::SongRowSpec {
                        start_beat: 0.0,
                        scene: 0,
                        overrides: Vec::new(),
                    }],
                    64.0,
                    false,
                )
                .expect("arrangement row");
            }
            app.song_transport_play(false).expect("song playback starts");

            let bpm = app.state.latest_scheduler_snapshot().transport.bpm.max(1) as f64;
            let spq = SAMPLE_RATE as f64 * 60.0 / bpm;
            let queue = Arc::new(ScheduledEventQueue::<4096>::new());
            let mut driver =
                SchedulerDriver::new(Arc::clone(&app.state), SAMPLE_RATE, BLOCK, queue.clone());
            let mut hits: Vec<(usize, u64)> = Vec::new();
            let mut rendered = 0_u64;
            let run_until = |driver: &mut SchedulerDriver,
                             rendered: &mut u64,
                             until: u64,
                             hits: &mut Vec<(usize, u64)>| {
                while *rendered < until {
                    driver.advance(*rendered, *rendered + LOOKAHEAD, SchedulerInput::Offline);
                    while let Some(event) = queue.pop_owned() {
                        if let ScheduledEventKind::NetworkTrigger { track, .. } = event.kind {
                            hits.push((track, event.sample_time));
                        }
                    }
                    *rendered += BLOCK as u64;
                }
            };
            let beats = |b: f64| ((b * spq) as u64 / BLOCK as u64) * BLOCK as u64;
            let (add_at, end) = (beats(2.0), beats(6.0));
            run_until(&mut driver, &mut rendered, add_at, &mut hits);
            assert!(hits.is_empty(), "no member 1 yet: {hits:?}");
            let snare = app.graph_controller().add_blank_sampler_track().expect("snare track");
            app.assign_rack_pad_track_recorded(group_id, 2, snare).expect("snare pad");
            run_until(&mut driver, &mut rendered, end, &mut hits);

            let label = if authored_scene_row { "scene row" } else { "auto-latched scene" };
            let errors = driver.take_runtime_errors();
            assert!(errors.is_empty(), "{label}: {errors:?}");
            assert!(
                hits.iter().all(|&(track, _)| track == snare),
                "{label}: member 1 is the snare track {snare}: {hits:?}"
            );
            assert!(
                hits.iter().any(|&(_, sample)| sample >= add_at + LOOKAHEAD),
                "{label}: hits reach the new member without a restart: {hits:?}"
            );
            app.song_transport_stop().expect("stop");
            graph.process_block();
        }
    }

    /// A two-slot 16th groove with a row per `pad_notes` note (each row
    /// distinct) and a `[0, shared]` shared row.
    fn two_slot_test_groove(
        id: crate::groove::GrooveId,
        name: &str,
        shared: f32,
        pad_notes: &[i32],
    ) -> crate::groove::ProjectGroove {
        use crate::groove::{mpc_swing_groove, GroovePadRow, GrooveRow, GrooveSlot};
        let row = |a: f32, b: f32| GrooveRow {
            slots: vec![
                GrooveSlot { offset: a, ..GrooveSlot::default() },
                GrooveSlot { offset: b, ..GrooveSlot::default() },
            ],
        };
        let mut groove = mpc_swing_groove(50, 0.25);
        groove.id = id;
        groove.name = name.to_string();
        groove.shared_row = row(0.0, shared);
        groove.pad_rows = pad_notes
            .iter()
            .map(|&pad_note| GroovePadRow { pad_note, role: None, row: row(0.01 * pad_note as f32, 0.3) })
            .collect();
        groove
    }

    /// Kit presets carry grooves (eseq-groove.7/.9, kit version 6): a saved
    /// kit brings a COPY of the rack's active pool groove plus its amounts.
    /// Loading it as a new rack imports the copy into the pool through the
    /// copy-on-apply dedupe (an identical pool groove is reused) and plays
    /// it; auditioning it onto a rack re-points that rack (no duplicates on
    /// re-audition) in the audition's one undo step; a pre-groove kit leaves
    /// the target rack's selection alone. A v5 kit (rev-1 list + selection)
    /// imports its selected groove only.
    #[test]
    fn a_kit_carries_a_copy_of_its_active_groove() {
        use crate::project::KitGrooveField;

        let graph = TestLiveGraph::new("drum-rack-kit-grooves-test", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        let sample = std::path::Path::new("../../content/impulses/lexicon-300-rich-plate.wav");
        let (group_id, _) = app
            .create_drum_rack_recorded(Some("Pocket Kit".to_string()))
            .expect("drum rack should be created");
        let kick = app.graph_controller().add_track(sample).expect("kick track");
        let hat = app.graph_controller().add_track(sample).expect("hat track");
        app.assign_rack_pad_track_recorded(group_id, 36, kick).expect("kick pad");
        app.assign_rack_pad_track_recorded(group_id, 42, hat).expect("hat pad");
        let dilla = two_slot_test_groove(3, "Dilla", 0.2, &[42]);
        let madlib = two_slot_test_groove(8, "Madlib", 0.4, &[36, 42]);
        let settings = crate::groove::RackGrooveSettings {
            active: Some(8),
            timing_amount: 1.25,
            velocity_amount: 0.0,
            random_amount: 0.0,
            ..Default::default()
        };
        app.grooves = vec![dilla.clone(), madlib.clone()];
        {
            let rack_index = app.groups.iter().position(|g| g.id == group_id).expect("rack");
            app.groups[rack_index].rack.as_mut().expect("rack config").groove = settings.clone();
        }

        let (kit, _) = app
            .capture_rack_as_kit(group_id, "Pocket Kit", Vec::new(), String::new(), &[])
            .expect("rack should capture as a kit");
        assert_eq!(kit.kit_version, crate::project::KIT_PRESET_VERSION);
        assert!(kit.carries_grooves());
        let Some(KitGrooveField::Copy(copy)) = &kit.groove else {
            panic!("a v6 kit carries a groove copy: {:?}", kit.groove);
        };
        assert_eq!(copy.groove, madlib, "only the active groove travels");
        assert_eq!(copy.timing_amount, 1.25);
        assert!(kit.legacy_grooves.is_empty());

        let directory = std::env::temp_dir().join(format!(
            "eseq-kit-grooves-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&directory).expect("kit test directory");
        let path = directory.join("Pocket-Kit.kit");
        std::fs::write(&path, serde_json::to_string(&kit).expect("serialize kit")).expect("write kit");

        // Load as a NEW rack: Madlib is already in the pool, so the copy is
        // deduped onto it and the new rack plays it with the kit's amounts.
        let (loaded_id, failures) = app.load_kit_as_rack(&path).expect("kit should load");
        assert!(failures.is_empty(), "{failures:?}");
        let rack_of = |app: &App, id: u64| {
            app.groups.iter().find(|g| g.id == id).and_then(|g| g.rack.clone()).expect("rack")
        };
        assert_eq!(app.grooves.len(), 2, "the identical pool groove is reused");
        let loaded = rack_of(&app, loaded_id);
        assert_eq!(loaded.groove.active, Some(8));
        assert_eq!(loaded.groove.timing_amount, 1.25);
        assert_eq!(app.racks_using_groove(8), vec![group_id, loaded_id]);
        let loaded_group = app.groups.iter().find(|g| g.id == loaded_id).unwrap().clone();
        let loaded_hat = loaded_group.rack_pad_track(42).expect("loaded hat");
        let loaded_kick = loaded_group.rack_pad_track(36).expect("loaded kick");
        let table = app.state.latest_scheduler_snapshot().track_grooves.clone();
        assert_eq!(*table[loaded_hat].as_ref().expect("hat grooved").row, *madlib.pad_row(42).unwrap());
        assert_eq!(*table[loaded_kick].as_ref().expect("kick grooved").row, *madlib.pad_row(36).unwrap());
        assert_eq!(table[loaded_hat].as_ref().unwrap().timing_amount, 1.25);

        // In a fresh project (no pool), the kit's copy lands as a new pool
        // groove.
        app.grooves.clear();
        let (fresh_id, _) = app.load_kit_as_rack(&path).expect("kit loads into an empty pool");
        assert_eq!(app.grooves.len(), 1);
        assert!(app.grooves[0].same_feel(&madlib));
        assert_eq!(rack_of(&app, fresh_id).groove.active, Some(app.grooves[0].id));
        app.grooves = vec![dilla.clone(), madlib.clone()];

        // Audition onto another rack that has its own groove playing.
        let (other_id, _) = app
            .create_drum_rack_recorded(Some("Other".to_string()))
            .expect("second rack");
        let other_member = app.graph_controller().add_track(sample).expect("other member");
        app.assign_rack_pad_track_recorded(other_id, 36, other_member).expect("other pad");
        let own = two_slot_test_groove(20, "Own", 0.1, &[]);
        app.grooves.push(own.clone());
        app.set_rack_active_groove_recorded(other_id, None, Some(20))
            .expect("pick own groove");
        let before_audition = rack_of(&app, other_id);
        let pool_before = app.grooves.clone();

        app.load_kit_onto_rack(other_id, &path).expect("kit auditions onto the other rack");
        let other = rack_of(&app, other_id);
        assert_eq!(app.grooves, pool_before, "Madlib is reused; the rack's old groove stays in the pool");
        assert_eq!(other.groove.active, Some(8), "kit selection wins");
        assert_eq!(other.groove.timing_amount, 1.25);
        // Auditioning the same kit again does not duplicate its groove.
        app.load_kit_onto_rack(other_id, &path).expect("audition again");
        assert_eq!(app.grooves.len(), pool_before.len());
        assert!(matches!(
            crate::app::edit::undo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert!(matches!(
            crate::app::edit::undo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        let restored = rack_of(&app, other_id);
        assert_eq!(restored.groove, before_audition.groove, "undo restores the selection");
        assert_eq!(app.grooves, pool_before);

        // A kit written before grooves travelled (version 4, no groove key)
        // says nothing about grooves: the rack keeps its selection.
        let mut old_kit = serde_json::to_value(&kit).expect("kit json");
        let object = old_kit.as_object_mut().expect("kit object");
        object.remove("groove");
        object.insert("kit_version".to_string(), serde_json::json!(4));
        let old_path = directory.join("Old-Kit.kit");
        std::fs::write(&old_path, old_kit.to_string()).expect("write old kit");
        app.load_kit_onto_rack(other_id, &old_path).expect("old kit auditions");
        assert_eq!(rack_of(&app, other_id).groove, before_audition.groove);
        let (old_loaded, _) = app.load_kit_as_rack(&old_path).expect("old kit loads");
        assert_eq!(rack_of(&app, old_loaded).groove, crate::groove::RackGrooveSettings::default());

        // A v5 kit (rev 1: the rack's whole list + a selection into it)
        // imports its SELECTED groove only.
        let mut v5 = old_kit.clone();
        let object = v5.as_object_mut().expect("kit object");
        object.insert("kit_version".to_string(), serde_json::json!(5));
        let take = two_slot_test_groove(1, "Take", 0.3, &[36]);
        let unused = two_slot_test_groove(2, "Unused", 0.35, &[]);
        object.insert("grooves".to_string(), serde_json::to_value(vec![&unused, &take]).unwrap());
        object.insert(
            "groove".to_string(),
            serde_json::json!({"active": {"rack": 1}, "timing_amount": 0.75}),
        );
        let v5_path = directory.join("V5-Kit.kit");
        std::fs::write(&v5_path, v5.to_string()).expect("write v5 kit");
        let pool_len = app.grooves.len();
        let (v5_loaded, failures) = app.load_kit_as_rack(&v5_path).expect("v5 kit loads");
        assert!(failures.is_empty(), "{failures:?}");
        assert_eq!(app.grooves.len(), pool_len + 1, "only the selected groove is imported");
        let imported = app.grooves.last().unwrap().clone();
        assert!(imported.same_feel(&take));
        assert!(!app.grooves.iter().any(|g| g.same_feel(&unused)));
        let v5_rack = rack_of(&app, v5_loaded);
        assert_eq!(v5_rack.groove.active, Some(imported.id));
        assert_eq!(v5_rack.groove.timing_amount, 0.75);

        std::fs::remove_dir_all(&directory).expect("clean kit test directory");
        graph.process_block();
    }

    /// On a clip rack every groove edit lands in the clip's own groove and
    /// `rack.groove` stays at its default, so the kit must carry the groove
    /// the exported clip PLAYS, and loading it plays that groove again.
    #[test]
    fn a_clip_rack_kit_carries_the_groove_its_clip_plays() {
        use crate::project::KitGrooveField;

        let graph = TestLiveGraph::new("drum-rack-clip-kit-groove-test", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        let sample = std::path::Path::new("../../content/impulses/lexicon-300-rich-plate.wav");
        let (group_id, _) = app
            .create_drum_rack_recorded(Some("Clip Pocket".to_string()))
            .expect("rack");
        let hat = app.graph_controller().add_track(sample).expect("hat track");
        app.assign_rack_pad_track_recorded(group_id, 42, hat).expect("hat pad");
        let madlib = two_slot_test_groove(8, "Madlib", 0.4, &[42]);
        app.grooves = vec![madlib.clone()];
        app.convert_rack_to_clips_recorded(group_id).expect("clips");
        let clip = app.current_rack_clip(group_id).expect("the scene's clip");
        app.set_rack_active_groove_recorded(group_id, Some(clip), Some(8))
            .expect("the clip plays Madlib");
        let rack = app.groups.iter().find(|g| g.id == group_id).and_then(|g| g.rack.clone()).unwrap();
        assert_eq!(rack.groove.active, None, "the rack's own groove stays off");
        assert_eq!(rack.clip_grooves.len(), 1);

        let current_scene = app.state.with_scenes(|scenes| scenes.current_scene);
        let (kit, _) = app
            .capture_rack_as_kit(group_id, "Clip Pocket", Vec::new(), String::new(), &[current_scene])
            .expect("rack should capture as a kit");
        let Some(KitGrooveField::Copy(copy)) = &kit.groove else {
            panic!("the clip's groove travels: {:?}", kit.groove);
        };
        assert_eq!(copy.groove, madlib);

        let directory = std::env::temp_dir().join(format!(
            "eseq-clip-kit-groove-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&directory).expect("kit test directory");
        let path = directory.join("Clip-Pocket.kit");
        std::fs::write(&path, serde_json::to_string(&kit).expect("serialize kit")).expect("write kit");
        let (loaded_id, _) = app.load_kit_as_rack(&path).expect("kit should load");
        let loaded = app.groups.iter().find(|g| g.id == loaded_id).and_then(|g| g.rack.clone()).unwrap();
        let loaded_clip = app.current_rack_clip(loaded_id);
        assert_eq!(loaded.groove_for_clip(loaded_clip).active, Some(8), "the loaded rack plays Madlib");
        std::fs::remove_dir_all(&directory).expect("clean kit test directory");
        graph.process_block();
    }

    /// Auditioning a kit without clips keeps the rack's clip bank, so its
    /// clips keep their own grooves when the kit says nothing about grooves;
    /// a kit that carries a groove plays it on every clip.
    #[test]
    fn a_kit_without_clips_keeps_the_racks_clip_grooves() {
        let graph = TestLiveGraph::new("drum-rack-audition-clip-grooves-test", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        let sample = std::path::Path::new("../../content/impulses/lexicon-300-rich-plate.wav");
        let (source_id, _) = app.create_drum_rack_recorded(Some("Plain".to_string())).expect("source");
        // Same note as the clip rack's pad, so the audition reuses its lane.
        let other_hat = app.graph_controller().add_track(sample).expect("other hat");
        app.assign_rack_pad_track_recorded(source_id, 42, other_hat).expect("hat pad");
        let (kit, _) = app
            .capture_rack_as_kit(source_id, "Plain", Vec::new(), String::new(), &[])
            .expect("capture");
        assert!(kit.clips.is_empty());

        let (group_id, _) = app.create_drum_rack_recorded(None).expect("clip rack");
        let hat = app.graph_controller().add_track(sample).expect("hat");
        app.assign_rack_pad_track_recorded(group_id, 42, hat).expect("hat pad");
        app.grooves = vec![two_slot_test_groove(8, "Madlib", 0.4, &[42])];
        app.convert_rack_to_clips_recorded(group_id).expect("clips");
        let clip = app.current_rack_clip(group_id).expect("clip");
        app.set_rack_active_groove_recorded(group_id, Some(clip), Some(8)).expect("clip groove");
        let rack_of = |app: &App| {
            app.groups.iter().find(|g| g.id == group_id).and_then(|g| g.rack.clone()).unwrap()
        };
        let before = rack_of(&app).clip_grooves.clone();
        assert_eq!(before.len(), 1);

        let directory = std::env::temp_dir().join(format!(
            "eseq-audition-clip-grooves-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&directory).expect("kit test directory");
        let mut old_kit = serde_json::to_value(&kit).expect("kit json");
        let object = old_kit.as_object_mut().expect("kit object");
        object.remove("groove");
        object.insert("kit_version".to_string(), serde_json::json!(4));
        let old_path = directory.join("Old.kit");
        std::fs::write(&old_path, old_kit.to_string()).expect("write old kit");

        app.load_kit_onto_rack(group_id, &old_path).expect("old kit auditions");
        assert_eq!(rack_of(&app).clip_grooves, before, "the clips keep their own grooves");
        assert!(app.state.with_scenes(|s| s.rack_bank(group_id).is_some_and(|b| b.clip(clip).is_some())));
        assert_eq!(rack_of(&app).groove_for_clip(Some(clip)).active, Some(8));
        assert!(matches!(
            crate::app::edit::undo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(rack_of(&app).clip_grooves, before);

        // A v6 kit carries its (off) groove: it plays on every clip.
        let path = directory.join("Plain.kit");
        std::fs::write(&path, serde_json::to_string(&kit).expect("serialize kit")).expect("write kit");
        app.load_kit_onto_rack(group_id, &path).expect("v6 kit auditions");
        assert!(rack_of(&app).clip_grooves.is_empty());
        assert_eq!(rack_of(&app).groove_for_clip(Some(clip)).active, None);
        std::fs::remove_dir_all(&directory).expect("clean kit test directory");
        graph.process_block();
    }

    /// Groove shares (Amt, include dot) follow the PAD when its note moves or
    /// swaps, in the rack's groove and every clip's; a removed pad's share
    /// goes with it.
    #[test]
    fn pad_note_moves_carry_their_groove_shares() {
        let graph = TestLiveGraph::new("drum-rack-pad-share-remap-test", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        let (group_id, _) = app.create_drum_rack_recorded(None).expect("rack");
        let snare = app.graph_controller().add_blank_sampler_track().expect("snare");
        let hat = app.graph_controller().add_blank_sampler_track().expect("hat");
        app.assign_rack_pad_track_recorded(group_id, 38, snare).expect("snare pad");
        app.assign_rack_pad_track_recorded(group_id, 42, hat).expect("hat pad");
        app.grooves = vec![two_slot_test_groove(8, "Madlib", 0.4, &[])];
        app.set_rack_active_groove_recorded(group_id, None, Some(8)).expect("groove");
        app.set_rack_groove_pad_enabled_recorded(group_id, None, 42, false).expect("hat straight");
        {
            let rack = app.groups.iter_mut().find(|g| g.id == group_id)
                .and_then(|g| g.rack.as_mut()).unwrap();
            rack.groove_target_mut(Some(77)).pad_mut(42).amount = 0.5;
        }
        let rack_of = |app: &App| {
            app.groups.iter().find(|g| g.id == group_id).and_then(|g| g.rack.clone()).unwrap()
        };

        app.set_rack_pad_note_recorded(group_id, 42, 38).expect("swap hat onto the snare");
        let rack = rack_of(&app);
        assert!(!rack.groove.pad(38).enabled, "the hat's exclusion moved with it");
        assert!(rack.groove.pad(42).enabled, "the snare is grooved");
        let clip = rack.clip_groove(77).expect("clip groove");
        assert_eq!(clip.pad(38).amount, 0.5);
        assert_eq!(clip.pad(42).amount, crate::groove::RackGroovePad::new(42).amount);
        assert!(matches!(
            crate::app::edit::undo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert!(!rack_of(&app).groove.pad(42).enabled, "undo puts it back");

        // A move onto an empty note.
        app.set_rack_pad_note_recorded(group_id, 42, 44).expect("move the hat");
        let rack = rack_of(&app);
        assert!(!rack.groove.pad(44).enabled);
        assert!(rack.groove.pads.iter().all(|pad| pad.pad_note != 42));

        // Removing the hat's pad drops its share.
        let mut rack = rack_of(&app);
        let index = rack.pad_index_for_note(44).expect("hat pad");
        rack.remove_pad(index);
        assert!(rack.groove.pads.iter().all(|pad| pad.pad_note != 44));
        assert!(rack.clip_grooves.iter().all(|own| own.settings.pads.iter().all(|pad| pad.pad_note != 44)));
        graph.process_block();
    }

    /// Deleting a clip drops its own groove (no orphan keeps the groove "in
    /// use"); undo brings both back.
    #[test]
    fn deleting_a_rack_clip_drops_its_own_groove() {
        let graph = TestLiveGraph::new("drum-rack-delete-clip-groove-test", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        let (group_id, _) = app.create_drum_rack_recorded(None).expect("rack");
        let hat = app.graph_controller().add_blank_sampler_track().expect("hat track");
        app.assign_rack_pad_track_recorded(group_id, 42, hat).expect("hat pad");
        app.grooves = vec![two_slot_test_groove(8, "Madlib", 0.4, &[42])];
        app.convert_rack_to_clips_recorded(group_id).expect("clips");
        let second = app.save_rack_clip_as_recorded(group_id, "Chorus").expect("second clip");
        let first = app.state.with_scenes(|s| {
            s.rack_bank(group_id).unwrap().clips.iter().map(|c| c.id).find(|id| *id != second)
        }).expect("first clip");
        app.set_current_rack_clip_recorded(group_id, Some(first)).expect("play the first");
        app.set_rack_active_groove_recorded(group_id, Some(second), Some(8)).expect("own groove");
        let rack_of = |app: &App| {
            app.groups.iter().find(|g| g.id == group_id).and_then(|g| g.rack.clone()).unwrap()
        };
        assert_eq!(app.racks_using_groove(8), vec![group_id]);

        app.delete_rack_clip_recorded(group_id, second).expect("delete");
        assert!(rack_of(&app).clip_grooves.is_empty());
        assert!(app.racks_using_groove(8).is_empty());
        assert!(matches!(
            crate::app::edit::undo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(rack_of(&app).clip_groove(second).and_then(|own| own.active), Some(8));
        graph.process_block();
    }

    /// Extract + Quantize on a clip whose pattern another clip shares forks
    /// the quantized copy into the source clip: the other clip keeps its
    /// delays (it gets no groove to make up for losing them).
    #[test]
    fn extract_quantize_forks_patterns_shared_with_other_clips() {
        use crate::app::rack_grooves::{GrooveExtractSource, RackGrooveExtractRequest};
        use crate::sequencer::StepParam;

        let graph = TestLiveGraph::new("drum-rack-extract-fork-test", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        let (group_id, _) = app.create_drum_rack_recorded(None).expect("rack");
        let hat = app.graph_controller().add_blank_sampler_track().expect("hat track");
        app.assign_rack_pad_track_recorded(group_id, 42, hat).expect("hat pad");
        let mut scenes = app.capture_synchronized_scene_structure_state().expect("scenes");
        let mut hat_data = scenes.effective_track_pattern(hat).expect("hat pattern");
        hat_data.clear_step_content();
        for step in [0usize, 1, 2, 3] {
            hat_data.track_bits[0] |= 1 << step;
            hat_data.step_data[step][StepParam::Delay.index()] = 0.2;
        }
        assert!(scenes.save_effective_track_pattern(hat, hat_data.clone()));
        app.restore_scene_structure_state(&scenes).expect("install the take");
        app.convert_rack_to_clips_recorded(group_id).expect("clips");
        let first = app.current_rack_clip(group_id).expect("the scene's clip");
        let second = app.save_rack_clip_as_recorded(group_id, "Chorus").expect("second clip");
        app.set_current_rack_clip_recorded(group_id, Some(first)).expect("play the first");
        // Make the chorus share the first clip's pattern, the way converted
        // legacy scenes that shared a pattern do.
        let mut scenes = app.capture_synchronized_scene_structure_state().expect("scenes");
        let bank = scenes.rack_bank_mut(group_id).expect("bank");
        let shared = bank.clip(first).unwrap().cells.clone();
        bank.clip_mut(second).unwrap().cells = shared.clone();
        app.restore_scene_structure_state(&scenes).expect("share the pattern");
        let member = shared.iter().position(Option::is_some).expect("hat cell");
        let shared_id = shared[member].unwrap();

        app.extract_rack_groove_recorded(group_id, &RackGrooveExtractRequest {
            source: GrooveExtractSource::Clip(first),
            quantize_source: true,
            ..Default::default()
        })
        .expect("groove");
        let cell = |app: &App, clip| {
            app.state.with_scenes(|s| s.rack_bank(group_id).unwrap().clip(clip).unwrap().cells[member])
        };
        let data = |app: &App, id| {
            app.state.with_scenes(|s| s.track_pools[hat].get(id).expect("pattern"))
        };
        assert_eq!(cell(&app, second), Some(shared_id), "the chorus keeps its pattern");
        assert_eq!(data(&app, shared_id).step_data[1][StepParam::Delay.index()], 0.2);
        let forked = cell(&app, first).expect("forked cell");
        assert_ne!(forked, shared_id, "the source clip got its own copy");
        assert_eq!(data(&app, forked).step_data[1][StepParam::Delay.index()], 0.0);
        let rack = app.groups.iter().find(|g| g.id == group_id).and_then(|g| g.rack.clone()).unwrap();
        assert!(rack.clip_groove(first).is_some());
        assert!(rack.clip_groove(second).is_none());

        assert!(matches!(
            crate::app::edit::undo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(cell(&app, first), Some(shared_id), "undo restores the shared cell");
        graph.process_block();
    }

    /// Cross-kit application through the pool (eseq-groove.7/.9): a pool
    /// groove extracted on rack A plays on rack B by pad note (a pad whose
    /// note has a row plays it, every other pad the shared row), and both
    /// racks are its instances.
    #[test]
    fn a_pool_groove_on_another_rack_maps_pad_rows_by_pad_note() {
        use crate::groove::GrooveRowChoice;

        let graph = TestLiveGraph::new("drum-rack-cross-groove-test", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        let (source_id, _) = app.create_drum_rack_recorded(None).expect("source rack");
        let kick = app.graph_controller().add_blank_sampler_track().expect("kick");
        let hat = app.graph_controller().add_blank_sampler_track().expect("hat");
        app.assign_rack_pad_track_recorded(source_id, 36, kick).expect("kick pad");
        app.assign_rack_pad_track_recorded(source_id, 42, hat).expect("hat pad");
        let take = two_slot_test_groove(5, "Take", 0.25, &[36, 42]);
        app.grooves = vec![take.clone()];
        app.set_rack_active_groove_recorded(source_id, None, Some(5)).expect("source plays it");

        let (target_id, _) = app.create_drum_rack_recorded(None).expect("target rack");
        let hat2 = app.graph_controller().add_blank_sampler_track().expect("hat 2");
        let snare = app.graph_controller().add_blank_sampler_track().expect("snare");
        app.assign_rack_pad_track_recorded(target_id, 42, hat2).expect("hat 2 pad");
        app.assign_rack_pad_track_recorded(target_id, 38, snare).expect("snare pad");
        let rack_of = |app: &App, id: u64| {
            app.groups.iter().find(|g| g.id == id).and_then(|g| g.rack.clone()).expect("rack")
        };
        assert_eq!(
            rack_of(&app, target_id).groove_row_mapping(&take),
            vec![GrooveRowChoice::Pad, GrooveRowChoice::Shared]
        );
        let table = |app: &App| app.state.latest_scheduler_snapshot().track_grooves.clone();
        assert!(table(&app)[hat2].is_none() && table(&app)[snare].is_none());

        app.set_rack_active_groove_recorded(target_id, None, Some(5)).expect("apply on the target");
        assert_eq!(app.grooves, vec![take.clone()], "one pool groove, two instances");
        assert_eq!(app.racks_using_groove(5), vec![source_id, target_id]);
        let grooves = table(&app);
        assert_eq!(
            *grooves[hat2].as_ref().expect("target hat grooved").row,
            *take.pad_row(42).unwrap(),
            "matching pad note: the source's hat row"
        );
        assert_eq!(
            *grooves[snare].as_ref().expect("target snare grooved").row,
            take.shared_row,
            "no row for the snare's note: shared row"
        );
        assert_eq!(*grooves[kick].as_ref().unwrap().row, *take.pad_row(36).unwrap());
        assert!(app.set_rack_active_groove_recorded(target_id, None, Some(5)).is_err(), "unchanged");
        assert!(app.set_rack_active_groove_recorded(target_id, None, Some(99)).is_err(), "not in the pool");
        assert!(matches!(
            crate::app::edit::undo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert!(table(&app)[hat2].is_none());
        assert!(table(&app)[hat].is_some(), "the source rack is untouched");
        graph.process_block();
    }

    /// Pad roles (eseq-groove.10): tagging a pad is one undo step that
    /// re-resolves the scheduler's groove table (a snare off the standard
    /// layout's snare note picks up the groove's snare row once tagged), and
    /// the explicit role travels in kit presets both ways — load as a new
    /// rack and audition onto an existing one.
    #[test]
    fn pad_role_edits_regroove_the_pad_and_travel_in_kits() {
        use crate::groove::{GroovePadRow, GrooveRow, GrooveSlot};
        use crate::project::PadRole;

        let graph = TestLiveGraph::new("drum-rack-pad-role-test", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        let sample = std::path::Path::new("../../content/impulses/lexicon-300-rich-plate.wav");
        let (group_id, _) = app.create_drum_rack_recorded(Some("Roles".to_string())).expect("rack");
        let kick = app.graph_controller().add_track(sample).expect("kick");
        let snare = app.graph_controller().add_track(sample).expect("snare");
        // Standard layout on the home octave: C1 kick, D1 snare; C1 + 20
        // (G#2) is the layout's perc.
        let c1 = crate::sequencer::DRUM_RACK_FIRST_PAD_NOTE;
        let perc_note = c1 + 20;
        app.assign_rack_pad_track_recorded(group_id, c1, kick).expect("kick pad");
        app.assign_rack_pad_track_recorded(group_id, perc_note, snare).expect("snare pad");
        // A groove from a standard-layout kit: kick row on C1, snare row on D1.
        let row = |offset: f32| GrooveRow {
            slots: vec![
                GrooveSlot { offset, ..GrooveSlot::default() },
                GrooveSlot::default(),
            ],
        };
        let mut groove = crate::groove::mpc_swing_groove(50, 0.25);
        groove.id = 4;
        groove.pad_rows = vec![
            GroovePadRow { pad_note: c1, role: Some(PadRole::Kick), row: row(0.1) },
            GroovePadRow { pad_note: c1 + 2, role: Some(PadRole::Snare), row: row(0.2) },
        ];
        app.grooves = vec![groove.clone()];
        app.set_rack_active_groove_recorded(group_id, None, Some(4)).expect("play it");
        let table = |app: &App| app.state.latest_scheduler_snapshot().track_grooves.clone();
        let row_at = |app: &App, track: usize| (*table(app)[track].as_ref().expect("grooved").row).clone();
        assert_eq!(row_at(&app, kick), row(0.1), "standard kick: the kick row");
        // The G#2 pad infers Perc: no perc row, so the shared row.
        assert_eq!(row_at(&app, snare), groove.shared_row);

        let undo_len = app.history.undo_len();
        app.set_rack_pad_role_recorded(group_id, perc_note, Some(PadRole::Snare)).expect("tag snare");
        assert_eq!(app.history.undo_len(), undo_len + 1, "one undo step");
        assert_eq!(row_at(&app, snare), row(0.2), "tagged snare: the snare row");
        assert!(
            app.set_rack_pad_role_recorded(group_id, perc_note, Some(PadRole::Snare)).is_err(),
            "unchanged"
        );
        assert!(app.set_rack_pad_role_recorded(group_id, 99, Some(PadRole::Snare)).is_err());
        assert!(matches!(
            crate::app::edit::undo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(row_at(&app, snare), groove.shared_row, "undo un-tags");
        assert!(matches!(
            crate::app::edit::redo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(row_at(&app, snare), row(0.2));

        // Kits carry the explicit role; Standard pads carry none.
        let (kit, _) = app
            .capture_rack_as_kit(group_id, "Roles", Vec::new(), String::new(), &[])
            .expect("capture kit");
        let kit_role = |note: i32| kit.pads.iter().find(|pad| pad.pad_note == note).unwrap().role;
        assert_eq!(kit_role(c1), None);
        assert_eq!(kit_role(perc_note), Some(PadRole::Snare));
        let directory = std::env::temp_dir().join(format!(
            "eseq-kit-roles-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&directory).expect("kit test directory");
        let path = directory.join("Roles.kit");
        std::fs::write(&path, serde_json::to_string(&kit).expect("serialize kit")).expect("write kit");
        let pad_role = |app: &App, id: u64, note: i32| {
            let rack = app.groups.iter().find(|g| g.id == id).and_then(|g| g.rack.clone()).unwrap();
            rack.pads.iter().find(|pad| pad.pad_note == note).expect("pad").role
        };

        let (loaded, failures) = app.load_kit_as_rack(&path).expect("load as rack");
        assert!(failures.is_empty(), "{failures:?}");
        assert_eq!(pad_role(&app, loaded, perc_note), Some(PadRole::Snare));
        assert_eq!(pad_role(&app, loaded, c1), None);
        let loaded_snare = app
            .groups
            .iter()
            .find(|g| g.id == loaded)
            .and_then(|g| g.rack_pad_track(perc_note))
            .expect("loaded snare");
        assert_eq!(row_at(&app, loaded_snare), row(0.2), "the loaded kit's snare is grooved as one");

        // Audition onto a rack whose G#2 pad is untagged.
        let (target, _) = app.create_drum_rack_recorded(None).expect("target rack");
        let other = app.graph_controller().add_track(sample).expect("other");
        app.assign_rack_pad_track_recorded(target, perc_note, other).expect("target pad");
        assert_eq!(pad_role(&app, target, perc_note), None);
        app.load_kit_onto_rack(target, &path).expect("audition kit");
        assert_eq!(pad_role(&app, target, perc_note), Some(PadRole::Snare));

        std::fs::remove_dir_all(&directory).expect("clean kit test directory");
        graph.process_block();
    }

    /// Copy-on-apply (eseq-groove.9): applying a library groove imports it
    /// into the project pool (reusing a pool groove with the same feel) and
    /// activates it, as ONE undo step; re-applying records nothing. The
    /// project then plays it without the library file: after the file is
    /// deleted, a save/load round trip still plays the copy.
    #[test]
    fn copy_on_apply_dedupes_and_survives_deleting_the_library_file() {
        use crate::groove::library;

        // A real headless engine: the save/load round trip below rebuilds the
        // bus graph.
        let engine = crate::audio::engine::init_headless_engine(44_100, 2).expect("engine");
        struct HeadlessGuard(LiveGraphPtr);
        impl Drop for HeadlessGuard {
            fn drop(&mut self) {
                unsafe {
                    crate::audiograph::engine_stop_workers();
                    crate::audiograph::destroy_live_graph(self.0 .0);
                }
            }
        }
        let _guard = HeadlessGuard(engine.lg_ptr);
        let mut app = App::new(
            engine.state,
            engine.lg_ptr,
            engine.sample_rate,
            engine.buses,
            engine.master_recorder,
            engine.keyboard_tx,
        );
        let process_block = || {
            let mut output = [0.0_f32; 1024];
            unsafe { engine.lg_ptr.process_next_block(output.as_mut_ptr(), 512) };
        };
        app.start_new_project();
        let (group_id, _) = app.create_drum_rack_recorded(None).expect("rack");
        let hat = app.graph_controller().add_blank_sampler_track().expect("hat");
        app.assign_rack_pad_track_recorded(group_id, 42, hat).expect("hat pad");
        let take = two_slot_test_groove(5, "Take", 0.25, &[42]);
        app.grooves = vec![take.clone()];
        let table = |app: &App| app.state.latest_scheduler_snapshot().track_grooves.clone();

        let library_dir = tempfile::tempdir().expect("library dir");
        let user = library_dir.path().join("grooves");
        // "Save to Library" then apply back: the same feel dedupes onto the
        // pool groove it came from.
        library::save_groove_to_library_in(&user, "Take", &take).expect("save take");
        let madlib = two_slot_test_groove(1, "Madlib", 0.4, &[42]);
        let madlib_path = library::save_groove_to_library_in(&user, "Madlib", &madlib).expect("save madlib");
        let load = |stem: &str| {
            library::load_library_groove_in(
                library_dir.path(),
                &user,
                crate::groove::GrooveLibraryTier::User,
                stem,
            )
            .expect("load library groove")
        };
        let undo_len = app.history.undo_len();
        assert_eq!(app.apply_library_groove_recorded(group_id, None, &load("Take")).expect("apply take"), 5);
        assert_eq!(app.grooves.len(), 1, "deduped onto the pool groove");
        assert_eq!(app.history.undo_len(), undo_len + 1);

        let id = app.apply_library_groove_recorded(group_id, None, &load("Madlib")).expect("apply madlib");
        assert_eq!(id, 6, "a new pool groove");
        assert_eq!(app.grooves.len(), 2);
        assert!(app.grooves[1].same_feel(&madlib));
        assert_eq!(app.history.undo_len(), undo_len + 2, "one undo step per apply");
        assert_eq!(*table(&app)[hat].as_ref().unwrap().row, *madlib.pad_row(42).unwrap());
        assert_eq!(app.apply_library_groove_recorded(group_id, None, &load("Madlib")).unwrap(), 6);
        assert_eq!(app.grooves.len(), 2, "re-applying does not duplicate");
        assert_eq!(app.history.undo_len(), undo_len + 2, "and records nothing");

        // Undo removes the copy and the selection together.
        assert!(matches!(
            crate::app::edit::undo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(app.grooves, vec![take.clone()]);
        assert_eq!(rack_active(&app, group_id), Some(5));
        assert!(matches!(
            crate::app::edit::redo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(rack_active(&app, group_id), Some(6));

        // The library file goes away; the project keeps playing its copy,
        // through a save/load round trip too.
        std::fs::remove_file(&madlib_path).expect("delete the library file");
        assert_eq!(*table(&app)[hat].as_ref().unwrap().row, *madlib.pad_row(42).unwrap());
        let project = app.capture_project("copy-on-apply").expect("capture project");
        assert_eq!(project.grooves, app.grooves);
        let project_path = library_dir.path().join("copy-on-apply.json");
        std::fs::write(&project_path, serde_json::to_string(&project).unwrap()).unwrap();
        app.start_new_project();
        assert!(app.grooves.is_empty());
        app.queue_project_load_from_path("copy-on-apply", &project_path).expect("queue load");
        for _ in 0..100 {
            if !app.has_pending_project_load() {
                break;
            }
            app.advance_pending_project_load().expect("load step");
            process_block();
        }
        assert!(!app.has_pending_project_load());
        assert_eq!(app.grooves.len(), 2);
        assert!(app.grooves[1].same_feel(&madlib));
        let group = app.groups.iter().find(|g| g.rack.is_some()).expect("the rack reloads");
        assert_eq!(group.rack.as_ref().unwrap().groove.active, Some(6));
        let hat_track = group.rack_pad_track(42).expect("hat reloads");
        assert_eq!(*table(&app)[hat_track].as_ref().unwrap().row, *madlib.pad_row(42).unwrap());
        process_block();
    }

    fn rack_active(app: &App, group_id: u64) -> Option<crate::groove::GrooveId> {
        app.groups
            .iter()
            .find(|g| g.id == group_id)
            .and_then(|g| g.rack.as_ref())
            .and_then(|rack| rack.groove.active)
    }

    /// Groove UI edits (eseq-groove.4/.9): renaming a pool groove is one undo
    /// step, deleting a pool groove turns it off on EVERY rack playing it in
    /// one undo step, and an amount knob drag coalesces into ONE undo step
    /// when the gesture ends while every drag frame reaches the scheduler's
    /// groove table at once.
    #[test]
    fn rack_groove_rename_delete_and_amount_drag_record_one_step_each() {
        use crate::app::rack_grooves::RackGrooveExtractRequest;
        use crate::sequencer::StepParam;

        let graph = TestLiveGraph::new("drum-rack-groove-ui-test", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        let (group_id, _) = app.create_drum_rack_recorded(None).expect("rack");
        let hat = app.graph_controller().add_blank_sampler_track().expect("hat");
        app.assign_rack_pad_track_recorded(group_id, 42, hat).expect("hat pad");
        let mut scenes = app.capture_synchronized_scene_structure_state().expect("scenes");
        let mut data = scenes.effective_track_pattern(hat).expect("hat pattern");
        data.clear_step_content();
        for step in [0usize, 2] {
            data.track_bits[0] |= 1 << step;
            data.step_data[step][StepParam::Delay.index()] = 0.2;
        }
        assert!(scenes.save_effective_track_pattern(hat, data));
        app.restore_scene_structure_state(&scenes).expect("install the take");
        let groove_id = app
            .extract_rack_groove_recorded(group_id, &RackGrooveExtractRequest::default())
            .expect("extract");
        let rack = |app: &App| app.groups[0].rack.clone().expect("rack");
        let settings = |app: &App| rack(app).groove.clone();
        let timing_in_table = |app: &App| {
            app.state.track_grooves()[hat].as_ref().map(|groove| groove.timing_amount)
        };

        // Rename: one step, refuses empty and unchanged names.
        let undo_len = app.history.undo_len();
        app.rename_pool_groove_recorded(groove_id, " Pocket ").expect("rename");
        assert_eq!(app.grooves[0].name, "Pocket");
        assert_eq!(app.history.undo_len(), undo_len + 1);
        assert!(app.rename_pool_groove_recorded(groove_id, "  ").is_err());
        assert!(app.rename_pool_groove_recorded(groove_id, "Pocket").is_err());
        assert!(app.rename_pool_groove_recorded(99, "X").is_err());
        assert_eq!(app.history.undo_len(), undo_len + 1, "refusals record nothing");

        // Amount drag: live on every frame, one undo step at the end.
        let undo_len = app.history.undo_len();
        for value in [0.9f32, 0.7, 0.4, 7.0] {
            assert!(crate::app::edit::apply_rack_groove_amount_drag(&mut app, group_id, None, |s| {
                s.timing_amount = value
            })
            .expect("drag"));
            let clamped = value.min(crate::groove::GROOVE_TIMING_AMOUNT_MAX);
            assert_eq!(settings(&app).timing_amount, clamped);
            assert_eq!(timing_in_table(&app), Some(clamped), "the scheduler sees each frame");
        }
        assert!(!crate::app::edit::apply_rack_groove_amount_drag(&mut app, group_id, None, |s| {
            s.timing_amount = 1.5
        })
        .expect("unchanged"), "an unchanged value is not an edit");
        assert_eq!(app.history.undo_len(), undo_len, "nothing recorded mid-drag");
        crate::app::edit::finish_active_gesture(&mut app);
        assert_eq!(app.history.undo_len(), undo_len + 1, "one step per drag");
        // A second drag on another amount is its own step.
        crate::app::edit::apply_rack_groove_amount_drag(&mut app, group_id, None, |s| {
            s.random_amount = 0.5
        })
        .expect("random drag");
        crate::app::edit::finish_active_gesture(&mut app);
        assert_eq!(app.history.undo_len(), undo_len + 2);
        assert!(matches!(
            crate::app::edit::undo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(settings(&app).random_amount, 0.0);
        assert_eq!(settings(&app).timing_amount, 1.5);
        assert!(matches!(
            crate::app::edit::undo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(settings(&app).timing_amount, 1.0, "the drag's start value");
        assert_eq!(timing_in_table(&app), Some(1.0));

        // A second rack plays the same pool groove, and a third plays
        // another one.
        let (second_id, _) = app.create_drum_rack_recorded(None).expect("second rack");
        let hat2 = app.graph_controller().add_blank_sampler_track().expect("hat 2");
        app.assign_rack_pad_track_recorded(second_id, 42, hat2).expect("hat 2 pad");
        app.set_rack_active_groove_recorded(second_id, None, Some(groove_id)).expect("second plays it");
        let (third_id, _) = app.create_drum_rack_recorded(None).expect("third rack");
        let other = app
            .apply_library_groove_recorded(third_id, None, &crate::groove::mpc_swing_groove(58, 0.25))
            .expect("third plays a swing");
        assert_eq!(app.racks_using_groove(groove_id), vec![group_id, second_id]);
        let active_of = |app: &App, id: u64| {
            app.groups.iter().find(|g| g.id == id).unwrap().rack.as_ref().unwrap().groove.active
        };

        // Delete the in-use groove: gone from the pool, and BOTH racks play
        // straight again, in ONE undo step.
        let undo_len = app.history.undo_len();
        let turned_off = app.delete_pool_groove_recorded(groove_id).expect("delete");
        assert_eq!(turned_off, vec![group_id, second_id]);
        assert_eq!(app.history.undo_len(), undo_len + 1, "one undo step");
        assert!(app.grooves.iter().all(|g| g.id != groove_id));
        assert_eq!(active_of(&app, group_id), None);
        assert_eq!(active_of(&app, second_id), None);
        assert_eq!(active_of(&app, third_id), Some(other), "another groove's rack is untouched");
        assert!(app.state.track_grooves()[hat].is_none());
        assert!(app.state.track_grooves()[hat2].is_none());
        assert!(app.delete_pool_groove_recorded(groove_id).is_err());
        assert!(matches!(
            crate::app::edit::undo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(app.grooves.len(), 2);
        assert_eq!(active_of(&app, group_id), Some(groove_id));
        assert_eq!(active_of(&app, second_id), Some(groove_id));
        assert!(app.state.track_grooves()[hat2].is_some(), "undo re-grooves both racks");
        // Deleting the swing turns off only the rack playing it.
        assert_eq!(app.delete_pool_groove_recorded(other).expect("delete swing"), vec![third_id]);
        assert_eq!(active_of(&app, group_id), Some(groove_id));
        graph.process_block();
    }

    /// Drum rack v2 slice 6: the pad-note badge moves a pad on the pad
    /// keyboard without disturbing anything else about it, and refuses to
    /// collide with a pad that is already there.
    #[test]
    fn rack_pad_notes_can_move_and_swap_on_collision() {
        let graph = TestLiveGraph::new("drum-rack-pad-note-test", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        let (group_id, _) = app
            .create_drum_rack_recorded(None)
            .expect("drum rack should be created");
        let kick = app.graph_controller().add_blank_sampler_track().expect("kick track");
        let snare = app.graph_controller().add_blank_sampler_track().expect("snare track");
        app.assign_rack_pad_track_recorded(group_id, 36, kick).expect("kick pad");
        app.assign_rack_pad_track_recorded(group_id, 38, snare).expect("snare pad");
        app.set_rack_pad_choke_group_recorded(group_id, 38, Some(2))
            .expect("snare choke");

        app.set_rack_pad_note_recorded(group_id, 38, 40)
            .expect("a free note accepts the pad");
        let rack = |app: &App| app.groups[0].rack.clone().expect("rack config");
        assert_eq!(rack(&app).pad_index_for_note(38), None);
        let moved = rack(&app).pad_index_for_note(40).expect("pad moved to 40");
        assert_eq!(
            app.groups[0].members[rack(&app).pads[moved].member],
            snare,
            "the pad keeps its member track"
        );
        assert_eq!(
            rack(&app).choke_group(moved),
            Some(2),
            "the pad keeps its choke group"
        );
        assert_eq!(app.groups[0].rack_pad_track(40), Some(snare));

        app.set_rack_pad_note_recorded(group_id, 40, 36)
            .expect("an occupied note swaps the two pads");
        assert_eq!(app.groups[0].rack_pad_track(36), Some(snare), "pads swap notes");
        assert_eq!(app.groups[0].rack_pad_track(40), Some(kick), "pads swap notes");
        app.set_rack_pad_note_recorded(group_id, 36, 40)
            .expect("swap back");
        assert_eq!(app.groups[0].rack_pad_track(40), Some(snare));
        assert_eq!(app.groups[0].rack_pad_track(36), Some(kick));
        assert!(
            app.set_rack_pad_note_recorded(group_id, 40, 40).is_err(),
            "a no-op is not an edit",
        );
        assert!(
            app.set_rack_pad_note_recorded(group_id, 40, 200).is_err(),
            "pad notes outside the drum rack range are rejected",
        );
        // Undo the swap-back, then the swap: a swap is one history entry that
        // restores both pads at once.
        assert!(matches!(
            crate::app::edit::undo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(app.groups[0].rack_pad_track(36), Some(snare), "undo restores the swap");
        assert_eq!(app.groups[0].rack_pad_track(40), Some(kick), "undo restores the swap");
        assert!(matches!(
            crate::app::edit::undo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(app.groups[0].rack_pad_track(36), Some(kick), "undo unswaps both pads");
        assert_eq!(app.groups[0].rack_pad_track(40), Some(snare), "undo unswaps both pads");
        assert!(matches!(
            crate::app::edit::undo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(
            app.groups[0].rack_pad_track(38),
            Some(snare),
            "undo puts the pad back on its old note"
        );
        graph.process_block();
    }

    /// A kit carries each member's variant pads and its voice settings (gate,
    /// envelope, polyphony): loading it as a new rack and auditioning it onto
    /// an existing one both bring them back.
    #[test]
    fn a_kit_carries_pad_variants_and_member_voice_settings() {
        let graph = TestLiveGraph::new("drum-rack-kit-variants-voice-test", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        let sample = std::path::Path::new("../../content/impulses/lexicon-300-rich-plate.wav");
        let (group_id, _) = app
            .create_drum_rack_recorded(Some("Variant Kit".to_string()))
            .expect("drum rack should be created");
        let kick = app.graph_controller().add_track(sample).expect("kick track");
        let hat = app.graph_controller().add_track(sample).expect("hat track");
        app.assign_rack_pad_track_recorded(group_id, 36, kick).expect("kick pad");
        app.assign_rack_pad_track_recorded(group_id, 42, hat).expect("hat pad");
        app.add_rack_pad_variant(group_id, hat, 43).expect("hat variant");
        app.set_rack_pad_variant_value(group_id, 43, "gain", Some(0.25)).expect("variant value");
        crate::app::edit::try_apply_command(&mut app, crate::app::AppCommand::ToggleTrackGate { track: hat })
            .expect("ungate the hat");
        crate::app::edit::try_apply_command(
            &mut app,
            crate::app::AppCommand::SetTrackRelease { track: hat, ms: 120.0 },
        )
        .expect("hat release");
        assert!(!app.state.pattern.track_params[hat].is_gate_on());

        let (kit, _) = app
            .capture_rack_as_kit(group_id, "Variant Kit", Vec::new(), String::new(), &[])
            .expect("rack should capture as a kit");
        assert_eq!(kit.pads[1].variants.len(), 1);
        let directory = std::env::temp_dir().join(format!(
            "eseq-kit-variants-voice-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&directory).expect("kit test directory");
        let path = directory.join("Variant-Kit.kit");
        std::fs::write(&path, serde_json::to_string(&kit).expect("serialize kit")).expect("write kit");

        let assert_loaded = |app: &App, rack_id: u64, what: &str| {
            let group = app.groups.iter().find(|group| group.id == rack_id).expect("rack");
            let rack = group.rack.as_ref().expect("rack config");
            assert_eq!(rack.pads.len(), 3, "{what}: two plain pads and the variant");
            let variant = &rack.pads[rack.pad_index_for_note(43).expect("variant pad")];
            let plain = &rack.pads[rack.pad_index_for_note(42).expect("hat pad")];
            assert_eq!(variant.variant, 1, "{what}");
            assert_eq!(variant.member, plain.member, "{what}: the variant plays the hat member");
            assert_eq!(variant.values.get("gain").copied(), Some(0.25), "{what}");
            let hat_track = group.rack_pad_track(42).expect("hat member");
            let kick_track = group.rack_pad_track(36).expect("kick member");
            assert!(
                app.state.rack_pad_variants().iter().any(|published| published.track == hat_track),
                "{what}: the variant is live, not just stored"
            );
            let hat_params = &app.state.pattern.track_params[hat_track];
            assert!(!hat_params.is_gate_on(), "{what}: the hat stays ungated");
            assert_eq!(hat_params.get_release_ms(), 120.0, "{what}");
            assert!(app.state.pattern.track_params[kick_track].is_gate_on(), "{what}");
            hat_track
        };
        // Every stored pattern of the member agrees with the live surface.
        let assert_saved_ungated = |app: &mut App, hat_track: usize, what: &str| {
            let project = app.capture_project("kit-voice").expect("capture project");
            for pattern in &project.patterns {
                assert!(!pattern.track_params[hat_track].gate, "{what}: saved patterns stay ungated");
            }
        };

        let (loaded_id, failures) = app.load_kit_as_rack(&path).expect("kit should load");
        assert!(failures.is_empty(), "kit should load cleanly: {failures:?}");
        let hat_track = assert_loaded(&app, loaded_id, "new rack");
        assert_saved_ungated(&mut app, hat_track, "new rack");

        // Auditioning onto an existing rack whose pads are gated again.
        let loaded_hat = app.groups.iter().find(|group| group.id == loaded_id)
            .and_then(|group| group.rack_pad_track(42)).expect("loaded hat");
        crate::app::edit::try_apply_command(
            &mut app,
            crate::app::AppCommand::ToggleTrackGate { track: loaded_hat },
        )
        .expect("gate the loaded hat again");
        app.remove_rack_pad_variant(loaded_id, 43).expect("drop the loaded variant");
        let history_before = app.history.undo_len();
        app.load_kit_onto_rack(loaded_id, &path).expect("audition");
        assert_eq!(app.history.undo_len(), history_before + 1, "audition is one undo entry");
        let hat_track = assert_loaded(&app, loaded_id, "audition");
        assert_saved_ungated(&mut app, hat_track, "audition");
        let _ = std::fs::remove_dir_all(&directory);
    }

    /// Drum rack v2 slice 6: a kit is the rack's config plus one Sound per
    /// pad. Loading one rebuilds the whole kit — group, pad map, choke groups
    /// and member instruments — beside whatever is already in the project, and
    /// carries no patterns with it.
    #[test]
    fn a_drum_rack_round_trips_through_a_saved_kit() {
        let graph = TestLiveGraph::new("drum-rack-kit-roundtrip-test", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        let sample = std::path::Path::new("../../content/impulses/lexicon-300-rich-plate.wav");
        let (group_id, _) = app
            .create_drum_rack_recorded(Some("Test Kit".to_string()))
            .expect("drum rack should be created");
        let kick = app.graph_controller().add_track(sample).expect("kick track");
        let hat = app.graph_controller().add_track(sample).expect("hat track");
        app.assign_rack_pad_track_recorded(group_id, 36, kick).expect("kick pad");
        app.assign_rack_pad_track_recorded(group_id, 42, hat).expect("hat pad");
        app.set_rack_pad_choke_group_recorded(group_id, 42, Some(3))
            .expect("hat choke");
        // A pattern on a member track is exactly what a kit must NOT carry.
        app.state.toggle_step_and_clear_plocks(kick, 0);
        // The rack bus's own insert chain IS part of the kit
        // (docs/rack-clips-and-break-kits-spec.md §7.1).
        let rack_bus_id = app.groups.iter().find(|group| group.id == group_id)
            .expect("rack group").bus_id;
        let rack_bus_idx = app.buses.iter().position(|bus| bus.id.0 == rack_bus_id)
            .expect("rack bus");
        let filter_slot = app
            .apply_recorded_bus_effect_chain_mutation(rack_bus_idx, "Add bus effect", |app| {
                app.add_builtin_bus_effect_sync(rack_bus_idx, "Filter")
            })
            .expect("rack bus filter");
        app.buses[rack_bus_idx].effect_slots[filter_slot].defaults[0] = 0.37;
        app.save_current_bus_pattern();

        let (kit, warnings) = app
            .capture_rack_as_kit(group_id, "Test Kit", Vec::new(), String::new(), &[])
            .expect("rack should capture as a kit");
        assert!(warnings.is_empty(), "a rack with no sequencers exports cleanly");
        assert!(kit.clips.is_empty(), "no scene chosen means no clip bank");
        assert_eq!(kit.pads.len(), 2);
        assert_eq!(kit.pads[0].pad_note, 36);
        assert_eq!(kit.pads[1].pad_note, 42);
        assert_eq!(kit.pads[1].choke_group, Some(3));
        let chain = kit.bus_chain.as_ref().expect("kit carries the rack bus chain");
        assert_eq!(chain.effects.len(), 1);
        assert_eq!(chain.effects[0].name, "builtin:Filter");
        assert_eq!(chain.effects[0].slot.defaults[0].to_bits(), 0.37_f32.to_bits());

        let directory = std::env::temp_dir().join(format!(
            "eseq-kit-roundtrip-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&directory).expect("kit test directory");
        let path = directory.join("Test-Kit.kit");
        std::fs::write(
            &path,
            serde_json::to_string(&kit).expect("serialize kit"),
        )
        .expect("write kit");

        let tracks_before = app.tracks.len();
        let (loaded_id, failures) = app.load_kit_as_rack(&path).expect("kit should load");
        assert!(failures.is_empty(), "kit pads should all load: {failures:?}");
        assert_ne!(loaded_id, group_id, "a kit loads as a NEW rack");
        assert_eq!(
            app.tracks.len(),
            tracks_before + 2,
            "each pad claims its own member track"
        );

        let loaded = app
            .groups
            .iter()
            .find(|group| group.id == loaded_id)
            .expect("loaded rack");
        assert_eq!(loaded.name, "Test Kit");
        let loaded_rack = loaded.rack.as_ref().expect("loaded rack config");
        assert_eq!(loaded_rack.pads.len(), 2);
        let hat_pad = loaded_rack.pad_index_for_note(42).expect("hat pad");
        assert_eq!(loaded_rack.choke_group(hat_pad), Some(3));
        let loaded_kick = loaded.rack_pad_track(36).expect("loaded kick member");
        assert_ne!(loaded_kick, kick, "the kit built its own member tracks");
        assert_eq!(
            app.state.runtime.rack_choke_keys[loaded.rack_pad_track(42).expect("loaded hat")]
                .load(std::sync::atomic::Ordering::Acquire),
            crate::sequencer::rack_choke_key(loaded_id, 3),
            "the loaded kit's choke groups are live, not just stored"
        );
        assert!(
            !app.state.pattern.patterns[loaded_kick].is_active(0),
            "a kit carries instruments and fx, never patterns"
        );
        let loaded_bus_idx = app.buses.iter().position(|bus| bus.id.0 == loaded.bus_id)
            .expect("loaded rack bus");
        assert_eq!(
            app.buses[loaded_bus_idx].effect_descriptors[0].name, "Filter",
            "the loaded kit rebuilt the rack bus chain"
        );
        assert_ne!(app.buses[loaded_bus_idx].effect_slots[0].node_id, 0, "bus effect is live");
        assert_eq!(
            app.buses[loaded_bus_idx].effect_slots[0].defaults[0].to_bits(),
            0.37_f32.to_bits(),
            "bus effect parameters travel with the kit"
        );
        assert_eq!(
            app.buses[loaded_bus_idx].effect_slots[1].node_id, 0,
            "only the saved chain lands"
        );

        // Auditioning the kit onto a rack whose bus has a different chain
        // replaces that chain, and one undo brings the old chain back.
        let (other_id, other_bus) = app
            .create_drum_rack_recorded(Some("Other".to_string()))
            .expect("second rack");
        let other_bus_idx = app.buses.iter().position(|bus| bus.id == other_bus).unwrap();
        let other_member = app.graph_controller().add_track(sample).expect("other member");
        app.assign_rack_pad_track_recorded(other_id, 36, other_member).expect("other pad");
        app.apply_recorded_bus_effect_chain_mutation(other_bus_idx, "Add bus effect", |app| {
            app.add_builtin_bus_effect_sync(other_bus_idx, "Reverb")
        })
        .expect("other rack reverb");
        app.load_kit_onto_rack(other_id, &path).expect("kit auditions onto the other rack");
        assert_eq!(app.buses[other_bus_idx].effect_descriptors[0].name, "Filter");
        assert_eq!(
            app.buses[other_bus_idx].effect_slots[0].defaults[0].to_bits(),
            0.37_f32.to_bits()
        );
        assert!(matches!(
            crate::app::edit::undo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(
            app.buses[other_bus_idx].effect_descriptors[0].name, "Reverb",
            "undoing the audition restores the rack's previous bus chain"
        );

        std::fs::remove_dir_all(&directory).expect("clean kit test directory");
        graph.process_block();
    }

    /// eseq-172r.4: a BREAK kit carries the rack's clip bank and its
    /// rack-owned sequencers, and importing one into a different project
    /// rebuilds all of it beside the existing tracks — silent, because every
    /// existing scene points at `None` until a clip is launched (spec 7.2-7.3).
    /// A rack's modulators are part of its patch (§7.5): a modulator member
    /// travels as a modulator pad with its settings, and the rack's internal
    /// cables — modulator -> member input, modulator -> the rack bus's own
    /// input — come back on load, in every scene. A cable leaving the rack
    /// does not travel, and an empty member track is left out with a warning
    /// rather than failing the export.
    #[test]
    fn a_kit_carries_its_modulators_and_internal_cables() {
        use crate::sequencer::{BusId, ModConnection, ModDestination};
        let graph = TestLiveGraph::new("kit-modulator-patch", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        let sample = std::path::Path::new("../../content/impulses/lexicon-300-rich-plate.wav");
        let outsider = app.graph_controller().add_track(sample).expect("outsider");
        let (group_id, rack_bus) = app
            .create_drum_rack_recorded(Some("Patch".to_string()))
            .expect("drum rack");
        let kick = app.graph_controller().add_track(sample).expect("kick");
        let lfo = app.graph_controller().add_modulator_track().expect("modulator");
        let blank = app.graph_controller().add_empty_track().expect("empty");
        for (note, track) in [(36, kick), (38, lfo), (40, blank)] {
            app.assign_rack_pad_track_recorded(group_id, note, track).expect("pad");
        }
        app.tracks[kick] = "Kick".to_string();
        app.tracks[lfo] = "LFO".to_string();
        app.tracks[blank] = "Blank".to_string();
        app.state.launch_scene(
            0,
            app.tracks.len(),
            &app.graph.track_buffer_ids,
            &app.graph.track_sample_rates,
            &app.tracks,
            &app.graph.track_instrument_types,
        );
        // A modulator setting that is not the default.
        let param_idx = 0;
        let default = app.effective_instrument_param_value(lfo, param_idx).expect("param");
        let changed = if default > 0.5 { default - 0.25 } else { default + 0.25 };
        crate::app::command::apply_command(
            &mut app,
            crate::app::command::AppCommand::SetInstrumentParam { track: lfo, param_idx, value: changed },
        );
        // Two internal cables and one leaving the rack.
        app.graph_controller()
            .set_mod_route_to_destination(lfo, 0, ModDestination::Track(kick), 0)
            .expect("lfo -> kick");
        app.graph_controller()
            .set_mod_route_to_destination(lfo, 0, ModDestination::Bus(rack_bus), 1)
            .expect("lfo -> rack bus");
        app.graph_controller()
            .set_mod_route_to_destination(lfo, 0, ModDestination::Track(outsider), 2)
            .expect("lfo -> outsider");

        let name = format!("kit-modulator-patch-{}", std::process::id());
        let (path, warnings) = app
            .save_rack_as_kit(group_id, &name, true, &[])
            .expect("save kit");
        let kit = crate::project::load_kit_preset(&path).expect("kit parses");
        assert!(
            warnings.iter().any(|w| w.contains("'Blank'") && w.contains("empty")),
            "the empty pad is reported: {warnings:?}"
        );
        assert!(
            warnings.iter().any(|w| w.contains("1 modulation cable leaving the rack")),
            "the outside cable is reported: {warnings:?}"
        );
        let pad_names: Vec<&str> = kit.pads.iter().map(|pad| pad.name.as_str()).collect();
        assert_eq!(pad_names, vec!["Kick", "LFO"]);
        assert!(kit.pads[0].sound.is_some() && kit.pads[0].modulator.is_none());
        assert!(kit.pads[1].sound.is_none() && kit.pads[1].is_modulator());
        assert_eq!(
            kit.mod_connections,
            vec![
                crate::project::ProjectKitModConnection {
                    source_output: 0,
                    source_pad: 1,
                    destination: crate::project::ProjectKitModDestination::Pad(0),
                    dest_input: 0,
                },
                crate::project::ProjectKitModConnection {
                    source_output: 0,
                    source_pad: 1,
                    destination: crate::project::ProjectKitModDestination::RackBus,
                    dest_input: 1,
                },
            ]
        );

        // Load into a project that already has two scenes: the patch lands
        // in both.
        let graph2 = TestLiveGraph::new("kit-modulator-patch-load", 64, 44_100, 2);
        let mut app2 = test_app_for_live_graph(&graph2, 0);
        app2.state.with_scenes_mut(|scenes| {
            scenes.new_scene();
        });
        let (gid2, failures) = app2.load_kit_as_rack(&path).expect("load kit");
        let _ = std::fs::remove_file(&path);
        assert!(failures.is_empty(), "clean load: {failures:?}");
        let group = app2.groups.iter().find(|g| g.id == gid2).unwrap().clone();
        assert_eq!(group.members.len(), 2);
        let rack = group.rack.as_ref().unwrap();
        let kick2 = group.members[rack.pads.iter().find(|p| p.pad_note == 36).unwrap().member];
        let lfo2 = group.members[rack.pads.iter().find(|p| p.pad_note == 38).unwrap().member];
        assert_eq!(app2.graph.track_instrument_types[lfo2], InstrumentType::Modulator);
        assert_eq!(app2.tracks[lfo2], "LFO");
        let restored = app2.effective_instrument_param_value(lfo2, param_idx).expect("param");
        assert!((restored - changed).abs() < 1e-5, "modulator setting restored: {restored} vs {changed}");
        let expected = vec![
            ModConnection { source_output: 0, source_track: lfo2, destination: ModDestination::Track(kick2), dest_input: 0 },
            ModConnection { source_output: 0, source_track: lfo2, destination: ModDestination::Bus(BusId(group.bus_id)), dest_input: 1 },
        ];
        app2.state.with_scenes(|scenes| {
            assert_eq!(scenes.scenes.len(), 2);
            for (idx, scene) in scenes.scenes.iter().enumerate() {
                assert_eq!(scene.mod_connections, expected, "scene {idx} carries the patch");
            }
        });
        assert_eq!(app2.graph.applied_mod_routes.len(), 2, "both cables reached the engine");
    }

    #[test]
    fn a_break_kit_round_trips_a_clip_bank_and_its_rack_sequencers() {
        let graph = TestLiveGraph::new("break-kit-export-test", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        let sample = std::path::Path::new("../../content/impulses/lexicon-300-rich-plate.wav");
        let (group_id, _) = app
            .create_drum_rack_recorded(Some("Break".to_string()))
            .expect("drum rack");
        let kick = app.graph_controller().add_track(sample).expect("kick");
        let snare = app.graph_controller().add_track(sample).expect("snare");
        let hat = app.graph_controller().add_track(sample).expect("hat");
        for (note, track) in [(36, kick), (38, snare), (42, hat)] {
            app.assign_rack_pad_track_recorded(group_id, note, track).expect("pad");
        }
        app.state.with_scenes_mut(|scenes| {
            for _ in 0..3 {
                scenes.new_scene();
            }
            scenes.current_scene = 0;
        });
        let relaunch = |app: &App, scene: usize| {
            app.state.launch_scene(
                scene,
                app.tracks.len(),
                &app.graph.track_buffer_ids,
                &app.graph.track_sample_rates,
                &app.tracks,
                &app.graph.track_instrument_types,
            );
        };
        // One distinct step pattern per scene, seeded through scene launch (the
        // live-grid save-back point).
        let seeded: [[usize; 3]; 4] = [[0, 1, 2], [3, 4, 5], [6, 7, 8], [9, 10, 11]];
        for (scene, steps) in seeded.iter().enumerate() {
            relaunch(&app, scene);
            for (track, step) in [kick, snare, hat].into_iter().zip(steps.iter()) {
                app.state.toggle_step_and_clear_plocks(track, *step);
            }
        }
        relaunch(&app, 0);

        // A rack-owned sequencer, and one clip-scoped override for it.
        let sequencer_id = crate::lisp_host::graph_instance_id("brk", Some(group_id));
        app.attach_rack_sequencer_recorded(
            group_id,
            sequencer_id,
            "brk",
            "(import demos.break)",
        )
        .expect("attach rack sequencer");
        app.convert_rack_to_clips_recorded(group_id).expect("convert to clips");
        let scene_clip = |app: &App, scene: usize| {
            app.state
                .with_scenes(|scenes| scenes.scene_rack_clip(scene, group_id))
        };
        // Route node instance 0 at member 2 (the hat) in scene 2's clip only.
        let clip_for_scene_2 = scene_clip(&app, 2).expect("scene 2 has a clip");
        app.state.with_scenes_mut(|scenes| {
            let clip = scenes
                .rack_bank_mut(group_id)
                .and_then(|bank| bank.clip_mut(clip_for_scene_2))
                .expect("clip");
            clip.graph_overrides = vec![crate::graph::ProjectGraphOverrides {
                sequencer_id,
                owner_rack: Some(group_id),
                node_intrinsics: vec![crate::graph::ProjectGraphNodeIntrinsicOverride {
                    group: "nrn".into(),
                    instance: 0,
                    resolution: None,
                    delay_steps: None,
                    quantize: None,
                    route: Some(crate::graph::ProjectGraphRouteOverride::Track(2)),
                    route_variant: None,
                    seed_from: None,
                    seed_on_reset: None,
                    duration: None,
                    swing: None,
                    neural_group: None,
                    process_chain: None,
                }],
                ..Default::default()
            }];
        });

        // Export scenes 1 and 2 only.
        let (kit, warnings) = app
            .capture_rack_as_kit(group_id, "Break Kit", Vec::new(), String::new(), &[1, 2])
            .expect("break kit captures");
        assert!(warnings.is_empty(), "an imported package source exports cleanly: {warnings:?}");
        assert_eq!(kit.clips.len(), 2, "one clip per chosen scene");
        assert_eq!(kit.sequencers.len(), 1);
        assert_eq!(kit.sequencers[0].source, "(import demos.break)");
        assert_eq!(kit.clips[0].members, vec![true, true, true]);

        let directory = std::env::temp_dir().join(format!(
            "eseq-break-kit-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&directory).expect("kit test directory");
        let path = directory.join("Break-Kit.kit");
        std::fs::write(&path, serde_json::to_string(&kit).expect("serialize kit"))
            .expect("write kit");

        // A DIFFERENT project, with more scenes than the kit knows about.
        let host_graph = TestLiveGraph::new("break-kit-import-test", 64, 44_100, 2);
        let mut host = test_app_for_live_graph(&host_graph, 0);
        host.state.with_scenes_mut(|scenes| {
            for _ in 0..5 {
                scenes.new_scene();
            }
            scenes.current_scene = 0;
        });
        let scene_count = host.state.with_scenes(|scenes| scenes.scenes.len());
        assert_eq!(scene_count, 6);
        // A rack already in the host project, so the imported one gets a
        // different group id and the re-derivation of the sequencer ids is
        // actually exercised.
        host.create_drum_rack_recorded(Some("Existing".to_string())).expect("host rack");
        let undo_len = host.history.undo_len();
        let (loaded_id, failures) = host.load_kit_as_rack(&path).expect("break kit loads");
        assert!(failures.is_empty(), "the kit should land whole: {failures:?}");
        assert_eq!(
            host.history.undo_len(),
            undo_len + 1,
            "the whole kit load is one undo entry"
        );

        let loaded = host.groups.iter().find(|group| group.id == loaded_id).expect("rack");
        let loaded_members = loaded.members.clone();
        assert_eq!(loaded_members.len(), 3);
        let loaded_rack = loaded.rack.as_ref().expect("rack config");
        // The sequencer came back, re-keyed for THIS rack.
        assert_eq!(loaded_rack.sequencers.len(), 1);
        let new_sequencer_id = crate::lisp_host::graph_instance_id("brk", Some(loaded_id));
        assert_eq!(loaded_rack.sequencers[0].sequencer_id, new_sequencer_id);
        assert_ne!(new_sequencer_id, sequencer_id, "a rack-owned id is derived from its rack");

        let bank = host.rack_clip_bank(loaded_id);
        assert_eq!(bank.len(), 2, "the kit's two clips fill the new rack's bank");
        assert!(
            host.state.with_scenes(|scenes| (0..scene_count)
                .all(|scene| scenes.scene_rack_clip(scene, loaded_id).is_none())),
            "every existing project scene points at None: the rack is silent until launched"
        );
        // The override followed the new rack: new instance id, new owner.
        let clip_overrides = host.state.with_scenes(|scenes| {
            scenes
                .rack_bank(loaded_id)
                .map(|bank| bank.clips[1].graph_overrides.clone())
                .unwrap_or_default()
        });
        assert_eq!(clip_overrides.len(), 1);
        assert_eq!(clip_overrides[0].sequencer_id, new_sequencer_id);
        assert_eq!(clip_overrides[0].owner_rack, Some(loaded_id));
        assert!(matches!(
            clip_overrides[0].node_intrinsics[0].route,
            Some(crate::graph::ProjectGraphRouteOverride::Track(2))
        ));

        // Launching a clip plays the exported scene's content on the new
        // members; the composed snapshot is the proof.
        let host_relaunch = |app: &App, scene: usize| {
            app.state.launch_scene(
                scene,
                app.tracks.len(),
                &app.graph.track_buffer_ids,
                &app.graph.track_sample_rates,
                &app.tracks,
                &app.graph.track_instrument_types,
            );
        };
        let member_bits = |app: &App, scene: usize| -> Vec<u64> {
            app.state.with_scenes(|scenes| {
                let snapshot = scenes.scene_snapshot(scene).expect("snapshot");
                loaded_members
                    .iter()
                    .map(|track| snapshot.track_pattern_data(*track).expect("lane").track_bits[0])
                    .collect()
            })
        };
        assert_eq!(member_bits(&host, 0), vec![0, 0, 0], "silent before a launch");
        host_relaunch(&host, 3);
        host.set_current_rack_clip_recorded(loaded_id, Some(bank[1].0))
            .expect("launch the kit's second clip");
        // Scene 2 of the source seeded steps 6, 7, 8 on kick, snare, hat.
        assert_eq!(member_bits(&host, 3), vec![1 << 6, 1 << 7, 1 << 8]);
        host_relaunch(&host, 3);
        assert_eq!(
            member_bits(&host, 0),
            vec![0, 0, 0],
            "the scenes nobody pointed stay silent"
        );

        std::fs::remove_dir_all(&directory).expect("clean kit test directory");
        graph.process_block();
        host_graph.process_block();
    }

    /// eseq-172r.2: a graph sequencer moves into a rack only when every route
    /// is a member; its overrides then speak member indices, a member leaving
    /// silences its nodes inside the same undo entry, and detaching expands
    /// the routes back to tracks.
    /// Converting a legacy rack to clips is ONE undoable patch and changes
    /// nothing audible: every scene keeps composing exactly the member slices
    /// it composed before (rack-clips spec §4.3). Launching a clip afterwards
    /// is a scene edit that composes the other clip's slices instead.
    #[test]
    fn a_legacy_rack_converts_to_clips_with_no_audible_change_and_undoes_in_one_step() {
        let graph = TestLiveGraph::new("rack-clips-convert-test", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        let sample = std::path::Path::new("../../content/impulses/lexicon-300-rich-plate.wav");
        let (group_id, _) = app
            .create_drum_rack_recorded(Some("Break".to_string()))
            .expect("drum rack");
        let kick = app.graph_controller().add_track(sample).expect("kick");
        let snare = app.graph_controller().add_track(sample).expect("snare");
        for (note, track) in [(36, kick), (38, snare)] {
            app.assign_rack_pad_track_recorded(group_id, note, track).expect("pad");
        }
        app.state.with_scenes_mut(|scenes| {
            scenes.new_scene();
            scenes.current_scene = 0;
        });
        let members = app.groups.iter().find(|g| g.id == group_id).unwrap().members.clone();
        assert_eq!(members, vec![kick, snare]);

        // Scene launch is also the live-grid save-back point, so seeding has to
        // go through it: write steps into the live lanes, then launch the other
        // scene, which persists them into the one being left.
        let relaunch = |app: &App, scene: usize| {
            app.state.launch_scene(
                scene,
                app.tracks.len(),
                &app.graph.track_buffer_ids,
                &app.graph.track_sample_rates,
                &app.tracks,
                &app.graph.track_instrument_types,
            );
        };
        relaunch(&app, 0);
        for track in [kick, snare] {
            app.state.toggle_step_and_clear_plocks(track, 0);
        }
        relaunch(&app, 1);
        for track in [kick, snare] {
            app.state.toggle_step_and_clear_plocks(track, 1);
            app.state.toggle_step_and_clear_plocks(track, 2);
        }
        relaunch(&app, 0);
        let member_bits = |app: &App| -> Vec<Vec<u64>> {
            app.state.with_scenes(|scenes| {
                (0..scenes.scenes.len())
                    .map(|scene_idx| {
                        let snapshot = scenes.scene_snapshot(scene_idx).expect("snapshot");
                        [kick, snare]
                            .into_iter()
                            .map(|track| {
                                snapshot.track_pattern_data(track).expect("lane").track_bits[0]
                            })
                            .collect()
                    })
                    .collect()
            })
        };
        let before = member_bits(&app);
        assert_eq!(before, vec![vec![0b0001, 0b0001], vec![0b0110, 0b0110]]);
        assert!(app.rack_is_legacy(group_id));

        let undo_len = app.history.undo_len();
        let created = app.convert_rack_to_clips_recorded(group_id).expect("convert");
        assert_eq!(created, 2, "one clip per scene that had content");
        assert!(!app.rack_is_legacy(group_id));
        assert_eq!(member_bits(&app), before, "conversion is not audible");
        assert_eq!(
            app.history.undo_len(),
            undo_len + 1,
            "the whole conversion is one undo entry"
        );

        // Launching scene 0's clip into scene 1 makes scene 1 play scene 0's
        // slices — the whole point of the clip pointer.
        let bank = app.rack_clip_bank(group_id);
        assert_eq!(bank.len(), 2);
        assert!(bank[0].2, "scene 0 points at the first clip");
        relaunch(&app, 1);
        app.set_current_rack_clip_recorded(group_id, Some(bank[0].0)).expect("launch");
        assert_eq!(member_bits(&app)[1], vec![0b0001, 0b0001]);
        relaunch(&app, 1);
        assert_eq!(
            member_bits(&app)[0],
            vec![0b0001, 0b0001],
            "scene 0's clip is untouched by scene 1 pointing at it too"
        );

        // Silence is explicit: a None pointer empties the members.
        app.set_current_rack_clip_recorded(group_id, None).expect("silence");
        assert_eq!(member_bits(&app)[1], vec![0, 0]);
        relaunch(&app, 1);

        // Undo back past the conversion restores the legacy rack exactly.
        for _ in 0..3 {
            assert!(matches!(
                crate::app::edit::undo(&mut app),
                crate::app::history::HistoryReplay::Applied(_)
            ));
        }
        assert!(app.rack_is_legacy(group_id));
        assert_eq!(member_bits(&app), before);
    }

    #[test]
    fn graph_sequencer_moves_into_rack_follows_member_leave_and_detaches() {
        use crate::graph::{
            GraphDurationSpec, GraphManifest, GraphSwingSpec, NodeProto,
            ProjectGraphNodeIntrinsicOverride, ProjectGraphOverrides, ProjectGraphRouteOverride,
            ShapeSpec,
        };
        let graph = TestLiveGraph::new("rack-owned-sequencer-test", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        let sample = std::path::Path::new("../../content/impulses/lexicon-300-rich-plate.wav");
        let (group_id, _) = app
            .create_drum_rack_recorded(Some("Break".to_string()))
            .expect("drum rack");
        let outside = app.graph_controller().add_track(sample).expect("outside track");
        let kick = app.graph_controller().add_track(sample).expect("kick");
        let snare = app.graph_controller().add_track(sample).expect("snare");
        let hat = app.graph_controller().add_track(sample).expect("hat");
        for (note, track) in [(36, kick), (38, snare), (42, hat)] {
            app.assign_rack_pad_track_recorded(group_id, note, track).expect("pad");
        }
        let members = app.groups.iter().find(|g| g.id == group_id).unwrap().members.clone();
        assert_eq!(members, vec![kick, snare, hat]);

        let project_id = crate::lisp_host::graph_instance_id("brk", None);
        let manifest = GraphManifest {
            id: project_id,
            name: "brk".into(),
            owner_rack: None,
            shape: ShapeSpec::Line(3),
            energy_decay: 1.0,
            reset_every_beats: 0.0,
            seed_on_reset: 0.0,
            max_poly: 0,
            max_poly_selection: crate::neural::NeuralMaxPolySelection::Deterministic,
            duration: GraphDurationSpec::default(),
            swing: GraphSwingSpec::default(),
            requires: Vec::new(),
            before_steps: false,
            // Default route 0 is track 1 (outside the rack); once owned it
            // reads as member 0, so it must not block the move.
            node: NodeProto { route: Some(0), ..NodeProto::default() },
            edge_sets: Vec::new(),
        };
        app.state.publish_sequencer(crate::sequencer::PublishedSequencer {
            id: project_id,
            name: "brk".into(),
            resolution: crate::sequencer::Timebase::Sixteenth as u8,
            tick_source: String::new(),
            requires: Vec::new(),
            graph: Some(manifest),
            owner_rack: None,
            trigger_source: None,
            before_steps: false,
        });
        let intrinsic = |instance: usize, route: usize| ProjectGraphNodeIntrinsicOverride {
            group: "nrn".into(),
            instance,
            resolution: None,
            delay_steps: None,
            quantize: None,
            route: Some(ProjectGraphRouteOverride::Track(route)),
            route_variant: None,
            seed_from: None,
            seed_on_reset: None,
            duration: None,
            swing: None,
            neural_group: None,
            process_chain: None,
        };
        app.state
            .edit_current_graph_overrides(|graphs| {
                graphs.push(ProjectGraphOverrides {
                    sequencer_id: project_id,
                    sequencer_name: "brk".into(),
                    node_intrinsics: vec![intrinsic(0, snare), intrinsic(1, outside)],
                    ..ProjectGraphOverrides::default()
                });
                Ok(())
            })
            .expect("seed overrides");

        // Node 1 routes outside the rack: the move still goes through, with
        // that route dropped to "off" rather than refused.
        let rack_id = app
            .move_sequencer_into_rack_recorded(group_id, project_id, "(load \"x.lisp\")")
            .expect("move into rack");
        {
            let graphs = app.state.current_graph_overrides();
            assert_eq!(
                graphs[0].node_intrinsics.iter().map(|i| i.route.clone()).collect::<Vec<_>>(),
                vec![Some(ProjectGraphRouteOverride::Track(1)), Some(ProjectGraphRouteOverride::None)],
                "in-rack route becomes a member index, outside route goes off"
            );
        }
        // Point node 1 at the hat (member 2) for the rest of the test.
        app.state
            .edit_current_graph_overrides(|graphs| {
                graphs[0].node_intrinsics[1].route = Some(ProjectGraphRouteOverride::Track(2));
                Ok(())
            })
            .expect("route inside the rack");
        assert_eq!(rack_id, crate::lisp_host::graph_instance_id("brk", Some(group_id)));
        let owned = app.rack_sequencers(group_id);
        assert_eq!(owned.len(), 1);
        assert_eq!(owned[0].sequencer_id, rack_id);
        assert_eq!(owned[0].source, "(load \"x.lisp\")");
        let published = app.state.published_sequencers();
        assert_eq!(published.len(), 1, "the project-owned instance was replaced");
        assert_eq!(published[0].graph.as_ref().unwrap().owner_rack, Some(group_id));
        let routes = |app: &App| -> Vec<Option<ProjectGraphRouteOverride>> {
            let graphs = app.state.current_graph_overrides();
            graphs[0].node_intrinsics.iter().map(|i| i.route.clone()).collect()
        };
        let graphs = app.state.current_graph_overrides();
        assert_eq!(graphs[0].owner_rack, Some(group_id));
        assert_eq!(graphs[0].sequencer_id, rack_id);
        assert_eq!(
            routes(&app),
            vec![Some(ProjectGraphRouteOverride::Track(1)), Some(ProjectGraphRouteOverride::Track(2))],
            "routes are member indices now"
        );

        // Snare leaves the rack: node 0 goes silent, hat shifts to member 1.
        app.remove_track_from_group_recorded(snare).expect("snare leaves");
        assert_eq!(
            routes(&app),
            vec![Some(ProjectGraphRouteOverride::None), Some(ProjectGraphRouteOverride::Track(1))]
        );
        assert!(matches!(
            crate::app::edit::undo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(
            routes(&app),
            vec![Some(ProjectGraphRouteOverride::Track(1)), Some(ProjectGraphRouteOverride::Track(2))],
            "the member leave and its route remap are one undo entry"
        );
        assert_eq!(
            app.groups.iter().find(|g| g.id == group_id).unwrap().members,
            vec![kick, snare, hat]
        );

        let (name, source) = app.detach_rack_sequencer_recorded(group_id, rack_id).expect("detach");
        assert_eq!(name, "brk");
        assert_eq!(source, "(load \"x.lisp\")");
        assert!(app.rack_sequencers(group_id).is_empty());
        let graphs = app.state.current_graph_overrides();
        assert_eq!(graphs[0].owner_rack, None);
        assert_eq!(graphs[0].sequencer_id, project_id);
        assert_eq!(
            routes(&app),
            vec![Some(ProjectGraphRouteOverride::Track(snare)), Some(ProjectGraphRouteOverride::Track(hat))],
            "detaching expands member routes back to tracks"
        );
        assert!(app.state.published_sequencers().is_empty(), "the rack instance is unpublished");
        graph.process_block();
    }

    /// eseq-4b5.19: auditioning a kit on a selected rack reuses lanes at the
    /// same pad notes, replaces the rest of the pad topology, and is one undo.
    #[test]
    fn selected_drum_rack_kit_audition_replaces_contents_and_undoes() {
        let graph = TestLiveGraph::new("drum-rack-selected-kit-test", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        let sample = std::path::Path::new("../../content/impulses/lexicon-300-rich-plate.wav");
        let (group_id, _) = app.create_drum_rack_recorded(Some("Old Kit".to_string())).unwrap();
        let kick = app.graph_controller().add_track(sample).unwrap();
        let snare = app.graph_controller().add_track(sample).unwrap();
        app.assign_rack_pad_track_recorded(group_id, 36, kick).unwrap();
        app.assign_rack_pad_track_recorded(group_id, 38, snare).unwrap();
        app.state.toggle_step_and_clear_plocks(kick, 0);
        app.state.toggle_step_and_clear_plocks(snare, 1);
        let kick_id = app.track_registry.id_at(kick).unwrap();
        let snare_id = app.track_registry.id_at(snare).unwrap();

        let mut kit = app.capture_rack_as_kit(group_id, "New Kit", Vec::new(), String::new(), &[]).unwrap().0;
        let new_pad = crate::project::ProjectKitPad {
            pad_note: 42,
            choke_group: Some(3),
            role: None,
            name: "Hat".to_string(),
            sound: kit.pads[0].sound.clone(),
            modulator: None,
            variants: Vec::new(),
        };
        kit.pads.retain(|pad| pad.pad_note == 36);
        kit.pads.push(new_pad);
        let directory = std::env::temp_dir().join(format!(
            "eseq-selected-kit-{}-{:?}", std::process::id(), std::thread::current().id()
        ));
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("New-Kit.kit");
        std::fs::write(&path, serde_json::to_string(&kit).unwrap()).unwrap();
        let history_before = app.history.undo_len();

        assert_eq!(app.load_kit_onto_rack(group_id, &path).unwrap(), "New Kit");
        assert_eq!(app.history.undo_len(), history_before + 1, "audition is one undo entry");
        let loaded = app.groups.iter().find(|group| group.id == group_id).unwrap();
        assert_eq!(loaded.name, "New Kit");
        assert_eq!(app.track_registry.index_of(kick_id), loaded.rack_pad_track(36));
        assert!(app.state.pattern.patterns[loaded.rack_pad_track(36).unwrap()].is_active(0),
            "the matching pad keeps its pattern lane");
        assert_eq!(loaded.rack_pad_track(38), None);
        let hat = loaded.rack_pad_track(42).expect("new kit pad");
        assert!(!app.state.pattern.patterns[hat].is_active(1), "new pads start with empty lanes");
        assert_eq!(loaded.rack.as_ref().unwrap().choke_group(
            loaded.rack.as_ref().unwrap().pad_index_for_note(42).unwrap()), Some(3));

        assert!(matches!(crate::app::edit::undo(&mut app), crate::app::history::HistoryReplay::Applied(_)));
        let restored = app.groups.iter().find(|group| group.id == group_id).unwrap();
        assert_eq!(restored.name, "Old Kit");
        assert_eq!(app.track_registry.index_of(kick_id), restored.rack_pad_track(36));
        assert_eq!(app.track_registry.index_of(snare_id), restored.rack_pad_track(38));
        assert!(app.state.pattern.patterns[restored.rack_pad_track(38).unwrap()].is_active(1));
        // Redo re-applies the squashed audition as one entry.
        assert!(matches!(crate::app::edit::redo(&mut app), crate::app::history::HistoryReplay::Applied(_)));
        let redone = app.groups.iter().find(|group| group.id == group_id).unwrap();
        assert_eq!(redone.name, "New Kit");
        assert_eq!(app.track_registry.index_of(kick_id), redone.rack_pad_track(36));
        assert_eq!(redone.rack_pad_track(38), None);
        assert!(redone.rack_pad_track(42).is_some(), "the new kit's pad comes back");

        std::fs::remove_dir_all(directory).unwrap();
        graph.process_block();
    }

    /// eseq-4b5.19: a Sound replaces the selected rack as one ordinary track;
    /// undo restores the complete rack and both member lanes.
    #[test]
    fn selected_drum_rack_sound_audition_swaps_to_one_track_and_undoes() {
        let graph = TestLiveGraph::new("drum-rack-selected-sound-test", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        let sample = std::path::Path::new("../../content/impulses/lexicon-300-rich-plate.wav");
        let (group_id, _) = app.create_drum_rack_recorded(Some("Kit".to_string())).unwrap();
        let kick = app.graph_controller().add_track(sample).unwrap();
        let snare = app.graph_controller().add_track(sample).unwrap();
        app.assign_rack_pad_track_recorded(group_id, 36, kick).unwrap();
        app.assign_rack_pad_track_recorded(group_id, 38, snare).unwrap();
        app.state.toggle_step_and_clear_plocks(kick, 0);
        app.state.toggle_step_and_clear_plocks(snare, 1);
        let kick_id = app.track_registry.id_at(kick).unwrap();
        let snare_id = app.track_registry.id_at(snare).unwrap();
        let sound = app.capture_rack_as_kit(
            group_id, "Kit", Vec::new(), String::new(), &[]).unwrap().0
            .pads.into_iter().find(|pad| pad.pad_note == 38).unwrap().sound;
        let directory = std::env::temp_dir().join(format!(
            "eseq-selected-sound-{}-{:?}", std::process::id(), std::thread::current().id()
        ));
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("Audition.sound");
        std::fs::write(&path, serde_json::to_string(&sound).unwrap()).unwrap();
        let history_before = app.history.undo_len();

        let track = app.replace_rack_with_sound(group_id, &path).unwrap();
        assert_eq!(app.history.undo_len(), history_before + 1, "audition is one undo entry");
        assert!(app.groups.iter().all(|group| group.id != group_id));
        assert_eq!(app.track_registry.index_of(kick_id), Some(track));
        assert_eq!(app.track_registry.index_of(snare_id), None);
        assert!(app.state.pattern.patterns[track].is_active(0), "the rack's first lane survives");

        assert!(matches!(crate::app::edit::undo(&mut app), crate::app::history::HistoryReplay::Applied(_)));
        let restored = app.groups.iter().find(|group| group.id == group_id).expect("rack restored");
        assert_eq!(app.track_registry.index_of(kick_id), restored.rack_pad_track(36));
        assert_eq!(app.track_registry.index_of(snare_id), restored.rack_pad_track(38));
        assert!(app.state.pattern.patterns[restored.rack_pad_track(38).unwrap()].is_active(1));
        // Redo re-applies the squashed audition as one entry.
        assert!(matches!(crate::app::edit::redo(&mut app), crate::app::history::HistoryReplay::Applied(_)));
        assert!(app.groups.iter().all(|group| group.id != group_id));
        let redone = app.track_registry.index_of(kick_id).expect("the Sound track comes back");
        assert_eq!(app.track_registry.index_of(snare_id), None);
        assert!(app.state.pattern.patterns[redone].is_active(0));

        std::fs::remove_dir_all(directory).unwrap();
        graph.process_block();
    }

    #[test]
    fn deleting_a_rack_member_track_drops_its_pad_and_reindexes_the_others() {
        let graph = TestLiveGraph::new("drum-rack-member-delete-test", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        let (group_id, bus_id) = app
            .create_drum_rack_recorded(None)
            .expect("drum rack should be created");
        let kick = app.graph_controller().add_blank_sampler_track().expect("kick track");
        let snare = app.graph_controller().add_blank_sampler_track().expect("snare track");
        let hat = app.graph_controller().add_blank_sampler_track().expect("hat track");
        app.assign_rack_pad_track_recorded(group_id, 36, kick).expect("kick pad");
        app.assign_rack_pad_track_recorded(group_id, 38, snare).expect("snare pad");
        app.assign_rack_pad_track_recorded(group_id, 42, hat).expect("hat pad");
        let hat_id = app.track_registry.id_at(hat).expect("hat identity");

        app.delete_track_recorded(snare).expect("delete the snare member");

        let group = &app.groups[0];
        // The rack survives, minus the deleted member's pad; the hat's pad
        // still points at the hat after the track vec was compacted.
        assert!(group.is_rack());
        let rack = group.rack.as_ref().expect("rack config");
        assert_eq!(rack.pads.len(), 2);
        assert_eq!(rack.pad_index_for_note(38), None);
        let hat_index = app.track_registry.index_of(hat_id).expect("hat still exists");
        let hat_pad = rack.pad_index_for_note(42).expect("hat pad survives");
        assert_eq!(group.members[rack.pads[hat_pad].member], hat_index);
        assert_eq!(
            app.state.with_scene_track_pattern(0, hat_index, |pattern| {
                pattern.track_params.output.clone()
            }),
            Some(crate::sequencer::TrackOutput::Bus(bus_id)),
        );
        graph.process_block();
    }

    /// Racks are born with zero members and stay alive when emptied — the
    /// "dissolve below two members" rule is for plain groups only.
    #[test]
    fn emptying_a_drum_rack_keeps_the_rack_but_drops_the_pad() {
        let graph = TestLiveGraph::new("drum-rack-empty-test", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        let (group_id, _) = app
            .create_drum_rack_recorded(None)
            .expect("drum rack should be created");
        let kick = app.graph_controller().add_blank_sampler_track().expect("kick track");
        app.graph_controller().add_blank_sampler_track().expect("spare track");
        app.assign_rack_pad_track_recorded(group_id, 36, kick).expect("kick pad");

        app.remove_track_from_group_recorded(kick).expect("pad member leaves the rack");

        assert_eq!(app.groups.len(), 1);
        assert!(app.groups[0].is_rack());
        assert!(app.groups[0].members.is_empty());
        assert!(app.groups[0].rack.as_ref().expect("rack config").pads.is_empty());
        assert_eq!(
            app.state.with_scene_track_pattern(0, kick, |pattern| {
                pattern.track_params.output.clone()
            }),
            Some(crate::sequencer::TrackOutput::Mix),
        );
        graph.process_block();
    }

    /// Slice 5 of docs/drum-rack-v2-spec.md: a rack joins a plain group as one
    /// unit, its bus chaining into the parent's instead of the master mix.
    #[test]
    fn grouping_a_rack_with_loose_tracks_chains_the_rack_bus_into_the_parent() {
        let graph = TestLiveGraph::new("rack-in-group-test", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        let (rack_id, rack_bus) = app
            .create_drum_rack_recorded(None)
            .expect("drum rack should be created");
        let kick = app.graph_controller().add_blank_sampler_track().expect("kick track");
        app.assign_rack_pad_track_recorded(rack_id, 36, kick).expect("kick pad");
        let bass = app.graph_controller().add_blank_sampler_track().expect("bass track");
        let lead = app.graph_controller().add_blank_sampler_track().expect("lead track");

        let bus_output = |app: &App, bus: crate::app::BusId| {
            app.buses.iter().find(|channel| channel.id == bus).expect("bus").output
        };
        assert_eq!(bus_output(&app, rack_bus), crate::project::BusOutput::Mix);

        let parent_bus = app
            .group_tracks_and_racks_recorded(vec![bass, lead], vec![rack_id])
            .expect("a rack groups with loose tracks");
        let parent = app.groups.iter().find(|group| group.bus_id == parent_bus.0)
            .expect("parent group");
        assert_eq!(parent.rack_members, vec![rack_id], "the rack joined as one unit");
        assert_eq!(parent.members, vec![bass, lead]);
        assert_eq!(
            bus_output(&app, rack_bus),
            crate::project::BusOutput::Bus(parent_bus.0),
            "the rack bus feeds the parent bus, so parent volume/fx/mute reach it",
        );
        // The rack's own member tracks still route into the rack bus: the
        // parent's chain sits downstream, with no per-track special casing.
        assert_eq!(
            app.state.with_scene_track_pattern(0, kick, |pattern| {
                pattern.track_params.output.clone()
            }),
            Some(crate::sequencer::TrackOutput::Bus(rack_bus)),
        );

        // Nesting rule: no second parent, no rack-in-rack, no group-in-group.
        assert!(
            app.group_tracks_and_racks_recorded(vec![], vec![rack_id]).is_err(),
            "a rack belongs to at most one parent group",
        );
        let rack_index = app.groups.iter().position(|group| group.id == rack_id).unwrap();
        let parent_id = app.groups.iter().find(|group| group.bus_id == parent_bus.0)
            .expect("parent group").id;
        assert!(
            app.move_rack_to_group_recorded(parent_id, rack_index).is_err(),
            "a plain group is not a rack and cannot nest",
        );

        app.remove_rack_from_group_recorded(rack_id)
            .expect("a rack leaves its parent group");
        assert_eq!(
            bus_output(&app, rack_bus),
            crate::project::BusOutput::Mix,
            "ungrouping restores the master-mix wiring",
        );
        assert!(app.groups.iter().all(|group| group.rack_members.is_empty()));

        assert!(matches!(
            crate::app::edit::undo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(
            bus_output(&app, rack_bus),
            crate::project::BusOutput::Bus(parent_bus.0),
            "undo replays the chained wiring",
        );
        graph.process_block();
    }

    /// Selecting one pad in each of two racks folds both racks into `racks`
    /// and leaves the loose-member list empty, so the group color has no track
    /// to come from. It must fall back instead of indexing an empty list.
    #[test]
    fn grouping_two_racks_with_no_loose_tracks_succeeds() {
        let graph = TestLiveGraph::new("two-racks-group-test", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        let (first_id, first_bus) = app
            .create_drum_rack_recorded(Some("Kit A".to_string()))
            .expect("first drum rack");
        let (second_id, second_bus) = app
            .create_drum_rack_recorded(Some("Kit B".to_string()))
            .expect("second drum rack");
        let kick = app.graph_controller().add_blank_sampler_track().expect("kick track");
        let snare = app.graph_controller().add_blank_sampler_track().expect("snare track");
        app.assign_rack_pad_track_recorded(first_id, 36, kick).expect("kick pad");
        app.assign_rack_pad_track_recorded(second_id, 38, snare).expect("snare pad");
        let first_color = app.groups.iter().find(|group| group.id == first_id)
            .expect("first rack").color;

        let parent_bus = app
            .group_tracks_and_racks_recorded(Vec::new(), vec![first_id, second_id])
            .expect("two racks group with no loose tracks");

        let parent = app.groups.iter().find(|group| group.bus_id == parent_bus.0)
            .expect("parent group");
        assert!(parent.members.is_empty());
        assert_eq!(parent.rack_members, vec![first_id, second_id]);
        assert_eq!(parent.color, first_color, "the color falls back to the first rack's");
        let bus_output = |app: &App, bus: crate::app::BusId| {
            app.buses.iter().find(|channel| channel.id == bus).expect("bus").output
        };
        for rack_bus in [first_bus, second_bus] {
            assert_eq!(
                bus_output(&app, rack_bus),
                crate::project::BusOutput::Bus(parent_bus.0),
                "both rack buses chain into the parent bus",
            );
        }
        graph.process_block();
    }

    /// Solo has to follow `BusOutput::Bus` edges in both directions, or a
    /// chained rack is silent when its parent is soloed (and inaudible when it
    /// is soloed itself, because the parent gates its only path to the mix).
    #[test]
    fn chained_bus_solo_keeps_both_ends_of_the_chain_audible() {
        let graph = TestLiveGraph::new("rack-in-group-solo-test", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        let (rack_id, rack_bus) = app
            .create_drum_rack_recorded(None)
            .expect("drum rack should be created");
        let kick = app.graph_controller().add_blank_sampler_track().expect("kick track");
        app.assign_rack_pad_track_recorded(rack_id, 36, kick).expect("kick pad");
        let bass = app.graph_controller().add_blank_sampler_track().expect("bass track");
        let lead = app.graph_controller().add_blank_sampler_track().expect("lead track");
        let parent_bus = app
            .group_tracks_and_racks_recorded(vec![bass, lead], vec![rack_id])
            .expect("a rack groups with loose tracks");
        let other_bus = app.add_bus_channel("Unrelated");

        let set_solo = |app: &mut App, bus: crate::app::BusId, solo: bool| {
            let index = app.buses.iter().position(|channel| channel.id == bus).expect("bus");
            app.buses[index].solo = solo;
            app.push_bus_solo_mutes();
        };

        set_solo(&mut app, parent_bus, true);
        let audible = app.solo_audible_buses();
        assert!(audible.contains(&parent_bus));
        assert!(audible.contains(&rack_bus), "soloing the parent keeps its rack audible");
        assert!(!audible.contains(&other_bus));
        set_solo(&mut app, parent_bus, false);

        set_solo(&mut app, rack_bus, true);
        let audible = app.solo_audible_buses();
        assert!(audible.contains(&rack_bus));
        assert!(
            audible.contains(&parent_bus),
            "soloing the rack keeps the downstream parent bus open",
        );
        assert!(!audible.contains(&other_bus));
        set_solo(&mut app, rack_bus, false);

        set_solo(&mut app, other_bus, true);
        let audible = app.solo_audible_buses();
        assert_eq!(audible, vec![other_bus], "an unchained solo mutes the chain");
        graph.process_block();
    }

    /// The two `BusOutput::Bus` walks must not chain through each other: from a
    /// soloed rack we may walk to its parent bus, but never back down from that
    /// parent into the rack's siblings, or solo leaves every sibling unmuted.
    #[test]
    fn soloing_one_rack_in_a_group_mutes_its_sibling_rack() {
        let graph = TestLiveGraph::new("sibling-rack-solo-test", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        let (first_id, first_bus) = app
            .create_drum_rack_recorded(None)
            .expect("first drum rack");
        let (second_id, second_bus) = app
            .create_drum_rack_recorded(None)
            .expect("second drum rack");
        let kick = app.graph_controller().add_blank_sampler_track().expect("kick track");
        let snare = app.graph_controller().add_blank_sampler_track().expect("snare track");
        app.assign_rack_pad_track_recorded(first_id, 36, kick).expect("kick pad");
        app.assign_rack_pad_track_recorded(second_id, 38, snare).expect("snare pad");
        let parent_bus = app
            .group_tracks_and_racks_recorded(Vec::new(), vec![first_id, second_id])
            .expect("two racks group under one parent bus");

        let index = app.buses.iter().position(|channel| channel.id == first_bus)
            .expect("first rack bus");
        app.buses[index].solo = true;
        app.push_bus_solo_mutes();

        let audible = app.solo_audible_buses();
        assert!(audible.contains(&first_bus), "the soloed rack stays audible");
        assert!(
            audible.contains(&parent_bus),
            "the parent bus stays open so the soloed rack reaches the mix",
        );
        assert!(
            !audible.contains(&second_bus),
            "the sibling rack must not leak back in through the shared parent bus",
        );
        graph.process_block();
    }

    /// Track and bus solo are one system: soloing a group must mute tracks
    /// routed straight to the mix, keep the group's member tracks audible, and
    /// never silence a track the user soloed directly.
    #[test]
    fn group_solo_mutes_mix_routed_tracks_and_respects_track_solos() {
        let graph = TestLiveGraph::new("group-solo-track-audibility-test", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        let bass = app.graph_controller().add_blank_sampler_track().expect("bass track");
        let lead = app.graph_controller().add_blank_sampler_track().expect("lead track");
        let loose = app.graph_controller().add_blank_sampler_track().expect("loose track");
        let group_bus = app.group_tracks_recorded(vec![bass, lead]).expect("tracks should group");

        let audibility = app.solo_audibility();
        assert!(!audibility.active, "no solo anywhere");
        assert!(!audibility.track_is_muted(&app.state.pattern.track_params[loose]));

        let index = app.buses.iter().position(|channel| channel.id == group_bus).expect("bus");
        app.buses[index].solo = true;
        app.push_solo_mutes();
        let audibility = app.solo_audibility();
        assert!(audibility.active);
        assert!(
            !audibility.track_is_muted(&app.state.pattern.track_params[bass]),
            "a member track stays audible under its group's solo",
        );
        assert!(!audibility.track_is_muted(&app.state.pattern.track_params[lead]));
        assert!(
            audibility.track_is_muted(&app.state.pattern.track_params[loose]),
            "a track routed straight to the mix is muted by a group solo",
        );

        // A track soloed directly stays audible through the group solo.
        app.state.pattern.track_params[loose].set_solo(true);
        app.push_solo_mutes();
        let audibility = app.solo_audibility();
        assert!(!audibility.track_is_muted(&app.state.pattern.track_params[loose]));
        assert!(!audibility.track_is_muted(&app.state.pattern.track_params[bass]));

        // Releasing the group solo leaves only the track solo: the group's
        // members are now the ones muted, and the manual solo is untouched.
        app.buses[index].solo = false;
        app.push_solo_mutes();
        let audibility = app.solo_audibility();
        assert!(app.state.pattern.track_params[loose].is_solo());
        assert!(!audibility.track_is_muted(&app.state.pattern.track_params[loose]));
        assert!(audibility.track_is_muted(&app.state.pattern.track_params[bass]));
        graph.process_block();
    }

    /// A soloed track routed into a non-soloed group must hold that group's
    /// bus open while another bus solo is engaged, or the track the user
    /// explicitly soloed would be inaudible — while the carrier group's other
    /// members stay muted.
    #[test]
    fn soloed_track_holds_its_carrier_bus_open_under_a_bus_solo() {
        let graph = TestLiveGraph::new("carrier-bus-solo-test", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        let a0 = app.graph_controller().add_blank_sampler_track().expect("track a0");
        let a1 = app.graph_controller().add_blank_sampler_track().expect("track a1");
        let b0 = app.graph_controller().add_blank_sampler_track().expect("track b0");
        let b1 = app.graph_controller().add_blank_sampler_track().expect("track b1");
        let bus_a = app.group_tracks_recorded(vec![a0, a1]).expect("group A");
        let bus_b = app.group_tracks_recorded(vec![b0, b1]).expect("group B");

        let index = app.buses.iter().position(|channel| channel.id == bus_a).expect("bus A");
        app.buses[index].solo = true;
        app.state.pattern.track_params[b0].set_solo(true);
        app.push_solo_mutes();

        let audible = app.solo_audible_buses();
        assert!(audible.contains(&bus_a));
        assert!(
            audible.contains(&bus_b),
            "the soloed track's carrier bus stays open under the other group's solo",
        );

        let audibility = app.solo_audibility();
        assert!(!audibility.track_is_muted(&app.state.pattern.track_params[b0]));
        assert!(
            audibility.track_is_muted(&app.state.pattern.track_params[b1]),
            "the carrier group's other members stay muted",
        );
        assert!(!audibility.track_is_muted(&app.state.pattern.track_params[a0]));
        graph.process_block();
    }

    /// User report 2026-11-24: soloing a group or drum rack silenced the whole
    /// project. The Mix is a `BusChannelState` with real graph nodes in the
    /// running engine, and no bus solo ever lists it as audible, so the solo
    /// push muted the master output along with the unrelated buses.
    #[test]
    fn a_bus_solo_never_mutes_the_mix() {
        use crate::sequencer::BusId;
        let graph = TestLiveGraph::new("bus-solo-keeps-mix-open", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        let bass = app.graph_controller().add_blank_sampler_track().expect("bass track");
        let lead = app.graph_controller().add_blank_sampler_track().expect("lead track");
        let group_bus = app.group_tracks_recorded(vec![bass, lead]).expect("tracks should group");
        assert!(app.buses.iter().any(|bus| bus.id == BusId::MIX), "the Mix is a bus channel");
        assert!(app.solo_muted_buses().is_empty(), "no solo mutes nothing");

        let index = app.buses.iter().position(|channel| channel.id == group_bus).expect("bus");
        app.buses[index].solo = true;
        app.push_solo_mutes();

        let muted = app.solo_muted_buses();
        assert!(!muted.contains(&BusId::MIX), "the soloed group still reaches the output");
        assert!(!muted.contains(&group_bus));
        assert!(muted.contains(&BusId::DEFAULT_A), "an unrelated bus is muted");
        graph.process_block();
    }

    #[test]
    fn bus_output_routing_is_scene_scoped_cycle_safe_and_undoable() {
        use crate::project::BusOutput;
        use crate::sequencer::BusId;
        let graph = TestLiveGraph::new("scene-bus-routing", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        app.graph_controller().add_blank_sampler_track().unwrap();
        app.graph_controller().add_blank_sampler_track().unwrap();
        let group = app.group_tracks_recorded(vec![0, 1]).unwrap();
        let extra = app.add_bus_recorded("Extra".into()).unwrap();
        let a = BusId::DEFAULT_A;
        let b = BusId::DEFAULT_B;
        app.set_bus_output_recorded(group, a).unwrap();
        app.set_bus_output_recorded(a, b).unwrap();
        app.set_bus_output_recorded(b, extra).unwrap();
        assert!(!app.bus_output_options(b).contains(&a));
        assert!(!app.bus_output_options(a).contains(&a));
        assert!(app.set_bus_output_recorded(extra, a).is_err());
        assert_eq!(app.buses.iter().find(|bus| bus.id == extra).unwrap().output, BusOutput::Mix);
        assert!(matches!(crate::app::edit::undo(&mut app), crate::app::history::HistoryReplay::Applied(_)));
        assert_eq!(app.buses.iter().find(|bus| bus.id == b).unwrap().output, BusOutput::Mix);
        assert!(matches!(crate::app::edit::redo(&mut app), crate::app::history::HistoryReplay::Applied(_)));
        assert_eq!(app.buses.iter().find(|bus| bus.id == b).unwrap().output, BusOutput::Bus(extra.0));
        app.save_current_bus_pattern();
        let first = app.capture_bus_pattern_snapshot();
        let second_scene = app.state.clone_pattern(app.tracks.len(), &app.graph.track_buffer_ids,
            &app.graph.track_sample_rates, &app.tracks, &app.graph.track_instrument_types);
        app.clone_bus_pattern_from_to(0, second_scene);
        let mut second = first.clone();
        for bus in &mut second { bus.output = BusOutput::Mix; }
        second.iter_mut().find(|bus| bus.id == b).unwrap().output = BusOutput::Bus(a.0);
        // Reverse A -> B to B -> A in one recall; intermediate edges must not form a loop.
        app.restore_bus_pattern_snapshot(&second);
        graph.process_block();
        assert_eq!(app.buses.iter().find(|bus| bus.id == b).unwrap().output, BusOutput::Bus(a.0));
        app.save_current_bus_pattern();
        app.switch_bus_pattern(0);
        app.state.switch_pattern(0, app.tracks.len(), &app.graph.track_buffer_ids,
            &app.graph.track_sample_rates, &app.tracks, &app.graph.track_instrument_types).unwrap();
        assert_eq!(app.buses.iter().find(|bus| bus.id == group).unwrap().output, BusOutput::Bus(a.0));
        graph.process_block();
        let project = app.capture_export_project().unwrap();
        let decoded: crate::project::ProjectFile = serde_json::from_str(&serde_json::to_string(&project).unwrap()).unwrap();
        assert!(decoded.patterns[0].bus_patterns.iter()
            .any(|bus| bus.id == b.0 && bus.output == BusOutput::Bus(extra.0)));
        assert!(decoded.patterns[second_scene].bus_patterns.iter()
            .any(|bus| bus.id == b.0 && bus.output == BusOutput::Bus(a.0)));
        app.switch_bus_pattern(second_scene);
        app.state.switch_pattern(second_scene, app.tracks.len(), &app.graph.track_buffer_ids,
            &app.graph.track_sample_rates, &app.tracks, &app.graph.track_instrument_types).unwrap();
        assert_eq!(app.buses.iter().find(|bus| bus.id == b).unwrap().output, BusOutput::Bus(a.0));
    }

    #[test]
    fn scene_push_morphs_group_fx_edited_per_scene_through_real_launches() {
        use crate::quantized_launch::PatternLaunchTarget;
        let graph = TestLiveGraph::new("scene-push-group-fx", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        app.graph_controller().add_blank_sampler_track().unwrap();
        app.graph_controller().add_blank_sampler_track().unwrap();
        let bus_id = app.group_tracks_recorded(vec![0, 1]).unwrap();
        let bus_idx = app.buses.iter().position(|bus| bus.id == bus_id).unwrap();
        app.add_builtin_bus_effect_sync(bus_idx, "OTT").unwrap();
        let desc = app.buses[bus_idx].effect_descriptors[0].params[0].clone();
        let lo = desc.min + (desc.max - desc.min) * 0.2;
        let hi = desc.min + (desc.max - desc.min) * 0.8;
        app.set_bus_effect_param(bus_idx, 0, 0, lo).unwrap();
        let second = app
            .apply_recorded_scene_structure_mutation("Create scene", |app| {
                Ok(crate::app::test_rig::new_scene(app))
            })
            .unwrap();
        app.apply_pattern_launch(&PatternLaunchTarget::Scene { scene: second }).unwrap();
        assert_eq!(app.state.current_scene_index(), second);
        app.set_bus_effect_param(bus_idx, 0, 0, hi).unwrap();
        app.apply_pattern_launch(&PatternLaunchTarget::Scene { scene: 0 }).unwrap();
        assert!((app.buses[bus_idx].effect_slots[0].defaults[0] - lo).abs() < 1.0e-4,
            "scene 0 recalls its group fx value");
        app.begin_scene_push(second, 1.0);
        let pushed = app.effective_bus_slot_param_value(bus_idx, 0, 0).unwrap();
        assert!((pushed - hi).abs() < 1.0e-3, "push to scene {second} reaches its group fx value: got {pushed}, base {lo}, target {hi}");
        app.end_scene_push();
        graph.process_block();
    }

    #[test]
    fn scene_push_morphs_clip_rack_pad_fx_toward_the_target_scenes_clip() {
        use crate::quantized_launch::PatternLaunchTarget;
        let graph = TestLiveGraph::new("scene-push-rack-clip", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        let (rack_id, _) = app.create_drum_rack_recorded(Some("Kit".to_string())).unwrap();
        let kick = app.graph_controller().add_blank_sampler_track().unwrap();
        let snare = app.graph_controller().add_blank_sampler_track().unwrap();
        app.assign_rack_pad_track_recorded(rack_id, 0, kick).unwrap();
        app.assign_rack_pad_track_recorded(rack_id, 1, snare).unwrap();
        app.add_builtin_effect_sync(snare, "Filter").unwrap();
        let desc = app.graph.effect_descriptors[snare][0].params[0].clone();
        let lo = desc.min + (desc.max - desc.min) * 0.2;
        let hi = desc.min + (desc.max - desc.min) * 0.8;
        crate::app::command::apply_command(&mut app, crate::app::command::AppCommand::SetEffectParam {
            track: snare, slot_idx: 0, param_idx: 0, value: lo,
        });
        app.convert_rack_to_clips_recorded(rack_id).unwrap();
        let second = app
            .apply_recorded_scene_structure_mutation("Create scene", |app| {
                Ok(crate::app::test_rig::new_scene(app))
            })
            .unwrap();
        app.apply_pattern_launch(&PatternLaunchTarget::Scene { scene: second }).unwrap();
        crate::app::command::apply_command(&mut app, crate::app::command::AppCommand::SetEffectParam {
            track: snare, slot_idx: 0, param_idx: 0, value: hi,
        });
        app.apply_pattern_launch(&PatternLaunchTarget::Scene { scene: 0 }).unwrap();
        assert!(!app.rack_is_legacy(rack_id), "the rack plays clips");
        assert!((app.state.pattern.effect_chains[snare][0].defaults.get(0) - lo).abs() < 1.0e-4,
            "scene 0's clip recalls its pad fx value");
        app.begin_scene_push(second, 1.0);
        let pushed = app.effective_slot_param_value(snare, 0, 0).unwrap();
        assert!((pushed - hi).abs() < 1.0e-3, "push reaches the target clip's pad value: got {pushed}, base {lo}, target {hi}");
        app.end_scene_push();
        graph.process_block();
    }

    #[test]
    fn recorded_group_delete_restores_backing_bus_fx_and_all_scene_routing() {
        let graph = TestLiveGraph::new("recorded-group-delete-test", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        app.graph_controller().add_blank_sampler_track()
            .expect("first sampler track");
        app.graph_controller().add_blank_sampler_track()
            .expect("second sampler track");
        let bus_id = app.group_tracks_recorded(vec![0, 1])
            .expect("tracks should group");
        let group_id = app.groups[0].id;
        let bus_idx = app.buses.iter().position(|bus| bus.id == bus_id)
            .expect("group backing bus");
        app.add_builtin_bus_effect_sync(bus_idx, "OTT")
            .expect("group bus should accept an effect");
        let effect_id = app.device_registry.bus_audio_effect(bus_id, 0);

        app.delete_group_recorded(group_id)
            .expect("group deletion should record");
        assert!(app.groups.is_empty());
        assert!(app.buses.iter().all(|bus| bus.id != bus_id));

        let undo = crate::app::edit::undo(&mut app);
        assert!(
            matches!(undo, crate::app::history::HistoryReplay::Applied(_)),
            "group delete undo failed: {undo:?}",
        );
        let restored_idx = app.buses.iter().position(|bus| bus.id == bus_id)
            .expect("undo should restore the same bus id");
        assert_eq!(app.groups[0].id, group_id);
        assert_eq!(app.groups[0].members, vec![0, 1]);
        assert_eq!(app.buses[restored_idx].effect_descriptors[0].name, "OTT");
        assert_eq!(app.device_registry.bus_audio_effect(bus_id, 0), effect_id);
        for track in 0..2 {
            assert_eq!(
                app.state.with_scene_track_pattern(0, track, |pattern| {
                    pattern.track_params.output.clone()
                }),
                Some(crate::sequencer::TrackOutput::Bus(bus_id)),
            );
        }

        assert!(matches!(
            crate::app::edit::redo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert!(app.groups.is_empty());
        assert!(app.buses.iter().all(|bus| bus.id != bus_id));
        graph.process_block();
    }

    #[test]
    fn destructive_rack_delete_removes_members_and_undo_restores_the_complete_rack() {
        let graph = TestLiveGraph::new("destructive-rack-delete-test", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        let (rack_id, rack_bus) = app
            .create_drum_rack_recorded(Some("Kit".to_string()))
            .expect("rack");
        let kick = app.graph_controller().add_blank_sampler_track().expect("kick");
        let snare = app.graph_controller().add_blank_sampler_track().expect("snare");
        app.assign_rack_pad_track_recorded(rack_id, 0, kick).expect("kick pad");
        app.assign_rack_pad_track_recorded(rack_id, 1, snare).expect("snare pad");
        app.add_builtin_effect_sync(snare, "Filter").expect("member effect");
        app.state.pattern.patterns[snare].set_step_active(3, true);
        app.state.pattern.timebase_plocks[snare].set(3, crate::sequencer::Timebase::Eighth);
        let member_ids = [
            app.track_registry.id_at(kick).expect("kick id"),
            app.track_registry.id_at(snare).expect("snare id"),
        ];
        let history_before_delete = app.history.undo_len();

        let selected = app
            .delete_group_with_members_recorded(rack_id)
            .expect("destructive rack delete");
        assert_eq!(selected, 0);
        assert_eq!(app.tracks.len(), 1, "the graph keeps one fresh loose track");
        assert!(
            !member_ids.contains(&app.track_registry.id_at(0).expect("replacement id")),
            "the surviving track must be a fresh replacement, not a rack member",
        );
        assert!(app.groups.iter().all(|group| group.id != rack_id));
        assert!(app.buses.iter().all(|bus| bus.id != rack_bus));
        assert_eq!(
            app.history.undo_len(),
            history_before_delete + 1,
            "the whole rack deletion is one undo entry",
        );

        assert!(matches!(
            crate::app::edit::undo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(app.tracks.len(), 2);
        let rack = app.groups.iter().find(|group| group.id == rack_id).expect("restored rack");
        assert_eq!(rack.members, vec![kick, snare]);
        assert_eq!(rack.rack_pad_track(0), Some(kick));
        assert_eq!(rack.rack_pad_track(1), Some(snare));
        assert!(app.buses.iter().any(|bus| bus.id == rack_bus));
        assert!(app.state.pattern.patterns[snare].is_active(3));
        assert_eq!(
            app.state.pattern.timebase_plocks[snare].get(3),
            Some(crate::sequencer::Timebase::Eighth),
        );
        assert_eq!(app.graph.effect_descriptors[snare][0].name, "Filter");
        for track in [kick, snare] {
            assert_eq!(
                app.state.with_scene_track_pattern(0, track, |pattern| {
                    pattern.track_params.output.clone()
                }),
                Some(crate::sequencer::TrackOutput::Bus(rack_bus)),
            );
        }

        assert!(matches!(
            crate::app::edit::redo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(app.tracks.len(), 1);
        assert!(app.groups.iter().all(|group| group.id != rack_id));
        assert!(app.buses.iter().all(|bus| bus.id != rack_bus));
        graph.process_block();
    }

    #[test]
    fn destructive_group_delete_takes_nested_racks_and_their_pad_tracks_with_it() {
        let graph = TestLiveGraph::new("destructive-group-delete-test", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        let (rack_id, rack_bus) = app.create_drum_rack_recorded(None).expect("rack");
        let kick = app.graph_controller().add_blank_sampler_track().expect("kick");
        app.assign_rack_pad_track_recorded(rack_id, 0, kick).expect("kick pad");
        let bass = app.graph_controller().add_blank_sampler_track().expect("bass");
        let lead = app.graph_controller().add_blank_sampler_track().expect("lead");
        let parent_bus = app
            .group_tracks_and_racks_recorded(vec![bass, lead], vec![rack_id])
            .expect("rack joins a parent group");
        let parent_id = app.groups.iter().find(|group| group.bus_id == parent_bus.0)
            .expect("parent group").id;
        app.state.pattern.patterns[kick].set_step_active(5, true);
        let history_before_delete = app.history.undo_len();

        app.delete_group_with_members_recorded(parent_id)
            .expect("destructive group delete");
        assert!(
            app.groups.iter().all(|group| group.id != parent_id && group.id != rack_id),
            "the parent group and its nested rack are both gone",
        );
        assert!(
            app.buses.iter().all(|bus| bus.id != rack_bus && bus.id != parent_bus),
            "both backing buses are gone",
        );
        assert_eq!(app.tracks.len(), 1, "one fresh replacement track survives");
        assert_eq!(
            app.history.undo_len(),
            history_before_delete + 1,
            "the container delete is one undo entry",
        );

        assert!(matches!(
            crate::app::edit::undo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(app.tracks.len(), 3);
        let parent = app.groups.iter().find(|group| group.id == parent_id)
            .expect("restored parent");
        assert_eq!(parent.members, vec![bass, lead]);
        assert_eq!(parent.rack_members, vec![rack_id]);
        let rack = app.groups.iter().find(|group| group.id == rack_id).expect("restored rack");
        assert_eq!(rack.members, vec![kick]);
        assert_eq!(rack.rack_pad_track(0), Some(kick));
        assert!(app.state.pattern.patterns[kick].is_active(5));
        assert_eq!(
            app.buses.iter().find(|bus| bus.id == rack_bus).expect("rack bus").output,
            crate::project::BusOutput::Bus(parent_bus.0),
            "the nested rack bus is rechained into the restored parent",
        );
        for track in [bass, lead] {
            assert_eq!(
                app.state.with_scene_track_pattern(0, track, |pattern| {
                    pattern.track_params.output.clone()
                }),
                Some(crate::sequencer::TrackOutput::Bus(parent_bus)),
            );
        }
        assert_eq!(
            app.state.with_scene_track_pattern(0, kick, |pattern| {
                pattern.track_params.output.clone()
            }),
            Some(crate::sequencer::TrackOutput::Bus(rack_bus)),
        );
        graph.process_block();
    }

    #[test]
    fn recorded_bus_effect_chain_restores_stable_identity_and_scene_values() {
        let graph = TestLiveGraph::new("bus-fx-history-test", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        let bus_id = app.add_bus_channel("History Bus");
        let bus_idx = app.buses.iter().position(|bus| bus.id == bus_id).unwrap();

        let slot = app
            .apply_recorded_bus_effect_chain_mutation(bus_idx, "Add bus effect", |app| {
                app.add_builtin_bus_effect_sync(bus_idx, "Filter")
            })
            .expect("recorded bus filter add should succeed");
        let instance = app.device_registry.bus_audio_effect(bus_id, slot);
        app.buses[bus_idx].effect_slots[slot].defaults[0] = 0.37;
        app.save_current_bus_pattern();

        app.apply_recorded_bus_effect_chain_mutation(bus_idx, "Delete bus effect", |app| {
            app.delete_bus_effect_slot(bus_idx, slot)
        })
        .expect("recorded bus filter delete should succeed");
        assert!(matches!(
            crate::app::edit::undo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(app.buses[bus_idx].effect_descriptors[slot].name, "Filter");
        assert_eq!(app.buses[bus_idx].effect_slots[slot].defaults[0].to_bits(), 0.37_f32.to_bits());
        assert_eq!(
            app.device_registry.bus_audio_effect_location(instance),
            Some((bus_id, slot))
        );

        assert!(matches!(
            crate::app::edit::redo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(app.buses[bus_idx].effect_slots[slot].node_id, 0);
        assert!(app.device_registry.bus_audio_effect_location(instance).is_none());
        graph.process_block();
    }

    #[test]
    fn recorded_bus_effect_parameter_drag_coalesces_and_replays() {
        let graph = TestLiveGraph::new("bus-fx-value-history-test", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        let bus_id = app.add_bus_channel("Value Bus");
        let bus_idx = app.buses.iter().position(|bus| bus.id == bus_id).unwrap();
        let slot = app.apply_recorded_bus_effect_chain_mutation(
            bus_idx,
            "Add bus effect",
            |app| app.add_builtin_bus_effect_sync(bus_idx, "Filter"),
        ).unwrap();
        let param = 2;
        let before = app.buses[bus_idx].effect_slots[slot].defaults[param];

        for value in [500.0, 1_000.0, 2_000.0] {
            app.apply_recorded_bus_effect_value_mutation(
                bus_idx,
                slot,
                "Set bus effect parameter",
                format!("param:{param}"),
                |app| app.set_bus_effect_param(bus_idx, slot, param, value),
            ).unwrap();
        }
        crate::app::edit::finish_active_gesture(&mut app);
        assert_eq!(app.history.undo_len(), 2, "the drag should add one history entry");
        assert_eq!(app.buses[bus_idx].effect_slots[slot].defaults[param].to_bits(), 2_000.0_f32.to_bits());
        assert!(matches!(
            crate::app::edit::undo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(app.buses[bus_idx].effect_slots[slot].defaults[param].to_bits(), before.to_bits());
        assert!(matches!(
            crate::app::edit::redo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(app.buses[bus_idx].effect_slots[slot].defaults[param].to_bits(), 2_000.0_f32.to_bits());
        graph.process_block();
    }

    #[test]
    fn bus_effect_value_history_follows_stable_scene_identity_after_reorder() {
        let graph = TestLiveGraph::new("bus-fx-scene-identity-test", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        let bus_id = app.add_bus_channel("Scene Identity Bus");
        let bus_idx = app.buses.iter().position(|bus| bus.id == bus_id).unwrap();
        let slot = app.apply_recorded_bus_effect_chain_mutation(
            bus_idx,
            "Add bus effect",
            |app| app.add_builtin_bus_effect_sync(bus_idx, "Filter"),
        ).unwrap();
        let original_scene = app.state.current_scene_id().unwrap();
        let param = 2;
        let before = app.buses[bus_idx].effect_slots[slot].defaults[param];
        app.apply_recorded_bus_effect_value_mutation(
            bus_idx,
            slot,
            "Set bus effect parameter",
            format!("param:{param}"),
            |app| app.set_bus_effect_param(bus_idx, slot, param, 4_000.0),
        ).unwrap();
        crate::app::edit::finish_active_gesture(&mut app);

        app.state.clone_pattern(0, &[], &[], &[], &[]);
        assert_eq!(app.state.reorder_scene(0, 1), Some(0));
        let original_scene_idx = app.state.scene_index(original_scene).unwrap();
        assert_eq!(original_scene_idx, 1);

        assert!(matches!(
            crate::app::edit::undo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        let live = app.capture_bus_pattern_snapshot();
        let repository = app.state.export_bus_pattern_repository(&live);
        let original_bus = repository[original_scene_idx]
            .iter()
            .find(|bus| bus.id == bus_id)
            .unwrap();
        assert_eq!(
            original_bus.effect_defaults[slot][param].to_bits(),
            before.to_bits(),
            "undo must update the original scene after its dense index changes"
        );
        graph.process_block();
    }

    #[test]
    fn track_builtin_effects_add_move_and_delete_through_shared_host() {
        let graph = TestLiveGraph::new("track-fx-chain-host-lifecycle-test", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 1);
        app.tracks = vec!["Track 1".to_string()];
        app.track_registry = crate::sequencer::TrackRegistry::for_legacy_track_count(1).unwrap();
        let pan_id = graph.add_gain(1.0, "track_fx_pan");
        let delay_name = CString::new("track_fx_delay").unwrap();
        let delay_id = unsafe {
            crate::audiograph::add_node(
                graph.ptr.0,
                crate::effects::delay::delay_vtable(),
                crate::effects::delay::DELAY_STATE_SIZE * std::mem::size_of::<f32>(),
                delay_name.as_ptr(),
                2,
                2,
                std::ptr::null(),
                0,
            )
        };
        assert!(delay_id > 0);
        app.graph.track_node_ids = vec![crate::app::TrackNodeIds {
            sampler_ids: Vec::new(),
            pdc_id: 0,
            sampler_gatepitch_ids: Vec::new(),
            sampler_modulator_ids: Vec::new(),
            voice_sum_id: 0,
            voice_sum_r_id: 0,
            pan_id,
            filter_id: 0,
            delay_id,
            send_id: 0,
            mod_out_ids: [0; crate::sequencer::MAX_TRACK_MOD_OUTPUTS],
            mod_in_clip_ids: [0; crate::sequencer::EXT_MOD_INPUT_COUNT],
            mod_env_id: 0,
            bus_send_ids: Vec::new(),
            rack_slots: Vec::new(),
            rack_signature: None,
            applied_output: None,
            audio_player: None,
        }];
        app.graph.effect_descriptors = vec![EffectDescriptor::default_full_chain()];
        app.graph.instrument_descriptors = vec![EffectDescriptor::builtin_sampler()];

        let filter_slot = app
            .add_builtin_effect_sync(0, "Filter")
            .expect("filter should install on track host");
        let ott_slot = app
            .add_builtin_effect_sync(0, "OTT")
            .expect("OTT should install after filter");
        let filter_node_id = app.state.pattern.effect_chains[0][filter_slot]
            .node_id
            .load(Ordering::Relaxed);
        let moved_slot = app
            .move_effect_slot_sync(0, ott_slot, Some(filter_slot))
            .expect("track effect move should rewire through the shared host");
        assert_eq!(moved_slot, filter_slot);
        assert_eq!(app.graph.effect_descriptors[0][moved_slot].name, "OTT");

        app.graph_controller()
            .delete_custom_effect_slot(0, moved_slot)
            .expect("track effect delete should rewire through the shared host");
        assert_eq!(
            app.state.pattern.effect_chains[0][moved_slot]
                .node_id
                .load(Ordering::Relaxed),
            filter_node_id,
            "deleting the moved first slot should shift the remaining filter into it",
        );
        assert_eq!(app.graph.effect_descriptors[0][moved_slot].name, "Filter");
        graph.process_block();
    }

    #[test]
    fn track_effect_reorder_from_second_scene_keeps_parameter_targets_valid() {
        let graph = TestLiveGraph::new("track-fx-second-scene-reorder-test", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        app.graph_controller()
            .add_blank_sampler_track()
            .expect("sampler track should be created");
        let str8_slot = app
            .add_builtin_effect_sync(0, "Str8 Delay")
            .expect("Str8 Delay should install");
        let track_id = app.track_registry.id_at(0).unwrap();
        let str8_instance = app.device_registry.audio_effect(track_id, str8_slot);
        let str8_node_id = app.state.pattern.effect_chains[0][str8_slot]
            .node_id
            .load(Ordering::Relaxed);

        let second_scene = app.state.clone_pattern(
            app.tracks.len(),
            &app.graph.track_buffer_ids,
            &app.graph.track_sample_rates,
            &app.tracks,
            &app.graph.track_instrument_types,
        );
        assert_eq!(second_scene, 1, "the cloned scene is active");

        let filter_slot = app
            .add_builtin_effect_sync(0, "Filter")
            .expect("Filter should install in the second slot");
        let filter_instance = app.device_registry.audio_effect(track_id, filter_slot);
        let filter_node_id = app.state.pattern.effect_chains[0][filter_slot]
            .node_id
            .load(Ordering::Relaxed);
        let moved_filter_slot = app
            .apply_recorded_track_effect_chain_mutation(0, "Move audio effect", |app| {
                app.move_effect_slot_sync(0, filter_slot, Some(str8_slot))
            })
            .expect("Filter should move before Str8 Delay");
        let moved_str8_slot = filter_slot;
        assert_eq!(moved_filter_slot, str8_slot);
        assert_eq!(
            app.device_registry.audio_effect_location(str8_instance),
            Some((track_id, moved_str8_slot)),
        );
        assert_eq!(
            app.device_registry.audio_effect_location(filter_instance),
            Some((track_id, moved_filter_slot)),
        );

        let assert_targets = |app: &mut App,
                              scene: usize,
                              expected_filter_slot: usize,
                              expected_str8_slot: usize| {
            app.apply_pattern_launch(&crate::app::PatternLaunchTarget::Scene { scene })
                .expect("scene should launch");
            for (reported_slot, target_node_id, expected_slot, expected_name) in [
                (filter_slot, filter_node_id, expected_filter_slot, "Filter"),
                (str8_slot, str8_node_id, expected_str8_slot, "Str8 Delay"),
            ] {
                let slot_idx = app
                    .state
                    .resolve_effect_slot_target(0, reported_slot, Some(target_node_id))
                    .expect("the rendered target identity should resolve after reordering");
                assert_eq!(slot_idx, expected_slot);
                assert_eq!(app.graph.effect_descriptors[0][slot_idx].name, expected_name);
                let param_count = app.graph.effect_descriptors[0][slot_idx].params.len();
                for param_idx in 0..param_count {
                    let value = app.state.pattern.effect_chains[0][slot_idx]
                        .defaults
                        .get(param_idx);
                    crate::app::edit::try_apply_command(
                        app,
                        crate::app::AppCommand::SetEffectParam {
                            track: 0,
                            slot_idx,
                            param_idx,
                            value,
                        },
                    )
                    .unwrap_or_else(|error| {
                        panic!(
                            "{expected_name} parameter {param_idx} is invalid in scene {}: {error:?}",
                            scene + 1
                        )
                    });
                    crate::app::edit::finish_active_gesture(app);
                }
            }
        };

        assert_targets(&mut app, 1, moved_filter_slot, moved_str8_slot);
        assert_targets(&mut app, 0, moved_filter_slot, moved_str8_slot);
        assert_targets(&mut app, 1, moved_filter_slot, moved_str8_slot);

        let restored_filter_slot = app
            .apply_recorded_track_effect_chain_mutation(0, "Move audio effect", |app| {
                app.move_effect_slot_sync(0, moved_filter_slot, None)
            })
            .expect("Filter should move after Str8 Delay again");
        assert_eq!(restored_filter_slot, filter_slot);
        assert_targets(&mut app, 0, filter_slot, str8_slot);
        assert_targets(&mut app, 1, filter_slot, str8_slot);

        let moved_filter_slot = app
            .apply_recorded_track_effect_chain_mutation(0, "Move audio effect", |app| {
                app.move_effect_slot_sync(0, filter_slot, Some(str8_slot))
            })
            .expect("Filter should repeatedly move before Str8 Delay");
        assert_targets(&mut app, 0, moved_filter_slot, moved_str8_slot);
        assert_targets(&mut app, 1, moved_filter_slot, moved_str8_slot);
        graph.process_block();
    }

    #[test]
    fn recorded_track_effect_add_undo_redo_restores_stable_instance() {
        let graph = TestLiveGraph::new("track-fx-history-add-test", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 1);
        app.tracks = vec!["Track 1".to_string()];
        app.track_registry = crate::sequencer::TrackRegistry::for_legacy_track_count(1).unwrap();
        let pan_id = graph.add_gain(1.0, "track_fx_history_pan");
        let delay_name = CString::new("track_fx_history_delay").unwrap();
        let delay_id = unsafe {
            crate::audiograph::add_node(
                graph.ptr.0,
                crate::effects::delay::delay_vtable(),
                crate::effects::delay::DELAY_STATE_SIZE * std::mem::size_of::<f32>(),
                delay_name.as_ptr(),
                2,
                2,
                std::ptr::null(),
                0,
            )
        };
        app.graph.track_node_ids = vec![crate::app::TrackNodeIds {
            sampler_ids: Vec::new(),
            pdc_id: 0,
            sampler_gatepitch_ids: Vec::new(),
            sampler_modulator_ids: Vec::new(),
            voice_sum_id: 0,
            voice_sum_r_id: 0,
            pan_id,
            filter_id: 0,
            delay_id,
            send_id: 0,
            mod_out_ids: [0; crate::sequencer::MAX_TRACK_MOD_OUTPUTS],
            mod_in_clip_ids: [0; crate::sequencer::EXT_MOD_INPUT_COUNT],
            mod_env_id: 0,
            bus_send_ids: Vec::new(),
            rack_slots: Vec::new(),
            rack_signature: None,
            applied_output: None,
            audio_player: None,
        }];
        app.graph.effect_descriptors = vec![EffectDescriptor::default_full_chain()];
        app.graph.instrument_descriptors = vec![EffectDescriptor::builtin_sampler()];

        let slot = app
            .apply_recorded_track_effect_chain_mutation(0, "Add audio effect", |app| {
                app.add_builtin_effect_sync(0, "Filter")
            })
            .expect("recorded filter add should succeed");
        let track_id = app.track_registry.id_at(0).unwrap();
        let instance = app.device_registry.audio_effect(track_id, slot);
        assert_eq!(app.history.undo_len(), 1);

        assert!(matches!(
            crate::app::edit::undo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(
            app.state.pattern.effect_chains[0][slot]
                .node_id
                .load(Ordering::Relaxed),
            0
        );
        assert!(app.device_registry.audio_effect_location(instance).is_none());

        assert!(matches!(
            crate::app::edit::redo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(app.graph.effect_descriptors[0][slot].name, "Filter");
        assert_eq!(
            app.device_registry.audio_effect_location(instance),
            Some((track_id, slot))
        );

        let ott_slot = app
            .apply_recorded_track_effect_chain_mutation(0, "Add audio effect", |app| {
                app.add_builtin_effect_sync(0, "OTT")
            })
            .expect("recorded OTT add should succeed");
        let ott_instance = app.device_registry.audio_effect(track_id, ott_slot);
        app.apply_recorded_track_effect_chain_mutation(0, "Move audio effect", |app| {
            app.move_effect_slot_sync(0, ott_slot, Some(slot))
        })
        .expect("recorded effect move should succeed");
        assert_eq!(
            app.device_registry.audio_effect_location(ott_instance),
            Some((track_id, slot)),
            "the moved logical effect keeps its identity"
        );
        assert_eq!(
            app.device_registry.audio_effect_location(instance),
            Some((track_id, ott_slot)),
            "the displaced effect identity follows its new slot"
        );
        assert!(matches!(
            crate::app::edit::undo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(
            app.device_registry.audio_effect_location(instance),
            Some((track_id, slot))
        );
        assert_eq!(
            app.device_registry.audio_effect_location(ott_instance),
            Some((track_id, ott_slot))
        );

        let retained_value = 0.37_f32;
        app.state.pattern.effect_chains[0][slot]
            .defaults
            .set(0, retained_value);
        app.delete_custom_effect_slot_recorded(0, slot)
            .expect("recorded effect delete should succeed");
        assert!(matches!(
            crate::app::edit::undo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(
            app.state.pattern.effect_chains[0][slot].defaults.get(0),
            retained_value,
            "undoing delete restores the effect's authoring values"
        );
        assert_eq!(
            app.device_registry.audio_effect_location(instance),
            Some((track_id, slot))
        );
        app.apply_recorded_track_effect_chain_mutation(0, "Replace audio effect", |app| {
            app.load_builtin_effect_to_slot_sync(0, slot, "OTT")
        })
        .expect("recorded source replacement should succeed");
        assert_eq!(app.graph.effect_descriptors[0][slot].name, "OTT");
        assert_eq!(
            app.device_registry.audio_effect_location(instance),
            Some((track_id, slot)),
            "source replacement keeps the logical instance identity"
        );
        assert!(matches!(
            crate::app::edit::undo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(app.graph.effect_descriptors[0][slot].name, "Filter");
        assert_eq!(app.state.pattern.effect_chains[0][slot].defaults.get(0), retained_value);
        graph.process_block();
    }

    #[test]
    fn audio_effect_clipboard_preserves_values_is_independent_and_undoable() {
        let graph = TestLiveGraph::new("audio-fx-clipboard-test", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        app.graph_controller().add_blank_sampler_track().unwrap();
        app.graph_controller().add_blank_sampler_track().unwrap();
        let source_slot = app.add_builtin_effect_sync(0, "Filter").unwrap();
        app.state.pattern.effect_chains[0][source_slot]
            .defaults
            .set(0, 0.37);

        assert_eq!(
            app.copy_track_effect_to_clipboard(0, source_slot).unwrap(),
            "Filter"
        );
        app.paste_effect_clipboard_to_track(1).unwrap();
        let pasted_slot = BUILTIN_SLOT_COUNT;
        assert_eq!(app.graph.effect_descriptors[1][pasted_slot].name, "Filter");
        assert_eq!(
            app.state.pattern.effect_chains[1][pasted_slot].defaults.get(0),
            0.37
        );
        let source_node = app.state.pattern.effect_chains[0][source_slot]
            .node_id
            .load(Ordering::Relaxed);
        let pasted_node = app.state.pattern.effect_chains[1][pasted_slot]
            .node_id
            .load(Ordering::Relaxed);
        assert_ne!(source_node, pasted_node, "paste must create an independent DSP instance");

        app.state.pattern.effect_chains[1][pasted_slot]
            .defaults
            .set(0, 0.91);
        assert_eq!(
            app.state.pattern.effect_chains[0][source_slot].defaults.get(0),
            0.37,
            "editing the paste must not mutate the source"
        );
        assert!(matches!(
            crate::app::edit::undo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(
            app.state.pattern.effect_chains[1][pasted_slot]
                .node_id
                .load(Ordering::Relaxed),
            0
        );
        graph.process_block();
    }

    #[test]
    fn midi_effect_clipboard_preserves_values_and_reports_empty_clipboard() {
        let mut app = test_app_with_track_count(2);
        assert_eq!(
            app.paste_effect_clipboard_to_track(1).unwrap_err(),
            "Effect clipboard is empty"
        );
        let source_slot = app.add_midi_fx_to_track_sync(0, "arp").unwrap();
        app.state.pattern.midi_fx_slots[0][source_slot]
            .defaults
            .set(0, 0.42);

        assert_eq!(
            app.copy_midi_effect_to_clipboard(0, source_slot).unwrap(),
            "arp"
        );
        app.paste_effect_clipboard_to_track(1).unwrap();
        assert_eq!(app.state.pattern.track_params[1].midi_fx_chain(), vec!["arp"]);
        assert_eq!(app.state.pattern.midi_fx_slots[1][0].defaults.get(0), 0.42);
        let source_id = app.device_registry.midi_effect(app.track_registry.id_at(0).unwrap(), 0);
        let pasted_id = app.device_registry.midi_effect(app.track_registry.id_at(1).unwrap(), 0);
        assert_ne!(source_id, pasted_id);

        app.state.pattern.midi_fx_slots[1][0].defaults.set(0, 0.73);
        assert_eq!(app.state.pattern.midi_fx_slots[0][0].defaults.get(0), 0.42);
        assert!(matches!(
            crate::app::edit::undo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert!(app.state.pattern.track_params[1].midi_fx_chain().is_empty());
    }

    #[test]
    fn copied_effect_uses_retained_draft_source_and_excludes_parameter_locks() {
        let graph = TestLiveGraph::new("retained-fx-clipboard-test", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        app.graph_controller().add_blank_sampler_track().unwrap();
        let slot = app.add_builtin_effect_sync(0, "Filter").unwrap();
        let retained = RetainedEffectSource::Compiled {
            name: "unsaved-draft".to_string(),
            source: "(effect (param cutoff 0.5))".to_string(),
            asset_base: Some(std::path::PathBuf::from("/tmp/unsaved-draft")),
            origin: lisp_host::DGenSourceOrigin::Custom,
        };
        app.retain_effect_source(FxChainLocator::Track(0), slot, retained.clone())
            .unwrap();
        app.state.pattern.effect_chains[0][slot]
            .plocks
            .set(0, 0, 0.25);

        app.copy_track_effect_to_clipboard(0, slot).unwrap();
        let Some(EffectClipboard::Audio { source, values, .. }) = &app.effect_clipboard else {
            panic!("audio effect should be copied");
        };
        assert_eq!(source, &retained, "copy must not resolve an unsaved draft by library name");
        assert!(values.plocks.iter().flatten().all(Option::is_none));
        assert!(values.key_locks.is_empty());
        graph.process_block();
    }

    #[test]
    fn sidechain_effect_descriptor_uses_other_tracks_as_options() {
        let app = test_app_with_track_count(2);
        let result = app
            .compile_saved_effect("sidechain")
            .expect("compile sidechain effect");
        let desc = app.build_effect_descriptor(0, "sidechain", &result.manifest);
        let sidechain = desc
            .params
            .iter()
            .find(|param| param.name == "sidechain")
            .expect("sidechain effect descriptor should expose sidechain selector");
        let ParamKind::Enum { labels } = &sidechain.kind else {
            panic!("sidechain selector should be an enum param");
        };
        assert_eq!(labels, &vec!["off".to_string(), "Track 2".to_string()]);
    }

    #[test]
    fn add_midi_fx_to_track_publishes_snapshot_without_deadlocking_pattern_bank() {
        let (ready_tx, ready_rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut app = test_app_with_track();
            let _ = ready_tx.send(());
            let result = app.add_midi_fx_to_track_sync(0, "arp");
            let published_chain = app
                .state
                .latest_scheduler_snapshot()
                .tracks
                .first()
                .map(|track| track.params.midi_fx_chain.clone())
                .unwrap_or_default();
            let _ = done_tx.send((result, published_chain));
        });

        ready_rx
            .recv_timeout(Duration::from_secs(60))
            .expect("test app should initialize");
        let (result, published_chain) = done_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("adding MIDI FX should not block on pattern_bank");
        assert_eq!(result.unwrap(), 0);
        assert_eq!(published_chain, vec!["arp".to_string()]);
    }

    #[test]
    fn add_midi_fx_to_track_reaches_every_pattern_of_the_track() {
        let mut app = test_app_with_track();
        let other = app.state.with_scenes_mut(|scenes| {
            let current = scenes.effective_pattern_id(0).expect("live lane resolves");
            let data = scenes.track_pools[0].get(current).expect("current pattern");
            scenes.track_pools[0].insert(data)
        });

        let slot = app.add_midi_fx_to_track_sync(0, "arp").unwrap();

        let (other_chain, other_slot_params) = app.state.with_scenes(|scenes| {
            let data = scenes.track_pools[0].get(other).expect("other pattern");
            (
                data.track_params.midi_fx_chain.clone(),
                data.midi_fx_slots[slot].num_params,
            )
        });
        assert_eq!(other_chain, vec!["arp".to_string()]);
        assert!(other_slot_params > 0, "the other pattern's slot carries the descriptor layout");
        let track_sound_chain = app.state.with_scenes(|scenes| {
            let id = scenes.track_sound_pattern(0).expect("track sound");
            scenes.track_pools[0].get(id).expect("track sound pattern").track_params.midi_fx_chain.clone()
        });
        assert_eq!(track_sound_chain, vec!["arp".to_string()], "track sound gets exactly one copy");
    }

    #[test]
    fn cross_track_audio_effect_move_preserves_identity_values_and_is_one_undo_step() {
        let graph = TestLiveGraph::new("cross-track-audio-fx-move-test", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        app.graph_controller().add_blank_sampler_track().unwrap();
        app.graph_controller().add_blank_sampler_track().unwrap();
        let slot = app.add_builtin_effect_sync(0, "Filter").unwrap();
        let source_track_id = app.track_registry.id_at(0).unwrap();
        let target_track_id = app.track_registry.id_at(1).unwrap();
        let instance = app.device_registry.audio_effect(source_track_id, slot);
        app.state.pattern.effect_chains[0][slot].defaults.set(0, 0.37);
        app.state.pattern.effect_chains[0][slot].plocks.set(0, 0, 0.81);

        let moved_slot = app
            .move_effect_slot_between_tracks_recorded(0, slot, 1, None)
            .unwrap();
        assert_eq!(moved_slot, BUILTIN_SLOT_COUNT);
        assert_eq!(app.history.undo_len(), 1, "both chains must share one history entry");
        assert_eq!(app.device_registry.audio_effect_location(instance), Some((target_track_id, moved_slot)));
        assert_eq!(app.state.pattern.effect_chains[1][moved_slot].defaults.get(0), 0.37);
        assert_eq!(app.state.pattern.effect_chains[1][moved_slot].plocks.get(0, 0), None);
        assert_eq!(app.state.pattern.effect_chains[0][slot].node_id.load(Ordering::Relaxed), 0);
        assert!(matches!(
            crate::app::edit::undo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(app.device_registry.audio_effect_location(instance), Some((source_track_id, slot)));
        assert_eq!(app.state.pattern.effect_chains[0][slot].defaults.get(0), 0.37);
        let replay = crate::app::edit::redo(&mut app);
        assert!(matches!(replay, crate::app::history::HistoryReplay::Applied(_)), "{replay:?}");
        assert_eq!(app.device_registry.audio_effect_location(instance), Some((target_track_id, moved_slot)));
        graph.process_block();
    }

    #[test]
    fn track_effect_move_into_rack_slot_keeps_values_and_is_one_undo_step() {
        let graph = TestLiveGraph::new("track-fx-into-rack-slot-test", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        app.graph_controller()
            .add_sampler_rack_track(&[std::path::Path::new(
                "../../content/impulses/lexicon-300-rich-plate.wav",
            )
            .to_path_buf()])
            .expect("sampler rack should be created");
        let rack_ott = app.add_builtin_rack_slot_effect_sync(0, 0, "OTT").unwrap();
        let slot = app
            .apply_recorded_track_effect_chain_mutation(0, "Add audio effect", |app| {
                app.add_builtin_effect_sync(0, "Filter")
            })
            .unwrap();
        let kept = app
            .apply_recorded_track_effect_chain_mutation(0, "Add audio effect", |app| {
                app.add_builtin_effect_sync(0, "Phaser-Flanger")
            })
            .unwrap();
        let default_value = app.state.pattern.effect_chains[0][slot].defaults.get(0);
        let authored = if (default_value - 0.37).abs() > 0.05 { 0.37 } else { 0.61 };
        app.state.pattern.effect_chains[0][slot].defaults.set(0, authored);
        app.state.pattern.effect_chains[0][slot].plocks.set(0, 0, 0.81);
        let rack_slot = |app: &App| {
            app.state.pattern.rack_tracks.lock().unwrap()[0]
                .clone()
                .expect("rack should remain live")
                .slots[0]
                .clone()
        };

        // Before the rack slot's existing effect.
        let undo_len = app.history.undo_len();
        let moved = app
            .move_track_effect_to_rack_slot_recorded(0, slot, 0, Some(rack_ott))
            .unwrap();
        assert_eq!(moved, rack_ott);
        assert_eq!(
            app.history.undo_len(),
            undo_len + 1,
            "both chains must share one history entry"
        );
        // Every pattern of the track keeps the effect that followed the moved
        // one (the track sound must not lose a second slot).
        let kept_params = app.graph.effect_descriptors[0][slot].params.len();
        for (pattern, values) in app
            .state
            .capture_track_effect_chain_values(0, BUILTIN_SLOT_COUNT, 2)
            .unwrap()
        {
            assert_eq!(values[0].num_params, kept_params, "{pattern:?}");
            assert_eq!(values[1].num_params, 0, "{pattern:?}");
        }
        let rack = rack_slot(&app);
        assert_eq!(rack.effect_descriptors[moved].name, "Filter");
        assert_eq!(rack.effect_descriptors[moved + 1].name, "OTT");
        assert_eq!(rack.effect_slots[moved].defaults[0], authored);
        assert!(rack.effect_slots[moved].plocks.iter().flatten().all(Option::is_none));
        // The track chain closed the gap over the moved effect.
        assert_eq!(app.graph.effect_descriptors[0][slot].name, "Phaser-Flanger");
        assert_eq!(app.state.pattern.effect_chains[0][kept].node_id.load(Ordering::Relaxed), 0);
        graph.process_block();

        assert!(matches!(
            crate::app::edit::undo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        let rack = rack_slot(&app);
        assert_eq!(rack.effect_descriptors[rack_ott].name, "OTT");
        assert_eq!(rack.effect_slots[rack_ott + 1].node_id, 0);
        assert_eq!(app.graph.effect_descriptors[0][slot].name, "Filter");
        assert_eq!(app.graph.effect_descriptors[0][kept].name, "Phaser-Flanger");
        assert_eq!(app.state.pattern.effect_chains[0][slot].defaults.get(0), authored);
        assert_eq!(app.state.pattern.effect_chains[0][slot].plocks.get(0, 0), Some(0.81));

        let replay = crate::app::edit::redo(&mut app);
        assert!(matches!(replay, crate::app::history::HistoryReplay::Applied(_)), "{replay:?}");
        let rack = rack_slot(&app);
        assert_eq!(rack.effect_descriptors[moved].name, "Filter");
        assert_eq!(rack.effect_slots[moved].defaults[0], authored);
        assert_eq!(app.graph.effect_descriptors[0][slot].name, "Phaser-Flanger");
        graph.process_block();
    }

    #[test]
    fn cross_track_midi_fx_move_preserves_identity_values_and_drops_source_plocks() {
        let graph = TestLiveGraph::new("cross-track-midi-fx-move-test", 64, 44_100, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        app.graph_controller().add_blank_sampler_track().unwrap();
        app.graph_controller().add_blank_sampler_track().unwrap();
        let slot = app.add_midi_fx_to_track_sync(0, "arp").unwrap();
        let source_track_id = app.track_registry.id_at(0).unwrap();
        let target_track_id = app.track_registry.id_at(1).unwrap();
        let instance = app.device_registry.midi_effect(source_track_id, slot);
        app.state.pattern.midi_fx_slots[0][slot].defaults.set(0, 0.42);
        app.state.pattern.midi_fx_slots[0][slot].plocks.set(0, 0, 0.75);

        let moved_slot = app
            .move_midi_fx_slot_between_tracks_recorded(0, slot, 1, None)
            .unwrap();
        assert_eq!(app.history.undo_len(), 1);
        assert_eq!(app.device_registry.midi_effect_location(instance), Some((target_track_id, moved_slot)));
        assert_eq!(app.state.pattern.midi_fx_slots[1][moved_slot].defaults.get(0), 0.42);
        assert_eq!(app.state.pattern.midi_fx_slots[1][moved_slot].plocks.get(0, 0), None);
        assert!(app.state.pattern.track_params[0].midi_fx_chain().is_empty());

        assert!(matches!(
            crate::app::edit::undo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(app.device_registry.midi_effect_location(instance), Some((source_track_id, slot)));
        assert_eq!(app.state.pattern.midi_fx_slots[0][slot].defaults.get(0), 0.42);
        let replay = crate::app::edit::redo(&mut app);
        assert!(matches!(replay, crate::app::history::HistoryReplay::Applied(_)), "{replay:?}");
        assert_eq!(app.device_registry.midi_effect_location(instance), Some((target_track_id, moved_slot)));
        graph.process_block();
    }

    #[test]
    fn recorded_midi_fx_chain_restores_order_values_and_stable_ids() {
        let mut app = test_app_with_track();
        let track_id = app.track_registry.id_at(0).unwrap();
        let arp_slot = app
            .apply_recorded_track_midi_fx_chain_mutation(0, "Add MIDI FX", |app| {
                app.add_midi_fx_to_track_sync(0, "arp")
            })
            .unwrap();
        let arp_id = app.device_registry.midi_effect(track_id, arp_slot);
        let trigger_slot = app
            .apply_recorded_track_midi_fx_chain_mutation(0, "Add MIDI FX", |app| {
                app.add_midi_fx_to_track_sync(0, "trigger-to-track")
            })
            .unwrap();
        let trigger_id = app.device_registry.midi_effect(track_id, trigger_slot);
        app.state.pattern.midi_fx_slots[0][arp_slot]
            .defaults
            .set(0, 0.42);

        app.apply_recorded_track_midi_fx_chain_mutation(0, "Move MIDI FX", |app| {
            app.move_midi_fx_slot_sync(0, trigger_slot, Some(arp_slot))
        })
        .unwrap();
        assert_eq!(
            app.device_registry.midi_effect_location(trigger_id),
            Some((track_id, arp_slot))
        );
        assert_eq!(
            app.device_registry.midi_effect_location(arp_id),
            Some((track_id, trigger_slot))
        );
        assert!(matches!(
            crate::app::edit::undo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(
            app.device_registry.midi_effect_location(arp_id),
            Some((track_id, arp_slot))
        );
        assert_eq!(app.state.pattern.midi_fx_slots[0][arp_slot].defaults.get(0), 0.42);

        app.apply_recorded_track_midi_fx_chain_mutation(0, "Delete MIDI FX", |app| {
            app.delete_midi_fx_slot(0, arp_slot)
        })
        .unwrap();
        assert!(matches!(
            crate::app::edit::undo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(
            app.device_registry.midi_effect_location(arp_id),
            Some((track_id, arp_slot))
        );
        assert_eq!(app.state.pattern.midi_fx_slots[0][arp_slot].defaults.get(0), 0.42);
        app.apply_recorded_track_midi_fx_chain_mutation(0, "Replace MIDI FX", |app| {
            app.replace_midi_fx_slot_sync(0, arp_slot, "trigger-to-track")
        })
        .unwrap();
        assert_eq!(
            app.device_registry.midi_effect_location(arp_id),
            Some((track_id, arp_slot)),
            "MIDI-FX source replacement preserves instance identity"
        );
        assert!(matches!(
            crate::app::edit::undo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(
            app.state.pattern.track_params[0].midi_fx_chain()[arp_slot],
            "arp"
        );
        assert_eq!(app.state.pattern.midi_fx_slots[0][arp_slot].defaults.get(0), 0.42);
    }

    #[test]
    fn copy_and_paste_audio_effects_across_tracks_groups_and_buses() {
        let graph = TestLiveGraph::new("fx-copy-paste-cross-chain", 64, 48_000, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        app.graph_controller().add_blank_sampler_track().unwrap();
        app.graph_controller().add_blank_sampler_track().unwrap();
        let bus_a_id = app.add_bus_channel("Return A");
        let bus_b_id = app.add_bus_channel("Group 1");
        let bus_a = app.buses.iter().position(|b| b.id == bus_a_id).unwrap();
        let bus_b = app.buses.iter().position(|b| b.id == bus_b_id).unwrap();

        // Install Limiter on Track 0 and tweak input & ceiling.
        let src_slot = app.add_builtin_effect_sync(0, "Limiter").unwrap();
        let input_idx = app.graph.effect_descriptors[0][src_slot]
            .params
            .iter()
            .position(|p| p.name == "input")
            .unwrap();
        let ceiling_idx = app.graph.effect_descriptors[0][src_slot]
            .params
            .iter()
            .position(|p| p.name == "ceiling")
            .unwrap();
        app.state.pattern.effect_chains[0][src_slot]
            .defaults
            .set(input_idx, 6.5);
        app.state.pattern.effect_chains[0][src_slot]
            .defaults
            .set(ceiling_idx, -1.2);

        // Track -> Bus A (copy/paste).
        assert_eq!(app.copy_track_effect_to_clipboard(0, src_slot).unwrap(), "Limiter");
        app.paste_effect_clipboard_to_bus(bus_a).unwrap();
        assert_eq!(app.buses[bus_a].effect_descriptors[0].name, "Limiter");
        assert!((app.buses[bus_a].effect_slots[0].defaults[input_idx] - 6.5).abs() < 1.0e-5);
        assert!((app.buses[bus_a].effect_slots[0].defaults[ceiling_idx] - (-1.2)).abs() < 1.0e-5);

        // Bus A -> Bus B (group bus) via copy/paste.
        app.set_bus_effect_param(bus_a, 0, input_idx, 3.25).unwrap();
        assert_eq!(app.copy_bus_effect_to_clipboard(bus_a, 0).unwrap(), "Limiter");
        app.paste_effect_clipboard_to_bus(bus_b).unwrap();
        assert_eq!(app.buses[bus_b].effect_descriptors[0].name, "Limiter");
        assert!((app.buses[bus_b].effect_slots[0].defaults[input_idx] - 3.25).abs() < 1.0e-5);

        // Bus B (group bus) -> Track 1 via copy/paste.
        app.paste_effect_clipboard_to_track(1).unwrap();
        assert_eq!(app.graph.effect_descriptors[1][BUILTIN_SLOT_COUNT].name, "Limiter");
        assert!(
            (app.state.pattern.effect_chains[1][BUILTIN_SLOT_COUNT].defaults.get(input_idx) - 3.25)
                .abs()
                < 1.0e-5
        );

        // MIDI FX cannot be pasted onto a bus or group.
        let midi_slot = app.add_midi_fx_to_track_sync(0, "arp").unwrap();
        app.copy_midi_effect_to_clipboard(0, midi_slot).unwrap();
        assert!(app.paste_effect_clipboard_to_bus(bus_a).is_err());

        graph.process_block();
    }

    #[test]
    fn move_audio_effects_across_tracks_groups_and_buses_with_atomic_undo_redo() {
        let graph = TestLiveGraph::new("fx-move-cross-chain", 64, 48_000, 2);
        let mut app = test_app_for_live_graph(&graph, 0);
        app.graph_controller().add_blank_sampler_track().unwrap();
        app.graph_controller().add_blank_sampler_track().unwrap();
        let bus_a_id = app.add_bus_channel("Return A");
        let bus_b_id = app.add_bus_channel("Group 1");
        let bus_a = app.buses.iter().position(|b| b.id == bus_a_id).unwrap();
        let bus_b = app.buses.iter().position(|b| b.id == bus_b_id).unwrap();

        let src_slot = app.add_builtin_effect_sync(0, "Limiter").unwrap();
        let input_idx = app.graph.effect_descriptors[0][src_slot]
            .params
            .iter()
            .position(|p| p.name == "input")
            .unwrap();
        app.state.pattern.effect_chains[0][src_slot]
            .defaults
            .set(input_idx, 4.5);
        let history_before = app.history.undo_len();

        // 1. Track 0 -> Bus A (atomic move + undo/redo).
        let bus_a_slot = app
            .move_track_effect_to_bus_recorded(0, src_slot, bus_a, None)
            .unwrap();
        assert_eq!(app.history.undo_len(), history_before + 1);
        assert_eq!(
            app.state.pattern.effect_chains[0][src_slot].node_id.load(Ordering::Relaxed),
            0,
            "source track slot must be cleared after moving to bus"
        );
        assert_eq!(app.buses[bus_a].effect_descriptors[bus_a_slot].name, "Limiter");
        assert!((app.buses[bus_a].effect_slots[bus_a_slot].defaults[input_idx] - 4.5).abs() < 1.0e-5);

        assert!(matches!(
            crate::app::edit::undo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_ne!(
            app.state.pattern.effect_chains[0][src_slot].node_id.load(Ordering::Relaxed),
            0,
            "undo must restore track effect"
        );
        assert_eq!(app.buses[bus_a].effect_slots[bus_a_slot].node_id, 0, "undo must clear bus effect");

        assert!(matches!(
            crate::app::edit::redo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(app.buses[bus_a].effect_descriptors[bus_a_slot].name, "Limiter");

        // 2. Bus A -> Bus B (Group bus) with atomic undo/redo.
        let bus_b_slot = app
            .move_bus_effect_between_buses_recorded(bus_a, bus_a_slot, bus_b, None)
            .unwrap();
        assert_eq!(app.buses[bus_a].effect_slots[bus_a_slot].node_id, 0);
        assert_eq!(app.buses[bus_b].effect_descriptors[bus_b_slot].name, "Limiter");
        assert!((app.buses[bus_b].effect_slots[bus_b_slot].defaults[input_idx] - 4.5).abs() < 1.0e-5);

        assert!(matches!(
            crate::app::edit::undo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(app.buses[bus_a].effect_descriptors[bus_a_slot].name, "Limiter");
        assert_eq!(app.buses[bus_b].effect_slots[bus_b_slot].node_id, 0);

        assert!(matches!(
            crate::app::edit::redo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(app.buses[bus_b].effect_descriptors[bus_b_slot].name, "Limiter");

        // 3. Bus B (Group bus) -> Track 1 with atomic undo/redo.
        let track1_slot = app
            .move_bus_effect_to_track_recorded(bus_b, bus_b_slot, 1, None)
            .unwrap();
        assert_eq!(app.buses[bus_b].effect_slots[bus_b_slot].node_id, 0);
        assert_eq!(app.graph.effect_descriptors[1][track1_slot].name, "Limiter");
        assert!(
            (app.state.pattern.effect_chains[1][track1_slot].defaults.get(input_idx) - 4.5).abs()
                < 1.0e-5
        );

        assert!(matches!(
            crate::app::edit::undo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(app.buses[bus_b].effect_descriptors[bus_b_slot].name, "Limiter");
        assert_eq!(
            app.state.pattern.effect_chains[1][track1_slot].node_id.load(Ordering::Relaxed),
            0
        );

        graph.process_block();
    }
}
