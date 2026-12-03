//! The agent's project tools, served in the running app: read the mixer,
//! write a snapshot for an offline render, and add, remove and set mix
//! effects and faders. Every edit goes through the path the user's own
//! gesture takes, so it is an ordinary undo step and the views follow.
//!
//! The pane's per-frame publish has no project in reach. It parks project
//! requests here and queues [`SERVE_COMMAND`]; the host command dispatcher,
//! which holds the app, then serves them.

use std::cell::RefCell;
use std::path::Path;
use std::sync::atomic::Ordering;

use serde_json::{json, Value as Json};

use sequencer::agent::harness::project_tools::{param_row, param_rows, DEFAULT_SCENE_BARS};
use sequencer::agent::harness::{LiveRequest, MixTarget, ProjectAction, RenderSection};
use sequencer::effects::{EffectDescriptor, ParamKind};
use sequencer::mixer_volume::{db_to_fader, fader_to_db, FADER_MAX_DB, FADER_MIN_DB};
use sequencer::sequencer::{ArrClip, BusId, ModDestination, ProjectArrangement, StepParam, Timebase, TrackOutput, MAX_STEPS};

use crate::*;

/// The host command that serves the parked requests.
pub(crate) const SERVE_COMMAND: &str = "agent-pane-project";

thread_local! {
    /// Project requests taken off the session, waiting for the dispatcher.
    static PARKED: RefCell<Vec<LiveRequest>> = const { RefCell::new(Vec::new()) };
}

/// Park `request` for the dispatcher and ask it to run.
pub(super) fn park(editor: &mut Editor, request: LiveRequest) {
    PARKED.with(|parked| parked.borrow_mut().push(request));
    editor.runtime_mut().enqueue_host_command(eseqlisp::host::HostCommand::Custom {
        name: SERVE_COMMAND.to_string(),
        payload: Value::Nil,
    });
}

/// Serve every parked request, in order.
pub(crate) fn serve_parked(app: &mut app::App, editor: &mut Editor, ctx: &mut LoopCtx<'_>) {
    let requests = PARKED.with(|parked| std::mem::take(&mut *parked.borrow_mut()));
    for request in requests {
        let result = match &request.action {
            sequencer::agent::harness::LiveAction::Project(action) => {
                serve(app, editor, ctx, action).map(|value| value.to_string())
            }
            sequencer::agent::harness::LiveAction::ReadUi => super::ui_edit::read_ui(app, ctx),
            sequencer::agent::harness::LiveAction::EditUi { ui_source, revert } => {
                super::ui_edit::edit_ui(app, editor, ctx, ui_source.as_deref(), *revert)
            }
            _ => Err("not a project request".to_string()),
        };
        request.reply(result);
    }
}

fn round(value: f64, places: i32) -> f64 {
    let scale = 10f64.powi(places);
    (value * scale).round() / scale
}

fn fader_db(fader: f32) -> f64 {
    round(fader_to_db(fader) as f64, 1)
}

fn bus_number(app: &app::App, id: BusId) -> Option<usize> {
    app.buses.iter().position(|bus| bus.id == id).map(|index| index + 1)
}

/// What a channel's output feeds, as the agent reads it.
fn output_label(app: &app::App, bus: Option<u64>, none: bool) -> Json {
    match bus {
        _ if none => json!("none"),
        Some(id) => match bus_number(app, BusId(id)) {
            Some(number) => json!({ "bus": number }),
            None => json!("mix"),
        },
        None => json!("mix"),
    }
}

/// The loaded effects of a track, as (slot, descriptor).
fn track_effects(app: &app::App, track: usize) -> Vec<(usize, EffectDescriptor)> {
    let Some(chain) = app.state.pattern.effect_chains.get(track) else { return Vec::new() };
    let descriptors = app.graph.effect_descriptors.get(track);
    chain
        .iter()
        .enumerate()
        .filter(|(_, slot)| slot.node_id.load(Ordering::Relaxed) != 0)
        .filter_map(|(index, _)| Some((index, descriptors?.get(index)?.clone())))
        .collect()
}

/// The loaded effects of a bus, as (slot, descriptor).
fn bus_effects(app: &app::App, bus: usize) -> Vec<(usize, EffectDescriptor)> {
    let Some(bus) = app.buses.get(bus) else { return Vec::new() };
    bus.effect_slots
        .iter()
        .enumerate()
        .filter(|(_, slot)| slot.node_id != 0)
        .filter_map(|(index, _)| Some((index, bus.effect_descriptors.get(index)?.clone())))
        .collect()
}

fn effects_of(app: &app::App, target: MixTarget) -> Vec<(usize, EffectDescriptor)> {
    match target {
        MixTarget::Track(track) => track_effects(app, track),
        MixTarget::Bus(bus) => bus_effects(app, bus),
    }
}

/// The values of the effect in `slot`, one per descriptor parameter.
fn effect_values(app: &app::App, target: MixTarget, slot: usize, count: usize) -> Vec<f32> {
    match target {
        MixTarget::Track(track) => {
            let state = &app.state.pattern.effect_chains[track][slot];
            (0..count).map(|index| state.defaults.get(index)).collect()
        }
        MixTarget::Bus(bus) => {
            let defaults = &app.buses[bus].effect_slots[slot].defaults;
            (0..count).map(|index| defaults.get(index).copied().unwrap_or(0.0)).collect()
        }
    }
}

fn target_name(app: &app::App, target: MixTarget) -> Result<String, String> {
    match target {
        MixTarget::Track(track) => app
            .tracks
            .get(track)
            .map(|name| format!("track {} ({name})", track + 1))
            .ok_or_else(|| format!("there is no track {}: the project has {}", track + 1, app.tracks.len())),
        MixTarget::Bus(bus) => app
            .buses
            .get(bus)
            .map(|state| format!("bus {} ({})", bus + 1, state.name))
            .ok_or_else(|| format!("there is no bus {}: the project has {}", bus + 1, app.buses.len())),
    }
}

