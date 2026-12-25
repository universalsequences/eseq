//! The automation lane under an arrangement track
//! (docs/arrangement-automation-spec.md §6): which parameter it shows, what
//! it draws and the edits made in it.
//!
//! The lane draws two layers: the automation itself, and everywhere else the
//! value the clips' patterns hold, derived from them on every read so that
//! editing a pattern moves the line at each place it is used.

use std::collections::HashSet;

use super::App;
use crate::effects::ParamDescriptor;
use crate::mixer_volume::{FADER_MAX_DB, FADER_MIN_DB};
use crate::process::ParamTarget;
use crate::sequencer::{
    AutomationShape, AutomationSpan, ClipId, PatternId, ProjectArrangement, RackMacroId,
    ScenePushPoint, TakeId, TrackId,
};

/// The shown lanes and each track's parameter, by track identity.
#[derive(Default)]
pub struct AutomationLanes {
    open: HashSet<TrackId>,
    /// The parameter last touched or picked on a track, as automation
    /// stores it.
    shown: std::collections::HashMap<TrackId, ParamTarget>,
}

/// A parameter a lane can show.
#[derive(Clone, Debug, PartialEq)]
pub struct AutomationOption {
    /// Names it among its track's; also what a pick sends back.
    pub label: String,
    pub target: ParamTarget,
    pub automated: bool,
}

/// One stretch of the lane where the patterns' value plays.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AutomationBase {
    pub start_beat: f64,
    pub end_beat: f64,
    pub value: f32,
}

/// What an open lane draws.
#[derive(Clone, Debug, PartialEq)]
pub struct AutomationLaneView {
    pub label: String,
    pub range: (f32, f32),
    pub shape: AutomationShape,
    /// The options of a switch or list, by value from the range's bottom.
    pub choices: Vec<String>,
    pub unit: String,
    /// Stored value to shown value: times `scale`, plus `offset`.
    pub scale: f32,
    pub offset: f32,
    /// The spans being recorded have the id [`RECORDING`].
    pub spans: Vec<AutomationSpan>,
    /// Where no span plays.
    pub base: Vec<AutomationBase>,
}

/// The id of a span still being recorded.
pub const RECORDING: ClipId = ClipId(u64::MAX);

/// An edit of the shown parameter's curve; beats are the timeline's.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AutomationEdit {
    /// Outside automation this automates the whole clip under it, starting
    /// from the pattern's value.
    AddPoint { beat: f64, value: f32 },
    MovePoint { span: ClipId, index: usize, beat: f64, value: f32 },
    /// The last point takes its span along.
    DeletePoint { span: ClipId, index: usize },
    Clear { start: f64, end: f64 },
}

impl App {
    pub fn automation_lane_open(&self, track: usize) -> bool {
        self.track_registry.id_at(track).is_some_and(|id| self.automation_lanes.open.contains(&id))
    }

    pub fn set_automation_lane_open(&mut self, track: usize, open: bool) {
        let Some(id) = self.track_registry.id_at(track) else { return };
        if open {
            self.automation_lanes.open.insert(id);
        } else {
            self.automation_lanes.open.remove(&id);
        }
    }

    /// Show exactly `tracks`' lanes (a project's saved view).
    pub fn restore_automation_lanes(&mut self, tracks: impl IntoIterator<Item = TrackId>) {
        self.automation_lanes = AutomationLanes {
            open: tracks.into_iter().collect(),
            shown: Default::default(),
        };
    }

    /// Have `track`'s lane show `target`, opened or not: a knob was touched
    /// or the parameter picked.
    pub fn show_automation(&mut self, track: usize, target: &ParamTarget) {
        let Some(id) = self.track_registry.id_at(track) else { return };
        let Some(param) = self.automatable_param(track, target) else { return };
        let target = self.stored_automation_target(track, &param);
        self.automation_lanes.shown.insert(id, target);
    }

