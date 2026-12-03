//! Pre-instrument sequencer device lifecycle and editing on [`App`]
//! (`docs/sequencer-devices-spec.md`).
//!
//! Each track owns an ordered chain of [`SequencerSlotSnapshot`]s stored in
//! `state.pattern.sequencer_slots[track]` and mirrored into the active
//! pattern's [`Patch`]. Mutations publish a fresh [`SequencerSnapshot`] so the
//! audio callback's pre-dispatch sequencer stage observes them cleanly.

use crate::effects::EffectDescriptor;
use crate::lisp_host::DGenManifest;
use crate::project::ProjectSequencerSlot;
use crate::sequencer::{
    RackMacroTarget, SequencerChainMode, SequencerDeviceKind, SequencerOutputTarget,
    SequencerPitchQuantize, SequencerResetMode, SequencerSlotSnapshot, MAX_STEPS,
};

use super::App;

/// Build an [`EffectDescriptor`] for a compiled DGenLisp sequencer device.
pub(crate) fn descriptor_for_dgen_sequencer(
    name: &str,
    manifest: &DGenManifest,
) -> EffectDescriptor {
    let display = name.rsplit('/').next().unwrap_or(name);
    EffectDescriptor::from_lisp_manifest_with_asset_base(
        display,
        &manifest.params,
        manifest.asset_base.as_deref(),
        manifest.n_inputs,
        manifest.n_outputs,
        manifest.effect_latency_samples,
    )
}

/// Remap or drop `RackMacroTarget::SequencerParam` mappings when a sequencer
/// slot at `removed_slot` is deleted.
fn remap_rack_macros_after_sequencer_remove(
    macros: &mut [crate::sequencer::RackMacro],
    removed_slot: usize,
) {
    for rack_macro in macros {
        rack_macro.mappings.retain_mut(|mapping| {
            let RackMacroTarget::SequencerParam { seq_slot, .. } = &mut mapping.target else {
                return true;
            };
            if *seq_slot == removed_slot {
                return false;
            }
            if *seq_slot > removed_slot {
                *seq_slot -= 1;
            }
            true
        });
    }
}

/// Remap `RackMacroTarget::SequencerParam` mappings when a sequencer slot moves
/// from `from_idx` to `to_idx`.
fn remap_rack_macros_after_sequencer_move(
    macros: &mut [crate::sequencer::RackMacro],
    from_idx: usize,
    to_idx: usize,
) {
    if from_idx == to_idx {
        return;
    }
    for rack_macro in macros {
        for mapping in &mut rack_macro.mappings {
            let RackMacroTarget::SequencerParam { seq_slot, .. } = &mut mapping.target else {
                continue;
            };
            if *seq_slot == from_idx {
                *seq_slot = to_idx;
            } else if from_idx < to_idx && *seq_slot > from_idx && *seq_slot <= to_idx {
                *seq_slot -= 1;
            } else if to_idx < from_idx && *seq_slot >= to_idx && *seq_slot < from_idx {
                *seq_slot += 1;
            }
        }
    }
}

impl App {
    /// Validate `track` against the live sequencer-slot table.
    fn check_sequencer_track(&self, track: usize) -> Result<(), String> {
        if track >= self.tracks.len() {
            return Err(format!("Track {} out of range", track + 1));
        }
        Ok(())
    }

    /// Add a saved DGenLisp instrument/sequencer by name onto `track`'s
    /// pre-instrument sequencer chain, auto-wiring outputs from its `@role`
    /// declarations. Returns the new slot index.
    pub fn add_dgen_sequencer_device_sync(
        &mut self,
        track: usize,
        name: &str,
    ) -> Result<usize, String> {
        self.check_sequencer_track(track)?;
        let prepared = self.prepare_saved_instrument_for_rack_slot_sync(name)?;
        let descriptor = descriptor_for_dgen_sequencer(name, &prepared.manifest);
        let slot = SequencerSlotSnapshot::new_dgen(name.to_string(), &prepared.manifest, descriptor);
        let slot_idx = self.push_sequencer_slot(track, slot)?;
        self.sync_track_sequencer_audio_runtimes(track);
        Ok(slot_idx)
    }

