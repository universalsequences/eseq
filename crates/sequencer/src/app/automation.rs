//! Arrangement automation playback and edits
//! (docs/arrangement-automation-spec.md §2, §7).
//!
//! Two paths, as for recorded scene pushes: the replay here sends each
//! curve's value at the RENDERED position to sounding notes and effects, and
//! the schedule (`App::schedule_arrangement_params`) lets the scheduler stamp
//! note-ons, up to a lookahead earlier, with the value at their own beat.
//! Automation sits under macros, scene pushes and p-locks.

use std::collections::HashMap;
use std::sync::atomic::Ordering;

use super::App;
use crate::effects::{EffectDescriptor, ParamDescriptor, ParamKind, ParamScaling};
use crate::macro_engine::{AutomatedParam, MacroParamKey, ParamScope, ScopedParamTarget};
use crate::process::ParamTarget;
use crate::sequencer::{automation_target, AutomationShape, AutomationSpan, BusId, ClipId, ProjectArrangement, RackMacroId, ScenePushPoint};

/// A stored target found on the devices its track has now.
pub(super) struct AutomatableParam {
    /// With the live node identity.
    pub(super) target: ParamTarget,
    pub(super) key: MacroParamKey,
    pub(super) range: (f32, f32),
    pub(super) shape: AutomationShape,
    /// The parameter's place in its device; `None` for a rack macro or a
    /// mixer control.
    pub(super) index: Option<usize>,
}

/// How `param` moves along its curve and where the lane draws its values.
///
/// Most instruments declare no scaling: that their cutoff turns in octaves is
/// known only to the panel that draws its knob. So a frequency or time that
/// spans a decade or more is taken to turn that way too.
fn automation_shape(param: &ParamDescriptor, (min, max): (f32, f32)) -> AutomationShape {
    const DECADE: f32 = 10.0;
    let ParamKind::Continuous { unit } = &param.kind else {
        return AutomationShape::Stepped;
    };
    if param.scaling == ParamScaling::Exponential && min > 0.0 {
        return AutomationShape::Exponential;
    }
    let unit = unit.as_deref().unwrap_or_default().to_ascii_lowercase();
    match unit.as_str() {
        "hz" | "khz" | "ms" | "s" if min > 0.0 && max / min >= DECADE => AutomationShape::Exponential,
        "ms" if min == 0.0 && max > 0.0 => AutomationShape::Cubic,
        _ => AutomationShape::Linear,
    }
}

impl App {
    /// The group whose bus `bus` is: only those have a row, so a lane, in the
    /// arrangement.
    fn bus_group(&self, bus: BusId) -> Option<&crate::project::ProjectTrackGroup> {
        self.groups.iter().find(|group| group.bus_id == bus.0)
    }

    /// Group `gid`'s bus, as what its automation is of.
    pub fn group_automation_scope(&self, gid: u64) -> Option<ParamScope> {
        let group = self.groups.iter().find(|group| group.id == gid)?;
        Some(ParamScope::Bus(BusId(group.bus_id)))
    }

    /// The tracks heard through `group`: its own, and its racks' pads.
    pub(super) fn group_tracks(&self, group: &crate::project::ProjectTrackGroup) -> Vec<usize> {
        let racks = self.groups.iter().filter(|other| group.rack_members.contains(&other.id));
        group.members.iter().chain(racks.flat_map(|rack| &rack.members)).copied().collect()
    }

    /// The tracks whose clips the automation of `scope` is laid over.
    pub(super) fn automation_tracks(&self, scope: ParamScope) -> Vec<usize> {
        match scope {
            ParamScope::Track(track) => vec![track],
            ParamScope::Bus(bus) => {
                self.bus_group(bus).map_or_else(Vec::new, |group| self.group_tracks(group))
            }
        }
    }

    pub(super) fn effect_chain(&self, scope: ParamScope) -> Option<&[EffectDescriptor]> {
        match scope {
            ParamScope::Track(track) => self.graph.effect_descriptors.get(track).map(Vec::as_slice),
            ParamScope::Bus(bus) => (self.buses.iter())
                .find(|entry| entry.id == bus)
                .map(|entry| entry.effect_descriptors.as_slice()),
        }
    }