    /// The parameter `track`'s lane shows: the last one touched or picked,
    /// else one already automated, else a likely one: a macro, a filter's
    /// cutoff, the first that moves smoothly.
    pub fn shown_automation(&self, track: usize) -> Option<ParamTarget> {
        let id = self.track_registry.id_at(track)?;
        (self.automation_lanes.shown.get(&id))
            .filter(|target| self.automatable_param(track, target).is_some())
            .cloned()
            .or_else(|| {
                let options = self.automation_options(track);
                let pick = |wanted: &dyn Fn(&AutomationOption) -> bool| options.iter().find(|option| wanted(option));
                let smooth = |option: &AutomationOption| {
                    self.automatable_param(track, &option.target)
                        .is_some_and(|param| param.shape != AutomationShape::Stepped)
                };
                pick(&|option| option.automated)
                    .or_else(|| pick(&|option| matches!(option.target, ParamTarget::RackMacroParam { .. })))
                    .or_else(|| pick(&|option| smooth(option) && option.label.to_lowercase().contains("cutoff")))
                    .or_else(|| pick(&|option| smooth(option) && !option.label.ends_with(" on")))
                    .or_else(|| pick(&smooth))
                    .or(options.first())
                    .map(|option| option.target.clone())
            })
    }

    /// The parameters automated anywhere in the arrangement.
    pub fn automated_params(&self) -> HashSet<crate::macro_engine::MacroParamKey> {
        let lanes: Vec<_> = self.state.with_committed_arrangement(|arrangement| {
            (arrangement.into_iter().flat_map(|arrangement| &arrangement.automation))
                .map(|lane| (lane.track, lane.target.clone()))
                .collect()
        });
        (lanes.iter())
            .filter_map(|(track, target)| Some(self.automatable_param(*track, target)?.key))
            .collect()
    }

    /// Every parameter of `track` that can be automated, those that are
    /// first. Labels are unique.
    pub fn automation_options(&self, track: usize) -> Vec<AutomationOption> {
        let mut found: Vec<(String, ParamTarget)> = Vec::new();
        {
            let racks = self.state.pattern.rack_tracks.lock().unwrap();
            for rack_macro in racks.get(track).into_iter().flatten().flat_map(|rack| &rack.macros) {
                let target = Self::rack_macro_automation_target(rack_macro.id);
                found.push((rack_macro.name.clone(), target));
            }
        }
        if let Some(instrument) = self.graph.instrument_descriptors.get(track) {
            for (index, param) in instrument.params.iter().enumerate() {
                if let Some(target) = self.instrument_automation_target(track, index) {
                    found.push((param.name.clone(), target));
                }
            }
        }
        for (slot, effect) in self.graph.effect_descriptors.get(track).into_iter().flatten().enumerate() {
            for (index, param) in effect.params.iter().enumerate() {
                if let Some(target) = self.effect_automation_target(track, slot, index) {
                    found.push((format!("{} · {}", effect.name, param.name), target));
                }
            }
        }
        if track < self.tracks.len() {
            let sends = self.buses.iter().filter(|bus| bus.id != crate::sequencer::BusId::MIX);
            let sends = sends.map(|bus| ParamTarget::BusSend { bus: bus.id.0 });
            for target in [ParamTarget::TrackVolume, ParamTarget::TrackPan].into_iter().chain(sends) {
                found.extend(self.mixer_automation_name(&target).map(|name| (name, target)));
            }
        }
        let automated: Vec<_> = self.state.with_committed_arrangement(|arrangement| {
            (arrangement.into_iter().flat_map(|arrangement| &arrangement.automation))
                .filter(|lane| lane.track == track)
                .map(|lane| lane.target.clone())
                .collect()
        });
        let automated: Vec<_> = (automated.iter())
            .filter_map(|target| Some(self.automatable_param(track, target)?.key))
            .collect();
        let mut taken = HashSet::new();
        let mut options: Vec<_> = (found.into_iter())
            .map(|(name, target)| {
                let name = name.replace('_', " ");
                let mut label = name.clone();
                let mut copy = 2;
                while !taken.insert(label.clone()) {
                    label = format!("{name} ({copy})");
                    copy += 1;
                }
                let automated = self
                    .automatable_param(track, &target)
                    .is_some_and(|param| automated.contains(&param.key));
                AutomationOption { label, target, automated }
            })
            .collect();
        options.sort_by_key(|option| !option.automated);
        options
    }