    /// Compile a transient draft DGenLisp sequencer source and attach it to
    /// `track` so the Patch Editor can live-audition it driving `track`'s
    /// instrument/rack before saving.
    pub fn add_transient_sequencer_device_sync(
        &mut self,
        track: usize,
        name: &str,
        source: &str,
        asset_base: Option<&std::path::Path>,
    ) -> Result<usize, String> {
        self.check_sequencer_track(track)?;
        let result = crate::lisp_host::compile_and_load_instrument_with_origin(
            source,
            self.graph.sample_rate,
            asset_base,
            crate::lisp_host::DGenSourceOrigin::Draft,
        )?;
        let manifest = result.manifest.clone();
        let lib_index = self.push_instrument_lib(result.lib, result.lease);
        let descriptor = descriptor_for_dgen_sequencer(name, &manifest);
        let slot = SequencerSlotSnapshot::new_dgen(name.to_string(), &manifest, descriptor);
        let slot_id = slot.id;
        self.editor
            .compiled_sequencer_overrides
            .insert(slot_id, (manifest, lib_index));
        let slot_idx = self.push_sequencer_slot(track, slot)?;
        self.sync_track_sequencer_audio_runtimes(track);
        Ok(slot_idx)
    }

    /// Hot-swap a live sequencer slot on `track` with a freshly compiled
    /// `CompileResult` (used by the Patch Editor's live preview and cancel
    /// restore), preserving user parameter values, p-locks, and output routes
    /// across matching names/slots.
    pub fn apply_compiled_sequencer_slot(
        &mut self,
        track: usize,
        slot_idx: usize,
        name: &str,
        result: crate::lisp_host::CompileResult,
    ) -> Result<(), String> {
        self.check_sequencer_track(track)?;
        let manifest = result.manifest.clone();
        let lib_index = self.push_instrument_lib(result.lib, result.lease);
        let descriptor = descriptor_for_dgen_sequencer(name, &manifest);
        let (slot_id, chain) = {
            let mut all = self.state.pattern.sequencer_slots.lock().unwrap();
            let slots = all
                .get_mut(track)
                .ok_or_else(|| format!("Track {} has no sequencer slots", track + 1))?;
            let slot = slots
                .get_mut(slot_idx)
                .ok_or_else(|| format!("Sequencer slot {slot_idx} out of range"))?;
            slot.kind = SequencerDeviceKind::DGen {
                name: name.to_string(),
            };
            slot.reconcile_manifest(&manifest, descriptor);
            (slot.id, slots.clone())
        };
        self.editor
            .compiled_sequencer_overrides
            .insert(slot_id, (manifest, lib_index));
        self.state.save_live_sequencer_chain_to_active_pattern(track, chain);
        self.state.publish_scheduler_snapshot();
        self.sync_track_sequencer_audio_runtimes(track);
        Ok(())
    }

    /// Finalize a draft or edited sequencer slot to a saved instrument name on
    /// disk, clearing any transient override and recompiling cleanly from disk.
    pub fn finalize_sequencer_slot_to_saved(
        &mut self,
        track: usize,
        slot_idx: usize,
        saved_name: &str,
    ) -> Result<(), String> {
        self.check_sequencer_track(track)?;
        let prepared = self.prepare_saved_instrument_for_rack_slot_sync(saved_name)?;
        let descriptor = descriptor_for_dgen_sequencer(saved_name, &prepared.manifest);
        let (slot_id, chain) = {
            let mut all = self.state.pattern.sequencer_slots.lock().unwrap();
            let slots = all
                .get_mut(track)
                .ok_or_else(|| format!("Track {} has no sequencer slots", track + 1))?;
            let slot = slots
                .get_mut(slot_idx)
                .ok_or_else(|| format!("Sequencer slot {slot_idx} out of range"))?;
            slot.kind = SequencerDeviceKind::DGen {
                name: saved_name.to_string(),
            };
            slot.reconcile_manifest(&prepared.manifest, descriptor);
            (slot.id, slots.clone())
        };
        self.editor.compiled_sequencer_overrides.remove(&slot_id);
        self.state.save_live_sequencer_chain_to_active_pattern(track, chain);
        self.state.publish_scheduler_snapshot();
        self.sync_track_sequencer_audio_runtimes(track);
        Ok(())
    }

