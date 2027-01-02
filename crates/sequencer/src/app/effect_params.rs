use std::sync::atomic::Ordering;

use crate::effects::reverb;
use crate::effects::{
    EffectDescriptor, EffectSlotState, ParamKind, SyncDivision, BUILTIN_SLOT_COUNT,
};

use super::command::{apply_command, AppCommand};
use super::fx_chain::push_fx_param;
use super::{App, EffectPaneEntry, EffectTab, InputMode};

const SCENE_MACRO_DIFF_EPSILON: f32 = 1.0e-5;

fn scene_macro_launch_quantize(
    quantize: crate::macro_engine::StealQuantize,
) -> crate::quantized_launch::LaunchQuantize {
    match quantize {
        crate::macro_engine::StealQuantize::Off => crate::quantized_launch::LaunchQuantize::Off,
        crate::macro_engine::StealQuantize::Sixteenth => {
            crate::quantized_launch::LaunchQuantize::Sixteenth
        }
        crate::macro_engine::StealQuantize::Bar => crate::quantized_launch::LaunchQuantize::Bar,
    }
}

fn scene_macro_launch_target(
    config: &crate::macro_engine::SceneMacroConfig,
) -> crate::quantized_launch::PatternLaunchTarget {
    scene_macro_launch_target_for_scene(config, config.target_scene)
}

fn scene_macro_launch_target_for_scene(
    config: &crate::macro_engine::SceneMacroConfig,
    scene: usize,
) -> crate::quantized_launch::PatternLaunchTarget {
    match &config.track_mask {
        None => crate::quantized_launch::PatternLaunchTarget::Scene { scene },
        Some(mask) => crate::quantized_launch::PatternLaunchTarget::SceneTracks {
            scene,
            tracks: mask
                .iter()
                .enumerate()
                .filter_map(|(track, enabled)| enabled.then_some(track))
                .collect(),
        },
    }
}

fn scene_macro_curve(param: &crate::effects::ParamDescriptor) -> crate::macro_engine::MacroCurve {
    match param.scaling {
        crate::effects::ParamScaling::Linear => crate::macro_engine::MacroCurve::Linear,
        crate::effects::ParamScaling::Exponential => crate::macro_engine::MacroCurve::LogDomain,
    }
}

fn scene_values_differ(param: &crate::effects::ParamDescriptor, base: f32, target: f32) -> bool {
    (param.normalize(base) - param.normalize(target)).abs() > SCENE_MACRO_DIFF_EPSILON
}

fn append_scene_instrument_mappings(
    app: &App,
    track: usize,
    target: &crate::sequencer::TrackPatternData,
    mappings: &mut Vec<crate::macro_engine::MacroMapping>,
) {
    let (Some(descriptor), Some(live_slot)) = (
        app.graph.instrument_descriptors.get(track),
        app.state.pattern.instrument_slots.get(track),
    ) else {
        return;
    };
    if live_slot.node_id.load(Ordering::Relaxed) != target.instrument_slot.node_id {
        return;
    }
    for (param_idx, param) in descriptor.params.iter().enumerate() {
        let Some(&target_value) = target.instrument_slot.defaults.get(param_idx) else {
            continue;
        };
        let base = live_slot.defaults.get(param_idx);
        if !scene_values_differ(param, base, target_value) {
            continue;
        }
        let target = crate::process::ParamTarget::InstrumentParam {
            param: param.name.clone(),
            param_id: live_slot.param_node_id(param_idx),
        };
        if let Ok(mapping) = crate::macro_engine::MacroMapping::new_resolved(
            track,
            target,
            Some(param_idx),
            base,
            target_value,
            scene_macro_curve(param),
        ) {
            mappings.push(mapping);
        }
    }
}

fn append_scene_effect_mappings(
    app: &App,
    track: usize,
    target: &crate::sequencer::TrackPatternData,
    mappings: &mut Vec<crate::macro_engine::MacroMapping>,
) {
    for (slot_idx, descriptor) in app
        .graph
        .effect_descriptors
        .get(track)
        .into_iter()
        .flatten()
        .enumerate()
    {
        let (Some(live_slot), Some(target_slot)) = (
            app.state
                .pattern
                .effect_chains
                .get(track)
                .and_then(|chain| chain.get(slot_idx)),
            target.effect_slots.get(slot_idx),
        ) else {
            continue;
        };
        if live_slot.node_id.load(Ordering::Relaxed) != target_slot.node_id {
            continue;
        }
        for (param_idx, param) in descriptor.params.iter().enumerate() {
            let Some(&target_value) = target_slot.defaults.get(param_idx) else {
                continue;
            };
            let base = live_slot.defaults.get(param_idx);
            if !scene_values_differ(param, base, target_value) {
                continue;
            }
            let target = crate::process::ParamTarget::EffectParam {
                slot: slot_idx,
                effect: descriptor.name.clone(),
                param: param.name.clone(),
                param_id: live_slot.param_node_id(param_idx),
            };
            if let Ok(mapping) = crate::macro_engine::MacroMapping::new_resolved(
                track,
                target,
                Some(param_idx),
                base,
                target_value,
                scene_macro_curve(param),
            ) {
                mappings.push(mapping);
            }
        }
    }
}

fn append_scene_rack_macro_mappings(
    app: &App,
    track: usize,
    target: &crate::sequencer::TrackPatternData,
    mappings: &mut Vec<crate::macro_engine::MacroMapping>,
) {
    let live_racks = app.state.pattern.rack_tracks.lock().unwrap();
    let (Some(Some(live_rack)), Some(target_rack)) =
        (live_racks.get(track), target.rack_track.as_ref())
    else {
        return;
    };
    for live_macro in &live_rack.macros {
        let Some(target_macro) = target_rack
            .macros
            .iter()
            .find(|target_macro| target_macro.id == live_macro.id)
        else {
            continue;
        };
        if (live_macro.value - target_macro.value).abs() <= SCENE_MACRO_DIFF_EPSILON {
            continue;
        }
        let target = crate::process::ParamTarget::RackMacroParam {
            macro_id: live_macro.id.index() as u8,
        };
        if let Ok(mapping) = crate::macro_engine::MacroMapping::new(
            track,
            target,
            live_macro.value,
            target_macro.value,
            crate::macro_engine::MacroCurve::Linear,
        ) {
            mappings.push(mapping);
        }
    }
}