    fn mixer_automation_name(&self, target: &ParamTarget) -> Option<String> {
        match target {
            ParamTarget::TrackVolume => Some("Track volume".to_string()),
            ParamTarget::TrackPan => Some("Track pan".to_string()),
            ParamTarget::BusSend { bus } => (self.buses.iter())
                .find(|entry| entry.id.0 == *bus)
                .map(|entry| format!("Send · {}", entry.name)),
            _ => None,
        }
    }

    /// What `track`'s lane draws; `None` for a track with nothing to
    /// automate. While a take records, `head` is where it has got to.
    pub fn automation_lane_view(&self, track: usize, head: Option<f64>) -> Option<AutomationLaneView> {
        let target = self.shown_automation(track)?;
        let param = self.automatable_param(track, &target)?;
        let target = self.stored_automation_target(track, &param);
        let (name, descriptor) = match &param.target {
            ParamTarget::TrackVolume | ParamTarget::TrackPan | ParamTarget::BusSend { .. } => {
                (self.mixer_automation_name(&param.target)?, None)
            }
            ParamTarget::RackMacroParam { macro_id } => {
                let racks = self.state.pattern.rack_tracks.lock().unwrap();
                let id = RackMacroId::from_index(*macro_id as usize)?;
                (racks.get(track)?.as_ref()?.macros.get(id.index())?.name.clone(), None)
            }
            ParamTarget::EffectParam { slot, .. } => {
                let effect = self.graph.effect_descriptors.get(track)?.get(*slot)?;
                let param = effect.params.get(param.index?)?;
                (format!("{} · {}", effect.name, param.name), Some(param))
            }
            _ => {
                let param = self.graph.instrument_descriptors.get(track)?.params.get(param.index?)?;
                (param.name.clone(), Some(param))
            }
        };
        let choices = descriptor.map_or_else(Vec::new, |param| choices(param));
        let base = self.pattern_values(track, &param.target, param.index);

        // The recorded passes over the stored curve, as Stop will leave them.
        let mut lane = ProjectArrangement::empty(0);
        lane.automation = self.state.with_committed_arrangement(|arrangement| {
            (arrangement.and_then(|arrangement| arrangement.automation_lane(track, &target)))
                .cloned()
                .into_iter()
                .collect()
        });
        // Past every id its pieces can take.
        lane.next_clip_id = 1 << 62;
        for pass in self.recorded_automation().1 {
            if pass.track != track || pass.target != target {
                continue;
            }
            let start = pass.points[0].beat;
            let last = pass.points[pass.points.len() - 1].beat;
            let end = match (pass.released, pass.hold_end) {
                (Some(_), Some(end)) => end,
                _ => head.unwrap_or(last),
            };
            let end = end.max(last).max(start + 1.0 / 64.0);
            let id = lane.write_automation(track, &target, (start, end), pass.curve(end), pass.shape).ok()?;
            for span in lane.automation.iter_mut().flat_map(|lane| &mut lane.spans) {
                if span.id == id {
                    span.id = RECORDING;
                }
            }
        }
        let spans = lane.automation.pop().map_or_else(Vec::new, |lane| lane.spans);
        let base = base.into_iter().flat_map(|base| uncovered(base, &spans)).collect();
        Some(AutomationLaneView {
            label: name.replace('_', " "),
            range: param.range,
            shape: param.shape,
            choices,
            unit: match param.target {
                ParamTarget::TrackVolume => "dB".to_string(),
                ParamTarget::BusSend { .. } => "%".to_string(),
                _ => descriptor.and_then(|param| param.kind.unit()).unwrap_or_default().to_string(),
            },
            scale: match param.target {
                ParamTarget::TrackVolume => FADER_MAX_DB - FADER_MIN_DB,
                ParamTarget::BusSend { .. } => 100.0,
                _ => descriptor.map_or(1.0, |param| param.stored_to_user(1.0)),
            },
            offset: if param.target == ParamTarget::TrackVolume { FADER_MIN_DB } else { 0.0 },
            spans,
            base,
        })
    }

