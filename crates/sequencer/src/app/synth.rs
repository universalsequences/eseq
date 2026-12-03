use std::sync::atomic::Ordering;

use super::command::{apply_command, AppCommand};

use crate::effects::EffectDescriptor;
use crate::sequencer::{InstrumentType, RackSlotParam, RackSlotSnapshot};
use crate::audio::live_params::{InstrumentParamOwner, InstrumentParamVoice, InstrumentParamWrite};
use crate::scheduled_event::{ScheduledInstrumentParam, ScheduledInstrumentParamTarget};

use super::App;

pub(super) const SYNTH_MIN_COLUMN_WIDTH: u16 = 42;
pub(super) const SYNTH_COLUMN_GAP: u16 = 2;

#[derive(Clone, Copy)]
struct RackSlotInstrumentParamRoute {
    instrument_type: InstrumentType,
    run_mode: crate::sequencer::CustomInstrumentRunMode,
    node_param_idx: u64,
    node_param_span: u32,
    sample_rate: Option<f32>,
}

#[derive(Clone, Copy)]
enum TransientRackMacroTarget {
    SlotGain {
        slot: usize,
    },
    SlotPan {
        slot: usize,
    },
    SlotMute {
        slot: usize,
    },
    SlotInstrumentParam {
        slot: usize,
        param_index: usize,
    },
    SlotEffectParam {
        slot: usize,
        effect_slot: usize,
        param_index: usize,
    },
}

#[derive(Clone, Copy)]
struct TransientRackMacroMapping {
    target: TransientRackMacroTarget,
    range_min: f32,
    range_max: f32,
    curve: crate::sequencer::RackMacroCurve,
}

impl App {
    pub(super) fn source_param_actual_indices(&self, track: usize) -> Vec<usize> {
        let Some(desc) = self.graph.instrument_descriptors.get(track) else {
            return Vec::new();
        };
        let slot = &self.state.pattern.instrument_slots[track];
        crate::instruments::voice_modulator::selected_source_param_indices(&desc.params, |idx, param| {
            if idx < slot.num_params.load(Ordering::Relaxed) as usize {
                slot.defaults.get(idx)
            } else {
                param.default
            }
        })
    }

    pub(super) fn source_display_rows(
        &self,
        track: usize,
    ) -> Vec<(Option<&'static str>, Option<usize>)> {
        let actual = self.source_param_actual_indices(track);
        let mut rows = Vec::new();
        for source_slot in 1..=crate::instruments::voice_modulator::SLOT_COUNT {
            let Some(section) = crate::instruments::voice_modulator::modulator_slot_label_static(source_slot)
            else {
                continue;
            };
            let section_params: Vec<usize> = actual
                .iter()
                .enumerate()
                .filter_map(|(row_idx, &actual_idx)| {
                    self.graph
                        .instrument_descriptors
                        .get(track)
                        .and_then(|desc| desc.params.get(actual_idx))
                        .and_then(|param| crate::instruments::voice_modulator::slot_from_param_name(&param.name))
                        .is_some_and(|slot| slot == source_slot)
                        .then_some(row_idx)
                })
                .collect();
            if section_params.is_empty() {
                continue;
            }
            rows.push((Some(section), None));
            for row_idx in section_params {
                rows.push((None, Some(row_idx)));
            }
        }

        rows
    }

    fn is_modulation_param_name(name: &str) -> bool {
        name.starts_with("mod ")
    }

    fn is_hidden_modulation_param_name(name: &str) -> bool {
        name.starts_with("__dgen_mod_active__")
    }

    fn is_mod_source_param(node_param_idx: u32) -> bool {
        node_param_idx >= crate::instruments::voice_modulator::MOD_PARAM_BASE
    }

