//! The automation drawn over an arrangement track's or group's lane
//! (docs/arrangement-automation-spec.md §6): which parameter it shows, what
//! it draws and the edits made in it.
//!
//! The lane draws two layers: the automation itself, and everywhere else the
//! value the clips' patterns hold, derived from them on every read so that
//! editing a pattern moves the line at each place it is used.

use std::collections::HashSet;

use super::App;
use crate::effects::ParamDescriptor;
use crate::macro_engine::ParamScope;
use crate::mixer_volume::{FADER_MAX_DB, FADER_MIN_DB};
use crate::process::ParamTarget;
use crate::sequencer::{
    AutomationShape, AutomationSpan, BusId, ClipId, PatternId, ProjectArrangement,
    ScenePushPoint, TakeId, TrackId,
};

/// Whose lane it is, by an identity that survives reordering.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum LaneOwner {
    Track(TrackId),
    Bus(BusId),
}

/// The shown lanes and the parameter each shows.
#[derive(Default)]
pub struct AutomationLanes {
    open: HashSet<LaneOwner>,
    /// The parameter last touched or picked on a track or group, as
    /// automation stores it.
    shown: std::collections::HashMap<LaneOwner, ParamTarget>,
}

/// A parameter a lane can show.
#[derive(Clone, Debug, PartialEq)]
pub struct AutomationOption {
    /// The device it is on; its name, or the mixer's, unique on the owner.
    pub device: String,
    /// Names it on that device.
    pub name: String,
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
    /// The shown parameter, as its [`AutomationOption`] names it.
    pub target: ParamTarget,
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

/// How far the patterns' line runs in a song shorter than this.
const SHORTEST_TIMELINE: f64 = 16.0;

/// The id of a span still being recorded.
pub const RECORDING: ClipId = ClipId(u64::MAX);

/// An edit of a drawn curve, the shown parameter's or the recorded scene
/// pushes'; beats are the timeline's.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum CurveEdit {
    /// Outside automation this automates the whole clip under it, starting
    /// from the pattern's value.
    AddPoint { beat: f64, value: f32 },
    MovePoint { span: ClipId, index: usize, beat: f64, value: f32 },
    /// The last point takes its span along.
    DeletePoint { span: ClipId, index: usize },
    Clear { start: f64, end: f64 },
}

impl App {
    fn lane_owner(&self, scope: ParamScope) -> Option<LaneOwner> {
        match scope {
            ParamScope::Track(track) => self.track_registry.id_at(track).map(LaneOwner::Track),
            ParamScope::Bus(bus) => Some(LaneOwner::Bus(bus)),
        }
    }

    pub fn automation_lane_open(&self, scope: impl Into<ParamScope>) -> bool {
        (self.lane_owner(scope.into()))
            .is_some_and(|owner| self.automation_lanes.open.contains(&owner))
    }

    pub fn set_automation_lane_open(&mut self, scope: impl Into<ParamScope>, open: bool) {
        let Some(owner) = self.lane_owner(scope.into()) else { return };
        if open {
            self.automation_lanes.open.insert(owner);
        } else {
            self.automation_lanes.open.remove(&owner);
        }
    }

    /// Show exactly the lanes of `tracks` and of the groups `gids` (a
    /// project's saved view).
    pub fn restore_automation_lanes(
        &mut self,
        tracks: impl IntoIterator<Item = TrackId>,
        gids: impl IntoIterator<Item = u64>,
    ) {
        let buses = (gids.into_iter())
            .filter_map(|gid| self.lane_owner(self.group_automation_scope(gid)?));
        let open = tracks.into_iter().map(LaneOwner::Track).chain(buses).collect();
        self.automation_lanes = AutomationLanes { open, shown: Default::default() };
    }

    /// Have `scope`'s lane show `target`, opened or not: a knob was touched
    /// or the parameter picked.
    pub fn show_automation(&mut self, scope: impl Into<ParamScope>, target: &ParamTarget) {
        let scope = scope.into();
        let Some(id) = self.lane_owner(scope) else { return };
        let Some(param) = self.automatable_param(scope, target) else { return };
        let target = self.stored_automation_target(scope, &param);
        self.automation_lanes.shown.insert(id, target);
    }

