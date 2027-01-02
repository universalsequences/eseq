//! The automation shown in the arrangement
//! (docs/arrangement-automation-spec.md §6): `automation-open`,
//! `automation` and `automation-options` of a track or a group. The options
//! are read again when a device or what is automated changed; a shown curve
//! each tick, and pushed when it changed.

use super::*;
use sequencer::app::automation_lane::{AutomationLaneView, AutomationOption, RECORDING};
use sequencer::process::ParamTarget;
use sequencer::macro_engine::ParamScope;
use sequencer::sequencer::{AutomationShape, BusId};

/// Where a lane is pushed: a track's fields or a group's.
struct LaneFields {
    open: FieldKey,
    lane: FieldKey,
    options: FieldKey,
}

const TRACK_LANE: LaneFields = LaneFields {
    open: f::TRACK_AUTOMATION_OPEN,
    lane: f::TRACK_AUTOMATION,
    options: f::TRACK_AUTOMATION_OPTIONS,
};

const GROUP_LANE: LaneFields = LaneFields {
    open: f::GROUP_AUTOMATION_OPEN,
    lane: f::GROUP_AUTOMATION,
    options: f::GROUP_AUTOMATION_OPTIONS,
};

#[derive(Default)]
pub(super) struct AutomationState {
    owners: HashMap<InstanceId, Owner>,
    /// What is automated, as of this song revision and this many recorded
    /// moves.
    automated: Vec<(ParamScope, ParamTarget)>,
    automated_at: Option<(u64, usize)>,
}

#[derive(Default)]
struct Owner {
    open: bool,
    view: Option<AutomationLaneView>,
    options: Vec<AutomationOption>,
    options_key: Option<OptionsKey>,
    /// A group's `automation-overridden`.
    overridden: bool,
}

/// What the options depend on: a hash of the devices and of the names from
/// elsewhere, and which parameters are automated.
type OptionsKey = (u64, Vec<ParamTarget>);

fn options_key(app: &app::App, scope: ParamScope, automated: &[(ParamScope, ParamTarget)]) -> OptionsKey {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    let mut device = |descriptor: &sequencer::effects::EffectDescriptor| {
        (descriptor.params.as_ptr() as usize, descriptor.params.len()).hash(&mut hasher);
        descriptor.name.hash(&mut hasher);
    };
    match scope {
        ParamScope::Track(track) => {
            app.graph.instrument_descriptors.get(track).into_iter().for_each(&mut device);
            app.graph.effect_descriptors.get(track).into_iter().flatten().for_each(&mut device);
            let racks = app.state.pattern.rack_tracks.lock().unwrap();
            for rack_macro in racks.get(track).into_iter().flatten().flat_map(|rack| &rack.macros) {
                rack_macro.name.hash(&mut hasher);
            }
            for bus in &app.buses {
                (bus.id.0, &bus.name).hash(&mut hasher);
            }
        }
        ParamScope::Bus(bus) => {
            let bus = app.buses.iter().find(|entry| entry.id == bus);
            bus.into_iter().flat_map(|bus| &bus.effect_descriptors).for_each(device);
        }
    }
    let automated = automated.iter().filter(|(on, _)| *on == scope);
    (hasher.finish(), automated.map(|(_, target)| target.clone()).collect())
}

/// The options by device: `:device`, its `:params` and which of them are
/// `:automated`.
fn options_value(options: &[AutomationOption]) -> Value {
    use crate::values::{list_value, map_value};
    list_value(options.chunk_by(|a, b| a.device == b.device).map(|params| {
        let automated = (params.iter().enumerate()).filter(|(_, param)| param.automated);
        map_value([
            ("device", Value::String(params[0].device.clone())),
            ("params", list_value(params.iter().map(|param| Value::String(param.name.clone())))),
            ("automated", list_value(automated.map(|(index, _)| number(index as f64)))),
        ])
    }))
}