    /// `target` on `scope`'s current devices; `None` when the device or its
    /// parameter is gone, or this kind of parameter is not automatable. An
    /// effect that moved to another slot is found by name if the track has
    /// only one of it. An instrument parameter is matched by name alone, so
    /// automation survives swapping in an instrument with the same one.
    pub(super) fn automatable_param(
        &self,
        scope: impl Into<ParamScope>,
        target: &ParamTarget,
    ) -> Option<AutomatableParam> {
        let scope = scope.into();
        let mut target = target.clone();
        let track = match scope {
            ParamScope::Track(track) => track,
            ParamScope::Bus(bus) => {
                self.bus_group(bus)?;
                match target {
                    ParamTarget::TrackVolume => {
                        return Some(AutomatableParam {
                            key: MacroParamKey::BusVolume { bus },
                            target,
                            range: (0.0, 1.0),
                            shape: AutomationShape::Linear,
                            index: None,
                        });
                    }
                    ParamTarget::EffectParam { .. } => usize::MAX,
                    _ => return None,
                }
            }
        };
        if let ParamTarget::TrackVolume | ParamTarget::TrackPan | ParamTarget::BusSend { .. } = target {
            if track >= self.tracks.len() {
                return None;
            }
            if let ParamTarget::BusSend { bus } = target {
                let sends = |entry: &super::BusChannelState| {
                    entry.id == BusId(bus) && entry.id != BusId::MIX
                };
                self.buses.iter().any(sends).then_some(())?;
            }
            return Some(AutomatableParam {
                key: MacroParamKey::from_target(scope, &target, None)?,
                range: if target == ParamTarget::TrackPan { (-1.0, 1.0) } else { (0.0, 1.0) },
                target,
                shape: AutomationShape::Linear,
                index: None,
            });
        }
        if let ParamTarget::RackMacroParam { macro_id } = target {
            let id = RackMacroId::from_index(macro_id as usize)?;
            let racks = self.state.pattern.rack_tracks.lock().unwrap();
            racks.get(track)?.as_ref()?.macros.get(id.index())?;
            return Some(AutomatableParam {
                key: MacroParamKey::for_rack_macro(track, macro_id),
                target,
                range: (0.0, 1.0),
                shape: AutomationShape::Linear,
                index: None,
            });
        }
        if let ParamTarget::EffectParam { slot, effect, .. } = &mut target {
            let chain = self.effect_chain(scope)?;
            let named = |index: usize| {
                chain.get(index).is_some_and(|desc| desc.name.eq_ignore_ascii_case(effect))
            };
            if !named(*slot) {
                let mut places = (0..chain.len()).filter(|index| named(*index));
                let only = places.next()?;
                if places.next().is_some() {
                    return None;
                }
                *slot = only;
            }
        }
        let descriptor = match &target {
            ParamTarget::EffectParam { slot, .. } => self.effect_chain(scope)?.get(*slot)?,
            ParamTarget::InstrumentParam { .. } => self.graph.instrument_descriptors.get(track)?,
            _ => return None,
        };
        let (target, index, min, max) = self.resolve_macro_target(scope, target).ok()?;
        // A bus plays no notes, so its modulators take no envelope source.
        let source = crate::instruments::voice_modulator::is_source_param;
        if matches!(scope, ParamScope::Bus(_)) && source(descriptor.params[index].node_param_idx) {
            return None;
        }
        Some(AutomatableParam {
            key: MacroParamKey::from_target(scope, &target, Some(index))?,
            target,
            range: (min, max),
            shape: automation_shape(&descriptor.params[index], (min, max)),
            index: Some(index),
        })
    }

    /// The name `param`'s automation is stored under: its lane's, which may
    /// still say where the effect was when it was recorded.
    pub(super) fn stored_automation_target(
        &self,
        scope: ParamScope,
        param: &AutomatableParam,
    ) -> ParamTarget {
        let stored: Vec<ParamTarget> = self.state.with_committed_arrangement(|arrangement| {
            (arrangement.into_iter().flat_map(|arrangement| &arrangement.automation))
                .filter(|lane| lane.scope == scope)
                .map(|lane| lane.target.clone())
                .collect()
        });
        (stored.into_iter())
            .find(|target| {
                self.automatable_param(scope, target).is_some_and(|found| found.key == param.key)
            })
            .unwrap_or_else(|| automation_target(&param.target))
    }