/// The descriptor of the effect in `slot` of `target`, or why there is none.
fn effect_at(app: &app::App, target: MixTarget, slot: usize) -> Result<EffectDescriptor, String> {
    let channel = target_name(app, target)?;
    let effects = effects_of(app, target);
    effects.iter().find(|(index, _)| *index == slot).map(|(_, descriptor)| descriptor.clone()).ok_or_else(|| {
        let have: Vec<String> = effects.iter().map(|(index, descriptor)| format!("{} {}", index + 1, descriptor.name)).collect();
        if have.is_empty() {
            format!("{channel} has no effects")
        } else {
            format!("{channel} has no effect in slot {}; it has: {}", slot + 1, have.join(", "))
        }
    })
}

fn effect_list(app: &app::App, target: MixTarget) -> Vec<Json> {
    effects_of(app, target)
        .iter()
        .map(|(slot, descriptor)| {
            let values = effect_values(app, target, *slot, descriptor.params.len());
            let enabled = descriptor.params.iter().position(|param| param.name == "enabled").map(|index| values[index] >= 0.5);
            let mut row = json!({ "slot": slot + 1, "name": descriptor.name });
            if let Some(enabled) = enabled {
                row["enabled"] = json!(enabled);
            }
            row
        })
        .collect()
}

fn mixer(app: &app::App) -> Json {
    let tracks: Vec<Json> = (0..app.tracks.len())
        .map(|track| {
            let params = &app.state.pattern.track_params[track];
            let (output, none) = match params.output() {
                TrackOutput::Mix => (None, false),
                TrackOutput::Bus(id) => (Some(id.0), false),
                TrackOutput::None => (None, true),
            };
            let sends: Vec<Json> = params
                .sends()
                .iter()
                .filter(|send| send.amount > 0.0)
                .filter_map(|send| Some(json!({ "bus": bus_number(app, send.destination)?, "amount": round(send.amount as f64, 3) })))
                .collect();
            json!({
                "track": track + 1,
                "name": app.tracks[track],
                "volume_db": fader_db(params.get_volume()),
                "pan": round(params.get_pan() as f64, 2),
                "transpose_semitones": round(base_note_offset(app, track, None) as f64, 2),
                "mute": params.mute.load(Ordering::Relaxed),
                "output": output_label(app, output, none),
                "sends": sends,
                "effects": effect_list(app, MixTarget::Track(track)),
            })
        })
        .enumerate()
        .map(|(track, mut row): (usize, Json)| {
            // A rack keeps its instruments on pads: name them, so the
            // instrument tools can be pointed at one.
            if let Some(pads) = rack_pads(app, track) {
                row["rack_pads"] = json!(pads.iter().map(|(slot, name)| json!({ "pad": slot + 1, "instrument": name })).collect::<Vec<_>>());
            }
            row
        })
        .collect();
    let buses: Vec<Json> = app
        .buses
        .iter()
        .enumerate()
        .map(|(index, bus)| {
            json!({
                "bus": index + 1,
                "name": bus.name,
                "volume_db": fader_db(bus.volume),
                "mute": bus.mute,
                "output": output_label(app, bus.output.destination(), false),
                "effects": effect_list(app, MixTarget::Bus(index)),
            })
        })
        .collect();
    json!({
        "tracks": tracks,
        "buses": buses,
        "scenes": app.state.scene_count(),
        "current_scene": app.state.current_scene_index() + 1,
        "note": "Effect settings and faders are stored per scene: an edit is heard in the current scene.",
    })
}

/// Redraw what shows effects and the mixer after an agent edit.
fn refresh(app: &app::App, editor: &mut Editor, ctx: &LoopCtx<'_>, bus: bool) {
    if bus {
        app.publish_bus_effect_runtime();
        *ctx.shared.bus_state.lock().unwrap() = app.buses.clone();
    }
    ctx.shared.fx_epoch.fetch_add(1, Ordering::Relaxed);
    ctx.shared.ui_epoch.fetch_add(1, Ordering::Relaxed);
    editor.runtime_mut().run_reactive_cycle();
    editor.refresh_runtime_side_effects();
    editor.mark_needs_redraw();
}

fn add_effect(app: &mut app::App, target: MixTarget, name: &str) -> Result<Json, String> {
    let channel = target_name(app, target)?;
    let canonical = sequencer::effects::builtin_effect_names()
        .into_iter()
        .find(|known| known.eq_ignore_ascii_case(name))
        .ok_or_else(|| format!("no built-in effect named `{name}`; describe_effect lists them"))?;
    let slot = match target {
        MixTarget::Track(track) => {
            app.apply_recorded_track_effect_chain_mutation(track, "Add audio effect", |app| app.add_builtin_effect_sync(track, canonical))?
        }
        MixTarget::Bus(bus) => {
            app.apply_recorded_bus_effect_chain_mutation(bus, "Add bus effect", |app| app.add_builtin_bus_effect_sync(bus, canonical))?
        }
    };
    let descriptor = effect_at(app, target, slot)?;
    let values = effect_values(app, target, slot, descriptor.params.len());
    Ok(json!({
        "added": canonical,
        "to": channel,
        "slot": slot + 1,
        "params": param_rows(&descriptor, Some(&values)),
    }))
}

fn remove_effect(app: &mut app::App, target: MixTarget, slot: usize) -> Result<Json, String> {
    let descriptor = effect_at(app, target, slot)?;
    let channel = target_name(app, target)?;
    match target {
        MixTarget::Track(track) => app.apply_recorded_track_effect_chain_mutation(track, "Delete audio effect", |app| {
            app.graph_controller().delete_custom_effect_slot(track, slot)
        })?,
        MixTarget::Bus(bus) => {
            app.apply_recorded_bus_effect_chain_mutation(bus, "Delete bus effect", |app| app.delete_bus_effect_slot(bus, slot))?
        }
    }
    Ok(json!({ "removed": descriptor.name, "from": channel, "effects": effect_list(app, target) }))
}