fn view_value(view: &AutomationLaneView, shown: &AutomationOption) -> Value {
    use crate::values::{list_value, map_value};
    let keyword = |name: &str| Value::Keyword(name.to_string());
    let spans = view.spans.iter().map(|span| {
        let points = (span.points.iter()).map(|point| {
            list_value([number(span.start_beat + point.beat), number(point.value as f64)])
        });
        map_value([
            ("id", number(span.id.0 as f64)),
            ("start", number(span.start_beat)),
            ("end", number(span.end_beat)),
            ("recording", Value::Bool(span.id == RECORDING)),
            ("points", list_value(points)),
        ])
    });
    let base = view.base.iter().map(|base| {
        list_value([number(base.start_beat), number(base.end_beat), number(base.value as f64)])
    });
    map_value([
        ("device", Value::String(shown.device.clone())),
        ("param", Value::String(shown.name.clone())),
        ("min", number(view.range.0 as f64)),
        ("max", number(view.range.1 as f64)),
        ("shape", keyword(match view.shape {
            AutomationShape::Linear => "linear",
            AutomationShape::Exponential => "log",
            AutomationShape::Cubic => "cube",
            AutomationShape::Stepped => "stepped",
        })),
        ("choices", list_value(view.choices.iter().cloned().map(Value::String))),
        ("unit", Value::String(view.unit.clone())),
        ("scale", number(view.scale as f64)),
        ("offset", number(view.offset as f64)),
        ("spans", list_value(spans)),
        ("base", list_value(base)),
    ])
}

impl HostKinds {
    pub(super) fn sync_automation_lanes(&mut self, pusher: &mut Pusher<'_>, app: &app::App) {
        let tracks = (self.track_ids.iter().enumerate())
            .filter_map(|(track, id)| Some(((*id)?, ParamScope::Track(track), &TRACK_LANE)));
        let groups = app.groups.iter().filter_map(|group| {
            let id = self.groups.get(&group.id).copied()?;
            Some((id, ParamScope::Bus(BusId(group.bus_id)), &GROUP_LANE))
        });
        let lanes: Vec<_> = tracks.chain(groups).collect();
        let state = &mut self.automation;
        let at = (app.state.committed_song_revision(), app.recorded_automation().1.len());
        if state.automated_at != Some(at) {
            state.automated = app.automated_targets();
            state.automated_at = Some(at);
        }
        let live: HashSet<InstanceId> = lanes.iter().map(|(id, ..)| *id).collect();
        state.owners.retain(|id, _| live.contains(id));
        let head = crate::state_values::quantized_pending_head(app);
        for (id, scope, fields) in lanes {
            let fresh = !state.owners.contains_key(&id);
            let owner = state.owners.entry(id).or_default();
            if matches!(scope, ParamScope::Bus(_)) {
                let by_hand = app.automation_overridden(scope);
                if fresh || owner.overridden != by_hand {
                    pusher.push(id, f::GROUP_AUTOMATION_OVERRIDDEN, Value::Bool(by_hand));
                    owner.overridden = by_hand;
                }
            }
            let key = options_key(app, scope, &state.automated);
            let renamed = owner.options_key.as_ref() != Some(&key);
            if renamed {
                let options = app.automation_options(scope);
                if fresh || options != owner.options {
                    pusher.push(id, fields.options, options_value(&options));
                }
                owner.options = options;
                owner.options_key = Some(key);
            }
            let open = app.automation_lane_open(scope);
            let view = open.then(|| app.automation_lane_view_among(scope, &owner.options, head)).flatten();
            if fresh || owner.view != view || (renamed && view.is_some()) {
                let shown = view.as_ref().and_then(|view| {
                    let at = app.automation_option(scope, &owner.options, &view.target)?;
                    Some(view_value(view, &owner.options[at]))
                });
                pusher.push(id, fields.lane, shown.unwrap_or(Value::Nil));
                owner.view = view;
            }
            if fresh || owner.open != open {
                pusher.push(id, fields.open, Value::Bool(open));
                owner.open = open;
            }
        }
    }
}