    /// The parameter `scope`'s lane shows: the last one touched or picked,
    /// else one already automated, else a likely one: a macro, a filter's
    /// cutoff, the first that moves smoothly.
    pub fn shown_automation(&self, scope: impl Into<ParamScope>) -> Option<ParamTarget> {
        let scope = scope.into();
        (self.remembered_automation(scope))
            .or_else(|| self.likely_automation(scope, &self.automation_options(scope)))
    }

    /// The parameter last touched or picked for `scope`'s lane, while it is
    /// there.
    fn remembered_automation(&self, scope: ParamScope) -> Option<ParamTarget> {
        (self.automation_lanes.shown.get(&self.lane_owner(scope)?))
            .filter(|target| self.automatable_param(scope, target).is_some())
            .cloned()
    }

    /// The one of `options` to show when none was asked for: one already
    /// automated, else a fader, a macro, a filter's cutoff, the first that
    /// moves smoothly.
    fn likely_automation(&self, scope: ParamScope, options: &[AutomationOption]) -> Option<ParamTarget> {
        let pick = |wanted: &dyn Fn(&AutomationOption) -> bool| options.iter().find(|option| wanted(option));
        let smooth = |option: &AutomationOption| {
            self.automatable_param(scope, &option.target)
                .is_some_and(|param| param.shape != AutomationShape::Stepped)
        };
        let bus = matches!(scope, ParamScope::Bus(_));
        pick(&|option| option.automated)
            .or_else(|| pick(&|option| bus && option.target == ParamTarget::TrackVolume))
            .or_else(|| pick(&|option| matches!(option.target, ParamTarget::RackMacroParam { .. })))
            .or_else(|| pick(&|option| smooth(option) && option.name.to_lowercase().contains("cutoff")))
            .or_else(|| pick(&|option| smooth(option) && option.name != "on"))
            .or_else(|| pick(&smooth))
            .or(options.first())
            .map(|option| option.target.clone())
    }

    /// Show `scope`'s automation on `device`, by its option name: on its
    /// `param`, else the one shown there now, else a likely one.
    pub fn pick_automation(
        &mut self,
        scope: impl Into<ParamScope>,
        device: &str,
        param: Option<&str>,
    ) -> Result<(), String> {
        let scope = scope.into();
        let mut options = self.automation_options(scope);
        options.retain(|option| option.device == device && param.is_none_or(|param| option.name == param));
        let shown = self.shown_automation(scope).and_then(|target| self.automation_option(scope, &options, &target));
        let target = match shown {
            Some(at) => Some(options[at].target.clone()),
            None => self.likely_automation(scope, &options),
        };
        let target = target.ok_or_else(|| match param {
            Some(param) => format!("no parameter {param} on {device}"),
            None => format!("nothing to automate on {device}"),
        })?;
        self.show_automation(scope, &target);
        self.set_automation_lane_open(scope, true);
        Ok(())
    }

    /// Which of `options` names the parameter `target` does.
    pub fn automation_option(
        &self,
        scope: impl Into<ParamScope>,
        options: &[AutomationOption],
        target: &ParamTarget,
    ) -> Option<usize> {
        let scope = scope.into();
        let key = self.automatable_param(scope, target)?.key;
        (options.iter()).position(|option| {
            self.automatable_param(scope, &option.target).is_some_and(|param| param.key == key)
        })
    }

    /// Everything automated: in the arrangement, or in the take being
    /// recorded.
    pub fn automated_targets(&self) -> Vec<(ParamScope, ParamTarget)> {
        let mut found: Vec<_> = self.state.with_committed_arrangement(|arrangement| {
            (arrangement.into_iter().flat_map(|arrangement| &arrangement.automation))
                .map(|lane| (lane.scope, lane.target.clone()))
                .collect()
        });
        for pass in self.recorded_automation().1 {
            if !found.iter().any(|(scope, target)| *scope == pass.scope && *target == pass.target) {
                found.push((pass.scope, pass.target.clone()));
            }
        }
        found
    }