/// The stored value `given` means for parameter `index`: a number in range,
/// or a choice's label.
fn param_value(descriptor: &EffectDescriptor, index: usize, given: &Json) -> Result<f32, String> {
    let param = &descriptor.params[index];
    let value = match (&param.kind, given) {
        (ParamKind::Enum { labels }, Json::String(label)) => labels
            .iter()
            .position(|known| known.eq_ignore_ascii_case(label.trim()))
            .map(|position| position as f32)
            .ok_or_else(|| format!("`{}` is one of: {}", param.name, labels.join(", ")))?,
        (ParamKind::Boolean, Json::Bool(on)) => f32::from(u8::from(*on)),
        (_, Json::Bool(on)) => f32::from(u8::from(*on)),
        (_, given) => given.as_f64().ok_or_else(|| format!("`{}` needs a number", param.name))? as f32,
    };
    if !value.is_finite() {
        return Err(format!("`{}` needs a finite number", param.name));
    }
    if value < param.min || value > param.max {
        return Err(format!("`{}` is {} to {}, not {value}", param.name, param.min, param.max));
    }
    Ok(value)
}

fn set_effect_params(app: &mut app::App, target: MixTarget, slot: usize, params: &[(String, Json)]) -> Result<Json, String> {
    let descriptor = effect_at(app, target, slot)?;
    // Resolve everything first: a bad name or value changes nothing.
    let mut resolved = Vec::new();
    for (name, given) in params {
        let index = descriptor
            .params
            .iter()
            .position(|param| param.name.eq_ignore_ascii_case(name.trim()) && param.host_control.is_none())
            .ok_or_else(|| {
                let names: Vec<&str> = descriptor.params.iter().filter(|param| param.host_control.is_none()).map(|param| param.name.as_str()).collect();
                format!("{} has no parameter `{name}`; it has: {}", descriptor.name, names.join(", "))
            })?;
        resolved.push((index, param_value(&descriptor, index, given)?));
    }
    let before = effect_values(app, target, slot, descriptor.params.len());
    for &(index, value) in &resolved {
        match target {
            MixTarget::Track(track) => {
                app::edit::try_apply_command(app, app::AppCommand::SetEffectParam { track, slot_idx: slot, param_idx: index, value })
                    .map_err(|error| format!("`{}` was not set: {error:?}", descriptor.params[index].name))?;
            }
            MixTarget::Bus(bus) => app.apply_recorded_bus_effect_value_mutation(
                bus,
                slot,
                "Set bus effect parameter",
                format!("param:{index}"),
                |app| app.set_bus_effect_param(bus, slot, index, value),
            )?,
        }
    }
    let after = effect_values(app, target, slot, descriptor.params.len());
    let changed: Vec<Json> = resolved
        .iter()
        .map(|&(index, _)| {
            let mut row = param_row(&descriptor, index, Some(after[index]));
            row["was"] = param_row(&descriptor, index, Some(before[index]))["value"].clone();
            row.as_object_mut().map(|row| {
                row.remove("default");
                row.remove("options");
            });
            row
        })
        .collect();
    Ok(json!({ "effect": descriptor.name, "on": target_name(app, target)?, "slot": slot + 1, "set": changed }))
}

fn set_volume(app: &mut app::App, target: MixTarget, db: f64) -> Result<Json, String> {
    let channel = target_name(app, target)?;
    if db < FADER_MIN_DB as f64 || db > FADER_MAX_DB as f64 {
        return Err(format!("a fader is {FADER_MIN_DB} to {FADER_MAX_DB} dB, not {db}"));
    }
    let value = db_to_fader(db as f32);
    let (was, command) = match target {
        MixTarget::Track(track) => {
            (app.state.pattern.track_params[track].get_volume(), app::AppCommand::SetTrackVolume { track, value })
        }
        MixTarget::Bus(bus) => (app.buses[bus].volume, app::AppCommand::SetBusVolume { bus: app.buses[bus].id, value }),
    };
    app::edit::try_apply_command(app, command).map_err(|error| format!("the fader was not set: {error:?}"))?;
    let now = match target {
        MixTarget::Track(track) => app.state.pattern.track_params[track].get_volume(),
        MixTarget::Bus(bus) => app.buses[bus].volume,
    };
    Ok(json!({ "on": channel, "volume_db": fader_db(now), "was": fader_db(was) }))
}

/// The pads of a rack track that hold an instrument: (slot, instrument id).
fn rack_pads(app: &app::App, track: usize) -> Option<Vec<(usize, String)>> {
    let racks = app.state.pattern.rack_tracks.lock().unwrap();
    let rack = racks.get(track)?.as_ref()?;
    Some(
        rack.slots
            .iter()
            .enumerate()
            .filter_map(|(slot, pad)| {
                let descriptor = app.rack_slot_descriptor(pad)?;
                let name = pad
                    .track_sound_state
                    .engine_id
                    .and_then(|id| app.editor.engine_registry.get(id).map(|engine| engine.name.clone()))
                    .unwrap_or_else(|| descriptor.name.clone());
                Some((slot, name))
            })
            .collect(),
    )
}

/// A copy of pad `slot` of rack track `track`.
fn rack_pad(app: &app::App, track: usize, slot: usize) -> Option<sequencer::sequencer::RackSlotSnapshot> {
    app.state.pattern.rack_tracks.lock().unwrap().get(track)?.as_ref()?.slots.get(slot).cloned()
}

/// Where the instrument a tool means lives: the track itself, or one pad
/// (slot) of a rack track. `pad` is what the caller asked for; a rack with a
/// single instrument needs none.
fn instrument_place(app: &app::App, track: usize, pad: Option<usize>) -> Result<Option<usize>, String> {
    let channel = target_name(app, MixTarget::Track(track))?;
    let Some(pads) = rack_pads(app, track) else {
        return match pad {
            Some(_) => Err(format!("{channel} is not a rack: leave `pad` out")),
            None => Ok(None),
        };
    };
    let listed = || pads.iter().map(|(slot, name)| format!("{} {name}", slot + 1)).collect::<Vec<_>>().join(", ");
    match pad {
        Some(slot) if pads.iter().any(|(known, _)| *known == slot) => Ok(Some(slot)),
        Some(slot) => Err(format!("{channel} has no instrument on pad {}; its pads are: {}", slot + 1, listed())),
        None if pads.len() == 1 => Ok(Some(pads[0].0)),
        None if pads.is_empty() => Err(format!("{channel} is a rack with no instruments on its pads")),
        None => Err(format!("{channel} is a rack with several instruments: say which with `pad`: {}", listed())),
    }
}