    /// Low-level helper (also used by tests and restores): append a built
    /// [`SequencerSlotSnapshot`] to `track` and publish.
    pub fn push_sequencer_slot(
        &mut self,
        track: usize,
        slot: SequencerSlotSnapshot,
    ) -> Result<usize, String> {
        self.check_sequencer_track(track)?;
        let slot_idx = {
            let mut chains = self.state.pattern.sequencer_slots.lock().unwrap();
            let chain = chains
                .get_mut(track)
                .ok_or_else(|| format!("Track {} sequencer chain unavailable", track + 1))?;
            chain.push(slot);
            chain.len() - 1
        };
        self.persist_live_sequencer_chain_to_active_pattern(track);
        self.state.publish_scheduler_snapshot();
        Ok(slot_idx)
    }

    /// Remove sequencer slot `slot_idx` from `track` and remap any Rack Macro
    /// mappings targeting sequencer slots.
    pub fn remove_sequencer_device(&mut self, track: usize, slot_idx: usize) -> Result<(), String> {
        self.check_sequencer_track(track)?;
        {
            let mut chains = self.state.pattern.sequencer_slots.lock().unwrap();
            let chain = chains
                .get_mut(track)
                .ok_or_else(|| format!("Track {} sequencer chain unavailable", track + 1))?;
            if slot_idx >= chain.len() {
                return Err(format!("Sequencer slot {} out of range", slot_idx + 1));
            }
            chain.remove(slot_idx);
        }
        if let Some(Some(rack)) = self.state.pattern.rack_tracks.lock().unwrap().get_mut(track) {
            remap_rack_macros_after_sequencer_remove(&mut rack.macros, slot_idx);
        }
        self.persist_live_sequencer_chain_to_active_pattern(track);
        self.sync_track_sequencer_audio_runtimes(track);
        self.state.publish_scheduler_snapshot();
        Ok(())
    }

    /// Reorder a sequencer slot from `from_idx` to `to_idx` on `track`.
    pub fn move_sequencer_device(
        &mut self,
        track: usize,
        from_idx: usize,
        to_idx: usize,
    ) -> Result<(), String> {
        self.check_sequencer_track(track)?;
        {
            let mut chains = self.state.pattern.sequencer_slots.lock().unwrap();
            let chain = chains
                .get_mut(track)
                .ok_or_else(|| format!("Track {} sequencer chain unavailable", track + 1))?;
            if from_idx >= chain.len() || to_idx >= chain.len() {
                return Err("Sequencer slot move index out of range".to_string());
            }
            if from_idx == to_idx {
                return Ok(());
            }
            let slot = chain.remove(from_idx);
            chain.insert(to_idx, slot);
        }
        if let Some(Some(rack)) = self.state.pattern.rack_tracks.lock().unwrap().get_mut(track) {
            remap_rack_macros_after_sequencer_move(&mut rack.macros, from_idx, to_idx);
        }
        self.persist_live_sequencer_chain_to_active_pattern(track);
        self.sync_track_sequencer_audio_runtimes(track);
        self.state.publish_scheduler_snapshot();
        Ok(())
    }

    pub fn set_sequencer_device_mode(
        &mut self,
        track: usize,
        slot_idx: usize,
        mode: SequencerChainMode,
    ) -> Result<(), String> {
        self.update_sequencer_slot(track, slot_idx, |slot| slot.mode = mode)
    }