fn append_scene_bus_effect_mappings(
    app: &App,
    bus_idx: usize,
    target: &crate::sequencer::BusPatternSnapshot,
    mappings: &mut Vec<crate::macro_engine::MacroMapping>,
) {
    let Some(bus) = app.buses.get(bus_idx) else {
        return;
    };
    for (slot_idx, descriptor) in bus.effect_descriptors.iter().enumerate() {
        let (Some(live_slot), Some(target_defaults)) = (
            bus.effect_slots.get(slot_idx),
            target.effect_defaults.get(slot_idx),
        ) else {
            continue;
        };
        for (param_idx, param) in descriptor.params.iter().enumerate() {
            let (Some(&base), Some(&target_value)) = (
                live_slot.defaults.get(param_idx),
                target_defaults.get(param_idx),
            ) else {
                continue;
            };
            if !scene_values_differ(param, base, target_value) {
                continue;
            }
            let Some(raw_idx) = live_slot.node_param_idx(param_idx) else {
                continue;
            };
            let target = crate::process::ParamTarget::EffectParam {
                slot: slot_idx,
                effect: descriptor.name.clone(),
                param: param.name.clone(),
                param_id: crate::neural::ParamNodeId::from_slot_param(
                    live_slot.node_id,
                    live_slot.modulator_node_id,
                    raw_idx,
                ),
            };
            if let Ok(mapping) = crate::macro_engine::MacroMapping::new_resolved(
                bus.id,
                target,
                Some(param_idx),
                base,
                target_value,
                scene_macro_curve(param),
            ) {
                mappings.push(mapping);
            }
        }
    }
}

impl App {
    pub(super) fn effect_pane_entries(&self) -> Vec<EffectPaneEntry> {
        let mut entries = Vec::new();
        if self.is_current_custom_track() {
            entries.push(EffectPaneEntry::Tab(EffectTab::Synth));
            entries.push(EffectPaneEntry::Tab(EffectTab::Mod));
            entries.push(EffectPaneEntry::Tab(EffectTab::Sources));
        }
        for slot_idx in self.visible_effect_indices() {
            entries.push(EffectPaneEntry::Tab(EffectTab::Slot(slot_idx)));
        }
        entries.push(EffectPaneEntry::Tab(EffectTab::Reverb));
        if self.can_add_custom_effect() {
            entries.push(EffectPaneEntry::PlusButton);
        }
        entries
    }

    pub(super) fn sync_effect_tab_cursor(&mut self) {
        let entries = self.effect_pane_entries();
        if let Some(idx) = entries.iter().position(
            |entry| matches!(entry, EffectPaneEntry::Tab(tab) if *tab == self.ui.effect_tab),
        ) {
            self.ui.effect_tab_cursor = idx;
        } else {
            self.ui.effect_tab_cursor = self
                .ui
                .effect_tab_cursor
                .min(entries.len().saturating_sub(1));
            if let Some(EffectPaneEntry::Tab(tab)) = entries.get(self.ui.effect_tab_cursor) {
                self.ui.effect_tab = *tab;
            }
        }
    }

    pub(super) fn select_effect_tab(&mut self, tab: EffectTab) {
        self.ui.effect_tab = tab;
        if tab == EffectTab::Synth {
            self.ui.instrument_param_cursor = 0;
            self.ui.synth_scroll_offset = 0;
        } else if tab == EffectTab::Mod {
            self.ui.mod_param_cursor = 0;
            self.ui.mod_scroll_offset = 0;
        } else if tab == EffectTab::Sources {
            self.ui.source_param_cursor = 0;
            self.ui.source_scroll_offset = 0;
        } else if tab == EffectTab::Reverb {
            self.ui.reverb_param_cursor = 0;
        } else {
            self.ui.effect_param_cursor = 0;
            self.ui.effect_scroll_offset = 0;
        }
        self.sync_effect_tab_cursor();
    }

    pub(super) fn effect_row_count(&self) -> usize {
        self.current_slot_descriptor()
            .map(|desc| desc.params.len())
            .unwrap_or(0)
    }




    fn activate_effect_pane_cursor_entry(&mut self) {
        let entries = self.effect_pane_entries();
        let Some(entry) = entries.get(self.ui.effect_tab_cursor).copied() else {
            return;
        };
        match entry {
            EffectPaneEntry::Tab(tab) => self.select_effect_tab(tab),
            EffectPaneEntry::PlusButton => {
                self.editor.picker_items = crate::lisp_host::list_saved_effects();
                self.editor.picker_cursor = 0;
                self.editor.picker_filter.clear();
                self.ui.input_mode = InputMode::EffectPicker;
            }
        }
    }

    fn preview_effect_pane_cursor_entry(&mut self) {
        let entries = self.effect_pane_entries();
        let Some(entry) = entries.get(self.ui.effect_tab_cursor).copied() else {
            return;
        };
        if let EffectPaneEntry::Tab(tab) = entry {
            self.select_effect_tab(tab);
        }
    }

    pub(super) fn current_slot_descriptor(&self) -> Option<&EffectDescriptor> {
        if self.tracks.is_empty() {
            return None;
        }
        let slot_idx = self.selected_effect_slot()?;
        self.graph
            .effect_descriptors
            .get(self.ui.cursor_track)
            .and_then(|descs| descs.get(slot_idx))
    }

    pub(super) fn current_slot(&self) -> Option<&EffectSlotState> {
        if self.tracks.is_empty() {
            return None;
        }
        let slot_idx = self.selected_effect_slot()?;
        self.state
            .pattern
            .effect_chains
            .get(self.ui.cursor_track)
            .and_then(|chain| chain.get(slot_idx))
    }

    pub(super) fn visible_effect_indices(&self) -> Vec<usize> {
        if self.tracks.is_empty() {
            return Vec::new();
        }
        let track = self.ui.cursor_track;
        let descs = &self.graph.effect_descriptors[track];
        let mut visible = Vec::new();
        for i in 0..descs.len() {
            if i < BUILTIN_SLOT_COUNT || !descs[i].name.is_empty() {
                visible.push(i);
            }
        }
        visible
    }

    pub(super) fn can_add_custom_effect(&self) -> bool {
        self.next_free_custom_slot().is_some()
    }




    pub(super) fn set_reverb_param(&mut self, cursor: usize, value: f32) {
        apply_command(
            self,
            AppCommand::SetReverbParam {
                param_idx: cursor,
                value,
            },
        );
    }

    pub(super) fn set_reverb_param_unrecorded(&mut self, cursor: usize, value: f32) {
        let clamped = value.clamp(0.0, 1.0);
        let param_idx = match cursor {
            0 => {
                self.ui.reverb_size = clamped;
                reverb::REVERB_PARAM_SIZE
            }
            1 => {
                self.ui.reverb_brightness = clamped;
                reverb::REVERB_PARAM_BRIGHT
            }
            2 => {
                self.ui.reverb_replace = clamped;
                reverb::REVERB_PARAM_REPLACE
            }
            _ => return,
        };
        unsafe {
            crate::audiograph::params_push_wrapper(
                self.graph.lg.0,
                crate::audiograph::ParamMsg {
                    idx: param_idx,
                    logical_id: self.graph.reverb_node_id as u64,
                    fvalue: clamped,
                },
            );
        }
    }