fn base_note_offset(app: &app::App, track: usize, place: Option<usize>) -> f32 {
    match place {
        Some(slot) => rack_pad(app, track, slot).map_or(0.0, |pad| pad.instrument_base_note_offset),
        None => f32::from_bits(app.state.pattern.instrument_base_note_offsets[track].load(Ordering::Relaxed)),
    }
}

/// The base note control's range, in semitones.
const TRANSPOSE_RANGE: f64 = 48.0;

fn transpose(app: &mut app::App, track: usize, pad: Option<usize>, semitones: f64) -> Result<Json, String> {
    let channel = target_name(app, MixTarget::Track(track))?;
    if semitones.abs() > TRANSPOSE_RANGE {
        return Err(format!("a track is transposed by -{TRANSPOSE_RANGE} to {TRANSPOSE_RANGE} semitones, not {semitones}"));
    }
    let place = instrument_place(app, track, pad)?;
    let was = base_note_offset(app, track, place);
    let value = semitones as f32;
    let command = match place {
        Some(slot_idx) => app::AppCommand::SetRackSlotBaseNoteOffset { track, slot_idx, value },
        None => app::AppCommand::SetInstrumentBaseNoteOffset { track, value },
    };
    app::edit::try_apply_command(app, command).map_err(|error| format!("the track was not transposed: {error:?}"))?;
    let mut out = json!({
        "on": channel,
        "transpose_semitones": round(base_note_offset(app, track, place) as f64, 2),
        "was": round(was as f64, 2),
    });
    if let Some(slot) = place {
        out["pad"] = json!(slot + 1);
    }
    Ok(out)
}

/// The instrument a tool means: its descriptor, its id, and where it lives
/// (None: the track itself; Some: that pad of a rack). A built-in (Sampler,
/// Modulator) goes by its descriptor's name.
fn instrument_of(app: &app::App, track: usize, pad: Option<usize>) -> Result<(EffectDescriptor, String, Option<usize>), String> {
    let channel = target_name(app, MixTarget::Track(track))?;
    let place = instrument_place(app, track, pad)?;
    if let Some(slot) = place {
        let snapshot = rack_pad(app, track, slot).ok_or_else(|| format!("{channel} lost pad {}", slot + 1))?;
        let descriptor = app
            .rack_slot_instrument_descriptor(&snapshot)
            .filter(|descriptor| !descriptor.params.is_empty())
            .ok_or_else(|| format!("pad {} of {channel} has no instrument parameters", slot + 1))?;
        let name = rack_pads(app, track).and_then(|pads| pads.into_iter().find(|(known, _)| *known == slot)).map_or_else(|| descriptor.name.clone(), |(_, name)| name);
        return Ok((descriptor, name, place));
    }
    let descriptor = app
        .graph
        .instrument_descriptors
        .get(track)
        .filter(|descriptor| !descriptor.params.is_empty())
        .cloned()
        .ok_or_else(|| format!("{channel} has no instrument parameters"))?;
    let name = app
        .graph
        .track_engine_ids
        .get(track)
        .and_then(|id| *id)
        .and_then(|id| app.editor.engine_registry.get(id).map(|engine| engine.name.clone()))
        .unwrap_or_else(|| descriptor.name.clone());
    Ok((descriptor, name, None))
}

/// The modulation a device (an instrument or an effect) carries, from its
/// descriptor and current values: the slots in use, each with its source and
/// that source's settings, and what each one moves and by how much. None
/// when nothing is being modulated.
fn device_modulation(descriptor: &EffectDescriptor, values: &[f32]) -> Option<Json> {
    let value = |index: usize| values.get(index).copied().unwrap_or(0.0);
    let mut routes = Vec::new();
    let mut used = Vec::new();
    for target in &descriptor.instrument_modulation_targets {
        let slot = match target.source_param_idx {
            Some(index) => value(index).round().max(0.0) as usize,
            None => target.modulator_slot,
        };
        let depth = value(target.depth_param_idx);
        let active = target.active_param_idx.is_none_or(|index| value(index) >= 0.5);
        let Some(param) = descriptor.params.get(target.base_param_idx) else { continue };
        if slot == 0 || !active || depth.abs() < 1e-6 {
            continue;
        }
        if !used.contains(&slot) {
            used.push(slot);
        }
        let mut route = json!({
            "param": param.name,
            "slot": slot,
            "depth": round(depth as f64, 4),
            "depth_range": [round(target.depth_min as f64, 4), round(target.depth_max as f64, 4)],
            "depth_param": descriptor.params.get(target.depth_param_idx).map(|param| param.name.clone()),
        });
        if let Some(unit) = &target.depth_unit {
            route["depth_unit"] = json!(unit);
        }
        routes.push(route);
    }
    if routes.is_empty() {
        return None;
    }
    used.sort_unstable();
    let slots: Vec<Json> = used
        .iter()
        .map(|&slot| {
            let prefix = format!("mod{slot}_");
            let named = |name: &str| descriptor.params.iter().position(|param| param.name == name);
            let source = named(&format!("{prefix}source")).map(|index| param_row(descriptor, index, Some(value(index)))["value"].clone());
            let pinned = descriptor.instrument_modulators.iter().find(|modulator| modulator.slot == slot).and_then(|modulator| modulator.ext);
            let source_name = match (pinned, &source) {
                (Some(ext), _) => format!("ext{ext}"),
                (None, Some(Json::String(label))) => label.clone(),
                _ => String::new(),
            };
            // The settings of the source in use (an LFO's rate, an envelope's times).
            let settings_prefix = format!("{prefix}{}", source_name.to_ascii_lowercase());
            let settings: Vec<Json> = descriptor
                .params
                .iter()
                .enumerate()
                .filter(|(_, param)| !source_name.is_empty() && !source_name.starts_with("ext") && param.name.starts_with(&settings_prefix))
                .map(|(index, _)| {
                    let row = param_row(descriptor, index, Some(value(index)));
                    json!({ "name": row["name"], "value": row["value"] })
                })
                .collect();
            let mut out = json!({ "slot": slot, "source": source_name });
            if !settings.is_empty() {
                out["settings"] = json!(settings);
            }
            out
        })
        .collect();
    Some(json!({ "slots": slots, "moves": routes }))
}