    pub fn set_sequencer_device_quantize(
        &mut self,
        track: usize,
        slot_idx: usize,
        quantize: SequencerPitchQuantize,
    ) -> Result<(), String> {
        self.update_sequencer_slot(track, slot_idx, |slot| slot.quantize = quantize)
    }

    pub fn set_sequencer_device_reset_mode(
        &mut self,
        track: usize,
        slot_idx: usize,
        reset_mode: SequencerResetMode,
    ) -> Result<(), String> {
        self.update_sequencer_slot(track, slot_idx, |slot| slot.reset_mode = reset_mode)
    }

    pub fn set_sequencer_device_enabled(
        &mut self,
        track: usize,
        slot_idx: usize,
        enabled: bool,
    ) -> Result<(), String> {
        self.update_sequencer_slot(track, slot_idx, |slot| slot.enabled = enabled)
    }

    pub fn set_sequencer_device_output_route(
        &mut self,
        track: usize,
        slot_idx: usize,
        mod_slot: usize,
        target: SequencerOutputTarget,
    ) -> Result<(), String> {
        self.update_sequencer_slot(track, slot_idx, |slot| {
            slot.set_output_route(mod_slot, target);
        })
    }

    pub fn set_sequencer_device_param(
        &mut self,
        track: usize,
        slot_idx: usize,
        param_idx: usize,
        value: f32,
    ) -> Result<(), String> {
        self.update_sequencer_slot(track, slot_idx, |slot| {
            let clamped = slot
                .descriptor
                .params
                .get(param_idx)
                .map_or(value, |p| p.clamp(value));
            if let Some(cell) = slot.params.defaults.get_mut(param_idx) {
                *cell = clamped;
            }
        })
    }

    pub fn set_sequencer_device_param_plock(
        &mut self,
        track: usize,
        slot_idx: usize,
        step: usize,
        param_idx: usize,
        value: f32,
    ) -> Result<(), String> {
        if step >= MAX_STEPS {
            return Err(format!("Step {} out of range", step + 1));
        }
        self.update_sequencer_slot(track, slot_idx, |slot| {
            let clamped = slot
                .descriptor
                .params
                .get(param_idx)
                .map_or(value, |p| p.clamp(value));
            if param_idx < slot.params.num_params as usize {
                slot.params.plocks.set(step, param_idx, Some(clamped));
            }
        })
    }

    pub fn clear_sequencer_device_param_plock(
        &mut self,
        track: usize,
        slot_idx: usize,
        step: usize,
        param_idx: usize,
    ) -> Result<(), String> {
        if step >= MAX_STEPS {
            return Err(format!("Step {} out of range", step + 1));
        }
        self.update_sequencer_slot(track, slot_idx, |slot| {
            if param_idx < slot.params.num_params as usize {
                slot.params.plocks.set(step, param_idx, None);
            }
        })
    }

    fn update_sequencer_slot(
        &mut self,
        track: usize,
        slot_idx: usize,
        edit: impl FnOnce(&mut SequencerSlotSnapshot),
    ) -> Result<(), String> {
        self.check_sequencer_track(track)?;
        {
            let mut chains = self.state.pattern.sequencer_slots.lock().unwrap();
            let slot = chains
                .get_mut(track)
                .and_then(|chain| chain.get_mut(slot_idx))
                .ok_or_else(|| format!("Sequencer slot {} out of range", slot_idx + 1))?;
            edit(slot);
        }
        self.persist_live_sequencer_chain_to_active_pattern(track);
        self.state.publish_scheduler_snapshot();
        Ok(())
    }