    fn adjust_reverb_param(&mut self, delta: f32) {
        let current = match self.ui.reverb_param_cursor {
            0 => self.ui.reverb_size,
            1 => self.ui.reverb_brightness,
            2 => self.ui.reverb_replace,
            _ => return,
        };
        self.set_reverb_param(self.ui.reverb_param_cursor, current + delta);
    }

    fn adjust_slot_param(&mut self, direction: f32) {
        let track = self.ui.cursor_track;
        let Some(slot_idx) = self.selected_effect_slot() else {
            return;
        };
        let param_idx = self.ui.effect_param_cursor;

        let desc = match self
            .graph
            .effect_descriptors
            .get(track)
            .and_then(|d| d.get(slot_idx))
        {
            Some(d) => d,
            None => return,
        };
        if param_idx >= desc.params.len() {
            return;
        }
        let param_desc = &desc.params[param_idx];
        let is_host_sidechain = matches!(
            param_desc.host_control,
            Some(crate::effects::HostControl::FxSidechain { .. })
        );

        let chain = &self.state.pattern.effect_chains[track];
        if slot_idx >= chain.len() {
            return;
        }
        let slot = &chain[slot_idx];

        if is_host_sidechain {
            let old = slot.defaults.get(param_idx);
            let inc = param_desc.increment(old);
            let new_val = param_desc.clamp(old + direction * inc);
            apply_command(
                self,
                AppCommand::SetEffectParam {
                    track,
                    slot_idx,
                    param_idx,
                    value: new_val,
                },
            );
        } else if self.has_selection() {
            let new_vals: Vec<(usize, f32)> = self
                .selected_steps()
                .into_iter()
                .map(|step| {
                    let current = slot
                        .plocks
                        .get(step, param_idx)
                        .unwrap_or_else(|| slot.defaults.get(param_idx));
                    let inc = param_desc.increment(current);
                    (step, param_desc.clamp(current + direction * inc))
                })
                .collect();
            for (step, value) in new_vals {
                apply_command(
                    self,
                    AppCommand::SetEffectPlock {
                        track,
                        step,
                        slot_idx,
                        param_idx,
                        value,
                    },
                );
            }
        } else {
            let slot = &self.state.pattern.effect_chains[track][slot_idx];
            let desc = &self.graph.effect_descriptors[track][slot_idx];
            let old = slot.defaults.get(param_idx);
            let inc = desc.params[param_idx].increment(old);
            let new_val = desc.params[param_idx].clamp(old + direction * inc);
            apply_command(
                self,
                AppCommand::SetEffectParam {
                    track,
                    slot_idx,
                    param_idx,
                    value: new_val,
                },
            );
        }
    }

    pub(super) fn send_slot_param(
        &self,
        track: usize,
        slot_idx: usize,
        param_idx: usize,
        value: f32,
    ) {
        if self.graph.lg.0.is_null() {
            return;
        }
        let chain = &self.state.pattern.effect_chains[track];
        if slot_idx >= chain.len() {
            return;
        }
        let slot = &chain[slot_idx];
        let Some(desc) = self
            .graph
            .effect_descriptors
            .get(track)
            .and_then(|d| d.get(slot_idx))
        else {
            return;
        };
        if desc
            .params
            .get(param_idx)
            .and_then(|p| p.host_control.as_ref())
            .is_some()
        {
            return;
        }
        push_fx_param(
            self.graph.lg.0,
            slot.node_id.load(Ordering::Relaxed),
            slot.modulator_node_id.load(Ordering::Relaxed),
            slot.resolve_node_idx(param_idx) as u32,
            1,
            value,
        );
    }

    pub fn effective_slot_param_value(
        &self,
        track: usize,
        slot_idx: usize,
        param_idx: usize,
    ) -> Option<f32> {
        let key = effect_param_macro_key(&self.state, track, slot_idx, param_idx)?;
        let base = self.state.pattern.effect_chains[track][slot_idx]
            .defaults
            .get(param_idx);
        Some(self.macro_engine.effective_value(&key, base))
    }

    /// Sends the current base value unless an engaged macro owns this param.
    /// Silent while the mirror holds a bound-but-not-audible clip (takes
    /// spec 16.7): tuning a past/future clip is display + edit only.
    pub(super) fn send_effective_slot_param(
        &self,
        track: usize,
        slot_idx: usize,
        param_idx: usize,
    ) {
        // A base edit under an engaged override is legal (release pops back
        // to the new base): keep the leak shadow tracking the fresh base.
        #[cfg(debug_assertions)]
        self.refresh_macro_base_shadow_for_slot(track, slot_idx, param_idx);
        if self.sound_binding_is_silent(track) {
            return;
        }
        let Some(value) = self.effective_slot_param_value(track, slot_idx, param_idx) else {
            return;
        };
        self.send_slot_param(track, slot_idx, param_idx, value);
    }

    pub fn effective_bus_slot_param_value(
        &self,
        bus_idx: usize,
        slot_idx: usize,
        param_idx: usize,
    ) -> Option<f32> {
        let bus = self.buses.get(bus_idx)?;
        let slot = bus.effect_slots.get(slot_idx)?;
        let base = *slot.defaults.get(param_idx)?;
        let key = bus_effect_param_macro_key(bus.id, slot_idx, slot, param_idx)?;
        Some(self.macro_engine.effective_value(&key, base))
    }