/// The devices of `target` that modulate something: (label, modulation).
fn channel_modulation(app: &app::App, target: MixTarget) -> Vec<Json> {
    let mut devices = Vec::new();
    if let MixTarget::Track(track) = target {
        let places: Vec<Option<usize>> = match rack_pads(app, track) {
            Some(pads) => pads.into_iter().map(|(slot, _)| Some(slot)).collect(),
            None => vec![None],
        };
        for place in places {
            let Ok((descriptor, name, place)) = instrument_of(app, track, place) else { continue };
            let values = instrument_values(app, track, place, descriptor.params.len());
            if let Some(mut modulation) = device_modulation(&descriptor, &values) {
                modulation["on"] = json!("instrument");
                modulation["name"] = json!(name);
                if let Some(slot) = place {
                    modulation["pad"] = json!(slot + 1);
                }
                devices.push(modulation);
            }
        }
    }
    for (slot, descriptor) in effects_of(app, target) {
        let values = effect_values(app, target, slot, descriptor.params.len());
        if let Some(mut modulation) = device_modulation(&descriptor, &values) {
            modulation["on"] = json!("effect");
            modulation["effect_slot"] = json!(slot + 1);
            modulation["name"] = json!(descriptor.name);
            devices.push(modulation);
        }
    }
    devices
}

fn modulation_map(app: &app::App) -> Json {
    let cables = app.state.current_mod_connections();
    let cable_rows = |into: ModDestination| -> Vec<Json> {
        cables
            .iter()
            .filter(|cable| cable.destination == into)
            .map(|cable| {
                let mut row = json!({
                    "into": format!("ext{}", cable.dest_input + 1),
                    "from_track": cable.source_track + 1,
                    "from_name": app.tracks.get(cable.source_track),
                });
                if cable.source_output > 0 {
                    row["from_output"] = json!(cable.source_output + 1);
                }
                row
            })
            .collect()
    };
    let tracks: Vec<Json> = (0..app.tracks.len())
        .filter_map(|track| {
            let modulator = app.graph.instrument_descriptors.get(track).is_some_and(|descriptor| descriptor.name == "Modulator");
            let devices = channel_modulation(app, MixTarget::Track(track));
            let inputs = cable_rows(ModDestination::Track(track));
            let feeds = cables.iter().filter(|cable| cable.source_track == track).count();
            if !modulator && devices.is_empty() && inputs.is_empty() && feeds == 0 {
                return None;
            }
            let mut row = json!({ "track": track + 1, "name": app.tracks[track] });
            if modulator {
                row["modulator"] = json!(true);
                row["feeds_cables"] = json!(feeds);
            }
            if !inputs.is_empty() {
                row["cables_in"] = json!(inputs);
                let roles = app.state.pattern.track_params[track].mod_roles();
                row["ext_roles"] = json!(roles.roles);
            }
            if !devices.is_empty() {
                row["modulation"] = json!(devices);
            }
            Some(row)
        })
        .collect();
    let buses: Vec<Json> = app
        .buses
        .iter()
        .enumerate()
        .filter_map(|(index, bus)| {
            let devices = channel_modulation(app, MixTarget::Bus(index));
            let inputs = cable_rows(ModDestination::Bus(bus.id));
            if devices.is_empty() && inputs.is_empty() {
                return None;
            }
            let mut row = json!({ "bus": index + 1, "name": bus.name });
            if !inputs.is_empty() {
                row["cables_in"] = json!(inputs);
            }
            if !devices.is_empty() {
                row["modulation"] = json!(devices);
            }
            Some(row)
        })
        .collect();
    json!({
        "scene": app.state.current_scene_index() + 1,
        "tracks": tracks,
        "buses": buses,
        "how_it_works": "A device (an instrument or an effect) has four modulation slots. Each slot has a source: lfo, env, rand, \
            drift and key are made inside the device; ext1 to ext4 read the cable patched into that input of the track or bus. \
            `moves` lists what each slot is moving: the parameter, the slot and the depth (in the depth's own unit, within \
            depth_range). A slot's source and settings and each depth are ordinary parameters of the device (the names shown: \
            mod1_source, and each move's depth_param), read and set with the instrument or effect parameter tools. A Modulator \
            track makes a control signal from its own pattern and settings; `cables_in` shows where each cable arrives. \
            ext_roles other than modulator mean that input plays the track instead of modulating it.",
    })
}

fn instrument_values(app: &app::App, track: usize, place: Option<usize>, count: usize) -> Vec<f32> {
    match place {
        Some(slot) => {
            let defaults = rack_pad(app, track, slot).map(|pad| pad.instrument_slot.defaults).unwrap_or_default();
            (0..count).map(|index| defaults.get(index).copied().unwrap_or(0.0)).collect()
        }
        None => {
            let slot = &app.state.pattern.instrument_slots[track];
            (0..count).map(|index| slot.defaults.get(index)).collect()
        }
    }
}

/// The value step `step` holds for itself for parameter `index`, if any.
fn instrument_lock(app: &app::App, track: usize, place: Option<usize>, step: usize, index: usize) -> Option<f32> {
    match place {
        Some(slot) => rack_pad(app, track, slot)?.instrument_slot.plocks.get(step).and_then(|row| row.get(index).copied().flatten()),
        None => app.state.pattern.instrument_slots[track].plocks.get(step, index),
    }
}

fn instrument_params(app: &app::App, track: usize, pad: Option<usize>) -> Result<Json, String> {
    let (descriptor, name, place) = instrument_of(app, track, pad)?;
    let values = instrument_values(app, track, place, descriptor.params.len());
    let mut out = json!({
        "instrument": name,
        "on": target_name(app, MixTarget::Track(track))?,
        "transpose_semitones": round(base_note_offset(app, track, place) as f64, 2),
        "params": param_rows(&descriptor, Some(&values)),
        "note": "These are the base values for the current scene. A step can carry its own locked value for a \
            parameter, and a macro or modulation can move one: a base value you set may not be what every note plays.",
    });
    if let Some(slot) = place {
        out["pad"] = json!(slot + 1);
    }
    Ok(out)
}