    /// Hydrate one persisted [`ProjectSequencerSlot`] into a live
    /// [`SequencerSlotSnapshot`], compiling/loading its DGenLisp device (cached
    /// per name in `self.editor.instrument_libs`) and restoring mode, quantize,
    /// reset mode, enabled flag, output route overrides, and synced params/p-locks.
    pub(crate) fn hydrate_project_sequencer_slot(
        &mut self,
        entry: ProjectSequencerSlot,
    ) -> Result<SequencerSlotSnapshot, String> {
        let mode = entry.mode;
        let quantize = entry.quantize;
        let reset_mode = entry.reset_mode;
        let enabled = entry.enabled;
        let saved_routes = entry.output_routes;
        let saved_params = entry.params;
        match entry.kind {
            SequencerDeviceKind::DGen { name } => {
                let prepared = self.prepare_saved_instrument_for_rack_slot_sync(&name)?;
                let descriptor = descriptor_for_dgen_sequencer(&name, &prepared.manifest);
                let mut slot = SequencerSlotSnapshot::new_dgen(
                    name,
                    &prepared.manifest,
                    descriptor.clone(),
                );
                slot.mode = mode;
                slot.quantize = quantize;
                slot.reset_mode = reset_mode;
                slot.enabled = enabled;
                for saved_route in &saved_routes {
                    slot.set_output_route(saved_route.mod_slot, saved_route.target);
                }
                let mut restored_params = saved_params.into_snapshot_with_node_id(0);
                restored_params.sync_to_descriptor(&descriptor, 0);
                slot.params = restored_params;
                Ok(slot)
            }
        }
    }

    /// Rehydrate persisted [`ProjectSequencerSlot`]s onto `track` (used when
    /// loading a Sound/Rack preset or a project file). Compiles each DGenLisp
    /// device and reconciles saved routes, mode, quantize, reset mode, enabled
    /// flag, and params.
    pub(crate) fn restore_sequencer_slots_from_project(
        &mut self,
        track: usize,
        saved: Vec<ProjectSequencerSlot>,
    ) -> Result<(), String> {
        self.check_sequencer_track(track)?;
        let mut hydrated = Vec::with_capacity(saved.len());
        for entry in saved {
            hydrated.push(self.hydrate_project_sequencer_slot(entry)?);
        }
        {
            let mut chains = self.state.pattern.sequencer_slots.lock().unwrap();
            if let Some(chain) = chains.get_mut(track) {
                *chain = hydrated;
            }
        }
        self.persist_live_sequencer_chain_to_active_pattern(track);
        self.sync_track_sequencer_audio_runtimes(track);
        self.state.publish_scheduler_snapshot();
        Ok(())
    }

    /// Publish compiled sequencer audio runtimes for every track in the project
    /// (called after project load and pattern/scene launches).
    pub(crate) fn sync_all_sequencer_audio_runtimes(&mut self) {
        let track_count = self.tracks.len();
        for track in 0..track_count {
            self.sync_track_sequencer_audio_runtimes(track);
        }
    }

    /// Keep the active pattern's live snapshot in sync with the edited
    /// sequencer chain (matching `update_live_rack_slot` semantics).
    fn persist_live_sequencer_chain_to_active_pattern(&self, track: usize) {
        let chain = self
            .state
            .pattern
            .sequencer_slots
            .lock()
            .unwrap()
            .get(track)
            .cloned()
            .unwrap_or_default();
        self.state.save_live_sequencer_chain_to_active_pattern(track, chain);
    }