    pub(super) fn send_effective_bus_slot_param(
        &self,
        bus_idx: usize,
        slot_idx: usize,
        param_idx: usize,
    ) {
        let Some(value) = self.effective_bus_slot_param_value(bus_idx, slot_idx, param_idx) else {
            return;
        };
        let Some(bus) = self.buses.get(bus_idx) else {
            return;
        };
        let Some(slot) = bus.effect_slots.get(slot_idx) else {
            return;
        };
        let Some(param) = bus
            .effect_descriptors
            .get(slot_idx)
            .and_then(|descriptor| descriptor.params.get(param_idx))
        else {
            return;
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

    /// Syncs every scene-slot-backed macro's live value from the current
    /// scene's `SceneSlotStore` (defaulting to `0.0` when unset in this scene).
    /// Returns every target whose effective macro override changed.
    pub fn sync_scene_backed_macros(&mut self) -> Vec<crate::macro_engine::ScopedParamTarget> {
        let slots = self.state.current_scene_slots();
        let updates: Vec<(crate::macro_engine::MacroId, f32)> = self
            .macro_engine
            .macros()
            .iter()
            .filter_map(|definition| {
                let slot_name = definition.scene_slot.as_deref()?;
                let target_value = match slots.get(slot_name) {
                    Some(crate::process::ProcessLiteral::Number(n)) if n.is_finite() => {
                        (*n as f32).clamp(0.0, 1.0)
                    }
                    _ => 0.0,
                };
                if (definition.value - target_value).abs() > 1e-6
                    || !self.macro_engine.is_engaged(definition.id)
                {
                    Some((definition.id, target_value))
                } else {
                    None
                }
            })
            .collect();
        let mut touched = Vec::new();
        for (id, value) in updates {
            touched.extend(self.macro_engine.set_value(id, value));
        }
        touched
    }

    /// Syncs every scene-slot-backed macro from the current scene and sends
    /// any affected targets to DSP immediately.
    pub fn sync_scene_backed_macros_and_send(&mut self) {
        let touched = self.sync_scene_backed_macros();
        if !touched.is_empty() {
            self.send_macro_targets(touched);
        }
    }

    /// Applies a live macro position and re-sends every affected target.
    /// Phase 2 commands call this entry point rather than mutating the engine
    /// directly so both engagement and release reach the DSP immediately.
    /// When the macro is bound to a `scene_slot`, the value is also stored in
    /// the current scene's `SceneSlotStore` with coalesced undo history.
    pub fn set_macro_value(&mut self, id: crate::macro_engine::MacroId, value: f32) {
        if !value.is_finite() {
            return;
        }
        let clamped = value.clamp(0.0, 1.0);
        let scene_config = self.macro_engine.scene_config(id).cloned();
        let scene_slot = self
            .macro_engine
            .macro_definition(id)
            .and_then(|definition| definition.scene_slot.clone());
        let touched = if let Some(config) = scene_config {
            if clamped > 0.0 && !self.macro_engine.is_engaged(id) {
                self.engage_scene_macro(id, &config, clamped)
            } else if self.macro_engine.is_engaged(id) {
                self.macro_engine.set_value(id, clamped)
            } else {
                Vec::new()
            }
        } else {
            self.macro_engine.set_value(id, clamped)
        };
        self.send_macro_targets(touched);
        if let Some(slot_name) = scene_slot {
            let literal = crate::process::ProcessLiteral::Number(clamped as f64);
            if let Ok((scene_id, previous, _epoch)) = self
                .state
                .write_current_scene_slot_identified(slot_name.clone(), literal.clone())
            {
                let _ = self.record_applied_scene_slot_write(scene_id, slot_name, previous, literal);
            }
        }
    }

    pub fn release_macro(&mut self, id: crate::macro_engine::MacroId) {
        let defer_release =
            self.macro_engine.scene_config(id).is_some() && self.release_scene_macro_patterns(id);
        let touched = if defer_release {
            self.macro_engine.set_value(id, 0.0)
        } else {
            self.macro_engine.release(id)
        };
        self.send_macro_targets(touched);
    }

    /// Begins the transport's ephemeral Shift gesture. This deliberately
    /// morphs parameter snapshots only: pattern switching is discrete and
    /// therefore has no meaningful value between 0 and 1. The live gesture
    /// takes the push over from arrangement replay and is recorded by an
    /// active capture take.
    pub fn begin_scene_push(&mut self, target_scene: usize, value: f32) {
        if target_scene >= self.state.scene_count() {
            return;
        }
        self.scene_push_owner = super::scene_push_lane::ScenePushOwner::Live;
        self.apply_scene_push_begin(target_scene, value);
        self.observe_scene_push(super::song_capture::ScenePushStep::Begin { target_scene, value });
    }

    pub fn set_scene_push_value(&mut self, value: f32) {
        if !self.scene_push_owner.is_live() {
            return;
        }
        self.apply_scene_push_value(value);
        if value.is_finite() {
            self.observe_scene_push(super::song_capture::ScenePushStep::Value(value));
        }
    }

    pub fn end_scene_push(&mut self) {
        if !self.scene_push_owner.is_live() {
            return;
        }
        self.scene_push_owner = super::scene_push_lane::ScenePushOwner::Idle;
        self.apply_scene_push_end();
        self.observe_scene_push(super::song_capture::ScenePushStep::End);
    }

    /// The push itself, shared by the live gesture and arrangement replay.
    pub(super) fn apply_scene_push_begin(&mut self, target_scene: usize, value: f32) {
        let Some(mappings) = self.scene_push_mappings(target_scene) else {
            return;
        };
        let touched = self.macro_engine.begin_scene_push(mappings, value);
        self.send_macro_targets(touched);
    }

    /// What a push toward `target_scene` morphs: every param it holds
    /// differently from the playing scene (`None`: no such scene). Shared by
    /// the push itself and the scheduler's push schedule.
    pub(super) fn scene_push_mappings(
        &self,
        target_scene: usize,
    ) -> Option<Vec<crate::macro_engine::MacroMapping>> {
        if target_scene >= self.state.scene_count() {
            return None;
        }
        Some(self.scene_macro_mappings(&crate::macro_engine::SceneMacroConfig {
            target_scene,
            morph_params: true,
            steal_patterns: false,
            quantize: crate::macro_engine::StealQuantize::Off,
            track_mask: None,
        }))
    }

    pub(super) fn apply_scene_push_value(&mut self, value: f32) {
        let touched = self.macro_engine.set_scene_push_value(value);
        self.send_macro_targets(touched);
    }

    pub(super) fn apply_scene_push_end(&mut self) {
        let touched = self.macro_engine.end_scene_push();
        self.send_macro_targets(touched);
    }

    fn engage_scene_macro(
        &mut self,
        id: crate::macro_engine::MacroId,
        config: &crate::macro_engine::SceneMacroConfig,
        value: f32,
    ) -> Vec<crate::macro_engine::ScopedParamTarget> {
        if config.target_scene >= self.state.scene_count() {
            return Vec::new();
        }
        let mappings = self.scene_macro_mappings(config);
        let touched = self
            .macro_engine
            .engage_scene(id, mappings, value)
            .unwrap_or_default();
        let mut runtime = super::SceneMacroRuntime {
            origin_scene: self.state.current_scene_index(),
            target_token: None,
            return_token: None,
            target_applied: config.target_scene == self.state.current_scene_index(),
        };
        // Spec 7.3: no scene-macro pattern steals while song playback is the
        // launch authority (the macro's param morphs still apply).
        if config.steal_patterns
            && config.target_scene != runtime.origin_scene
            && self.manual_launch_rejection().is_none()
        {
            let target = scene_macro_launch_target(config);
            let quantize = scene_macro_launch_quantize(config.quantize);
            runtime.target_token = self
                .state
                .schedule_quantized_pattern_launch(
                    target,
                    quantize,
                    crate::quantized_launch::QuantizedLaunchOwner::SceneMacro(id),
                )
                .ok();
        }
        self.scene_macro_runtime.insert(id, runtime);
        touched
    }

    fn release_scene_macro_patterns(&mut self, id: crate::macro_engine::MacroId) -> bool {
        let owner = crate::quantized_launch::QuantizedLaunchOwner::SceneMacro(id);
        let _ = self.state.quantized_launches().cancel_owner(owner);
        let Some(mut runtime) = self.scene_macro_runtime.remove(&id) else {
            return false;
        };
        if !runtime.target_applied || runtime.origin_scene == self.state.current_scene_index() {
            return false;
        }
        let Some(config) = self.macro_engine.scene_config(id).cloned() else {
            return false;
        };
        runtime.return_token = self
            .state
            .schedule_quantized_pattern_launch(
                scene_macro_launch_target_for_scene(&config, runtime.origin_scene),
                scene_macro_launch_quantize(config.quantize),
                owner,
            )
            .ok();
        let scheduled = runtime.return_token.is_some();
        self.scene_macro_runtime.insert(id, runtime);
        scheduled
    }

    pub(super) fn cancel_scene_macro(&mut self, id: crate::macro_engine::MacroId) {
        let _ = self.state.quantized_launches().cancel_owner(
            crate::quantized_launch::QuantizedLaunchOwner::SceneMacro(id),
        );
        self.scene_macro_runtime.remove(&id);
    }

    fn scene_macro_mappings(
        &self,
        config: &crate::macro_engine::SceneMacroConfig,
    ) -> Vec<crate::macro_engine::MacroMapping> {
        if !config.morph_params {
            return Vec::new();
        }
        let mut mappings = Vec::new();
        for track in 0..self.tracks.len() {
            if !config.covers_track(track) {
                continue;
            }
            self.state
                .with_scene_track_pattern(config.target_scene, track, |target| {
                    append_scene_instrument_mappings(self, track, target, &mut mappings);
                    append_scene_effect_mappings(self, track, target, &mut mappings);
                    append_scene_rack_macro_mappings(self, track, target, &mut mappings);
                });
        }
        let current_bus_snapshot = self.capture_bus_pattern_snapshot();
        let target_buses = self
            .state
            .bus_pattern_snapshot_or_default(config.target_scene, &current_bus_snapshot);
        for (bus_idx, bus) in self.buses.iter().enumerate() {
            if let Some(target) = target_buses.iter().find(|target| target.id == bus.id) {
                append_scene_bus_effect_mappings(self, bus_idx, target, &mut mappings);
            }
        }
        mappings
    }

    pub fn scene_macro_diff_count(&self, config: &crate::macro_engine::SceneMacroConfig) -> usize {
        self.scene_macro_mappings(config).len()
    }

    /// The base value the capture seams are allowed to persist for a macro
    /// key: the live slot's default. `None` for keys whose base lives outside
    /// the per-track slot surface (bus/rack/MIDI-FX targets — buses never
    /// reach a Patch/Mix save-back).
    #[cfg(debug_assertions)]
    fn macro_param_base_value(&self, key: &crate::macro_engine::MacroParamKey) -> Option<f32> {
        use crate::macro_engine::MacroParamKey as Key;
        match key {
            Key::Effect { track, slot, param } => self
                .state
                .pattern
                .effect_chains
                .get(*track)?
                .get(*slot)
                .map(|slot| slot.defaults.get(*param)),
            Key::Instrument { track, param } => self
                .state
                .pattern
                .instrument_slots
                .get(*track)
                .map(|slot| slot.defaults.get(*param)),
            Key::Node { track, param_id } => {
                let instrument = self.state.pattern.instrument_slots.get(*track);
                let chain = self.state.pattern.effect_chains.get(*track)?;
                for slot in instrument.into_iter().chain(chain.iter()) {
                    let num_params = slot.num_params.load(Ordering::Relaxed) as usize;
                    for param_idx in 0..num_params {
                        if slot.param_node_id(param_idx) == Some(*param_id) {
                            return Some(slot.defaults.get(param_idx));
                        }
                    }
                }
                None
            }
            _ => None,
        }
    }

    /// Effective-send-path shadow refresh for one slot param: base edits are
    /// the only legal writers of `defaults` and they always re-send through
    /// the effective layer, so this keeps the shadow current without letting
    /// a send-less capture path masquerade as a base edit.
    #[cfg(debug_assertions)]
    pub(crate) fn refresh_macro_base_shadow_for_slot(
        &self,
        track: usize,
        slot_idx: usize,
        param_idx: usize,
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
        let raw_idx = slot.resolve_node_idx(param_idx) as u32;
        let param_id = crate::neural::ParamNodeId::from_slot_param(
            slot.node_id.load(Ordering::Relaxed),
            slot.modulator_node_id.load(Ordering::Relaxed),
            raw_idx,
        );
        let key =
            crate::macro_engine::MacroParamKey::for_effect(track, slot_idx, param_idx, param_id);
        if self.macro_engine.override_value(&key).is_some() {
            self.macro_base_shadow
                .lock()
                .unwrap()
                .insert(key, slot.defaults.get(param_idx));
        }
    }

    /// Instrument twin of `refresh_macro_base_shadow_for_slot`.
    #[cfg(debug_assertions)]
    pub(crate) fn refresh_macro_base_shadow_for_instrument(&self, track: usize, param_idx: usize) {
        let Some(slot) = self.state.pattern.instrument_slots.get(track) else {
            return;
        };
        let raw_idx = slot.resolve_node_idx(param_idx) as u32;
        let param_id = crate::neural::ParamNodeId::from_slot_param(
            slot.node_id.load(Ordering::Relaxed),
            slot.modulator_node_id.load(Ordering::Relaxed),
            raw_idx,
        );
        let key = crate::macro_engine::MacroParamKey::for_instrument(track, param_idx, param_id);
        if self.macro_engine.override_value(&key).is_some() {
            self.macro_base_shadow
                .lock()
                .unwrap()
                .insert(key, slot.defaults.get(param_idx));
        }
    }

    /// Keep the override-leak shadow (takes spec §17.10) tracking the base
    /// beneath every engaged override. Newly engaged keys record the current
    /// default; released keys drop out.
    #[cfg(debug_assertions)]
    pub(crate) fn refresh_macro_base_shadow(&self) {
        let overrides = self.macro_engine.override_snapshot();
        let mut shadow = self.macro_base_shadow.lock().unwrap();
        shadow.retain(|key, _| overrides.contains_key(key));
        for key in overrides.keys() {
            if !shadow.contains_key(key) {
                if let Some(base) = self.macro_param_base_value(key) {
                    shadow.insert(key.clone(), base);
                }
            }
        }
    }

    /// Override-leak tripwire (takes spec §17.10 / macro spec §8.7), run at
    /// every save-back/capture seam: an engaged override's value must never
    /// have replaced the base the capture is about to persist — under the
    /// sounds model that write would corrupt every referent of a shared
    /// Patch/Mix silently. Fires only when the base now equals the override
    /// while the recorded base did not (a legal base edit refreshes the
    /// shadow through the effective-send path).
    #[cfg(debug_assertions)]
    pub(crate) fn debug_assert_no_macro_override_leak(&self) {
        let shadow = self.macro_base_shadow.lock().unwrap();
        for (key, override_value) in self.macro_engine.override_snapshot() {
            let Some(recorded_base) = shadow.get(&key) else {
                continue;
            };
            let Some(current_base) = self.macro_param_base_value(&key) else {
                continue;
            };
            debug_assert!(
                current_base.to_bits() != override_value.to_bits()
                    || recorded_base.to_bits() == override_value.to_bits(),
                "macro override leaked into the base value about to be captured \
                 (key {key:?}: base was {recorded_base}, now equals the engaged \
                 override {override_value}) — a save-back would persist it into \
                 a shared Patch/Mix (takes spec 17.10)"
            );
        }
    }

    #[cfg(not(debug_assertions))]
    #[inline]
    pub(crate) fn debug_assert_no_macro_override_leak(&self) {}

    pub(super) fn send_macro_targets(
        &mut self,
        touched: Vec<crate::macro_engine::ScopedParamTarget>,
    ) {
        #[cfg(debug_assertions)]
        self.refresh_macro_base_shadow();
        self.state
            .publish_macro_overrides(self.macro_engine.override_snapshot());
        let mut bus_touched = false;
        for (scope, target) in touched {
            match (scope, target) {
                (
                    crate::macro_engine::ParamScope::Track(track),
                    crate::process::ParamTarget::EffectParam {
                        slot,
                        effect,
                        param,
                        ..
                    },
                ) => {
                    let Some(param_idx) = self
                        .graph
                        .effect_descriptors
                        .get(track)
                        .and_then(|descriptors| descriptors.get(slot))
                        .filter(|descriptor| descriptor.name.eq_ignore_ascii_case(&effect))
                        .and_then(|descriptor| {
                            descriptor
                                .params
                                .iter()
                                .position(|descriptor| descriptor.has_tag_or_name(&param))
                        })
                    else {
                        continue;
                    };
                    self.send_effective_slot_param(track, slot, param_idx);
                }
                (
                    crate::macro_engine::ParamScope::Track(track),
                    crate::process::ParamTarget::InstrumentParam { param, .. },
                ) => {
                    let Some(param_idx) =
                        self.graph
                            .instrument_descriptors
                            .get(track)
                            .and_then(|descriptor| {
                                descriptor
                                    .params
                                    .iter()
                                    .position(|descriptor| descriptor.has_tag_or_name(&param))
                            })
                    else {
                        continue;
                    };
                    self.send_effective_instrument_param(track, param_idx);
                }
                (
                    crate::macro_engine::ParamScope::Bus(bus_id),
                    crate::process::ParamTarget::EffectParam {
                        slot,
                        effect,
                        param,
                        ..
                    },
                ) => {
                    bus_touched = true;
                    let Some(bus_idx) = self.buses.iter().position(|bus| bus.id == bus_id) else {
                        continue;
                    };
                    let Some(param_idx) = self
                        .buses
                        .get(bus_idx)
                        .and_then(|bus| bus.effect_descriptors.get(slot))
                        .filter(|descriptor| descriptor.name.eq_ignore_ascii_case(&effect))
                        .and_then(|descriptor| {
                            descriptor
                                .params
                                .iter()
                                .position(|descriptor| descriptor.has_tag_or_name(&param))
                        })
                    else {
                        continue;
                    };
                    self.send_effective_bus_slot_param(bus_idx, slot, param_idx);
                }
                (
                    crate::macro_engine::ParamScope::Track(track),
                    crate::process::ParamTarget::RackMacroParam { macro_id },
                ) => {
                    let Some(id) = crate::sequencer::RackMacroId::from_index(macro_id as usize)
                    else {
                        continue;
                    };
                    let base = self
                        .state
                        .pattern
                        .rack_tracks
                        .lock()
                        .unwrap()
                        .get(track)
                        .and_then(Option::as_ref)
                        .and_then(|rack| rack.macros.get(id.index()))
                        .map(|rack_macro| rack_macro.value);
                    let Some(base) = base else {
                        continue;
                    };
                    let key = crate::macro_engine::MacroParamKey::for_rack_macro(track, macro_id);
                    let value = self.macro_engine.effective_value(&key, base);
                    self.send_transient_rack_macro_value(track, id, value);
                }
                (
                    crate::macro_engine::ParamScope::Track(track),
                    crate::process::ParamTarget::BusSend { bus },
                ) => {
                    let destination = crate::sequencer::BusId(bus);
                    let base = self
                        .state
                        .pattern
                        .track_params
                        .get(track)
                        .and_then(|tp| {
                            tp.sends()
                                .into_iter()
                                .find(|send| send.destination == destination)
                                .map(|send| send.amount)
                        })
                        .unwrap_or(0.0);
                    let key = crate::macro_engine::MacroParamKey::for_bus_send(track, destination);
                    let value = self.macro_engine.effective_value(&key, base).clamp(0.0, 1.0);
                    let send_nodes = self
                        .graph
                        .track_node_ids
                        .get(track)
                        .and_then(|nodes| {
                            nodes
                                .bus_send_ids
                                .iter()
                                .find(|send| send.destination == destination)
                        })
                        .cloned();
                    if let Some(send_nodes) = send_nodes {
                        let lg = self.graph.lg.0;
                        unsafe {
                            crate::audiograph::params_push_wrapper(
                                lg,
                                crate::audiograph::ParamMsg {
                                    idx: 0,
                                    logical_id: send_nodes.left_id as u64,
                                    fvalue: value,
                                },
                            );
                            crate::audiograph::params_push_wrapper(
                                lg,
                                crate::audiograph::ParamMsg {
                                    idx: 0,
                                    logical_id: send_nodes.right_id as u64,
                                    fvalue: value,
                                },
                            );
                        }
                    } else {
                        self.graph_controller().apply_track_bus_sends(track);
                    }
                }
                (
                    crate::macro_engine::ParamScope::Track(track),
                    crate::process::ParamTarget::TrackVolume,
                ) if track < self.tracks.len() => self.push_track_volume(track),
                (
                    crate::macro_engine::ParamScope::Track(track),
                    crate::process::ParamTarget::TrackPan,
                ) if track < self.tracks.len() => self.push_track_pan(track),
                (
                    crate::macro_engine::ParamScope::Bus(bus),
                    crate::process::ParamTarget::TrackVolume,
                ) => self.push_bus_volume(bus),
                _ => {}
            }
        }
        if bus_touched {
            self.publish_bus_effect_runtime();
        }
    }

    /// `target` as the live device in `scope` has it now: with its stable node
    /// identity, its param index and its range.
    pub(super) fn resolve_macro_target(
        &self,
        scope: crate::macro_engine::ParamScope,
        target: crate::process::ParamTarget,
    ) -> Result<(crate::process::ParamTarget, usize, f32, f32), crate::macro_engine::MacroEngineError> {
        Ok(match (scope, target) {
            (
                crate::macro_engine::ParamScope::Bus(bus_id),
                crate::process::ParamTarget::EffectParam {
                    slot,
                    effect,
                    param,
                    ..
                },
            ) => {
                let Some(bus) = self.buses.iter().find(|bus| bus.id == bus_id) else {
                    return Err(crate::macro_engine::MacroEngineError::UnsupportedTarget);
                };
                let Some(descriptor) = bus
                    .effect_descriptors
                    .get(slot)
                    .filter(|descriptor| descriptor.name.eq_ignore_ascii_case(&effect))
                else {
                    return Err(crate::macro_engine::MacroEngineError::UnsupportedTarget);
                };
                let Some(param_idx) = descriptor
                    .params
                    .iter()
                    .position(|descriptor| descriptor.has_tag_or_name(&param))
                else {
                    return Err(crate::macro_engine::MacroEngineError::UnsupportedTarget);
                };
                let param_descriptor = &descriptor.params[param_idx];
                let Some(live_slot) = bus.effect_slots.get(slot) else {
                    return Err(crate::macro_engine::MacroEngineError::UnsupportedTarget);
                };
                let param_id = live_slot.node_param_idx(param_idx).and_then(|raw_idx| {
                    crate::neural::ParamNodeId::from_slot_param(
                        live_slot.node_id,
                        live_slot.modulator_node_id,
                        raw_idx,
                    )
                });
                let target = crate::process::ParamTarget::EffectParam {
                    slot,
                    effect: descriptor.name.clone(),
                    param: param_descriptor.name.clone(),
                    param_id,
                };
                (
                    target,
                    param_idx,
                    param_descriptor.min,
                    param_descriptor.max,
                )
            }
            (
                crate::macro_engine::ParamScope::Track(track),
                crate::process::ParamTarget::EffectParam {
                    slot,
                    effect,
                    param,
                    ..
                },
            ) => {
                let Some(descriptor) = self
                    .graph
                    .effect_descriptors
                    .get(track)
                    .and_then(|descriptors| descriptors.get(slot))
                    .filter(|descriptor| descriptor.name.eq_ignore_ascii_case(&effect))
                else {
                    return Err(crate::macro_engine::MacroEngineError::UnsupportedTarget);
                };
                let Some(param_idx) = descriptor
                    .params
                    .iter()
                    .position(|descriptor| descriptor.has_tag_or_name(&param))
                else {
                    return Err(crate::macro_engine::MacroEngineError::UnsupportedTarget);
                };
                let param_descriptor = &descriptor.params[param_idx];
                let Some(slot_state) = self
                    .state
                    .pattern
                    .effect_chains
                    .get(track)
                    .and_then(|chain| chain.get(slot))
                else {
                    return Err(crate::macro_engine::MacroEngineError::UnsupportedTarget);
                };
                let target = crate::process::ParamTarget::EffectParam {
                    slot,
                    effect: descriptor.name.clone(),
                    param: param_descriptor.name.clone(),
                    param_id: slot_state.param_node_id(param_idx),
                };
                (
                    target,
                    param_idx,
                    param_descriptor.min,
                    param_descriptor.max,
                )
            }
            (
                crate::macro_engine::ParamScope::Track(track),
                crate::process::ParamTarget::InstrumentParam { param, .. },
            ) => {
                let Some(descriptor) = self.graph.instrument_descriptors.get(track) else {
                    return Err(crate::macro_engine::MacroEngineError::UnsupportedTarget);
                };
                let Some(param_idx) = descriptor
                    .params
                    .iter()
                    .position(|descriptor| descriptor.has_tag_or_name(&param))
                else {
                    return Err(crate::macro_engine::MacroEngineError::UnsupportedTarget);
                };
                let param_descriptor = &descriptor.params[param_idx];
                let Some(slot_state) = self.state.pattern.instrument_slots.get(track) else {
                    return Err(crate::macro_engine::MacroEngineError::UnsupportedTarget);
                };
                let target = crate::process::ParamTarget::InstrumentParam {
                    param: param_descriptor.name.clone(),
                    param_id: slot_state.param_node_id(param_idx),
                };
                (
                    target,
                    param_idx,
                    param_descriptor.min,
                    param_descriptor.max,
                )
            }
            (
                crate::macro_engine::ParamScope::Track(track),
                crate::process::ParamTarget::BusSend { bus },
            ) => {
                let destination = crate::sequencer::BusId(bus);
                if track >= self.tracks.len()
                    || !self.buses.iter().any(|entry| entry.id == destination)
                {
                    return Err(crate::macro_engine::MacroEngineError::UnsupportedTarget);
                }
                (crate::process::ParamTarget::BusSend { bus }, 0, 0.0, 1.0)
            }
            _ => return Err(crate::macro_engine::MacroEngineError::UnsupportedTarget),
        })
    }

    /// Resolves a host target against the live descriptor and captures its
    /// absolute device range and stable node identity at mapping time.
    pub(super) fn map_macro_param(
        &mut self,
        id: crate::macro_engine::MacroId,
        scope: crate::macro_engine::ParamScope,
        target: crate::process::ParamTarget,
    ) -> Result<(), crate::macro_engine::MacroEngineError> {
        let (target, param_idx, min, max) = self.resolve_macro_target(scope, target)?;
        let resend_target = target.clone();
        let is_bus_send = matches!(resend_target, crate::process::ParamTarget::BusSend { .. });
        let mapping = crate::macro_engine::MacroMapping::new_resolved(
            scope,
            target,
            Some(param_idx),
            min,
            max,
            crate::macro_engine::MacroCurve::Linear,
        )?;
        self.macro_engine.add_mapping(id, mapping)?;
        if is_bus_send {
            if let crate::macro_engine::ParamScope::Track(track) = scope {
                self.graph_controller().apply_track_bus_sends(track);
            }
        }
        let engaged = self.macro_engine.is_engaged(id);
        if engaged {
            self.send_macro_targets(vec![(scope, resend_target)]);
        }
        Ok(())
    }

    fn toggle_slot_boolean(&mut self) {
        let param_idx = self.ui.effect_param_cursor;
        let track = self.ui.cursor_track;
        let Some(slot_idx) = self.selected_effect_slot() else {
            return;
        };
        let Some(slot) = self.current_slot() else {
            return;
        };

        if self.has_selection() {
            let new_vals: Vec<(usize, f32)> = self
                .selected_steps()
                .into_iter()
                .map(|step| {
                    let current = slot
                        .plocks
                        .get(step, param_idx)
                        .unwrap_or_else(|| slot.defaults.get(param_idx));
                    (step, if current > 0.5 { 0.0 } else { 1.0 })
                })
                .collect();
            for (step, value) in new_vals {
                apply_command(
                    self,
                    AppCommand::SetEffectPlock {
                        track,
                        step,
                        slot_idx,
                        param_idx,
                        value,
                    },
                );
            }
        } else {
            let current = slot.defaults.get(param_idx);
            let new_val = if current > 0.5 { 0.0 } else { 1.0 };
            apply_command(
                self,
                AppCommand::SetEffectParam {
                    track,
                    slot_idx,
                    param_idx,
                    value: new_val,
                },
            );
        }
    }

    fn update_delay_time_param_kind(&mut self) {
        const SYNCED_PARAM: usize = 1;
        const TIME_PARAM: usize = 2;

        let EffectTab::Slot(slot_idx) = self.ui.effect_tab else {
            return;
        };
        if self.ui.effect_param_cursor != SYNCED_PARAM {
            return;
        }

        let track = self.ui.cursor_track;
        let slot = match self
            .state
            .pattern
            .effect_chains
            .get(track)
            .and_then(|c| c.get(slot_idx))
        {
            Some(s) => s,
            None => return,
        };
        let synced = slot.defaults.get(SYNCED_PARAM) > 0.5;

        let desc = match self
            .graph
            .effect_descriptors
            .get_mut(track)
            .and_then(|d| d.get_mut(slot_idx))
        {
            Some(d) => d,
            None => return,
        };
        if desc.name != "Delay" {
            return;
        }
        if TIME_PARAM >= desc.params.len() {
            return;
        }

        if synced {
            let labels: Vec<String> = SyncDivision::ALL
                .iter()
                .map(|d| d.label().to_string())
                .collect();
            desc.params[TIME_PARAM].kind = ParamKind::Enum { labels };
            desc.params[TIME_PARAM].min = 0.0;
            desc.params[TIME_PARAM].max = (SyncDivision::ALL.len() - 1) as f32;
            apply_command(
                self,
                AppCommand::SetEffectParam {
                    track,
                    slot_idx,
                    param_idx: TIME_PARAM,
                    value: 6.0,
                },
            );
        } else {
            desc.params[TIME_PARAM].kind = ParamKind::Continuous {
                unit: Some("ms".to_string()),
            };
            desc.params[TIME_PARAM].min = 1.0;
            desc.params[TIME_PARAM].max = 2000.0;
            apply_command(
                self,
                AppCommand::SetEffectParam {
                    track,
                    slot_idx,
                    param_idx: TIME_PARAM,
                    value: 250.0,
                },
            );
        }
    }

    fn get_current_slot_value(&self) -> f32 {
        match self.current_slot() {
            Some(slot) => slot.defaults.get(self.ui.effect_param_cursor),
            None => 0.0,
        }
    }

    fn scrub_param_display_value(
        &self,
        param_desc: &crate::effects::ParamDescriptor,
        start_display_value: f32,
        dx: i32,
        cells_for_full_range: f32,
    ) -> f32 {
        let display_min = param_desc.stored_to_user(param_desc.min);
        let display_max = param_desc.stored_to_user(param_desc.max);
        let display_range = (display_max - display_min).abs();
        let cells_for_full_range = cells_for_full_range.max(8.0);
        match &param_desc.kind {
            ParamKind::Boolean => {
                if dx >= 2 {
                    1.0
                } else if dx <= -2 {
                    0.0
                } else {
                    start_display_value
                }
            }
            ParamKind::Enum { .. } => {
                let step = (dx as f32 / 2.0).round();
                (start_display_value + step).clamp(display_min, display_max)
            }
            ParamKind::Continuous { .. } => {
                let sensitivity = if display_range > 0.0 {
                    display_range / cells_for_full_range
                } else {
                    0.0
                };
                (start_display_value + dx as f32 * sensitivity).clamp(display_min, display_max)
            }
        }
    }


    pub(super) fn effect_row_display_value(
        &self,
        track: usize,
        slot_idx: usize,
        param_idx: usize,
    ) -> Option<f32> {
        let desc = self.graph.effect_descriptors.get(track)?.get(slot_idx)?;
        let param_desc = desc.params.get(param_idx)?;
        let slot = self.state.pattern.effect_chains.get(track)?.get(slot_idx)?;
        Some(param_desc.stored_to_user(slot.defaults.get(param_idx)))
    }

}

/// The macro engine's key for effect param `param_idx` in `track`'s chain
/// slot `slot_idx`; `None` when the slot or the param (past the slot's live
/// params) does not exist. Shared by [`App::effective_slot_param_value`] and
/// the host kinds, which look the key up in a copy of the override layer.
pub fn effect_param_macro_key(
    state: &crate::sequencer::SequencerState,
    track: usize,
    slot_idx: usize,
    param_idx: usize,
) -> Option<crate::macro_engine::MacroParamKey> {
    let slot = state.pattern.effect_chains.get(track)?.get(slot_idx)?;
    if param_idx >= slot.num_params.load(Ordering::Relaxed) as usize {
        return None;
    }
    let raw_idx = slot.resolve_node_idx(param_idx) as u32;
    let param_id = crate::neural::ParamNodeId::from_slot_param(
        slot.node_id.load(Ordering::Relaxed),
        slot.modulator_node_id.load(Ordering::Relaxed),
        raw_idx,
    );
    Some(crate::macro_engine::MacroParamKey::for_effect(
        track, slot_idx, param_idx, param_id,
    ))
}

/// The macro engine's key for param `param_idx` of bus `bus_id`'s effect slot
/// `slot_idx`; `None` when the param has no live node param. Shared by
/// [`App::effective_bus_slot_param_value`], the bus runtime publish and the
/// host kinds, so all three resolve the same key.
pub fn bus_effect_param_macro_key(
    bus_id: crate::sequencer::BusId,
    slot_idx: usize,
    slot: &crate::effects::EffectSlotSnapshot,
    param_idx: usize,
) -> Option<crate::macro_engine::MacroParamKey> {
    let raw_idx = slot.node_param_idx(param_idx)?;
    let param_id = crate::neural::ParamNodeId::from_slot_param(
        slot.node_id,
        slot.modulator_node_id,
        raw_idx,
    );
    Some(crate::macro_engine::MacroParamKey::for_bus_effect(
        bus_id, slot_idx, param_idx, param_id,
    ))
}