fn set_instrument_params(app: &mut app::App, track: usize, pad: Option<usize>, params: &[(String, Json)]) -> Result<Json, String> {
    let (descriptor, name, place) = instrument_of(app, track, pad)?;
    // Resolve everything first: a bad name or value changes nothing.
    let mut resolved = Vec::new();
    for (given_name, given) in params {
        let index = descriptor
            .params
            .iter()
            .position(|param| param.name.eq_ignore_ascii_case(given_name.trim()) && param.host_control.is_none())
            .ok_or_else(|| {
                let names: Vec<&str> = descriptor.params.iter().filter(|param| param.host_control.is_none()).map(|param| param.name.as_str()).collect();
                format!("{name} has no parameter `{given_name}`; it has: {}", names.join(", "))
            })?;
        resolved.push((index, param_value(&descriptor, index, given)?));
    }
    let before = instrument_values(app, track, place, descriptor.params.len());
    for &(index, value) in &resolved {
        let command = match place {
            Some(slot_idx) => app::AppCommand::SetRackSlotInstrumentParam { track, slot_idx, param_idx: index, value },
            None => app::AppCommand::SetInstrumentParam { track, param_idx: index, value },
        };
        app::edit::try_apply_command(app, command).map_err(|error| format!("`{}` was not set: {error:?}", descriptor.params[index].name))?;
    }
    let after = instrument_values(app, track, place, descriptor.params.len());
    let changed: Vec<Json> = resolved
        .iter()
        .map(|&(index, _)| {
            let mut row = param_row(&descriptor, index, Some(after[index]));
            row["was"] = param_row(&descriptor, index, Some(before[index]))["value"].clone();
            row.as_object_mut().map(|row| {
                row.remove("default");
                row.remove("options");
            });
            row
        })
        .collect();
    let mut out = json!({ "instrument": name, "on": target_name(app, MixTarget::Track(track))?, "set": changed });
    if let Some(slot) = place {
        out["pad"] = json!(slot + 1);
    }
    Ok(out)
}

/// A track's pattern as the agent reads it: only the steps that are on.
fn read_pattern(app: &app::App, track: usize, pad: Option<usize>) -> Result<Json, String> {
    let channel = target_name(app, MixTarget::Track(track))?;
    let params = &app.state.pattern.track_params[track];
    let (steps, rate) = (params.get_num_steps(), params.get_timebase());
    // The instrument settings a step holds its own value for.
    let instrument = instrument_of(app, track, pad).ok();
    let locks_of = |step: usize| -> Option<Json> {
        let (descriptor, _, place) = instrument.as_ref()?;
        let locks: serde_json::Map<String, Json> = (0..descriptor.params.len())
            .filter_map(|index| {
                let value = instrument_lock(app, track, *place, step, index)?;
                let row = param_row(descriptor, index, Some(value));
                Some((row["name"].as_str()?.to_string(), row["value"].clone()))
            })
            .collect();
        (!locks.is_empty()).then(|| Json::Object(locks))
    };
    let notes: Vec<Json> = (0..steps)
        .filter_map(|step| {
            let snapshot = app.state.capture_step_snapshot(track, step);
            snapshot.active.then(|| {
                let value = |param: StepParam| round(snapshot.params[param as usize] as f64, 3);
                let mut note = json!({
                    "step": step + 1,
                    "note": value(StepParam::Transpose),
                    "velocity": value(StepParam::Velocity),
                    "length": value(StepParam::Duration),
                });
                if snapshot.chord.len() > 1 {
                    note["chord"] = json!(snapshot.chord);
                }
                if let Some(locks) = locks_of(step) {
                    note["locks"] = locks;
                }
                note
            })
        })
        .collect();
    let beats = rate.cycle_beats(steps);
    Ok(json!({
        "on": channel,
        "steps": steps,
        "step_rate": rate.label(),
        "length_beats": round(beats, 4),
        "length_bars": round(beats / BEATS_PER_BAR, 4),
        "notes": notes,
    }))
}

/// A whole number in `low..=high` from `value`, or why not.
fn whole(value: &Json, name: &str, low: i64, high: i64) -> Result<i64, String> {
    let number = value.as_f64().filter(|number| number.fract() == 0.0).ok_or_else(|| format!("`{name}` is a whole number"))? as i64;
    (low..=high).contains(&number).then_some(number).ok_or_else(|| format!("`{name}` is {low} to {high}, not {number}"))
}