    /// Whether `scope` plays something other than the arrangement, which
    /// takes its automation off with its clips. A group's bus follows the
    /// arrangement until a scene is launched over all of it.
    pub(super) fn automation_suspended(&self, scope: ParamScope) -> bool {
        let overridden = |track: usize| {
            track < 64 && self.state.arrangement_override_mask() >> track & 1 == 1
        };
        self.state.song_scene_latch()
            || matches!(scope, ParamScope::Track(track) if overridden(track))
    }

    /// Play the arrangement's automation at song beat `beat` (`None`: the
    /// arrangement is not playing, so every parameter returns to its own
    /// value). A value being recorded, or set by hand over the automation,
    /// plays instead of what is stored.
    pub fn drive_arrangement_automation(&mut self, beat: Option<f64>) {
        let recording = self.sync_automation_passes(beat);
        let stored: Vec<(ParamScope, ParamTarget, f32)> = beat.map_or_else(Vec::new, |beat| {
            self.state.with_committed_arrangement(|arrangement| {
                (arrangement.map_or(&[][..], |arrangement| &arrangement.automation).iter())
                    .filter_map(|lane| Some((lane.scope, lane.target.clone(), lane.value_at(beat)?)))
                    .collect()
            })
        });
        if stored.is_empty() && recording.is_empty() && !self.macro_engine.automation_playing() {
            return;
        }
        let playing = (stored.into_iter())
            .filter(|(scope, ..)| !self.automation_suspended(*scope))
            .map(|(scope, target, value)| {
                let manual = self.automation_overrides.get(&(scope, target.clone()));
                (scope, target, manual.copied().unwrap_or(value))
            })
            .chain(recording);
        let params: HashMap<_, _> = playing
            .filter_map(|(scope, target, value)| {
                let param = self.automatable_param(scope, &target)?;
                let value = value.clamp(param.range.0, param.range.1);
                let target = (scope, param.target);
                Some((param.key, AutomatedParam { target, value }))
            })
            .collect();
        let touched = self.macro_engine.set_automation(params);
        if touched.is_empty() {
            return;
        }
        // A p-lock in force keeps its value: the trigger that ends its hold
        // stamps the automation's.
        let sent = touched.into_iter().filter(|target| !self.plock_holds(target)).collect();
        self.send_macro_targets(sent);
    }

    /// The curves the scheduler plays: the stored ones about to sound
    /// (`lanes`), with what is set by hand or being recorded (`held`) in
    /// their place while it lasts.
    pub(super) fn automation_heard(
        &self,
        lanes: Vec<(ParamScope, ParamTarget, Vec<AutomationSpan>)>,
        held: Vec<(ParamScope, ParamTarget, f64, Option<f64>, f32)>,
    ) -> Vec<(ParamScope, ParamTarget, Vec<AutomationSpan>)> {
        let flat = |value| vec![ScenePushPoint { beat: 0.0, value }];
        let mut heard: Vec<_> = lanes
            .into_iter()
            .filter(|(scope, ..)| !self.automation_suspended(*scope))
            .map(|(scope, target, mut spans)| {
                if let Some(value) = self.automation_overrides.get(&(scope, target.clone())) {
                    spans.iter_mut().for_each(|span| span.points = flat(*value));
                }
                (scope, target, spans)
            })
            .collect();
        for (scope, target, start_beat, end, value) in held {
            let end_beat = end.unwrap_or(f64::INFINITY);
            let span = AutomationSpan {
                id: ClipId(0),
                start_beat,
                end_beat,
                points: flat(value),
                shape: AutomationShape::Stepped,
            };
            match heard.iter_mut().find(|(on, lane, _)| *on == scope && *lane == target) {
                Some((_, _, spans)) => {
                    // Past the hold the stored curve is back.
                    let after = spans.iter().filter_map(|span| span.tail_from(end_beat)).collect();
                    *spans = after;
                    spans.insert(0, span);
                }
                None => heard.push((scope, target, vec![span])),
            }
        }
        heard
    }