    pub(super) fn synth_param_indices(&self, track: usize) -> Vec<usize> {
        self.graph
            .instrument_descriptors
            .get(track)
            .map(|d| {
                d.params
                    .iter()
                    .enumerate()
                    .filter_map(|(i, p)| {
                        (!Self::is_modulation_param_name(&p.name)
                            && !Self::is_hidden_modulation_param_name(&p.name)
                            && !Self::is_mod_source_param(p.node_param_idx))
                        .then_some(i)
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    pub(super) fn mod_param_indices(&self, track: usize) -> Vec<usize> {
        self.graph
            .instrument_descriptors
            .get(track)
            .map(|d| {
                d.params
                    .iter()
                    .enumerate()
                    .filter_map(|(i, p)| {
                        (Self::is_modulation_param_name(&p.name)
                            && !Self::is_hidden_modulation_param_name(&p.name)
                            && !Self::is_mod_source_param(p.node_param_idx))
                        .then_some(i)
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    pub(super) fn source_param_indices(&self, track: usize) -> Vec<usize> {
        self.graph
            .instrument_descriptors
            .get(track)
            .map(|d| {
                d.params
                    .iter()
                    .enumerate()
                    .filter_map(|(i, p)| Self::is_mod_source_param(p.node_param_idx).then_some(i))
                    .collect()
            })
            .unwrap_or_default()
    }

    pub(super) fn instrument_base_note_offset(&self, track: usize) -> f32 {
        f32::from_bits(
            self.state.pattern.instrument_base_note_offsets[track].load(Ordering::Relaxed),
        )
    }

    pub(super) fn set_instrument_base_note_offset(&mut self, track: usize, value: f32) {
        apply_command(
            self,
            AppCommand::SetInstrumentBaseNoteOffset { track, value },
        );
    }

    pub(super) fn synth_row_count(&self) -> usize {
        self.synth_param_indices(self.ui.cursor_track).len() + 1
    }

    pub(super) fn mod_row_count(&self) -> usize {
        self.mod_param_indices(self.ui.cursor_track).len()
    }

    pub(super) fn source_row_count(&self) -> usize {
        self.source_display_row_count()
    }


    pub(super) fn is_current_custom_track(&self) -> bool {
        !self.is_sampler_track(self.ui.cursor_track)
    }

    pub(super) fn current_instrument_descriptor(&self) -> Option<&EffectDescriptor> {
        if !self.is_current_custom_track() {
            return None;
        }
        self.graph.instrument_descriptors.get(self.ui.cursor_track)
    }

    pub(super) fn current_mod_descriptor(&self) -> Option<EffectDescriptor> {
        let desc = self.current_instrument_descriptor()?;
        let params = self
            .mod_param_indices(self.ui.cursor_track)
            .into_iter()
            .filter_map(|i| desc.params.get(i).cloned())
            .collect::<Vec<_>>();
        Some(crate::effects::EffectDescriptor::new(crate::effects::EffectDescriptorData {
            name: "Mod".to_string(),
            params,
            input_channels: 0,
            output_channels: 0,
            instrument_modulators: Vec::new(),
            declared_latency_samples: None,
            instrument_modulation_targets: Vec::new(),
            tensor_params: Vec::new(),
        }))
    }

    pub(super) fn current_source_descriptor(&self) -> Option<EffectDescriptor> {
        let desc = self.current_instrument_descriptor()?;
        let params = self
            .source_param_actual_indices(self.ui.cursor_track)
            .into_iter()
            .filter_map(|i| desc.params.get(i).cloned())
            .map(|mut p| {
                p.name = crate::instruments::voice_modulator::source_param_display_name(&p.name);
                if p.name == "rate" && matches!(p.kind, crate::effects::ParamKind::Enum { .. }) {
                    p.scaling = crate::effects::ParamScaling::Linear;
                }
                p
            })
            .collect::<Vec<_>>();
        Some(crate::effects::EffectDescriptor::new(crate::effects::EffectDescriptorData {
            name: "Sources".to_string(),
            params,
            input_channels: 0,
            output_channels: 0,
            instrument_modulators: Vec::new(),
            declared_latency_samples: None,
            instrument_modulation_targets: Vec::new(),
            tensor_params: Vec::new(),
        }))
    }

    pub(super) fn synth_row_display_value(&self, track: usize, row_idx: usize) -> Option<f32> {
        if row_idx == 0 {
            return Some(self.instrument_base_note_offset(track));
        }

        let synth_indices = self.synth_param_indices(track);
        let param_idx = *synth_indices.get(row_idx.checked_sub(1)?)?;
        let desc = self.graph.instrument_descriptors.get(track)?;
        let param_desc = desc.params.get(param_idx)?;
        let stored = self.state.pattern.instrument_slots[track]
            .defaults
            .get(param_idx);
        Some(param_desc.stored_to_user(stored))
    }

    pub(super) fn mod_row_display_value(&self, track: usize, row_idx: usize) -> Option<f32> {
        let mod_indices = self.mod_param_indices(track);
        let param_idx = *mod_indices.get(row_idx)?;
        let desc = self.graph.instrument_descriptors.get(track)?;
        let param_desc = desc.params.get(param_idx)?;
        let stored = self.state.pattern.instrument_slots[track]
            .defaults
            .get(param_idx);
        Some(param_desc.stored_to_user(stored))
    }

    pub(super) fn source_row_display_value(&self, track: usize, row_idx: usize) -> Option<f32> {
        let source_indices = self.source_param_actual_indices(track);
        let param_idx = *source_indices.get(row_idx)?;
        let desc = self.graph.instrument_descriptors.get(track)?;
        let param_desc = desc.params.get(param_idx)?;
        let stored = self.state.pattern.instrument_slots[track]
            .defaults
            .get(param_idx);
        Some(param_desc.stored_to_user(stored))
    }

    pub(super) fn source_param_count(&self) -> usize {
        self.source_param_actual_indices(self.ui.cursor_track).len()
    }

    fn source_display_row_count(&self) -> usize {
        self.source_display_rows(self.ui.cursor_track).len()
    }

    pub(super) fn source_display_row_for_param_row(&self, param_row: usize) -> usize {
        self.source_display_rows(self.ui.cursor_track)
            .iter()
            .enumerate()
            .find_map(|(display_idx, (_, maybe_row))| {
                (*maybe_row == Some(param_row)).then_some(display_idx)
            })
            .unwrap_or(0)
    }

    pub(super) fn source_param_row_for_display(&self, display_row: usize) -> Option<usize> {
        self.source_display_rows(self.ui.cursor_track)
            .get(display_row)
            .and_then(|(_, maybe_row)| *maybe_row)
    }

    pub(super) fn set_instrument_param_or_plock(
        &mut self,
        track: usize,
        param_idx: usize,
        value: f32,
    ) {
        if self.has_selection() {
            apply_command(
                self,
                AppCommand::SetInstrumentPlockMulti {
                    track,
                    steps: self.selected_steps(),
                    param_idx,
                    value,
                },
            );
        } else {
            apply_command(
                self,
                AppCommand::SetInstrumentParam {
                    track,
                    param_idx,
                    value,
                },
            );
        }
    }

    fn adjust_instrument_param(&mut self, direction: f32) {
        let track = self.ui.cursor_track;
        if self.ui.instrument_param_cursor == 0 {
            return;
        }
        let synth_indices = self.synth_param_indices(track);
        let Some(&param_idx) = synth_indices.get(self.ui.instrument_param_cursor - 1) else {
            return;
        };
        let desc = match self.graph.instrument_descriptors.get(track) {
            Some(d) => d,
            None => return,
        };
        if param_idx >= desc.params.len() {
            return;
        }
        let param_desc = &desc.params[param_idx];
        let slot = &self.state.pattern.instrument_slots[track];
        if self.has_selection() {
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
                    AppCommand::SetInstrumentPlock {
                        track,
                        step,
                        param_idx,
                        value,
                    },
                );
            }
        } else {
            let old = slot.defaults.get(param_idx);
            let inc = param_desc.increment(old);
            let new_val = param_desc.clamp(old + direction * inc);
            self.set_instrument_param_or_plock(track, param_idx, new_val);
        }
    }

    fn adjust_mod_param(&mut self, direction: f32) {
        let track = self.ui.cursor_track;
        let mod_indices = self.mod_param_indices(track);
        let Some(&param_idx) = mod_indices.get(self.ui.mod_param_cursor) else {
            return;
        };
        let desc = match self.graph.instrument_descriptors.get(track) {
            Some(d) => d,
            None => return,
        };
        let Some(param_desc) = desc.params.get(param_idx) else {
            return;
        };
        let slot = &self.state.pattern.instrument_slots[track];
        if self.has_selection() {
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
                    AppCommand::SetInstrumentPlock {
                        track,
                        step,
                        param_idx,
                        value,
                    },
                );
            }
        } else {
            let old = slot.defaults.get(param_idx);
            let inc = param_desc.increment(old);
            let new_val = param_desc.clamp(old + direction * inc);
            self.set_instrument_param_or_plock(track, param_idx, new_val);
        }
    }

    fn adjust_source_param(&mut self, direction: f32) {
        let track = self.ui.cursor_track;
        let source_indices = self.source_param_actual_indices(track);
        let Some(&param_idx) = source_indices.get(self.ui.source_param_cursor) else {
            return;
        };
        let desc = match self.graph.instrument_descriptors.get(track) {
            Some(d) => d,
            None => return,
        };
        let Some(param_desc) = desc.params.get(param_idx) else {
            return;
        };
        let slot = &self.state.pattern.instrument_slots[track];
        if self.has_selection() {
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
                    AppCommand::SetInstrumentPlock {
                        track,
                        step,
                        param_idx,
                        value,
                    },
                );
            }
        } else {
            let old = slot.defaults.get(param_idx);
            let inc = param_desc.increment(old);
            let new_val = param_desc.clamp(old + direction * inc);
            self.set_instrument_param_or_plock(track, param_idx, new_val);
        }
    }

    pub fn send_instrument_param(&self, track: usize, param_idx: usize, value: f32) {
        if self.graph.lg.0.is_null() {
            return;
        }
        let slot = &self.state.pattern.instrument_slots[track];
        let idx = slot.resolve_node_idx(param_idx);
        let span = slot.resolve_node_span(param_idx);
        if crate::instruments::voice_modulator::is_bar_resync_param(idx as u32) {
            self.state.schedule_mod_resync();
        }
        if self.is_sampler_track(track) {
            // Slice controls are host-resolved at trigger time and deliberately
            // have no sampler/modulator DSP state cell to push live.
            if idx == u32::MAX as u64 {
                return;
            }
            let sample_rate = self.graph.sample_rate as f32;
            let (idx, fvalue) = match param_idx {
                0 => (
                    crate::instruments::sampler::PARAM_ATTACK_SAMPLES,
                    value * sample_rate / 1000.0,
                ),
                1 => (
                    crate::instruments::sampler::PARAM_RELEASE_SAMPLES,
                    value * sample_rate / 1000.0,
                ),
                2 => (crate::instruments::sampler::PARAM_START_POINT, value),
                3 => (crate::instruments::sampler::PARAM_END_POINT, value),
                4 => (crate::instruments::sampler::PARAM_ENABLED, value),
                5 => (crate::instruments::sampler::PARAM_REVERSE, value),
                6 => (crate::instruments::sampler::PARAM_LOOP_MODE, value),
                7 => (
                    crate::instruments::sampler::PARAM_LOOP_XFADE_SAMPLES,
                    value * sample_rate / 1000.0,
                ),
                8 => (crate::instruments::sampler::PARAM_SR_HZ, value),
                9 => (crate::instruments::sampler::PARAM_WARP_ENABLED, value),
                10 => (crate::instruments::sampler::PARAM_WARP_MODE, value),
                11 => (crate::instruments::sampler::PARAM_WARP_SAMPLE_BPM, value),
                _ => (idx, value),
            };
            if crate::instruments::sampler::srange_debug_enabled() && (param_idx == 2 || param_idx == 3) {
                eprintln!(
                    "[srange] live push track={} param={} value={} voice_lids={}",
                    track,
                    param_idx,
                    fvalue,
                    self.graph
                        .track_voice_lids
                        .get(track)
                        .map_or(0, |lids| lids.len()),
                );
            }
            let is_mod_param = idx as u32 >= crate::instruments::voice_modulator::MOD_PARAM_BASE;
            let resolved_idx = if is_mod_param {
                idx - crate::instruments::voice_modulator::MOD_PARAM_BASE as u64
            } else {
                idx
            };
            if is_mod_param {
                if let Some(nodes) = self.graph.track_node_ids.get(track) {
                    for &logical_id in &nodes.sampler_modulator_ids {
                        unsafe {
                            for lane in 0..span as u64 {
                                crate::audiograph::params_push_wrapper(
                                    self.graph.lg.0,
                                    crate::audiograph::ParamMsg {
                                        idx: resolved_idx + lane,
                                        logical_id: logical_id as u64,
                                        fvalue,
                                    },
                                );
                            }
                        }
                    }
                }
            } else if let Some(voice_lids) = self.graph.track_voice_lids.get(track) {
                for &logical_id in voice_lids {
                    unsafe {
                        for lane in 0..span as u64 {
                            crate::audiograph::params_push_wrapper(
                                self.graph.lg.0,
                                crate::audiograph::ParamMsg {
                                    idx: resolved_idx + lane,
                                    logical_id,
                                    fvalue,
                                },
                            );
                        }
                    }
                }
            }
            return;
        }
        if self.graph.track_instrument_types.get(track) == Some(&InstrumentType::Modulator) {
            // One node, no voices: an edit is heard at once (a free-running
            // LFO has no next trigger to pick it up).
            let Some(nodes) = self.graph.track_node_ids.get(track) else {
                return;
            };
            if idx > u32::MAX as u64 || nodes.mod_env_id <= 0 {
                return;
            }
            let cell = crate::instruments::track_modulator::node_cell_for_param(idx as u32);
            unsafe {
                for lane in 0..span as u64 {
                    crate::audiograph::params_push_wrapper(
                        self.graph.lg.0,
                        crate::audiograph::ParamMsg {
                            idx: cell + lane,
                            logical_id: nodes.mod_env_id as u64,
                            fvalue: value,
                        },
                    );
                }
            }
            return;
        }
        let Some(engine_id) = self.graph.track_engine_ids.get(track).and_then(|id| *id) else {
            return;
        };
        let free_patch = self.graph.track_instrument_run_modes[track]
            == crate::sequencer::CustomInstrumentRunMode::FreePatch;
        self.publish_live_instrument_param(engine_id, track, free_patch, param_idx, idx, span, value);
    }

    fn live_instrument_param_owner(
        &self,
        engine_id: usize,
        route: usize,
        free_patch: bool,
    ) -> Option<InstrumentParamOwner> {
        if self.graph.lg.0.is_null() { return None; }
        let engine = self.graph.engine_node_ids.get(engine_id)?.as_ref()?;
        let synth_id = *engine.synth_ids.first()?;
        let route_lid = engine.route_gain_ids.get(route)?.first()?[0];
        if synth_id <= 0 || route_lid <= 0 { return None; }
        Some(InstrumentParamOwner {
            engine_id, route, route_lid: route_lid as u64, free_patch,
            voices: std::array::from_fn(|voice| InstrumentParamVoice {
                synth_id: engine.synth_ids.get(voice).copied().unwrap_or(0) as u32,
                modulator_id: engine.modulator_ids.get(voice).copied().unwrap_or(0) as u32,
                gatepitch_id: engine.gatepitch_ids.get(voice).copied().unwrap_or(0) as u32,
            }),
        })
    }

    fn publish_live_instrument_param(
        &self,
        engine_id: usize,
        route: usize,
        free_patch: bool,
        param_idx: usize,
        idx: u64,
        span: u32,
        value: f32,
    ) {
        let Some(owner) = self.live_instrument_param_owner(engine_id, route, free_patch) else {
            return;
        };
        let mod_base = crate::instruments::voice_modulator::MOD_PARAM_BASE as u64;
        let (target, idx) = if idx >= mod_base {
            (ScheduledInstrumentParamTarget::Modulator, idx - mod_base)
        } else {
            (ScheduledInstrumentParamTarget::Synth, idx)
        };
        self.state.live_instrument_params.publish(owner, param_idx,
            InstrumentParamWrite::Scalar(ScheduledInstrumentParam { target, idx, span, value }));
    }

    pub fn effective_instrument_param_value(&self, track: usize, param_idx: usize) -> Option<f32> {
        let key = instrument_param_macro_key(&self.state, track, param_idx)?;
        let base = self.state.pattern.instrument_slots[track]
            .defaults
            .get(param_idx);
        Some(self.macro_engine.effective_value(&key, base))
    }

    /// Sends the current base value unless an engaged macro owns this param.
    /// Silent while the mirror holds a bound-but-not-audible clip (takes
    /// spec 16.7): tuning a past/future clip is display + edit only.
    pub(super) fn send_effective_instrument_param(&self, track: usize, param_idx: usize) {
        // A base edit under an engaged override is legal (release pops back
        // to the new base): keep the leak shadow tracking the fresh base.
        #[cfg(debug_assertions)]
        self.refresh_macro_base_shadow_for_instrument(track, param_idx);
        if self.sound_binding_is_silent(track) {
            return;
        }
        let Some(value) = self.effective_instrument_param_value(track, param_idx) else {
            return;
        };
        self.send_instrument_param(track, param_idx, value);
    }

    pub fn send_instrument_tensor_param(&self, track: usize, tensor_idx: usize, values: &[f32]) {
        if self.is_sampler_track(track) {
            return;
        }
        let Some(cell_offset) = self.state.pattern.instrument_slots[track]
            .tensor_params
            .tensor_cell_offset(tensor_idx)
        else {
            return;
        };
        let Some(engine_id) = self.graph.track_engine_ids.get(track).and_then(|id| *id) else {
            return;
        };
        let free_patch = self.graph.track_instrument_run_modes[track]
            == crate::sequencer::CustomInstrumentRunMode::FreePatch;
        let Some(owner) = self.live_instrument_param_owner(engine_id, track, free_patch) else {
            return;
        };
        self.state.live_instrument_params.publish(owner, tensor_idx,
            InstrumentParamWrite::Tensor { cell_offset, values: values.into() });
    }

    pub fn rack_slot_instrument_descriptor(
        &self,
        slot: &RackSlotSnapshot,
    ) -> Option<EffectDescriptor> {
        match slot.instrument_type {
            InstrumentType::Sampler => Some(EffectDescriptor::builtin_sampler()),
            InstrumentType::Custom | InstrumentType::Modulator => {
                let engine_id = slot.track_sound_state.engine_id?;
                self.editor
                    .engine_registry
                    .get_instrument_descriptor(engine_id)
                    .cloned()
            }
            InstrumentType::Empty | InstrumentType::Audio | InstrumentType::Rack => None,
        }
    }

    pub fn rack_slot_cached_instrument_descriptor(
        &self,
        slot: &RackSlotSnapshot,
    ) -> Option<&EffectDescriptor> {
        match slot.instrument_type {
            InstrumentType::Custom | InstrumentType::Modulator => {
                slot.track_sound_state.engine_id.and_then(|engine_id| {
                    self.editor
                        .engine_registry
                        .get_instrument_descriptor(engine_id)
                })
            }
            InstrumentType::Empty | InstrumentType::Audio | InstrumentType::Sampler | InstrumentType::Rack => None,
        }
    }

    /// The descriptor a rack slot's instrument plays, borrowed: the builtin
    /// sampler's (one shared copy: it is derived from constants, so one is
    /// as good as another, and building it costs ~100 param descriptors) or
    /// its engine's (`None` for an empty slot or an engine the registry does
    /// not know yet). The borrowing twin of
    /// [`Self::rack_slot_instrument_descriptor`].
    pub fn rack_slot_descriptor(&self, slot: &RackSlotSnapshot) -> Option<&EffectDescriptor> {
        static SAMPLER: std::sync::OnceLock<EffectDescriptor> = std::sync::OnceLock::new();
        match slot.instrument_type {
            InstrumentType::Sampler => Some(SAMPLER.get_or_init(EffectDescriptor::builtin_sampler)),
            _ => self.rack_slot_cached_instrument_descriptor(slot),
        }
    }

    fn rack_slot_snapshot(&self, track: usize, slot_idx: usize) -> Option<RackSlotSnapshot> {
        self.state
            .pattern
            .rack_tracks
            .lock()
            .unwrap()
            .get(track)
            .and_then(|rack| rack.as_ref())
            .and_then(|rack| rack.slots.get(slot_idx))
            .cloned()
    }

    /// Copies only the immutable routing metadata needed to send one live
    /// parameter value. A rack slot owns large effect descriptors and p-lock
    /// grids, so cloning the complete authoring snapshot on a pointer-rate
    /// control path is both unnecessary and disproportionately expensive.
    fn rack_slot_instrument_param_route(
        &self,
        track: usize,
        slot_idx: usize,
        param_idx: usize,
    ) -> Option<RackSlotInstrumentParamRoute> {
        let racks = self.state.pattern.rack_tracks.lock().unwrap();
        let slot = racks
            .get(track)
            .and_then(Option::as_ref)
            .and_then(|rack| rack.slots.get(slot_idx))?;
        Some(RackSlotInstrumentParamRoute {
            instrument_type: slot.instrument_type,
            run_mode: slot.instrument_run_mode,
            node_param_idx: slot
                .instrument_slot
                .param_node_indices
                .get(param_idx)
                .copied()
                .unwrap_or(0) as u64,
            node_param_span: slot
                .instrument_slot
                .param_node_spans
                .get(param_idx)
                .copied()
                .unwrap_or(1)
                .max(1),
            sample_rate: slot
                .sample_id
                .as_ref()
                .map(|(_, _, rate)| (*rate).max(1) as f32),
        })
    }

    fn push_rack_slot_panner_param(&self, track: usize, slot_idx: usize, idx: u64, value: f32) {
        let Some(nodes) = self
            .graph
            .track_node_ids
            .get(track)
            .and_then(|track_nodes| track_nodes.rack_slots.get(slot_idx))
        else {
            return;
        };
        unsafe {
            crate::audiograph::params_push_wrapper(
                self.graph.lg.0,
                crate::audiograph::ParamMsg {
                    idx,
                    logical_id: nodes.slot_pan_id as u64,
                    fvalue: value,
                },
            );
        }
    }

    pub fn push_rack_slot_solo_mutes(&self, track: usize) {
        let solos = {
            // A parked slot never sounds, so its solo must not mute the
            // enabled slots around it (eseq-bw9v). Parked = disabled in the
            // playing scene (docs/rig-spec.md §3.2).
            let solos = self.state.with_resolved_live_rack(track, |rack, entry| {
                rack.slots
                    .iter()
                    .map(|slot| crate::sequencer::resolve_slot_enabled(slot, entry) && slot.solo)
                    .collect::<Vec<_>>()
            });
            let Some(solos) = solos else { return };
            solos
        };
        let has_solo = solos.iter().any(|solo| *solo);
        let Some(track_nodes) = self.graph.track_node_ids.get(track) else {
            return;
        };
        for (slot_idx, nodes) in track_nodes.rack_slots.iter().enumerate() {
            let muted_by_solo = has_solo && !solos.get(slot_idx).copied().unwrap_or(false);
            unsafe {
                crate::audiograph::params_push_wrapper(
                    self.graph.lg.0,
                    crate::audiograph::ParamMsg {
                        idx: crate::effects::stereo_panner::STEREO_PANNER_PARAM_MUTED_BY_SOLO,
                        logical_id: nodes.slot_pan_id as u64,
                        fvalue: if muted_by_solo { 1.0 } else { 0.0 },
                    },
                );
            }
        }
    }

    pub fn set_rack_slot_gain(&mut self, track: usize, slot_idx: usize, value: f32) -> bool {
        let value = value.clamp(0.0, 2.0);
        let updated = self
            .state
            .update_live_rack_slot(track, slot_idx, |slot| slot.gain = value);
        if updated {
            self.push_rack_slot_panner_param(
                track,
                slot_idx,
                crate::effects::stereo_panner::STEREO_PANNER_PARAM_VOLUME,
                value,
            );
        }
        updated
    }

    pub fn set_rack_slot_pan(&mut self, track: usize, slot_idx: usize, value: f32) -> bool {
        let value = value.clamp(-1.0, 1.0);
        let updated = self
            .state
            .update_live_rack_slot(track, slot_idx, |slot| slot.pan = value);
        if updated {
            self.push_rack_slot_panner_param(
                track,
                slot_idx,
                crate::effects::stereo_panner::STEREO_PANNER_PARAM_PAN,
                value,
            );
        }
        updated
    }

    pub fn set_rack_slot_mute(&mut self, track: usize, slot_idx: usize, value: bool) -> bool {
        let updated = self
            .state
            .update_live_rack_slot(track, slot_idx, |slot| slot.mute = value);
        if updated {
            self.push_rack_slot_panner_param(
                track,
                slot_idx,
                crate::effects::stereo_panner::STEREO_PANNER_PARAM_MUTE,
                if value { 1.0 } else { 0.0 },
            );
        }
        updated
    }

    /// eseq-ka5t.12: switch rack slot `slot_idx` of `track` on or off in
    /// every scene of `bank` (the viewed bank; `None`: the bank holding the
    /// playing scene), as ONE scene-structure undo step. Scene state, not the
    /// pattern: other banks keep playing what they played (docs/rig-spec.md
    /// §3.2, §4 "a drop changes only the viewed bank"). The audio thread
    /// derives the slot's FX gate and the rack's solo mutes from the
    /// published snapshot. Returns whether anything changed.
    pub fn set_rack_slot_enabled_in_bank_recorded(
        &mut self,
        track: usize,
        slot_idx: usize,
        value: bool,
        bank: Option<crate::sequencer::SceneBankId>,
    ) -> Result<bool, String> {
        let slot_id = self
            .state
            .live_rack_slot_id(track, slot_idx)
            .ok_or_else(|| format!("Track {} has no rack slot {}", track + 1, slot_idx + 1))?;
        let (_, range) = self.bank_scene_range(bank)?;
        let changes = self.state.with_project_scenes(|scenes| {
            scenes.rack_slot_enable_would_change(track, slot_id, value, range.clone())
        });
        if !changes {
            return Ok(false);
        }
        let changed = self.apply_recorded_scene_structure_mutation(
            if value { "Enable rack slot in bank" } else { "Disable rack slot in bank" },
            |app| Ok(app.state.set_rack_slot_enabled_in_scenes(track, slot_id, value, range)),
        )?;
        self.state.publish_scheduler_snapshot();
        Ok(changed)
    }

    /// The rack header's on/off dot: switch EVERY slot of `track`'s rack on
    /// or off in every scene of `bank` (`None`: the playing scene's bank),
    /// as ONE scene-structure undo step. A rack has no enable of its own;
    /// this is `set_rack_slot_enabled_in_bank_recorded` over all its slots.
    /// Returns whether anything changed.
    pub fn set_rack_enabled_in_bank_recorded(
        &mut self,
        track: usize,
        value: bool,
        bank: Option<crate::sequencer::SceneBankId>,
    ) -> Result<bool, String> {
        let slot_ids = self.state.live_rack_slot_ids(track);
        if slot_ids.is_empty() {
            return Err(format!("Track {} has no rack slots", track + 1));
        }
        let (_, range) = self.bank_scene_range(bank)?;
        let changes = self.state.with_project_scenes(|scenes| {
            slot_ids
                .iter()
                .any(|id| scenes.rack_slot_enable_would_change(track, *id, value, range.clone()))
        });
        if !changes {
            return Ok(false);
        }
        let changed = self.apply_recorded_scene_structure_mutation(
            if value { "Enable rack in bank" } else { "Disable rack in bank" },
            |app| {
                let mut changed = false;
                for id in &slot_ids {
                    changed |= app.state.set_rack_slot_enabled_in_scenes(track, *id, value, range.clone());
                }
                Ok(changed)
            },
        )?;
        self.state.publish_scheduler_snapshot();
        Ok(changed)
    }

    /// Push each slot effect's `enabled` node param for the live slot's
    /// enable state in the playing scene: 0 while the slot is parked, the
    /// effect's own stored value once it plays (eseq-bw9v). For paths that
    /// rebuild a slot's chain (load); scene changes are handled audio-side.
    pub fn push_rack_slot_fx_gate(&self, track: usize, slot_idx: usize) {
        let lg = self.graph.lg.0;
        self.state.with_resolved_live_rack(track, |rack, entry| {
            let Some(slot) = rack.slots.get(slot_idx) else {
                return;
            };
            let enabled = crate::sequencer::resolve_slot_enabled(slot, entry);
            for (effect, descriptor) in slot.effect_slots.iter().zip(&slot.effect_descriptors) {
                let Some(param_idx) = descriptor.enabled_param_idx() else {
                    continue;
                };
                let Some(idx) = effect.node_param_idx(param_idx) else {
                    continue;
                };
                if effect.node_id == 0
                    || idx == u32::MAX
                    || idx >= crate::instruments::voice_modulator::MOD_PARAM_BASE
                {
                    continue;
                }
                let stored = effect.defaults.get(param_idx).copied().unwrap_or(1.0);
                let fvalue = if enabled { stored } else { 0.0 };
                unsafe {
                    crate::audiograph::params_push_wrapper(
                        lg,
                        crate::audiograph::ParamMsg {
                            idx: idx as u64,
                            logical_id: effect.node_id as u64,
                            fvalue,
                        },
                    );
                }
            }
        });
    }

    pub fn set_rack_slot_solo(&mut self, track: usize, slot_idx: usize, value: bool) -> bool {
        let updated = self
            .state
            .update_live_rack_slot(track, slot_idx, |slot| slot.solo = value);
        if updated {
            self.push_rack_slot_solo_mutes(track);
        }
        updated
    }

    pub fn set_rack_slot_max_polyphony(
        &mut self,
        track: usize,
        slot_idx: usize,
        value: usize,
    ) -> bool {
        // Note: this can exceed the voice nodes actually built for this slot
        // (build_sampler_voices sizes the fan at slot-creation time). That's
        // fine — VoicePool::allocate_voice_retriggering_same_note_with_limit
        // already self-clamps to the pool's real voice count at allocation
        // time, so a higher value here just means "as polyphonic as the
        // built voices allow" rather than silently snapping the UI control
        // back down.
        self.state.update_live_rack_slot(track, slot_idx, |slot| {
            slot.max_polyphony = value.clamp(1, crate::audio::MAX_VOICES);
        })
    }

    pub fn set_rack_slot_choke_group(&mut self, track: usize, slot_idx: usize, value: u8) -> bool {
        self.state.update_live_rack_slot(track, slot_idx, |slot| {
            slot.choke_group = if value == 0 { None } else { Some(value) };
        })
    }

    pub fn set_rack_slot_base_note_offset(
        &mut self,
        track: usize,
        slot_idx: usize,
        value: f32,
    ) -> bool {
        let value = value.clamp(-48.0, 48.0);
        self.state.update_live_rack_slot(track, slot_idx, |slot| {
            slot.instrument_base_note_offset = value;
            slot.track_sound_state.dirty = true;
        })
    }

    pub fn set_rack_slot_param_plock(
        &mut self,
        track: usize,
        slot_idx: usize,
        step: usize,
        param: RackSlotParam,
        value: f32,
    ) -> bool {
        let value = param.clamp(value);
        self.state.update_live_rack_slot(track, slot_idx, |slot| {
            if slot.set_param_plock(step, param, value) && param == RackSlotParam::BaseNote {
                slot.track_sound_state.dirty = true;
            }
        })
    }

    pub fn send_rack_slot_instrument_param(
        &self,
        track: usize,
        slot_idx: usize,
        param_idx: usize,
        value: f32,
    ) {
        let Some(route) = self.rack_slot_instrument_param_route(track, slot_idx, param_idx) else {
            return;
        };
        let Some(nodes) = self
            .graph
            .track_node_ids
            .get(track)
            .and_then(|track_nodes| track_nodes.rack_slots.get(slot_idx))
        else {
            return;
        };
        let idx = route.node_param_idx;
        let span = route.node_param_span;
        if crate::instruments::voice_modulator::is_bar_resync_param(idx as u32) {
            self.state.schedule_mod_resync();
        }
        if route.instrument_type == InstrumentType::Sampler {
            // Slice controls are host-resolved at trigger time and deliberately
            // have no sampler/modulator DSP state cell to push live.
            if idx == u32::MAX as u64 {
                return;
            }
            let sample_rate = route
                .sample_rate
                .unwrap_or(self.graph.sample_rate.max(1) as f32);
            let (idx, fvalue) = match param_idx {
                0 => (
                    crate::instruments::sampler::PARAM_ATTACK_SAMPLES,
                    value * sample_rate / 1000.0,
                ),
                1 => (
                    crate::instruments::sampler::PARAM_RELEASE_SAMPLES,
                    value * sample_rate / 1000.0,
                ),
                2 => (crate::instruments::sampler::PARAM_START_POINT, value),
                3 => (crate::instruments::sampler::PARAM_END_POINT, value),
                4 => (crate::instruments::sampler::PARAM_ENABLED, value),
                5 => (crate::instruments::sampler::PARAM_REVERSE, value),
                6 => (crate::instruments::sampler::PARAM_LOOP_MODE, value),
                7 => (
                    crate::instruments::sampler::PARAM_LOOP_XFADE_SAMPLES,
                    value * sample_rate / 1000.0,
                ),
                8 => (crate::instruments::sampler::PARAM_SR_HZ, value),
                9 => (crate::instruments::sampler::PARAM_WARP_ENABLED, value),
                10 => (crate::instruments::sampler::PARAM_WARP_MODE, value),
                11 => (crate::instruments::sampler::PARAM_WARP_SAMPLE_BPM, value),
                _ => (idx, value),
            };
            if crate::instruments::sampler::srange_debug_enabled() && (param_idx == 2 || param_idx == 3) {
                eprintln!(
                    "[srange] rack live push track={} slot={} param={} value={} sampler_ids={}",
                    track,
                    slot_idx,
                    param_idx,
                    fvalue,
                    nodes.sampler_ids.len(),
                );
            }
            let is_mod_param = idx as u32 >= crate::instruments::voice_modulator::MOD_PARAM_BASE;
            let resolved_idx = if is_mod_param {
                idx - crate::instruments::voice_modulator::MOD_PARAM_BASE as u64
            } else {
                idx
            };
            let target_ids: &[i32] = if is_mod_param {
                &nodes.sampler_modulator_ids
            } else {
                &nodes.sampler_ids
            };
            for &node_id in target_ids {
                unsafe {
                    for lane in 0..span as u64 {
                        crate::audiograph::params_push_wrapper(
                            self.graph.lg.0,
                            crate::audiograph::ParamMsg {
                                idx: resolved_idx + lane,
                                logical_id: node_id as u64,
                                fvalue,
                            },
                        );
                    }
                }
            }
            return;
        }

        let Some(engine_id) = nodes.engine_id else {
            return;
        };
        let Some(route_idx) = crate::sequencer::rack_slot_pool_index(track, slot_idx) else {
            return;
        };
        let free_patch = route.run_mode == crate::sequencer::CustomInstrumentRunMode::FreePatch;
        self.publish_live_instrument_param(engine_id, route_idx, free_patch, param_idx, idx, span, value);
    }

    fn set_rack_slot_instrument_default_only(
        &mut self,
        track: usize,
        slot_idx: usize,
        param_idx: usize,
        value: f32,
    ) -> bool {
        let mut wrote = false;
        let slot_exists = self.state.update_live_rack_slot(track, slot_idx, |slot| {
            let param_count = slot.instrument_slot.num_params as usize;
            if param_idx < param_count {
                if slot.instrument_slot.defaults.len() < param_count {
                    slot.instrument_slot.defaults.resize(param_count, 0.0);
                }
                slot.instrument_slot.defaults[param_idx] = value;
                slot.track_sound_state.dirty = true;
                wrote = true;
            }
        });
        slot_exists && wrote
    }

    pub fn set_rack_slot_instrument_param(
        &mut self,
        track: usize,
        slot_idx: usize,
        param_idx: usize,
        value: f32,
    ) -> bool {
        let updated = self.set_rack_slot_instrument_default_only(track, slot_idx, param_idx, value);
        if updated {
            self.send_rack_slot_instrument_param(track, slot_idx, param_idx, value);
            self.sync_rack_slot_mod_active_default(track, slot_idx, param_idx);
        }
        updated
    }

    /// Key-locks a rack layer's instrument param on `notes`; `true` when the
    /// slot and param exist.
    pub fn set_rack_slot_instrument_key_locks(
        &mut self,
        track: usize,
        slot_idx: usize,
        notes: &[u8],
        param_idx: usize,
        value: f32,
    ) -> bool {
        let mut wrote = false;
        let slot_exists = self.state.update_live_rack_slot(track, slot_idx, |slot| {
            for &note in notes {
                wrote |= slot.instrument_slot.set_key_lock(note, param_idx, value);
            }
            if wrote {
                slot.track_sound_state.dirty = true;
            }
        });
        if slot_exists && wrote {
            for &note in notes {
                self.sync_rack_slot_mod_active_key_lock(track, slot_idx, note, param_idx);
            }
        }
        slot_exists && wrote
    }

    /// Stamps key-lock variant `key` onto `notes` of a rack layer's
    /// instrument (each note's locks replaced by the variant's), or clears
    /// those notes' locks (`None`); `true` when any note changed.
    pub fn stamp_rack_slot_key_lock_variant(
        &mut self,
        track: usize,
        slot_idx: usize,
        notes: &[u8],
        key: Option<&crate::plock_variants::PlockVariantKey>,
    ) -> bool {
        use crate::plock_variants::{rack_slot_key_lock_variant_key, PlockVariantDomain};
        let mut changed = false;
        self.state.update_live_rack_slot(track, slot_idx, |slot| {
            let instrument = &mut slot.instrument_slot;
            for &note in notes {
                let now = rack_slot_key_lock_variant_key(instrument, note);
                if now.as_ref() == key {
                    continue;
                }
                instrument.clear_note_key_locks(note);
                for entry in key.iter().flat_map(|key| &key.entries) {
                    if entry.domain == PlockVariantDomain::InstrumentKeyLock
                        && entry.slot == 0
                        && entry.cell.is_none()
                    {
                        instrument.set_key_lock(note, entry.param, f32::from_bits(entry.value_bits));
                    }
                }
                changed = true;
            }
            if changed {
                slot.track_sound_state.dirty = true;
            }
        });
        changed
    }

    pub fn set_rack_slot_instrument_plock(
        &mut self,
        track: usize,
        slot_idx: usize,
        step: usize,
        param_idx: usize,
        value: f32,
    ) -> bool {
        let mut wrote = false;
        let slot_exists = self.state.update_live_rack_slot(track, slot_idx, |slot| {
            if slot.instrument_slot.set_plock(step, param_idx, value) {
                slot.track_sound_state.dirty = true;
                wrote = true;
            }
        });
        if slot_exists && wrote {
            self.sync_rack_slot_mod_active_plock(track, slot_idx, step, param_idx);
        }
        slot_exists && wrote
    }

    /// Clears a rack layer's instrument step p-lock; `true` when a lock was
    /// held (the derived modulation-active lock is re-synced like a set).
    pub fn clear_rack_slot_instrument_plock(
        &mut self,
        track: usize,
        slot_idx: usize,
        step: usize,
        param_idx: usize,
    ) -> bool {
        let mut cleared = false;
        let slot_exists = self.state.update_live_rack_slot(track, slot_idx, |slot| {
            let held = slot
                .instrument_slot
                .plocks
                .get(step)
                .and_then(|row| row.get(param_idx))
                .is_some_and(Option::is_some);
            if held && slot.instrument_slot.clear_plock(step, param_idx) {
                slot.track_sound_state.dirty = true;
                cleared = true;
            }
        });
        if slot_exists && cleared {
            self.sync_rack_slot_mod_active_plock(track, slot_idx, step, param_idx);
        }
        slot_exists && cleared
    }

    pub fn set_rack_macro_plock(
        &mut self,
        track: usize,
        id: crate::sequencer::RackMacroId,
        step: usize,
        value: f32,
    ) -> bool {
        if step >= crate::sequencer::MAX_STEPS {
            return false;
        }
        self.state
            .set_rack_macro_plocks_in_current_pattern(track, id, &[step], value)
    }

    pub fn set_rack_macro_plocks(
        &mut self,
        track: usize,
        id: crate::sequencer::RackMacroId,
        steps: &[usize],
        value: f32,
    ) -> bool {
        self.state
            .set_rack_macro_plocks_in_current_pattern(track, id, steps, value)
    }

    pub fn clear_rack_macro_plock(
        &mut self,
        track: usize,
        id: crate::sequencer::RackMacroId,
        step: usize,
    ) -> bool {
        if step >= crate::sequencer::MAX_STEPS {
            return false;
        }
        self.state
            .update_rack_macro_in_current_pattern(track, id, |rack_macro| {
                rack_macro.plocks[step] = None;
            })
    }

    pub fn map_rack_macro(
        &mut self,
        track: usize,
        id: crate::sequencer::RackMacroId,
        mapping: crate::sequencer::RackMacroMapping,
    ) -> Result<(), String> {
        // Unrecorded: a rack macro edit's open gesture ends before it.
        super::edit::finish_active_gesture(self);
        if !mapping.range_min.is_finite() || !mapping.range_max.is_finite() {
            return Err("Rack macro mapping range must be finite".to_string());
        }
        let rack = self
            .state
            .pattern
            .rack_tracks
            .lock()
            .unwrap()
            .get(track)
            .and_then(Clone::clone)
            .ok_or_else(|| "Track does not contain a rack".to_string())?;
        if rack
            .macros
            .iter()
            .flat_map(|rack_macro| rack_macro.mappings.iter())
            .any(|existing| existing.target == mapping.target)
        {
            return Err("Rack parameter is already owned by a rack macro".to_string());
        }
        if !self
            .state
            .update_rack_macro_in_current_pattern(track, id, |rack_macro| {
                rack_macro.mappings.push(mapping.clone())
            })
        {
            return Err("Rack macro does not exist".to_string());
        }
        Ok(())
    }

    /// The target of mapping `mapping` of rack macro `id` of `track` (the
    /// live rack's), which a recorded range or curve edit names it by.
    pub fn rack_macro_mapping_target(
        &self,
        track: usize,
        id: crate::sequencer::RackMacroId,
        mapping: usize,
    ) -> Option<crate::sequencer::RackMacroTarget> {
        let racks = self.state.pattern.rack_tracks.lock().unwrap();
        let rack_macro = racks.get(track)?.as_ref()?.macros.get(id.index())?;
        Some(rack_macro.mappings.get(mapping)?.target.clone())
    }

    /// Set rack macro `id`'s own value (clamped to 0–1), unrecorded (a
    /// fresh mapping's reset), through the recorded edit's write; a value
    /// it already holds still reaches its targets.
    pub fn set_rack_macro_value(
        &mut self,
        track: usize,
        id: crate::sequencer::RackMacroId,
        value: f32,
    ) -> bool {
        let value = value.clamp(0.0, 1.0);
        let field = crate::sequencer::RackMacroField::Value(value);
        let Some(pattern) = self.rack_macro_pattern(track) else {
            return false;
        };
        let Ok(before) = self.write_rack_macro_field(track, pattern, id, &field) else {
            return false;
        };
        if before == field {
            self.state.set_live_rack_macro_default(track, id, value);
            self.send_transient_rack_macro_value(track, id, value);
        }
        true
    }

    pub(super) fn send_transient_rack_macro_value(
        &mut self,
        track: usize,
        id: crate::sequencer::RackMacroId,
        value: f32,
    ) -> bool {
        let value = value.clamp(0.0, 1.0);
        let mappings = {
            let racks = self.state.pattern.rack_tracks.lock().unwrap();
            let Some(rack_macro) = racks
                .get(track)
                .and_then(Option::as_ref)
                .and_then(|rack| rack.macros.get(id.index()))
            else {
                return false;
            };
            rack_macro
                .mappings
                .iter()
                .filter_map(|mapping| {
                    let target = match &mapping.target {
                        crate::sequencer::RackMacroTarget::SlotParam { slot, param } => {
                            match param.replace('_', "-").as_str() {
                                "gain" => TransientRackMacroTarget::SlotGain { slot: *slot },
                                "pan" => TransientRackMacroTarget::SlotPan { slot: *slot },
                                "mute" => TransientRackMacroTarget::SlotMute { slot: *slot },
                                _ => return None,
                            }
                        }
                        crate::sequencer::RackMacroTarget::SlotInstrumentParam {
                            slot,
                            param_index,
                            ..
                        } => TransientRackMacroTarget::SlotInstrumentParam {
                            slot: *slot,
                            param_index: *param_index,
                        },
                        crate::sequencer::RackMacroTarget::SlotEffectParam {
                            slot,
                            effect_slot,
                            param_index,
                            ..
                        } => TransientRackMacroTarget::SlotEffectParam {
                            slot: *slot,
                            effect_slot: *effect_slot,
                            param_index: *param_index,
                        },
                        crate::sequencer::RackMacroTarget::SequencerParam { .. } => return None,
                    };
                    Some(TransientRackMacroMapping {
                        target,
                        range_min: mapping.range_min,
                        range_max: mapping.range_max,
                        curve: mapping.curve,
                    })
                })
                .collect::<Vec<_>>()
        };
        for mapping in mappings {
            let normalized = match mapping.curve {
                crate::sequencer::RackMacroCurve::Linear => value,
                crate::sequencer::RackMacroCurve::Exp => value * value,
                crate::sequencer::RackMacroCurve::Log => value.sqrt(),
            };
            let mapped = mapping.range_min + (mapping.range_max - mapping.range_min) * normalized;
            match mapping.target {
                TransientRackMacroTarget::SlotGain { slot } => self.push_rack_slot_panner_param(
                    track,
                    slot,
                    crate::effects::stereo_panner::STEREO_PANNER_PARAM_VOLUME,
                    mapped.clamp(0.0, 2.0),
                ),
                TransientRackMacroTarget::SlotPan { slot } => self.push_rack_slot_panner_param(
                    track,
                    slot,
                    crate::effects::stereo_panner::STEREO_PANNER_PARAM_PAN,
                    mapped.clamp(-1.0, 1.0),
                ),
                TransientRackMacroTarget::SlotMute { slot } => self.push_rack_slot_panner_param(
                    track,
                    slot,
                    crate::effects::stereo_panner::STEREO_PANNER_PARAM_MUTE,
                    if mapped >= 0.5 { 1.0 } else { 0.0 },
                ),
                TransientRackMacroTarget::SlotInstrumentParam { slot, param_index } => {
                    self.send_rack_slot_instrument_param(track, slot, param_index, mapped);
                }
                TransientRackMacroTarget::SlotEffectParam {
                    slot,
                    effect_slot,
                    param_index,
                } => {
                    let _ = self.send_rack_slot_effect_param(
                        track,
                        slot,
                        effect_slot,
                        param_index,
                        mapped,
                    );
                }
            }
        }
        true
    }

    pub fn effective_rack_macro_value(
        &self,
        track: usize,
        id: crate::sequencer::RackMacroId,
        step: Option<usize>,
    ) -> Option<f32> {
        let take = self.state.take_rack_macro_override.values_for_track(track)[id.index()];
        let racks = self.state.pattern.rack_tracks.lock().unwrap();
        let rack_macro = racks
            .get(track)
            .and_then(Option::as_ref)
            .and_then(|rack| rack.macros.get(id.index()))?;
        let overrides = self.macro_engine.overrides();
        Some(rack_macro_shown_value(
            take, overrides, track, rack_macro, step,
        ))
    }

    pub fn unmap_rack_macro(
        &mut self,
        track: usize,
        id: crate::sequencer::RackMacroId,
        mapping_idx: usize,
    ) -> bool {
        // Unrecorded: a rack macro edit's open gesture ends before it.
        super::edit::finish_active_gesture(self);
        let exists = self
            .state
            .pattern
            .rack_tracks
            .lock()
            .unwrap()
            .get(track)
            .and_then(Option::as_ref)
            .and_then(|rack| rack.macros.get(id.index()))
            .is_some_and(|rack_macro| mapping_idx < rack_macro.mappings.len());
        if !exists {
            return false;
        }
        let updated = self
            .state
            .update_rack_macro_in_current_pattern(track, id, |rack_macro| {
                rack_macro.mappings.remove(mapping_idx);
            });
        if updated {
            self.state.publish_scheduler_snapshot();
        }
        updated
    }

    fn sync_rack_slot_mod_active_default(
        &mut self,
        track: usize,
        slot_idx: usize,
        changed_param_idx: usize,
    ) {
        let Some((active_param_idx, value, _)) =
            self.rack_slot_mod_active_value(track, slot_idx, ModActiveLock::Default, changed_param_idx)
        else {
            return;
        };
        if self.set_rack_slot_instrument_default_only(track, slot_idx, active_param_idx, value) {
            self.send_rack_slot_instrument_param(track, slot_idx, active_param_idx, value);
        }
    }

    /// The rack-layer counterpart of `sync_instrument_mod_active_key_lock`:
    /// re-derives the modulation-active key lock of `note` after
    /// `changed_param_idx` (a depth) was key-locked or cleared there.
    fn sync_rack_slot_mod_active_key_lock(
        &mut self,
        track: usize,
        slot_idx: usize,
        note: u8,
        changed_param_idx: usize,
    ) {
        let Some((active_param_idx, value, note_locked)) = self.rack_slot_mod_active_value(
            track,
            slot_idx,
            ModActiveLock::Note(note),
            changed_param_idx,
        ) else {
            return;
        };
        self.state.update_live_rack_slot(track, slot_idx, |slot| {
            if note_locked {
                slot.instrument_slot.set_key_lock(note, active_param_idx, value);
            } else {
                slot.instrument_slot.clear_key_lock(note, active_param_idx);
            }
            slot.track_sound_state.dirty = true;
        });
    }

    fn sync_rack_slot_mod_active_plock(
        &mut self,
        track: usize,
        slot_idx: usize,
        step: usize,
        changed_param_idx: usize,
    ) {
        let Some((active_param_idx, value, step_locked)) =
            self.rack_slot_mod_active_value(track, slot_idx, ModActiveLock::Step(step), changed_param_idx)
        else {
            return;
        };
        self.state.update_live_rack_slot(track, slot_idx, |slot| {
            // No depth lock left on the step (a cleared p-lock): the derived
            // active lock goes too, as `sync_instrument_mod_active_plock` does.
            let wrote = if step_locked {
                slot.instrument_slot
                    .set_plock(step, active_param_idx, value)
            } else {
                slot.instrument_slot.clear_plock(step, active_param_idx)
            };
            if wrote {
                slot.track_sound_state.dirty = true;
            }
        });
    }

    /// Computes the derived modulation-active parameter while borrowing the
    /// live rack slot in place. Rack slots contain large p-lock grids and
    /// effect descriptors; cloning one for every pointer movement made even a
    /// parameter unrelated to modulation pay for copying the entire slot.
    fn rack_slot_mod_active_value(
        &self,
        track: usize,
        slot_idx: usize,
        lock: ModActiveLock,
        changed_param_idx: usize,
    ) -> Option<(usize, f32, bool)> {
        let racks = self.state.pattern.rack_tracks.lock().unwrap();
        let slot = racks
            .get(track)
            .and_then(Option::as_ref)
            .and_then(|rack| rack.slots.get(slot_idx))?;

        let sampler_descriptor;
        let descriptor = match slot.instrument_type {
            InstrumentType::Sampler => {
                sampler_descriptor = EffectDescriptor::builtin_sampler();
                &sampler_descriptor
            }
            InstrumentType::Custom | InstrumentType::Modulator => {
                self.rack_slot_cached_instrument_descriptor(slot)?
            }
            InstrumentType::Empty | InstrumentType::Audio | InstrumentType::Rack => return None,
        };
        let active_param_idx = descriptor
            .instrument_modulation_targets
            .iter()
            .find(|target| target.depth_param_idx == changed_param_idx)
            .and_then(|target| target.active_param_idx)?;
        let step_lock = |target: &crate::effects::InstrumentModulationTarget| match lock {
            ModActiveLock::Default => None,
            ModActiveLock::Step(step) => slot
                .instrument_slot
                .plocks
                .get(step)
                .and_then(|step_plocks| step_plocks.get(target.depth_param_idx))
                .copied()
                .flatten(),
            ModActiveLock::Note(note) => slot
                .instrument_slot
                .key_locks
                .get(&note)
                .and_then(|row| row.get(target.depth_param_idx))
                .copied()
                .flatten(),
        };
        let step_locked = descriptor
            .instrument_modulation_targets
            .iter()
            .filter(|target| target.active_param_idx == Some(active_param_idx))
            .any(|target| step_lock(target).is_some());
        let active = descriptor
            .instrument_modulation_targets
            .iter()
            .filter(|target| target.active_param_idx == Some(active_param_idx))
            .any(|target| {
                step_lock(target)
                .or_else(|| {
                    slot.instrument_slot
                        .defaults
                        .get(target.depth_param_idx)
                        .copied()
                })
                .unwrap_or_else(|| {
                    descriptor
                        .params
                        .get(target.depth_param_idx)
                        .map(|param| param.default)
                        .unwrap_or_default()
                })
                .abs()
                    > f32::EPSILON
            });
        Some((
            active_param_idx,
            if active { 1.0 } else { 0.0 },
            step_locked,
        ))
    }

    pub(super) fn push_instrument_defaults_for_track(&self, track: usize) {
        let slot = &self.state.pattern.instrument_slots[track];
        let num_params = slot.num_params.load(Ordering::Relaxed) as usize;
        for param_idx in 0..num_params {
            self.send_effective_instrument_param(track, param_idx);
        }
    }

    pub(super) fn push_rack_slot_instrument_defaults_for_track(&self, track: usize) {
        // Parameter dispatch takes the rack lock itself. Copy only the
        // defaults it needs before releasing the lock, never the step grids.
        let defaults = {
            let racks = self.state.pattern.rack_tracks.lock().unwrap();
            let Some(rack) = racks.get(track).and_then(Option::as_ref) else { return };
            rack.slots.iter().enumerate().filter_map(|(slot_idx, slot)| {
                // Note-on owns sampler and instrument-mode voice values.
                if slot.instrument_type == InstrumentType::Sampler
                    || (slot.instrument_type == InstrumentType::Custom
                        && slot.instrument_run_mode == crate::sequencer::CustomInstrumentRunMode::Instrument)
                {
                    return None;
                }
                let values = (0..slot.instrument_slot.num_params as usize)
                    .map(|param| slot.instrument_slot.defaults.get(param).copied().unwrap_or_default())
                    .collect::<Vec<_>>();
                Some((slot_idx, values))
            }).collect::<Vec<_>>()
        };
        for (slot_idx, values) in defaults {
            for (param_idx, value) in values.into_iter().enumerate() {
                self.send_rack_slot_instrument_param(track, slot_idx, param_idx, value);
            }
        }
        self.push_rack_slot_solo_mutes(track);
    }

    pub fn force_instrument_enabled(&self, track: usize) -> bool {
        let Some(desc) = self.graph.instrument_descriptors.get(track) else {
            return false;
        };
        let Some(slot) = self.state.pattern.instrument_slots.get(track) else {
            return false;
        };
        let Some(enabled_idx) = slot.force_enabled_default(desc) else {
            return false;
        };

        self.send_instrument_param(track, enabled_idx, 1.0);
        true
    }

    /// Custom-instrument voices in Instrument mode are fully stamped per
    /// note-on (defaults + p-locks, fingerprint-gated in the audio thread).
    /// An out-of-band defaults push can only stomp p-locked values sitting
    /// on the voice nodes — and because a looping pattern keeps producing
    /// the same fingerprints, the audio thread then skips re-dispatch
    /// forever, so every later note plays base params. Same bug class the
    /// sampler exemption covers. Free-patch tracks keep the push: the idle
    /// drone has no note-ons to stamp it.
    pub(super) fn instrument_defaults_push_would_stomp(&self, track: usize) -> bool {
        self.graph.track_instrument_types.get(track) == Some(&InstrumentType::Custom)
            && self.graph.track_instrument_run_modes.get(track)
                != Some(&crate::sequencer::CustomInstrumentRunMode::FreePatch)
    }

    pub(super) fn push_all_restored_instrument_defaults(&self) {
        self.push_all_restored_instrument_defaults_except(0);
    }

    /// `push_all_restored_instrument_defaults` sparing the lanes in
    /// `hold_mask` — see `push_all_restored_defaults_except`.
    pub(super) fn push_all_restored_instrument_defaults_except(&self, hold_mask: u64) {
        for track in 0..self.tracks.len() {
            if track < 64 && hold_mask >> track & 1 == 1 {
                continue;
            }
            if self.graph.track_instrument_types.get(track) == Some(&InstrumentType::Rack) {
                self.push_rack_slot_instrument_defaults_for_track(track);
                continue;
            }
            if self.is_sampler_track(track) || self.instrument_defaults_push_would_stomp(track) {
                continue;
            }
            self.push_instrument_defaults_for_track(track);
        }
    }

    fn toggle_instrument_boolean(&mut self) {
        let track = self.ui.cursor_track;
        if self.ui.instrument_param_cursor == 0 {
            return;
        }
        let synth_indices = self.synth_param_indices(track);
        let Some(&param_idx) = synth_indices.get(self.ui.instrument_param_cursor - 1) else {
            return;
        };
        let slot = &self.state.pattern.instrument_slots[track];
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
                    AppCommand::SetInstrumentPlock {
                        track,
                        step,
                        param_idx,
                        value,
                    },
                );
            }
        } else {
            let current = slot.defaults.get(param_idx);
            let new_val = if current > 0.5 { 0.0 } else { 1.0 };
            self.set_instrument_param_or_plock(track, param_idx, new_val);
        }
    }

    fn toggle_mod_boolean(&mut self) {
        let track = self.ui.cursor_track;
        let mod_indices = self.mod_param_indices(track);
        let Some(&param_idx) = mod_indices.get(self.ui.mod_param_cursor) else {
            return;
        };
        let slot = &self.state.pattern.instrument_slots[track];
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
                    AppCommand::SetInstrumentPlock {
                        track,
                        step,
                        param_idx,
                        value,
                    },
                );
            }
        } else {
            let current = slot.defaults.get(param_idx);
            let new_val = if current > 0.5 { 0.0 } else { 1.0 };
            self.set_instrument_param_or_plock(track, param_idx, new_val);
        }
    }

    fn toggle_source_boolean(&mut self) {
        let track = self.ui.cursor_track;
        let source_indices = self.source_param_actual_indices(track);
        let Some(&param_idx) = source_indices.get(self.ui.source_param_cursor) else {
            return;
        };
        let slot = &self.state.pattern.instrument_slots[track];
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
                    AppCommand::SetInstrumentPlock {
                        track,
                        step,
                        param_idx,
                        value,
                    },
                );
            }
        } else {
            let current = slot.defaults.get(param_idx);
            let new_val = if current > 0.5 { 0.0 } else { 1.0 };
            self.set_instrument_param_or_plock(track, param_idx, new_val);
        }
    }
}

