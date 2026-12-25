//! The automation lanes of the arrangement
//! (docs/arrangement-automation-spec.md §6): `track.automation-open`,
//! `automation` and `automation-options`. A lane that is not shown costs
//! nothing; a shown one is read each tick and pushed when it changed.

use super::*;
use sequencer::app::automation_lane::{AutomationLaneView, RECORDING};
use sequencer::sequencer::AutomationShape;

#[derive(Default)]
pub(super) struct AutomationState {
    shown: HashMap<InstanceId, Shown>,
    /// Every track instance with a pushed `automation-open`.
    known: HashSet<InstanceId>,
}

#[derive(Default, PartialEq)]
struct Shown {
    view: Option<AutomationLaneView>,
    /// What the picker's list depends on.
    options_key: Option<OptionsKey>,
}

/// The committed song, and the devices (their shared descriptors).
type OptionsKey = (u64, Vec<(usize, usize)>, Vec<String>);

fn options_key(app: &app::App, track: usize) -> OptionsKey {
    let device = |descriptor: &sequencer::effects::EffectDescriptor| {
        (descriptor.params.as_ptr() as usize, descriptor.params.len())
    };
    let devices = (app.graph.instrument_descriptors.get(track).into_iter().map(device))
        .chain(app.graph.effect_descriptors.get(track).into_iter().flatten().map(device))
        .collect();
    let racks = app.state.pattern.rack_tracks.lock().unwrap();
    let macros = (racks.get(track).into_iter().flatten())
        .flat_map(|rack| rack.macros.iter().map(|rack_macro| rack_macro.name.clone()))
        .chain(app.buses.iter().map(|bus| bus.name.clone()))
        .collect();
    (app.state.committed_song_revision(), devices, macros)
}

fn view_value(view: &AutomationLaneView) -> Value {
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
        ("label", Value::String(view.label.clone())),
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
        let state = &mut self.automation;
        let live: HashSet<InstanceId> = self.track_ids.iter().flatten().copied().collect();
        state.known.retain(|id| live.contains(id));
        state.shown.retain(|id, _| live.contains(id));
        for (track, id) in self.track_ids.iter().enumerate() {
            let Some(id) = *id else { continue };
            let fresh = state.known.insert(id);
            if !app.automation_lane_open(track) {
                if state.shown.remove(&id).is_some() || fresh {
                    pusher.push(id, f::TRACK_AUTOMATION_OPEN, Value::Bool(false));
                    pusher.push(id, f::TRACK_AUTOMATION, Value::Nil);
                }
                continue;
            }
            let opened = !state.shown.contains_key(&id);
            let shown = state.shown.entry(id).or_default();
            let key = options_key(app, track);
            if shown.options_key.as_ref() != Some(&key) {
                let options = app.automation_options(track);
                let options = options.iter().map(|option| {
                    crate::values::map_value([
                        ("label", Value::String(option.label.clone())),
                        ("automated", Value::Bool(option.automated)),
                    ])
                });
                pusher.push(id, f::TRACK_AUTOMATION_OPTIONS, crate::values::list_value(options));
                shown.options_key = Some(key);
            }
            let head = crate::state_values::quantized_pending_head(app);
            let view = app.automation_lane_view(track, head);
            if opened || shown.view != view {
                pusher.push(id, f::TRACK_AUTOMATION, view.as_ref().map_or(Value::Nil, view_value));
                shown.view = view;
            }
            if opened {
                pusher.push(id, f::TRACK_AUTOMATION_OPEN, Value::Bool(true));
            }
        }
    }
}