    /// Publish compiled audio runtimes for `track`'s sequencer chain to the
    /// audio callback's pre-dispatch stage.
    pub(crate) fn sync_track_sequencer_audio_runtimes(&mut self, track: usize) {
        let slots = self
            .state
            .pattern
            .sequencer_slots
            .lock()
            .unwrap()
            .get(track)
            .cloned()
            .unwrap_or_default();
        let mut runtimes = Vec::with_capacity(slots.len());
        for slot in &slots {
            if let Some((manifest, lib_index)) =
                self.editor.compiled_sequencer_overrides.get(&slot.id)
            {
                if let Some(lib) = self.editor.instrument_libs.get(*lib_index) {
                    runtimes.push(
                        crate::audio::sequencer_stage::CompiledSequencerSlotRuntime::from_manifest(
                            slot.id,
                            manifest,
                            lib.process_fn,
                        ),
                    );
                    continue;
                }
            }
            match &slot.kind {
                SequencerDeviceKind::DGen { name } => {
                    if let Ok(prepared) = self.prepare_saved_instrument_for_rack_slot_sync(name) {
                        if let Some(lib) = self.editor.instrument_libs.get(prepared.lib_index) {
                            runtimes.push(
                                crate::audio::sequencer_stage::CompiledSequencerSlotRuntime::from_manifest(
                                    slot.id,
                                    &prepared.manifest,
                                    lib.process_fn,
                                ),
                            );
                        }
                    }
                }
            }
        }
        self.state
            .sequencer_runtime_handoff()
            .publish_track(track, runtimes);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lisp_host::{DGenModOutput, DGenModOutputRole, DGenParam};
    use crate::project::{
        ProjectPattern, ProjectRackMacroTarget, ProjectRackTrackPattern, ProjectSoundMetadata,
        ProjectSoundPreset, ProjectTrack, ProjectTrackKind,
    };
    use crate::sequencer::{
        NoteCombineMode, PatternSnapshot, RackMacro, RackMacroCurve, RackMacroId, RackMacroMapping,
        TrackId,
    };

    fn test_manifest() -> DGenManifest {
        DGenManifest {
            effect_latency_samples: None,
            tail_sleep: None,
            dylib_path: Default::default(),
            asset_base: None,
            version: 3,
            process_abi: "dgen-host-abi-v1".into(),
            total_memory_slots: 4,
            params: vec![],
            groups: vec![],
            envelopes: vec![],
            inputs: vec![],
            modulators: vec![],
            mod_outputs: vec![
                DGenModOutput {
                    slot: 1,
                    channel: 0,
                    name: "trig".into(),
                    range: "unipolar".into(),
                    role: DGenModOutputRole::Trigger,
                },
                DGenModOutput {
                    slot: 2,
                    channel: 1,
                    name: "note".into(),
                    range: "unipolar".into(),
                    role: DGenModOutputRole::Note,
                },
                DGenModOutput {
                    slot: 3,
                    channel: 2,
                    name: "env".into(),
                    range: "unipolar".into(),
                    role: DGenModOutputRole::Mod,
                },
            ],
            amp_output_channel: None,
            probes: vec![],
            mod_destinations: vec![],
            n_inputs: 9,
            n_outputs: 3,
            tensors: vec![],
            tensor_init_data: vec![],
            voice_cell_id: None,
            binding_shapes: Default::default(),
        }
    }

    fn test_descriptor() -> EffectDescriptor {
        let param = DGenParam {
            name: "rate".into(),
            display_name: "rate".into(),
            cell_id: 0,
            cell_span: 1,
            default: 4.0,
            min: 1.0,
            max: 32.0,
            unit: Some("hz".into()),
            hidden: false,
            group: None,
            env: None,
            role: None,
            options: None,
        };
        EffectDescriptor::from_lisp_manifest("ratchet", &[param], 9, 3, None)
    }

    #[test]
    fn sound_preset_and_pattern_round_trip_sequencer_slots() {
        let manifest = test_manifest();
        let mut slot = SequencerSlotSnapshot::new_dgen(
            "Sequencers/Ratchet".into(),
            &manifest,
            test_descriptor(),
        );
        slot.mode = SequencerChainMode::Layer;
        slot.quantize = SequencerPitchQuantize::Raw;
        slot.reset_mode = SequencerResetMode::Bar;
        slot.set_output_route(
            2,
            SequencerOutputTarget::Note {
                mode: NoteCombineMode::ChordTone,
            },
        );
        slot.params.defaults[0] = 8.0;
        slot.params.plocks.set(4, 0, Some(16.0));

        let mut snap = PatternSnapshot::new_default(2, &[]);
        snap.sequencer_slots[0].push(slot.clone());
        let project_pattern = ProjectPattern::from_snapshot(
            &snap,
            vec![None; 2],
            vec![String::new(); 2],
            Vec::new(),
        );
        let json = serde_json::to_string(&project_pattern).expect("pattern serializes");
        let parsed: ProjectPattern = serde_json::from_str(&json).expect("pattern deserializes");
        assert_eq!(parsed.sequencer_slots.len(), 2);
        assert_eq!(parsed.sequencer_slots[0].len(), 1);
        assert!(parsed.sequencer_slots[1].is_empty());
        assert_eq!(parsed.sequencer_slots[0][0].mode, SequencerChainMode::Layer);
        assert_eq!(parsed.sequencer_slots[0][0].quantize, SequencerPitchQuantize::Raw);
        assert_eq!(parsed.sequencer_slots[0][0].reset_mode, SequencerResetMode::Bar);
        assert_eq!(
            parsed.sequencer_slots[0][0].output_routes[1].target,
            SequencerOutputTarget::Note {
                mode: NoteCombineMode::ChordTone
            }
        );

        // Sound preset carries sequencers and omits them when empty.
        let sound = ProjectSoundPreset {
            version: crate::project::project_file_version(),
            metadata: ProjectSoundMetadata {
                name: "Autechre Strip".into(),
                tags: vec![],
                author: String::new(),
            },
            track: ProjectTrack {
                id: TrackId(1),
                name: None,
                name_user_authored: false,
                color: None,
                collapsed: false,
                kind: ProjectTrackKind::Empty,
            },
            rack: ProjectRackTrackPattern {
                routing: Default::default(),
                slots: vec![],
                macros: crate::project::default_project_rack_macros(),
            },
            voice: None,
            sequencers: vec![ProjectSequencerSlot::from(&slot)],
        };
        let sound_json = serde_json::to_string(&sound).expect("sound serializes");
        assert!(sound_json.contains("\"sequencers\""));
        let decoded_sound: ProjectSoundPreset =
            serde_json::from_str(&sound_json).expect("sound deserializes");
        assert_eq!(decoded_sound.sequencers.len(), 1);
        assert_eq!(
            decoded_sound.sequencers[0].kind,
            SequencerDeviceKind::DGen {
                name: "Sequencers/Ratchet".into()
            }
        );
    }

    #[test]
    fn rack_macro_sequencer_param_target_round_trips_and_remaps() {
        let target = RackMacroTarget::SequencerParam {
            seq_slot: 1,
            param: "rate".into(),
            param_index: 0,
        };
        let persisted = ProjectRackMacroTarget::from(target.clone());
        assert_eq!(RackMacroTarget::from(persisted), target);

        let mut macros = vec![RackMacro {
            id: RackMacroId::ALL[0],
            name: "Macro 1".into(),
            value: 0.5,
            mappings: vec![
                RackMacroMapping {
                    target: RackMacroTarget::SequencerParam {
                        seq_slot: 0,
                        param: "a".into(),
                        param_index: 0,
                    },
                    range_min: 0.0,
                    range_max: 1.0,
                    curve: RackMacroCurve::Linear,
                },
                RackMacroMapping {
                    target: RackMacroTarget::SequencerParam {
                        seq_slot: 2,
                        param: "b".into(),
                        param_index: 1,
                    },
                    range_min: 0.0,
                    range_max: 1.0,
                    curve: RackMacroCurve::Linear,
                },
            ],
            plocks: vec![None; MAX_STEPS],
        }];

        remap_rack_macros_after_sequencer_remove(&mut macros, 0);
        assert_eq!(macros[0].mappings.len(), 1);
        assert_eq!(
            macros[0].mappings[0].target,
            RackMacroTarget::SequencerParam {
                seq_slot: 1,
                param: "b".into(),
                param_index: 1,
            }
        );

        remap_rack_macros_after_sequencer_move(&mut macros, 1, 0);
        assert_eq!(
            macros[0].mappings[0].target,
            RackMacroTarget::SequencerParam {
                seq_slot: 0,
                param: "b".into(),
                param_index: 1,
            }
        );
    }
}