/// A rack macro's shown value: a take's override (`take`), else its p-lock
/// on `step`, else its own value under an engaged project macro (the
/// `overrides` layer). Shared by [`App::effective_rack_macro_value`] and the
/// host kinds' `rack-macro.value`, which reads a copy of the layer.
pub fn rack_macro_shown_value(
    take: Option<f32>,
    overrides: &std::collections::HashMap<crate::macro_engine::MacroParamKey, f32>,
    track: usize,
    rack_macro: &crate::sequencer::RackMacro,
    step: Option<usize>,
) -> f32 {
    if let Some(value) = take {
        return value;
    }
    if let Some(value) = step
        .and_then(|step| rack_macro.plocks.get(step))
        .and_then(|value| *value)
    {
        return value.clamp(0.0, 1.0);
    }
    let key =
        crate::macro_engine::MacroParamKey::for_rack_macro(track, rack_macro.id.index() as u8);
    let value = overrides.get(&key).copied().unwrap_or(rack_macro.value);
    value.clamp(0.0, 1.0)
}

/// The macro engine's key for `track`'s instrument param `param_idx`; `None`
/// when the track or the param (past the slot's live params) does not exist.
/// Shared by [`App::effective_instrument_param_value`] and the host kinds,
/// which look the key up in a copy of the override layer.
pub fn instrument_param_macro_key(
    state: &crate::sequencer::SequencerState,
    track: usize,
    param_idx: usize,
) -> Option<crate::macro_engine::MacroParamKey> {
    let slot = state.pattern.instrument_slots.get(track)?;
    if param_idx >= slot.num_params.load(Ordering::Relaxed) as usize {
        return None;
    }
    let raw_idx = slot.resolve_node_idx(param_idx) as u32;
    let param_id = crate::neural::ParamNodeId::from_slot_param(
        slot.node_id.load(Ordering::Relaxed),
        slot.modulator_node_id.load(Ordering::Relaxed),
        raw_idx,
    );
    Some(crate::macro_engine::MacroParamKey::for_instrument(
        track, param_idx, param_id,
    ))
}

/// Which lock a rack layer's derived modulation-active value follows.
#[derive(Clone, Copy)]
enum ModActiveLock {
    Default,
    Step(usize),
    Note(u8),
}