fn write_pattern(
    app: &mut app::App,
    track: usize,
    steps: Option<usize>,
    rate: Option<&str>,
    clear: bool,
    notes: &[Json],
    pad: Option<usize>,
) -> Result<Json, String> {
    let before = read_pattern(app, track, pad)?;
    // Resolve everything first: a bad step or value changes nothing.
    let rate = rate
        .map(|label| Timebase::from_label(label.trim()).ok_or_else(|| format!("`step_rate` is one of: {}", Timebase::LABELS.join(", "))))
        .transpose()?;
    if let Some(steps) = steps {
        if !(1..=MAX_STEPS).contains(&steps) {
            return Err(format!("`steps` is 1 to {MAX_STEPS}, not {steps}"));
        }
    }
    let length = steps.unwrap_or_else(|| app.state.pattern.track_params[track].get_num_steps());
    let instrument = instrument_of(app, track, pad);
    // (step, parameter index, the value to lock or None to unlock).
    let mut locks: Vec<(usize, usize, Option<f32>)> = Vec::new();
    let mut edits: Vec<(usize, Option<bool>, Vec<(StepParam, f32)>)> = Vec::new();
    for note in notes {
        let step = whole(&note["step"], "step", 1, length as i64).map_err(|why| format!("{why} (the pattern has {length} steps)"))? as usize - 1;
        let mut values = Vec::new();
        for (key, param) in [("note", StepParam::Transpose), ("velocity", StepParam::Velocity), ("length", StepParam::Duration)] {
            if let Some(value) = note.get(key).filter(|value| !value.is_null()) {
                let number = value.as_f64().filter(|number| number.is_finite()).ok_or_else(|| format!("`{key}` needs a number"))? as f32;
                if number < param.min() || number > param.max() {
                    return Err(format!("`{key}` is {} to {}, not {number}", param.min(), param.max()));
                }
                values.push((param, number));
            }
        }
        let mut locked = false;
        for (name, given) in note.get("locks").and_then(Json::as_object).into_iter().flatten() {
            let (descriptor, instrument_name, _) = instrument.as_ref().map_err(Clone::clone)?;
            let index = descriptor
                .params
                .iter()
                .position(|param| param.name.eq_ignore_ascii_case(name.trim()) && param.host_control.is_none())
                .ok_or_else(|| format!("{instrument_name} has no parameter `{name}` to lock; instrument_params lists them"))?;
            if given.is_null() {
                locks.push((step, index, None));
            } else {
                locks.push((step, index, Some(param_value(descriptor, index, given)?)));
                locked = true;
            }
        }
        // A step that is given a note or a lock is switched on unless told otherwise.
        let on = note.get("on").and_then(Json::as_bool).or((!values.is_empty() || locked).then_some(true));
        edits.push((step, on, values));
    }

    let apply = |app: &mut app::App, command: app::AppCommand| {
        app::edit::try_apply_command(app, command).map_err(|error| format!("the pattern was not fully written: {error:?}"))
    };
    if let Some(n) = steps {
        apply(app, app::AppCommand::SetTrackNumSteps { track, n })?;
    }
    if let Some(timebase) = rate {
        apply(app, app::AppCommand::SetTrackTimebase { track, timebase })?;
    }
    if clear {
        apply(app, app::AppCommand::ClearSteps { track, steps: (0..length).collect() })?;
    }
    for (step, on, values) in edits {
        if let Some(active) = on {
            apply(app, app::AppCommand::SetStepActive { track, step, active })?;
        }
        for (param, value) in values {
            apply(app, app::AppCommand::SetStepParam { track, step, param, value })?;
        }
    }
    let place = instrument.as_ref().ok().and_then(|(_, _, place)| *place);
    for (step, param_idx, value) in locks {
        apply(
            app,
            match (place, value) {
                (None, Some(value)) => app::AppCommand::SetInstrumentPlock { track, step, param_idx, value },
                (None, None) => app::AppCommand::ClearInstrumentPlockMulti { track, steps: vec![step], param_idx },
                (Some(slot_idx), Some(value)) => app::AppCommand::SetRackSlotInstrumentPlock { track, slot_idx, step, param_idx, value },
                (Some(slot_idx), None) => app::AppCommand::ClearRackSlotInstrumentPlockMulti { track, slot_idx, steps: vec![step], param_idx },
            },
        )?;
    }
    let mut after = read_pattern(app, track, pad)?;
    let summary = |pattern: &Json| {
        format!("{} steps at {}, {} on", pattern["steps"], pattern["step_rate"].as_str().unwrap_or_default(), pattern["notes"].as_array().map_or(0, Vec::len))
    };
    after["pattern"] = json!(summary(&after));
    after["was"] = json!(summary(&before));
    Ok(after)
}

fn add_modulator_track(app: &mut app::App) -> Result<Json, String> {
    let track = app.graph_controller().add_modulator_track()?;
    app.commit_created_track(track, "Add modulator track")?;
    Ok(json!({
        "added": "Modulator track",
        "track": track + 1,
        "name": app.tracks.get(track),
        "next": "Its signal goes nowhere until a cable is patched from it (patch_cable) and a slot at the destination \
            reads that ext input. Its mode and shape are its instrument parameters; its pattern says when it fires.",
    }))
}

fn patch_cable(app: &mut app::App, from_track: usize, to: MixTarget, input: usize, remove: bool) -> Result<Json, String> {
    let from = target_name(app, MixTarget::Track(from_track))?;
    let into = target_name(app, to)?;
    if input >= sequencer::sequencer::EXT_MOD_INPUT_COUNT {
        return Err("`ext` is 1 to 4".to_string());
    }
    let destination = match to {
        MixTarget::Track(track) => ModDestination::Track(track),
        MixTarget::Bus(bus) => ModDestination::Bus(app.buses[bus].id),
    };
    let existing = app.state.current_mod_connections();
    let has = existing.iter().any(|cable| cable.source_track == from_track && cable.destination == destination && cable.dest_input == input);
    if remove {
        if !has {
            return Err(format!("there is no cable from {from} into ext{} of {into}", input + 1));
        }
        app.apply_recorded_scene_structure_mutation("Disconnect modulation route", |app| {
            app.graph_controller().delete_mod_route_to_destination(from_track, 0, destination, input)
        })?;
    } else if !has {
        app.apply_recorded_scene_structure_mutation("Connect modulation route", |app| {
            app.graph_controller().set_mod_route_to_destination(from_track, 0, destination, input)
        })?;
    }
    // The graph drops a cable that would feed a Modulator its own signal.
    let now = app.state.current_mod_connections();
    let present = now.iter().any(|cable| cable.source_track == from_track && cable.destination == destination && cable.dest_input == input);
    if !remove && !present {
        return Err(format!("{from} has no modulation output to patch from (only a Modulator track, or a patch that declares one, does)"));
    }
    Ok(json!({
        "cable": format!("{from} → ext{} of {into}", input + 1),
        "on": into,
        "patched": present,
        "was": has,
        "next": if remove { "" } else { "Nothing moves yet unless a modulation slot at the destination has this ext input as its source and a depth on some parameter (see modulation_map)." },
    }))
}

fn copy_to_all_scenes(app: &mut app::App, target: MixTarget, slot: usize) -> Result<Json, String> {
    let descriptor = effect_at(app, target, slot)?;
    let updated = match target {
        MixTarget::Track(track) => app.state.copy_current_effect_values_to_all_track_patterns(track, slot),
        MixTarget::Bus(bus) => app.copy_bus_effect_values_to_all_scenes(bus, slot),
    };
    Ok(json!({ "effect": descriptor.name, "on": target_name(app, target)?, "copied_to": updated }))
}