    /// The parameter's value along the timeline with no automation at all:
    /// one stretch per clip, and between clips the value of the one before.
    fn pattern_values(
        &self,
        track: usize,
        target: &ParamTarget,
        index: Option<usize>,
    ) -> Vec<AutomationBase> {
        const SHORTEST_TIMELINE: f64 = 16.0;
        let mixer = matches!(
            target,
            ParamTarget::TrackVolume | ParamTarget::TrackPan | ParamTarget::BusSend { .. }
        );
        let live = match target {
            ParamTarget::TrackVolume | ParamTarget::TrackPan | ParamTarget::BusSend { .. } => {
                (self.state.pattern.track_params.get(track)).map(|params| match target {
                    ParamTarget::TrackVolume => params.get_volume(),
                    ParamTarget::BusSend { bus } => {
                        params.send_amount(crate::sequencer::BusId(*bus)).unwrap_or(0.0)
                    }
                    _ => params.get_pan(),
                })
            }
            ParamTarget::RackMacroParam { macro_id } => {
                let racks = self.state.pattern.rack_tracks.lock().unwrap();
                (racks.get(track).and_then(Option::as_ref))
                    .and_then(|rack| Some(rack.macros.get(*macro_id as usize)?.value))
            }
            ParamTarget::EffectParam { slot, .. } => (index)
                .and_then(|index| Some(self.state.pattern.effect_chains.get(track)?.get(*slot)?.defaults.get(index))),
            _ => index.and_then(|index| {
                Some(self.state.pattern.instrument_slots.get(track)?.defaults.get(index))
            }),
        };
        let Some(live) = live else {
            return Vec::new();
        };
        let (clips, end) = self.state.with_committed_arrangement(|arrangement| {
            arrangement.map_or((Vec::new(), 0.0), |arrangement| {
                (arrangement.track_lanes.get(track).cloned().unwrap_or_default(), arrangement.end_beat)
            })
        });
        let end = clips.iter().map(|clip| clip.end_beat).fold(end.max(SHORTEST_TIMELINE), f64::max);
        let values: Vec<f32> = self.state.with_project_scenes(|scenes| {
            let pool = scenes.track_pools.get(track);
            let playing = (self.state.mirror_device_pattern_id(track, scenes))
                .and_then(|id| pool?.refs(id));
            let stored = |clip: &crate::sequencer::ArrClip| {
                let id = match clip.take_id {
                    Some(take) => *scenes.take_pools.get(track)?.get(TakeId(take))?.chunks.first()?,
                    None => PatternId(clip.pattern_id?),
                };
                // What plays now is edited in place: its stored copy lags.
                let refs = pool?.refs(id)?;
                if playing.is_some_and(|playing| {
                    if mixer { playing.mix == refs.mix } else { playing.patch == refs.patch }
                }) {
                    return Some(live);
                }
                if mixer {
                    let mix = pool?.sounds.mixes.get(&refs.mix)?;
                    return Some(match target {
                        ParamTarget::TrackVolume => mix.volume,
                        ParamTarget::BusSend { bus } => (mix.sends.iter())
                            .find(|send| send.destination.0 == *bus)
                            .map_or(0.0, |send| send.amount),
                        _ => mix.pan,
                    });
                }
                let patch = pool?.patch(id)?;
                match target {
                    ParamTarget::RackMacroParam { macro_id } => {
                        Some(patch.rack_track.as_ref()?.macros.get(*macro_id as usize)?.value)
                    }
                    ParamTarget::EffectParam { slot, .. } => {
                        patch.effect_slots.get(*slot)?.defaults.get(index?).copied()
                    }
                    _ => patch.instrument_slot.defaults.get(index?).copied(),
                }
            };
            clips.iter().map(|clip| stored(clip).unwrap_or(live)).collect()
        });
        let mut line = Vec::new();
        let mut push = |start_beat: f64, end_beat: f64, value: f32| {
            if end_beat > start_beat {
                line.push(AutomationBase { start_beat, end_beat, value });
            }
        };
        let (mut at, mut value) = (0.0, values.first().copied().unwrap_or(live));
        for (clip, &own) in clips.iter().zip(&values) {
            push(at, clip.start_beat, value);
            push(clip.start_beat, clip.end_beat, own);
            (at, value) = (clip.end_beat, own);
        }
        push(at, end, value);
        line
    }