    /// The parameters of [`Self::automated_targets`].
    pub fn automated_params(&self) -> HashSet<crate::macro_engine::MacroParamKey> {
        (self.automated_targets().iter())
            .filter_map(|(scope, target)| Some(self.automatable_param(*scope, target)?.key))
            .collect()
    }

    /// Every parameter of `scope` that can be automated, device by device in
    /// the order of its chain, the mixer last.
    pub fn automation_options(&self, scope: impl Into<ParamScope>) -> Vec<AutomationOption> {
        let scope = scope.into();
        const MIXER: &str = "Mixer";
        // (device, its name, parameter, target)
        let mut found: Vec<(usize, String, String, ParamTarget)> = Vec::new();
        let effects = 2;
        if let ParamScope::Track(track) = scope {
            let racks = self.state.pattern.rack_tracks.lock().unwrap();
            for rack_macro in racks.get(track).into_iter().flatten().flat_map(|rack| &rack.macros) {
                let target = Self::rack_macro_automation_target(rack_macro.id);
                found.push((0, "Macros".to_string(), rack_macro.name.clone(), target));
            }
            drop(racks);
            if let Some(instrument) = self.graph.instrument_descriptors.get(track) {
                for (index, param) in instrument.params.iter().enumerate() {
                    if let Some(target) = self.instrument_automation_target(track, index) {
                        found.push((1, instrument.name.clone(), param.name.clone(), target));
                    }
                }
            }
        }
        for (slot, effect) in self.effect_chain(scope).into_iter().flatten().enumerate() {
            for (index, param) in effect.params.iter().enumerate() {
                if let Some(target) = self.effect_automation_target(scope, slot, index) {
                    found.push((effects + slot, effect.name.clone(), param.name.clone(), target));
                }
            }
        }
        let mut strip = vec![ParamTarget::TrackVolume];
        if matches!(scope, ParamScope::Track(_)) {
            strip.push(ParamTarget::TrackPan);
            let sends = self.buses.iter().filter(|bus| bus.id != BusId::MIX);
            strip.extend(sends.map(|bus| ParamTarget::BusSend { bus: bus.id.0 }));
        }
        if matches!(scope, ParamScope::Bus(_)) || matches!(scope, ParamScope::Track(track) if track < self.tracks.len()) {
            for target in strip {
                if let Some(name) = self.mixer_automation_name(&target) {
                    found.push((usize::MAX, MIXER.to_string(), name, target));
                }
            }
        }
        let automated = self.automated_params();
        // Two of a name are told apart by a number.
        fn unique<'a, T: std::hash::Hash + Eq>(
            taken: &mut HashSet<(T, String)>,
            of: impl Fn() -> T,
            name: &'a str,
        ) -> String {
            let name = name.replace('_', " ");
            let mut label = name.clone();
            let mut copy = 2;
            while !taken.insert((of(), label.clone())) {
                label = format!("{name} ({copy})");
                copy += 1;
            }
            label
        }
        // The mixer's name is its own whatever a device is called.
        let mut devices = HashSet::from([((), MIXER.to_string())]);
        let mut params = HashSet::new();
        let mut device: Option<(usize, String)> = None;
        (found.into_iter())
            .map(|(at, device_name, name, target)| {
                let label = match &device {
                    Some((last, label)) if *last == at => label.clone(),
                    _ if at == usize::MAX => MIXER.to_string(),
                    _ => unique(&mut devices, || (), &device_name),
                };
                device = Some((at, label.clone()));
                AutomationOption {
                    name: unique(&mut params, || at, &name),
                    device: label,
                    automated: (self.automatable_param(scope, &target))
                        .is_some_and(|param| automated.contains(&param.key)),
                    target,
                }
            })
            .collect()
    }

    fn mixer_automation_name(&self, target: &ParamTarget) -> Option<String> {
        match target {
            ParamTarget::TrackVolume => Some("Volume".to_string()),
            ParamTarget::TrackPan => Some("Pan".to_string()),
            ParamTarget::BusSend { bus } => (self.buses.iter())
                .find(|entry| entry.id.0 == *bus)
                .map(|entry| format!("Send · {}", entry.name)),
            _ => None,
        }
    }

    /// What `scope`'s lane draws; `None` for one with nothing to
    /// automate. While a take records, `head` is where it has got to.
    pub fn automation_lane_view(&self, scope: impl Into<ParamScope>, head: Option<f64>) -> Option<AutomationLaneView> {
        let scope = scope.into();
        self.lane_view(scope, self.shown_automation(scope)?, head)
    }

    /// [`Self::automation_lane_view`] for a caller that holds `scope`'s
    /// options, which are slow to gather.
    pub fn automation_lane_view_among(
        &self,
        scope: ParamScope,
        options: &[AutomationOption],
        head: Option<f64>,
    ) -> Option<AutomationLaneView> {
        let target = self.remembered_automation(scope).or_else(|| self.likely_automation(scope, options))?;
        self.lane_view(scope, target, head)
    }

    fn lane_view(&self, scope: ParamScope, target: ParamTarget, head: Option<f64>) -> Option<AutomationLaneView> {
        let param = self.automatable_param(scope, &target)?;
        let target = self.stored_automation_target(scope, &param);
        let descriptor = match (&param.target, scope) {
            (ParamTarget::EffectParam { slot, .. }, _) => {
                Some(self.effect_chain(scope)?.get(*slot)?.params.get(param.index?)?)
            }
            (ParamTarget::InstrumentParam { .. }, ParamScope::Track(track)) => {
                Some(self.graph.instrument_descriptors.get(track)?.params.get(param.index?)?)
            }
            _ => None,
        };
        let choices = descriptor.map_or_else(Vec::new, |param| choices(param));
        // Only what the values depend on, copied out: they read the scenes,
        // whose lock is not taken under the arrangement's.
        let rack = match scope {
            ParamScope::Track(track) => self.state.with_project_scenes(|scenes| scenes.rack_member_slot(track)),
            ParamScope::Bus(_) => None,
        };
        let mut arranged = ProjectArrangement::empty(0);
        self.state.with_committed_arrangement(|arrangement| {
            let Some(arrangement) = arrangement else { return };
            arranged.end_beat = arrangement.end_beat;
            match scope {
                ParamScope::Track(track) => {
                    arranged.track_lanes = vec![Vec::new(); track + 1];
                    arranged.track_lanes[track] =
                        arrangement.track_lanes.get(track).cloned().unwrap_or_default();
                    let lane = rack.and_then(|(group, _)| arrangement.rack_lanes.get_key_value(&group));
                    arranged.rack_lanes.extend(lane.map(|(group, clips)| (*group, clips.clone())));
                }
                ParamScope::Bus(_) => arranged.scene_lane = arrangement.scene_lane.clone(),
            }
        });
        let base = self.own_values(&arranged, scope, &param);

        // The recorded passes over the stored curve, as Stop will leave them.
        let mut lane = ProjectArrangement::empty(0);
        lane.automation = self.state.with_committed_arrangement(|arrangement| {
            (arrangement.and_then(|arrangement| arrangement.automation_lane(scope, &target)))
                .cloned()
                .into_iter()
                .collect()
        });
        // Past every id its pieces can take.
        lane.next_clip_id = 1 << 62;
        for pass in self.recorded_automation().1 {
            if pass.scope != scope || pass.target != target {
                continue;
            }
            let start = pass.points[0].beat;
            let last = pass.points[pass.points.len() - 1].beat;
            let end = match (pass.released, pass.hold_end) {
                (Some(_), Some(end)) => end,
                _ => head.unwrap_or(last),
            };
            let end = end.max(last).max(start + 1.0 / 64.0);
            let id = lane.write_automation(scope, &target, (start, end), pass.curve(end), pass.shape).ok()?;
            for span in lane.automation.iter_mut().flat_map(|lane| &mut lane.spans) {
                if span.id == id {
                    span.id = RECORDING;
                }
            }
        }
        let spans = lane.automation.pop().map_or_else(Vec::new, |lane| lane.spans);
        let base = base.into_iter().flat_map(|base| uncovered(base, &spans)).collect();
        Some(AutomationLaneView {
            target,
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

    /// What `param` plays along `arrangement` with no automation at all: what
    /// the clips' patterns set, or the scenes for a group's bus.
    pub(super) fn own_values(
        &self,
        arrangement: &ProjectArrangement,
        scope: ParamScope,
        param: &super::automation::AutomatableParam,
    ) -> Vec<AutomationBase> {
        match scope {
            ParamScope::Track(track) => self.pattern_values(arrangement, track, &param.target, param.index),
            ParamScope::Bus(bus) => self.scene_values(arrangement, bus, &param.target, param.index),
        }
    }

    /// [`Self::pattern_values`] for a group's bus: its fader is the
    /// project's, its effects are set per scene.
    fn scene_values(
        &self,
        arrangement: &ProjectArrangement,
        bus: BusId,
        target: &ParamTarget,
        index: Option<usize>,
    ) -> Vec<AutomationBase> {
        let Some(place) = self.buses.iter().position(|entry| entry.id == bus) else {
            return Vec::new();
        };
        let entry = &self.buses[place];
        let end = arrangement.end_beat.max(SHORTEST_TIMELINE);
        let ParamTarget::EffectParam { slot, .. } = target else {
            return vec![AutomationBase { start_beat: 0.0, end_beat: end, value: entry.volume }];
        };
        let live = index
            .and_then(|index| entry.effect_slots.get(*slot)?.defaults.get(index).copied());
        let Some(live) = live else {
            return Vec::new();
        };
        let current = self.state.current_scene_index();
        let changes: Vec<(f64, f32)> = self.state.with_project_scenes(|scenes| {
            let value = |scene: usize| {
                // What plays now is edited in place: its stored copy lags.
                if scene == current {
                    return live;
                }
                (scenes.scenes.get(scene))
                    .and_then(|scene| scene.bus_patterns.iter().find(|saved| saved.id == bus))
                    .and_then(|saved| saved.effect_defaults.get(*slot)?.get(index?).copied())
                    .unwrap_or(live)
            };
            arrangement.scene_lane.iter().map(|event| (event.start_beat, value(event.scene))).collect()
        });
        let mut line: Vec<AutomationBase> = Vec::new();
        let first = changes.first().map_or(live, |(_, value)| *value);
        for (beat, value) in std::iter::once((0.0, first)).chain(changes) {
            match line.last_mut() {
                Some(last) if last.value == value => continue,
                Some(last) => last.end_beat = beat,
                None => {}
            }
            line.push(AutomationBase { start_beat: beat, end_beat: end, value });
        }
        line.retain(|base| base.end_beat > base.start_beat);
        line
    }

    /// The parameter's value along the timeline with no automation at all:
    /// one stretch per clip, and between clips the value of the one before.
    fn pattern_values(
        &self,
        arrangement: &ProjectArrangement,
        track: usize,
        target: &ParamTarget,
        index: Option<usize>,
    ) -> Vec<AutomationBase> {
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
        // (start, end, pattern): the track's own clips, and its rack's where
        // it has none.
        let clips: Vec<(f64, f64, Option<PatternId>)> = self.state.with_project_scenes(|scenes| {
            let pattern = |clip: &crate::sequencer::ArrClip| match clip.take_id {
                Some(take) => scenes.take_pools.get(track)?.get(TakeId(take))?.chunks.first().copied(),
                None => clip.pattern_id.map(PatternId),
            };
            let mut clips: Vec<_> = (arrangement.track_lanes.get(track).into_iter().flatten())
                .map(|clip| (clip.start_beat, clip.end_beat, pattern(clip)))
                .collect();
            let own = clips.clone();
            if let Some((group, member)) = scenes.rack_member_slot(track) {
                for clip in arrangement.rack_lanes.get(&group).into_iter().flatten() {
                    let cell = scenes.rack_clip_cell(group, clip.rack_clip, member);
                    if cell.is_none() {
                        continue;
                    }
                    let own = own.iter().map(|&(start, end, _)| (start, end));
                    let free = gaps((clip.start_beat, clip.end_beat), own);
                    clips.extend(free.into_iter().map(|(start, end)| (start, end, cell)));
                }
                clips.sort_by(|a, b| a.0.total_cmp(&b.0));
            }
            clips
        });
        let end = clips.iter().map(|clip| clip.1).fold(arrangement.end_beat.max(SHORTEST_TIMELINE), f64::max);
        let values: Vec<f32> = self.state.with_project_scenes(|scenes| {
            let pool = scenes.track_pools.get(track);
            let playing = (self.state.mirror_device_pattern_id(track, scenes))
                .and_then(|id| pool?.refs(id));
            let stored = |id: Option<PatternId>| {
                let id = id?;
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
            clips.iter().map(|clip| stored(clip.2).unwrap_or(live)).collect()
        });
        let mut line = Vec::new();
        let mut push = |start_beat: f64, end_beat: f64, value: f32| {
            if end_beat > start_beat {
                line.push(AutomationBase { start_beat, end_beat, value });
            }
        };
        let (mut at, mut value) = (0.0, values.first().copied().unwrap_or(live));
        for (&(from, to, _), &own) in clips.iter().zip(&values) {
            push(at, from, value);
            push(from, to, own);
            (at, value) = (to, own);
        }
        push(at, end, value);
        line
    }

    /// Edit the curve `scope`'s lane shows. One undo step.
    pub fn edit_shown_automation(&mut self, scope: impl Into<ParamScope>, edit: CurveEdit) -> Result<(), String> {
        let scope = scope.into();
        let gone = || "That automation is no longer there".to_string();
        let target = self.shown_automation(scope).ok_or_else(gone)?;
        let param = self.automatable_param(scope, &target).ok_or_else(gone)?;
        let target = self.stored_automation_target(scope, &param);
        let (lo, hi) = param.range;
        let snap = |value: f32| match param.shape {
            AutomationShape::Stepped => (lo + (value - lo).round()).clamp(lo, hi),
            _ => value.clamp(lo, hi),
        };
        let base = match edit {
            CurveEdit::AddPoint { .. } => {
                self.automation_lane_view(scope, None).ok_or_else(gone)?.base
            }
            _ => Vec::new(),
        };
        self.edit_arrangement("Edit automation", move |arrangement, _| {
            if let CurveEdit::Clear { start, end } = edit {
                return arrangement.occlude_automation_span(scope, &target, start, end);
            }
            let lane = (arrangement.automation.iter_mut())
                .find(|lane| lane.scope == scope && lane.target == target);
            if let CurveEdit::AddPoint { beat, value } = edit {
                let value = snap(value);
                let span = lane.and_then(|lane| lane.spans.iter_mut().find(|span| {
                    span.start_beat <= beat && beat < span.end_beat
                }));
                if let Some(span) = span {
                    span.shape = param.shape;
                    span.insert_point(beat, value);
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
                arrangement.write_automation(scope, &target, (start, end), points, param.shape)?;
                return Ok(());
            }
            let (CurveEdit::MovePoint { span: id, index, .. }
            | CurveEdit::DeletePoint { span: id, index }) = edit
            else {
                unreachable!("adds and clears returned above");
            };
            let span = (lane.into_iter().flat_map(|lane| &mut lane.spans))
                .find(|span| span.id == id && index < span.points.len())
                .ok_or_else(gone)?;
            span.shape = param.shape;
            if let CurveEdit::MovePoint { beat, value, .. } = edit {
                span.move_point(index, beat, snap(value));
                return Ok(());
            }
            if span.points.len() > 1 {
                span.points.remove(index);
                return Ok(());
            }
            let (start, end) = (span.start_beat, span.end_beat);
            arrangement.occlude_automation_span(scope, &target, start, end)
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
    let spans = spans.iter().map(|span| (span.start_beat, span.end_beat));
    (gaps((base.start_beat, base.end_beat), spans).into_iter())
        .map(|(start_beat, end_beat)| AutomationBase { start_beat, end_beat, ..base })
        .collect()
}

/// What `spans`, in time order, leave free of `start..end`.
fn gaps((start, end): (f64, f64), spans: impl Iterator<Item = (f64, f64)>) -> Vec<(f64, f64)> {
    let mut free = Vec::new();
    let mut at = start;
    for (from, to) in spans.filter(|span| span.1 > start && span.0 < end) {
        if from > at {
            free.push((at, from));
        }
        at = at.max(to);
    }
    if at < end {
        free.push((at, end));
    }
    free
}