/// Beats in a bar; scene renders count bars in 4/4.
const BEATS_PER_BAR: f64 = 4.0;

fn arrangement_has_clips(arrangement: &ProjectArrangement) -> bool {
    arrangement.track_lanes.iter().any(|lane| !lane.is_empty())
        || arrangement.rack_lanes.values().any(|lane| !lane.is_empty())
        || arrangement.audio_lanes.iter().any(|lane| !lane.is_empty())
}

/// An arrangement that plays `scene` for `beats`: each track's cell as one
/// clip, since a scene only sounds through clips.
fn scene_arrangement(app: &app::App, scene: usize, beats: f64) -> Result<ProjectArrangement, String> {
    let scenes = app.state.capture_project_scenes();
    let cells = &scenes.scenes.get(scene).ok_or("the current scene is missing")?.cells;
    let mut arrangement = ProjectArrangement::new(app.tracks.len(), beats);
    arrangement.scene_lane[0].scene = scene;
    arrangement.loop_enabled = false;
    for (track, cell) in cells.iter().enumerate().take(app.tracks.len()) {
        if let Some(pattern) = cell {
            let id = arrangement.allocate_clip_id()?;
            arrangement.track_lanes[track].push(ArrClip::new(id, 0.0, beats, Some(pattern.0)));
        }
    }
    if !arrangement_has_clips(&arrangement) {
        return Err("the current scene has no patterns to play".to_string());
    }
    Ok(arrangement)
}

fn snapshot(app: &mut app::App, editor: &mut Editor, dir: &Path, section: &RenderSection) -> Result<Json, String> {
    pull_named_scratch_buffer_into_project(editor, app);
    let mut project = app.capture_export_project()?;
    let arranged = project.arrangement.as_ref().is_some_and(arrangement_has_clips);
    let scene = app.state.current_scene_index();
    let scene_bars = match section {
        RenderSection::Scene { bars } => Some(*bars),
        RenderSection::Auto if !arranged => Some(DEFAULT_SCENE_BARS),
        RenderSection::Auto | RenderSection::Arrangement { .. } => None,
    };
    let mut described = json!({ "bpm": project.bpm });
    match scene_bars {
        Some(bars) => {
            let beats = (bars * BEATS_PER_BAR).max(1.0);
            project.arrangement = Some(scene_arrangement(app, scene, beats)?);
            described["section"] = json!("scene");
            described["scene"] = json!(scene + 1);
            described["bars"] = json!(bars);
        }
        None => {
            let arrangement = project.arrangement.as_ref().filter(|_| arranged).ok_or(
                "the arrangement is empty: render the current scene instead (section \"scene\")",
            )?;
            let end = arrangement.end_beat;
            described["section"] = json!("arrangement");
            described["arrangement_beats"] = json!(end);
            if let RenderSection::Arrangement { from_beat, to_beat } = section {
                if from_beat.is_some() || to_beat.is_some() {
                    let (from, to) = (from_beat.unwrap_or(0.0).min(end), to_beat.unwrap_or(end).min(end));
                    if to <= from {
                        return Err(format!("beats {from}..{to} is empty: the arrangement is {end} beats long"));
                    }
                    described["from_beat"] = json!(from);
                    described["to_beat"] = json!(to);
                }
            }
        }
    }
    let path = dir.join("project.json");
    let file = std::fs::File::create(&path).map_err(|error| format!("cannot write {}: {error}", path.display()))?;
    serde_json::to_writer(file, &project).map_err(|error| format!("cannot write the project: {error}"))?;
    described["project"] = json!(path);
    Ok(described)
}

pub(crate) fn serve(app: &mut app::App, editor: &mut Editor, ctx: &mut LoopCtx<'_>, action: &ProjectAction) -> Result<Json, String> {
    let (result, bus) = match action {
        ProjectAction::Snapshot { dir, section } => return snapshot(app, editor, dir, section),
        ProjectAction::Mixer => return Ok(mixer(app)),
        ProjectAction::EffectParams { target, slot } => {
            let descriptor = effect_at(app, *target, *slot)?;
            let values = effect_values(app, *target, *slot, descriptor.params.len());
            return Ok(json!({
                "effect": descriptor.name,
                "on": target_name(app, *target)?,
                "slot": slot + 1,
                "params": param_rows(&descriptor, Some(&values)),
            }));
        }
        ProjectAction::AddEffect { target, name } => (add_effect(app, *target, name), target),
        ProjectAction::RemoveEffect { target, slot } => (remove_effect(app, *target, *slot), target),
        ProjectAction::SetEffectParams { target, slot, params } => (set_effect_params(app, *target, *slot, params), target),
        ProjectAction::SetVolume { target, db } => (set_volume(app, *target, *db), target),
        ProjectAction::CopyToAllScenes { target, slot } => (copy_to_all_scenes(app, *target, *slot), target),
        ProjectAction::ModulationMap => return Ok(modulation_map(app)),
        ProjectAction::ReadPattern { track, pad } => return read_pattern(app, *track, *pad),
        ProjectAction::WritePattern { track, steps, rate, clear, notes, pad } => {
            (write_pattern(app, *track, *steps, rate.as_deref(), *clear, notes, *pad), &MixTarget::Track(*track))
        }
        ProjectAction::AddModulatorTrack => (add_modulator_track(app), &MixTarget::Track(0)),
        ProjectAction::PatchCable { from_track, to, input, remove } => (patch_cable(app, *from_track, *to, *input, *remove), to),
        ProjectAction::InstrumentParams { track, pad } => return instrument_params(app, *track, *pad),
        ProjectAction::SetInstrumentParams { track, pad, params } => {
            (set_instrument_params(app, *track, *pad, params), &MixTarget::Track(*track))
        }
        ProjectAction::Transpose { track, pad, semitones } => (transpose(app, *track, *pad, *semitones), &MixTarget::Track(*track)),
    };
    // Also after a failure: an edit of several parameters may have set some.
    refresh(app, editor, ctx, matches!(bus, MixTarget::Bus(_)));
    result
}