    /// Whether a p-lock is in force on `target` at its track's playhead.
    pub(super) fn plock_holds(&self, (scope, target): &ScopedParamTarget) -> bool {
        let ParamScope::Track(track) = *scope else {
            return false;
        };
        let Some(playhead) = self.state.transport.track_playheads.get(track) else {
            return false;
        };
        let step = playhead.load(Ordering::Relaxed) as usize;
        let param_index = |descriptor: &crate::effects::EffectDescriptor, name: &str| {
            descriptor.params.iter().position(|param| param.has_tag_or_name(name))
        };
        let held = match target {
            ParamTarget::InstrumentParam { param, .. } => (|| {
                let index = param_index(self.graph.instrument_descriptors.get(track)?, param)?;
                let slot = self.state.pattern.instrument_slots.get(track)?;
                slot.plocks.has_any_plock().then_some(())?;
                self.state.held_plock_value(track, step, |step| slot.plocks.get(step, index))
            })(),
            ParamTarget::EffectParam { slot, param, .. } => (|| {
                let index = param_index(self.graph.effect_descriptors.get(track)?.get(*slot)?, param)?;
                let slot = self.state.pattern.effect_chains.get(track)?.get(*slot)?;
                slot.plocks.has_any_plock().then_some(())?;
                self.state.held_plock_value(track, step, |step| slot.plocks.get(step, index))
            })(),
            ParamTarget::RackMacroParam { macro_id } => (|| {
                let racks = self.state.pattern.rack_tracks.lock().unwrap();
                let rack_macro = racks.get(track)?.as_ref()?.macros.get(*macro_id as usize)?;
                self.state.held_plock_value(track, step, |step| {
                    rack_macro.plocks.get(step).copied().flatten()
                })
            })(),
            ParamTarget::BusSend { bus } => (|| {
                let locks = self.state.pattern.track_send_plocks.get(track)?;
                self.state.held_plock_value(track, step, |step| locks.get(step, BusId(*bus)))
            })(),
            _ => None,
        };
        held.is_some()
    }

    /// Automate `target` of `scope` over `[start, end)` with `points`
    /// (offsets from `start`, in the parameter's units), replacing that
    /// parameter's automation there. One undo step.
    pub fn automation_write(
        &mut self,
        scope: impl Into<ParamScope>,
        target: &ParamTarget,
        (start, end): (f64, f64),
        mut points: Vec<ScenePushPoint>,
    ) -> Result<ClipId, String> {
        let scope = scope.into();
        if !(start.is_finite() && end.is_finite()) || start < 0.0 || end <= start {
            return Err(format!("Automation span {start}..{end} is not a valid span"));
        }
        let param = self
            .automatable_param(scope, target)
            .ok_or_else(|| match scope {
                ParamScope::Track(track) => {
                    format!("Track {} has no such automatable parameter", track + 1)
                }
                ParamScope::Bus(_) => "That group has no such automatable parameter".to_string(),
            })?;
        for point in &mut points {
            point.value = point.value.clamp(param.range.0, param.range.1);
        }
        let target = self.stored_automation_target(scope, &param);
        let mut id = None;
        self.edit_arrangement("Edit automation", |arrangement: &mut ProjectArrangement, _| {
            id = Some(arrangement.write_automation(
                scope,
                &target,
                (start, end),
                points,
                param.shape,
            )?);
            Ok(())
        })?;
        id.ok_or_else(|| "automation was not written".to_string())
    }

    /// Return `target` of `scope` to its patterns' values over
    /// `[start, end)`. One undo step.
    pub fn automation_clear(
        &mut self,
        scope: impl Into<ParamScope>,
        target: &ParamTarget,
        start: f64,
        end: f64,
    ) -> Result<(), String> {
        let scope = scope.into();
        let target = self
            .automatable_param(scope, target)
            .map_or_else(|| target.clone(), |param| self.stored_automation_target(scope, &param));
        self.edit_arrangement("Clear automation", move |arrangement, _| {
            arrangement.occlude_automation_span(scope, &target, start, end)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wide_frequency_or_time_is_automated_on_a_knobs_scale() {
        let shape = |unit: &str, min, max| {
            let mut param = crate::effects::EffectDescriptor::enabled_param(0, min);
            param.kind = ParamKind::Continuous { unit: Some(unit.to_string()) };
            (param.min, param.max) = (min, max);
            automation_shape(&param, (min, max))
        };
        assert_eq!(shape("Hz", 10.0, 20_000.0), AutomationShape::Exponential);
        assert_eq!(shape("ms", 20.0, 3_000.0), AutomationShape::Exponential);
        assert_eq!(shape("ms", 0.0, 60_000.0), AutomationShape::Cubic);
        assert_eq!(shape("Hz", 100.0, 400.0), AutomationShape::Linear);
        assert_eq!(shape("Hz", -8_000.0, 8_000.0), AutomationShape::Linear);
        assert_eq!(shape("dB", -120.0, 12.0), AutomationShape::Linear);
    }
}