    /// Edit the curve `track`'s lane shows. One undo step.
    pub fn edit_shown_automation(&mut self, track: usize, edit: AutomationEdit) -> Result<(), String> {
        let gone = || "That automation is no longer there".to_string();
        let target = self.shown_automation(track).ok_or_else(gone)?;
        let param = self.automatable_param(track, &target).ok_or_else(gone)?;
        let target = self.stored_automation_target(track, &param);
        let (lo, hi) = param.range;
        let snap = |value: f32| match param.shape {
            AutomationShape::Stepped => (lo + (value - lo).round()).clamp(lo, hi),
            _ => value.clamp(lo, hi),
        };
        let base = match edit {
            AutomationEdit::AddPoint { .. } => {
                self.automation_lane_view(track, None).ok_or_else(gone)?.base
            }
            _ => Vec::new(),
        };
        self.edit_arrangement("Edit automation", move |arrangement, _| {
            if let AutomationEdit::Clear { start, end } = edit {
                return arrangement.occlude_automation_span(track, &target, start, end);
            }
            let lane = (arrangement.automation.iter_mut())
                .find(|lane| lane.track == track && lane.target == target);
            if let AutomationEdit::AddPoint { beat, value } = edit {
                let value = snap(value);
                let span = lane.and_then(|lane| lane.spans.iter_mut().find(|span| {
                    span.start_beat <= beat && beat < span.end_beat
                }));
                if let Some(span) = span {
                    span.shape = param.shape;
                    let point = ScenePushPoint { beat: beat - span.start_beat, value };
                    let at = span.points.partition_point(|other| other.beat <= point.beat);
                    span.points.insert(at, point);
                    return Ok(());
                }
                let under = (base.iter())
                    .find(|base| base.start_beat <= beat && beat < base.end_beat)
                    .ok_or("There is no clip to automate there")?;
                let (start, end) = (under.start_beat, under.end_beat);
                let mut points = vec![ScenePushPoint { beat: beat - start, value }];
                if beat > start {
                    points.insert(0, ScenePushPoint { beat: 0.0, value: snap(under.value) });
                }
                arrangement.write_automation(track, &target, (start, end), points, param.shape)?;
                return Ok(());
            }
            let (AutomationEdit::MovePoint { span: id, index, .. }
            | AutomationEdit::DeletePoint { span: id, index }) = edit
            else {
                unreachable!("adds and clears returned above");
            };
            let span = (lane.into_iter().flat_map(|lane| &mut lane.spans))
                .find(|span| span.id == id && index < span.points.len())
                .ok_or_else(gone)?;
            span.shape = param.shape;
            if let AutomationEdit::MovePoint { beat, value, .. } = edit {
                let before = index.checked_sub(1).map_or(0.0, |before| span.points[before].beat);
                let after = (span.points.get(index + 1))
                    .map_or(span.end_beat - span.start_beat, |after| after.beat);
                let beat = (beat - span.start_beat).clamp(before, after.max(before));
                span.points[index] = ScenePushPoint { beat, value: snap(value) };
                return Ok(());
            }
            if span.points.len() > 1 {
                span.points.remove(index);
                return Ok(());
            }
            let (start, end) = (span.start_beat, span.end_beat);
            arrangement.occlude_automation_span(track, &target, start, end)
        })
    }
}

fn choices(param: &ParamDescriptor) -> Vec<String> {
    match &param.kind {
        crate::effects::ParamKind::Continuous { .. } => Vec::new(),
        crate::effects::ParamKind::Boolean => vec!["Off".into(), "On".into()],
        crate::effects::ParamKind::Enum { labels } => labels.clone(),
    }
}

/// The parts of `base` no span covers.
fn uncovered(base: AutomationBase, spans: &[AutomationSpan]) -> Vec<AutomationBase> {
    let mut parts = Vec::new();
    let mut at = base.start_beat;
    for span in spans.iter().filter(|span| span.end_beat > base.start_beat && span.start_beat < base.end_beat) {
        if span.start_beat > at {
            parts.push(AutomationBase { start_beat: at, end_beat: span.start_beat, ..base });
        }
        at = at.max(span.end_beat);
    }
    if at < base.end_beat {
        parts.push(AutomationBase { start_beat: at, ..base });
    }
    parts
}
