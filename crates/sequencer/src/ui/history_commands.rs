use super::*;

pub(super) fn map_number(
    map: &std::collections::HashMap<String, Rc<RefCell<Value>>>,
    key: &str,
) -> Option<f64> {
    map.get(key).and_then(|cell| match &*cell.borrow() {
        Value::Number(value) => Some(*value),
        _ => None,
    })
}

pub(super) fn map_number_or_bool(
    map: &std::collections::HashMap<String, Rc<RefCell<Value>>>,
    key: &str,
) -> Option<f64> {
    map.get(key).and_then(|cell| match &*cell.borrow() {
        Value::Number(value) => Some(*value),
        Value::Bool(value) => Some(if *value { 1.0 } else { 0.0 }),
        _ => None,
    })
}

pub(super) fn map_string(
    map: &std::collections::HashMap<String, Rc<RefCell<Value>>>,
    key: &str,
) -> Option<String> {
    map.get(key).and_then(|cell| match &*cell.borrow() {
        Value::String(value) | Value::Symbol(value) | Value::Keyword(value) => {
            Some(value.trim_start_matches(':').to_string())
        }
        _ => None,
    })
}

pub(super) fn map_bool(map: &std::collections::HashMap<String, Rc<RefCell<Value>>>, key: &str) -> bool {
    map.get(key)
        .and_then(|cell| match &*cell.borrow() {
            Value::Bool(value) => Some(*value),
            _ => None,
        })
        .unwrap_or(false)
}

pub(super) fn map_usize(
    map: &std::collections::HashMap<String, Rc<RefCell<Value>>>,
    key: &str,
) -> Option<usize> {
    map_number(map, key).and_then(|value| {
        (value.is_finite() && value >= 0.0 && value <= usize::MAX as f64).then_some(value as usize)
    })
}

pub(super) fn map_param_updates(
    map: &std::collections::HashMap<String, Rc<RefCell<Value>>>,
) -> Option<Vec<(usize, f32)>> {
    let updates = map.get("updates")?;
    let updates = updates.borrow();
    let Value::List(items) = &*updates else {
        return None;
    };
    let parsed = items
        .iter()
        .map(|item| {
            let item = item.borrow();
            let Value::Map(update) = &*item else {
                return None;
            };
            Some((map_usize(update, "param-idx")?, map_number(update, "value")? as f32))
        })
        .collect::<Option<Vec<_>>>()?;
    (!parsed.is_empty()).then_some(parsed)
}

pub(super) fn apply_toggle_step_host_command(
    app: &mut app::App,
    payload: &Value,
) -> Result<(app::edit::EditOutcome, usize, usize), String> {
    let Value::Map(map) = payload else {
        return Err("step toggle payload was invalid".to_string());
    };
    let track = map_usize(map, "track")
        .ok_or_else(|| "step toggle track was invalid".to_string())?;
    let step =
        map_usize(map, "step").ok_or_else(|| "step toggle index was invalid".to_string())?;
    // An absolute set (`seq-set-track-step`) toggles only when the step
    // differs, judged when the command lands rather than when it was queued.
    let wanted = map.get("active").and_then(|cell| match &*cell.borrow() {
        Value::Bool(active) => Some(*active),
        _ => None,
    });
    let unchanged = wanted.is_some_and(|active| {
        track < app.state.active_track_count()
            && step < MAX_STEPS
            && app.state.pattern.patterns[track].is_active(step) == active
    });
    if unchanged {
        return Ok((app::edit::EditOutcome::NoOp, track, step));
    }
    app::try_apply_command(app, app::AppCommand::ToggleStep { track, step })
        .map(|outcome| (outcome, track, step))
        .map_err(|error| format!("could not toggle step: {error:?}"))
}

pub(super) fn apply_selected_steps_delete(
    app: &mut app::App,
    track: usize,
    selected_steps: &Arc<Mutex<HashSet<usize>>>,
) -> Result<(app::edit::EditOutcome, Vec<usize>), String> {
    let mut steps = selected_steps
        .lock()
        .unwrap()
        .iter()
        .copied()
        .collect::<Vec<_>>();
    steps.sort_unstable();
    let outcome = app::try_apply_command(
        app,
        app::AppCommand::ClearSteps {
            track,
            steps: steps.clone(),
        },
    )
    .map_err(|error| format!("could not delete selected steps: {error:?}"))?;
    if matches!(outcome, app::edit::EditOutcome::Applied(_)) {
        selected_steps.lock().unwrap().clear();
    }
    Ok((outcome, steps))
}

/// Multi-track selected-step delete (rack-wide / multi-track select-all): the
/// shared step set is clipped to each track's length and cleared on every
/// listed track as ONE history entry. Returns the per-track steps actually
/// targeted so the caller can invalidate exactly those.
pub(super) fn apply_selected_steps_delete_multi(
    app: &mut app::App,
    tracks: &[usize],
    selected_steps: &Arc<Mutex<HashSet<usize>>>,
) -> Result<(app::edit::EditOutcome, Vec<(usize, Vec<usize>)>), String> {
    let mut steps = selected_steps
        .lock()
        .unwrap()
        .iter()
        .copied()
        .collect::<Vec<_>>();
    steps.sort_unstable();
    let track_count = app.state.active_track_count();
    let targets = tracks
        .iter()
        .copied()
        .filter(|track| *track < track_count)
        .map(|track| {
            let num_steps = app.state.pattern.track_params[track].get_num_steps();
            (
                track,
                steps
                    .iter()
                    .copied()
                    .filter(|step| *step < num_steps)
                    .collect::<Vec<_>>(),
            )
        })
        .collect::<Vec<_>>();
    let outcome = app::edit::apply_recorded_multi_track_step_clear(app, &targets)
        .map_err(|error| format!("could not delete selected steps: {error:?}"))?;
    if matches!(outcome, app::edit::EditOutcome::Applied(_)) {
        selected_steps.lock().unwrap().clear();
    }
    Ok((outcome, targets))
}

pub(super) fn apply_step_paste_host_command(
    app: &mut app::App,
    clipboard: &Arc<Mutex<Option<(usize, Vec<(usize, sequencer::sequencer::StepSnapshot)>)>>>,
    payload: &Value,
) -> Result<(app::edit::EditOutcome, usize), String> {
    let Value::Map(map) = payload else {
        return Err("step paste payload was invalid".to_string());
    };
    let track = map_usize(map, "track")
        .ok_or_else(|| "step paste track was invalid".to_string())?;
    let dest_start = map_usize(map, "dest-start")
        .ok_or_else(|| "step paste destination was invalid".to_string())?;
    let Some((source_track, clipboard)) = clipboard.lock().unwrap().clone() else {
        return Ok((app::edit::EditOutcome::NoOp, track));
    };
    let num_steps = app
        .state
        .pattern
        .track_params
        .get(track)
        .ok_or_else(|| format!("step paste track {track} was out of range"))?
        .get_num_steps();
    app::try_apply_command(
        app,
        app::AppCommand::PasteSteps {
            track,
            source_track,
            clipboard,
            dest_start,
            num_steps,
        },
    )
    .map(|outcome| (outcome, track))
    .map_err(|error| format!("could not paste steps: {error:?}"))
}

pub(super) fn step_param_from_name(name: &str) -> Option<StepParam> {
    match name.trim_start_matches(':') {
        "velocity" | "vel" => Some(StepParam::Velocity),
        "duration" | "dur" => Some(StepParam::Duration),
        "aux-a" | "aux_a" | "auxa" | "axa" => Some(StepParam::AuxA),
        "aux-b" | "aux_b" | "auxb" => Some(StepParam::AuxB),
        "transpose" => Some(StepParam::Transpose),
        "pan" => Some(StepParam::Pan),
        "sync" | "syn" => Some(StepParam::Sync),
        "delay" | "dly" => Some(StepParam::Delay),
        "speed" => Some(StepParam::Speed),
        "chop" => Some(StepParam::Chop),
        "retrig" | "rtrg" => Some(StepParam::Retrig),
        "retrig-rate" | "retrig_rate" | "rate" => Some(StepParam::RetrigRate),
        "variant" | "pad-variant" => Some(StepParam::Variant),
        _ => None,
    }
}

pub(super) fn apply_step_param_history_host_command(
    app: &mut app::App,
    payload: &Value,
) -> Result<(app::edit::EditOutcome, usize, Vec<usize>, StepParam), String> {
    let Value::Map(map) = payload else {
        return Err("step parameter payload was invalid".to_string());
    };
    let track = map_usize(map, "track")
        .ok_or_else(|| "step parameter track was invalid".to_string())?;
    let param = map_string(map, "param")
        .and_then(|name| step_param_from_name(&name))
        .ok_or_else(|| "step parameter name was invalid".to_string())?;
    let value = map_number(map, "value")
        .filter(|value| value.is_finite())
        .ok_or_else(|| "step parameter value was invalid".to_string())?
        as f32;
    let steps = map_usize_list(map, "steps")
        .ok_or_else(|| "step parameter targets were invalid".to_string())?;
    let outcome = app::edit::apply_recorded_step_mutation(
        app,
        track,
        &steps,
        "Set step parameter",
        |app| {
            for step in &steps {
                app.state.set_step_param_no_publish(track, *step, param, value);
            }
            Ok(())
        },
    )
    .map_err(|error| format!("could not set step parameter: {error:?}"))?;
    Ok((outcome, track, steps, param))
}

pub(super) fn apply_move_step_history_host_command(
    app: &mut app::App,
    payload: &Value,
) -> Result<(app::edit::EditOutcome, usize, Vec<usize>, Vec<usize>, isize, bool), String> {
    let Value::Map(map) = payload else {
        return Err("step move payload was invalid".to_string());
    };
    let track = map_usize(map, "track")
        .ok_or_else(|| "step move track was invalid".to_string())?;
    let steps = map_usize_list(map, "steps")
        .ok_or_else(|| "step move targets were invalid".to_string())?;
    let delta = map_number(map, "delta")
        .filter(|value| value.is_finite())
        .ok_or_else(|| "step move delta was invalid".to_string())?
        .round() as isize;
    let move_selection = map_bool(map, "move-selection");
    let num_steps = app
        .state
        .pattern
        .track_params
        .get(track)
        .ok_or_else(|| format!("step move track {track} was out of range"))?
        .get_num_steps()
        .min(MAX_STEPS);
    if steps.is_empty()
        || delta == 0
        || steps.iter().any(|step| {
            *step >= num_steps
                || (*step as isize + delta) < 0
                || (*step as isize + delta) >= num_steps as isize
        })
    {
        return Err("step move range was invalid".to_string());
    }
    let sources = steps
        .iter()
        .map(|step| (*step, app.state.capture_step_snapshot(track, *step)))
        .collect::<Vec<_>>();
    let mut affected = Vec::new();
    for (step, snapshot) in &sources {
        let duration_cells = if snapshot.active {
            snapshot.params[StepParam::Duration as usize]
                .max(1.0)
                .ceil() as usize
        } else {
            1
        };
        let destination = (*step as isize + delta) as usize;
        for base in [*step, destination] {
            affected.extend(base..base.saturating_add(duration_cells).min(num_steps));
        }
    }
    affected.sort_unstable();
    affected.dedup();
    let outcome = app::edit::apply_recorded_step_mutation(
        app,
        track,
        &affected,
        "Move steps",
        |app| {
            for (step, _) in &sources {
                app.state.clear_step_payload_no_publish(track, *step);
            }
            for (step, snapshot) in &sources {
                app.state.restore_step_snapshot_no_publish(
                    track,
                    (*step as isize + delta) as usize,
                    snapshot,
                );
            }
            Ok(())
        },
    )
    .map_err(|error| format!("could not move steps: {error:?}"))?;
    Ok((outcome, track, steps, affected, delta, move_selection))
}

pub(super) fn apply_slice2_history_host_command(
    app: &mut app::App,
    payload: &Value,
) -> Result<(app::edit::EditOutcome, usize), String> {
    let Value::Map(map) = payload else {
        return Err("Slice 2 edit payload was invalid".to_string());
    };
    let op = map_string(map, "op")
        .ok_or_else(|| "Slice 2 edit operation was missing".to_string())?;
    let track = map_usize(map, "track")
        .ok_or_else(|| "Slice 2 edit track was invalid".to_string())?;
    let command = match op.as_str() {
        "duplicate" => app::AppCommand::DuplicateTrackPattern { track },
        "halve" => app::AppCommand::HalveTrackPattern { track },
        "set-length" => app::AppCommand::SetTrackNumSteps {
            track,
            n: map_usize(map, "value")
                .ok_or_else(|| "track pattern length was invalid".to_string())?,
        },
        "set-loop" => app::AppCommand::SetTrackLoopWindow {
            track,
            start: map_usize(map, "start")
                .ok_or_else(|| "pattern loop start was invalid".to_string())?,
            end: map_usize(map, "end")
                .ok_or_else(|| "pattern loop end was invalid".to_string())?,
        },
        "timebase-plock" => app::AppCommand::SetTimebasePlockMulti {
            track,
            steps: map_usize_list(map, "steps")
                .ok_or_else(|| "timebase p-lock steps were invalid".to_string())?,
            // A label (`step.timebase`, any case) or an index into
            // `Timebase::ALL`; anything else is an error, never a default.
            timebase: match map_string(map, "value") {
                Some(label) => Timebase::from_label(&label)
                    .ok_or_else(|| format!("unknown timebase '{label}'"))?,
                None => map_usize(map, "value")
                    .and_then(|i| Timebase::ALL.get(i).copied())
                    .ok_or_else(|| "timebase p-lock value was invalid".to_string())?,
            },
        },
        "timebase-plock-clear" => app::AppCommand::ClearTimebasePlockMulti {
            track,
            steps: map_usize_list(map, "steps")
                .ok_or_else(|| "timebase p-lock clear steps were invalid".to_string())?,
        },
        "swing-plock" => app::AppCommand::SetTrackSwingPlockMulti {
            track,
            steps: map_usize_list(map, "steps")
                .ok_or_else(|| "swing p-lock steps were invalid".to_string())?,
            value: map_number(map, "value")
                .filter(|value| value.is_finite())
                .ok_or_else(|| "swing p-lock value was invalid".to_string())?
                as f32,
        },
        "swing-resolution-plock" => app::AppCommand::SetTrackSwingResolutionPlockMulti {
            track,
            steps: map_usize_list(map, "steps")
                .ok_or_else(|| "swing-resolution p-lock steps were invalid".to_string())?,
            resolution: SwingResolution::from_index(
                map_usize(map, "value")
                    .ok_or_else(|| "swing-resolution p-lock value was invalid".to_string())?
                    as u32,
            ),
        },
        _ => return Err(format!("unknown Slice 2 edit operation {op}")),
    };
    app::try_apply_command(app, command)
        .map(|outcome| (outcome, track))
        .map_err(|error| format!("could not apply Slice 2 edit: {error:?}"))
}

/// An absolute mute or solo op (`set-mute` / `set-solo`, from the
/// `seq-set-…-mute` / `-solo` natives) as the matching toggle, judged when the
/// command lands: `None` when the target already is so (`muted`, `soloed`).
fn absolute_as_toggle(
    map: &std::collections::HashMap<String, Rc<RefCell<Value>>>,
    op: &str,
    (muted, soloed): (bool, bool),
    toggle_mute: app::AppCommand,
    toggle_solo: app::AppCommand,
) -> Option<app::AppCommand> {
    let on = map_number(map, "value").is_some_and(|value| value != 0.0);
    let (current, toggle) = if op == "set-mute" {
        (muted, toggle_mute)
    } else {
        (soloed, toggle_solo)
    };
    (current != on).then_some(toggle)
}

/// A Slice 3 op's payload with a numeric `value` (`{op, track?, value}`),
/// as `slice3-history-action` takes it. Shared by the track-param natives
/// and the host kinds' track settings.
pub(crate) fn slice3_numeric_payload(
    op: &str,
    track: Option<usize>,
    value: f64,
) -> std::collections::HashMap<String, Rc<RefCell<Value>>> {
    let cell = |value| Rc::new(RefCell::new(value));
    let mut payload = std::collections::HashMap::new();
    payload.insert("op".to_string(), cell(Value::Keyword(op.to_string())));
    if let Some(track) = track {
        payload.insert("track".to_string(), cell(Value::Number(track as f64)));
    }
    payload.insert("value".to_string(), cell(Value::Number(value)));
    payload
}

/// The index of the accumulator `label` names among `names`
/// ([`build_accumulator_names`]), case-insensitively.
pub(crate) fn accumulator_index(names: &[String], label: &str) -> Option<usize> {
    names
        .iter()
        .position(|name| name.eq_ignore_ascii_case(label))
}

/// The Slice 3 `accumulator` op choosing accumulator `idx` of `names`
/// ([`build_accumulator_names`]) on `track`: a built-in one resets the limit
/// to its default, a script one is named. Shared by `seq-set-accumulator`
/// and the host kinds' `track.accumulator`.
pub(crate) fn accumulator_edit_payload(
    track: usize,
    idx: usize,
    names: &[String],
) -> std::collections::HashMap<String, Rc<RefCell<Value>>> {
    let cell = |value| Rc::new(RefCell::new(value));
    let mut payload = slice3_numeric_payload("accumulator", Some(track), idx as f64);
    if idx < BUILTIN_ACCUMULATOR_NAMES.len() {
        let limit = builtin_accumulator_default_limit(idx) as f64;
        payload.insert("default-limit".to_string(), cell(Value::Number(limit)));
    } else if let Some(name) = names.get(idx) {
        payload.insert("script-name".to_string(), cell(Value::String(name.clone())));
    }
    payload
}

pub(super) fn apply_slice3_history_host_command(
    app: &mut app::App,
    payload: &Value,
) -> Result<(app::edit::EditOutcome, Option<usize>), String> {
    let Value::Map(map) = payload else {
        return Err("Slice 3 edit payload was invalid".to_string());
    };
    let op = map_string(map, "op")
        .ok_or_else(|| "Slice 3 edit operation was missing".to_string())?;
    let track = map_usize(map, "track");
    let command = if op == "set-mute" || op == "set-solo" {
        // An absolute mute or solo (`seq-set-track-mute`,
        // `seq-set-track-solo`): toggle only when the track differs, judged
        // when the command lands.
        let track = track
            .filter(|track| *track < app.state.active_track_count())
            .ok_or_else(|| "Slice 3 edit track was invalid".to_string())?;
        let params = &app.state.pattern.track_params[track];
        let Some(command) = absolute_as_toggle(
            map,
            &op,
            (params.is_muted(), params.is_solo()),
            app::AppCommand::ToggleTrackMute { track },
            app::AppCommand::ToggleTrackSolo { track },
        ) else {
            return Ok((app::edit::EditOutcome::NoOp, Some(track)));
        };
        command
    } else {
        slice3_command(map, &op, track)?
    };
    app::try_apply_command(app, command)
        .map(|outcome| (outcome, track))
        .map_err(|error| format!("could not apply Slice 3 edit: {error:?}"))
}

/// Builds the app command for one Slice 3 op against one track (or none for
/// the global ops). Shared by the single-track path and the multi-track batch.
pub(super) fn slice3_command(
    map: &std::collections::HashMap<String, Rc<RefCell<Value>>>,
    op: &str,
    track: Option<usize>,
) -> Result<app::AppCommand, String> {
    let value = || {
        map_number(map, "value")
            .filter(|value| value.is_finite())
            .ok_or_else(|| "Slice 3 edit value was invalid".to_string())
    };
    let track_required = || track.ok_or_else(|| "Slice 3 edit track was invalid".to_string());
    let command = match op {
        "volume" => app::AppCommand::SetTrackVolume {
            track: track_required()?,
            value: value()? as f32,
        },
        "pan" => app::AppCommand::SetTrackPan {
            track: track_required()?,
            value: value()? as f32,
        },
        "send" => app::AppCommand::SetTrackSend {
            track: track_required()?,
            value: value()? as f32,
        },
        "attack" => app::AppCommand::SetTrackAttack {
            track: track_required()?,
            ms: value()? as f32,
        },
        "release" => app::AppCommand::SetTrackRelease {
            track: track_required()?,
            ms: value()? as f32,
        },
        "swing" => app::AppCommand::SetTrackSwing {
            track: track_required()?,
            value: value()? as f32,
        },
        "toggle-gate" => app::AppCommand::ToggleTrackGate {
            track: track_required()?,
        },
        "toggle-poly" => app::AppCommand::ToggleTrackPolyphonic {
            track: track_required()?,
        },
        "toggle-mute" => app::AppCommand::ToggleTrackMute {
            track: track_required()?,
        },
        "toggle-solo" => app::AppCommand::ToggleTrackSolo {
            track: track_required()?,
        },
        "max-polyphony" => app::AppCommand::SetTrackMaxPolyphony {
            track: track_required()?,
            value: value()?.round().max(1.0) as usize,
        },
        "swing-resolution" => app::AppCommand::SetTrackSwingResolution {
            track: track_required()?,
            resolution: SwingResolution::from_index(value()? as u32),
        },
        "timebase" => app::AppCommand::SetTrackTimebase {
            track: track_required()?,
            timebase: Timebase::from_index(value()? as u32),
        },
        "voice-priority" => app::AppCommand::SetTrackVoicePriority {
            track: track_required()?,
            priority: sequencer::sequencer::VoicePriority::from_index(value()? as u32),
        },
        "mono-trigger" => app::AppCommand::SetTrackMonoTrigger {
            track: track_required()?,
            mode: sequencer::sequencer::MonoTrigger::from_index(value()? as u32),
        },
        "fts" => app::AppCommand::SetTrackFtsScale {
            track: track_required()?,
            scale_idx: value()? as usize,
        },
        "accumulator" => app::AppCommand::SetTrackAccumIdx {
            track: track_required()?,
            idx: value()? as usize,
            default_limit: map_number(map, "default-limit").map(|value| value as f32),
            script_name: map_string(map, "script-name"),
        },
        "accum-limit" => app::AppCommand::SetTrackAccumLimit {
            track: track_required()?,
            value: value()? as f32,
        },
        "accum-mode" => app::AppCommand::SetTrackAccumMode {
            track: track_required()?,
            mode: value()? as u32,
        },
        "mute-group" => app::AppCommand::SetTrackMuteGroup {
            track: track_required()?,
            group: value()?.round().clamp(0.0, 8.0) as u8,
        },
        "global-transpose" => app::AppCommand::SetTrackGlobalTranspose {
            track: track_required()?,
            enabled: value()? != 0.0,
        },
        // value = input * 16 + role index (docs/mod-input-roles-spec.md).
        "mod-role" => {
            let packed = value()?.max(0.0) as u32;
            app::AppCommand::SetTrackModRoles {
                track: track_required()?,
                edit: app::ModRolesEdit::Role {
                    input: (packed / 16) as usize,
                    role: sequencer::sequencer::ModInputRole::from_index(packed % 16),
                },
            }
        }
        "mod-steps" => app::AppCommand::SetTrackModRoles {
            track: track_required()?,
            edit: app::ModRolesEdit::Steps(sequencer::sequencer::ModSteps::from_index(value()? as u32)),
        },
        "base-note" => app::AppCommand::SetInstrumentBaseNoteOffset {
            track: track_required()?,
            value: value()? as f32,
        },
        "master-volume" => app::AppCommand::SetMasterVolume {
            value: value()? as f32,
        },
        "bpm" => app::AppCommand::SetBpm {
            bpm: value()?.round() as u32,
        },
        _ => return Err(format!("unknown Slice 3 edit operation {op}")),
    };
    Ok(command)
}

/// One track-settings op (steps / poly / voices / priority / trigger / swing
/// / swing resolution / timebase / mute group / scale) applied to every track
/// of a multi-track selection as a single undo entry.
pub(super) fn apply_track_params_batch_host_command(
    app: &mut app::App,
    payload: &Value,
) -> Result<(app::edit::EditOutcome, Vec<usize>), String> {
    let Value::Map(map) = payload else {
        return Err("Track-settings batch payload was invalid".to_string());
    };
    let op = map_string(map, "op")
        .ok_or_else(|| "Track-settings batch operation was missing".to_string())?;
    let mut tracks = map_usize_list(map, "tracks")
        .ok_or_else(|| "Track-settings batch tracks were invalid".to_string())?;
    tracks.sort_unstable();
    tracks.dedup();
    let track_count = app.state.active_track_count();
    if let Some(track) = tracks.iter().find(|track| **track >= track_count) {
        return Err(format!("Track-settings batch track {track} does not exist"));
    }
    if tracks.is_empty() {
        return Ok((app::edit::EditOutcome::NoOp, tracks));
    }
    let value = map_number(map, "value")
        .filter(|value| value.is_finite())
        .ok_or_else(|| "Track-settings batch value was invalid".to_string())?;
    let outcome = match op.as_str() {
        "set-length" => {
            let n = value.round().max(1.0) as usize;
            let commands = tracks
                .iter()
                .map(|track| app::AppCommand::SetTrackNumSteps { track: *track, n })
                .collect::<Vec<_>>();
            app::edit::apply_recorded_pattern_geometry_commands(
                app,
                &commands,
                "Set track lengths",
            )
        }
        "toggle-poly" => {
            // The panel asked for a target state, so only flip the tracks
            // that differ; toggling all would leave a mixed selection mixed.
            let want_on = value != 0.0;
            let commands = tracks
                .iter()
                .filter(|track| app.state.pattern.track_params[**track].is_polyphonic() != want_on)
                .map(|track| app::AppCommand::ToggleTrackPolyphonic { track: *track })
                .collect::<Vec<_>>();
            app::edit::apply_recorded_track_params_batch(app, &commands)
        }
        _ => {
            let commands = tracks
                .iter()
                .map(|track| slice3_command(map, &op, Some(*track)))
                .collect::<Result<Vec<_>, _>>()?;
            app::edit::apply_recorded_track_params_batch(app, &commands)
        }
    };
    outcome
        .map(|outcome| (outcome, tracks))
        .map_err(|error| format!("could not apply track-settings batch: {error:?}"))
}

/// Mixer-strip ops stay on the targeted per-track invalidation (Mute/Solo
/// already fan the effective-mute/color fields out to every track);
/// everything else falls back to the full whole-track + ui-epoch resync.
/// One scale-editor edit (`seq-tuning`) against the track's current tuning,
/// recorded as a single `SetTrackTuning` (degree drags and morph coalesce).
/// Payload: `{op, track, value?, degree?}`.
pub(super) fn apply_track_tuning_host_command(
    app: &mut app::App,
    payload: &Value,
) -> Result<(app::edit::EditOutcome, Option<usize>), String> {
    let Value::Map(map) = payload else {
        return Err("Scale edit payload was invalid".to_string());
    };
    let track =
        map_usize(map, "track").ok_or_else(|| "Scale edit track was invalid".to_string())?;
    if map_string(map, "op").as_deref() == Some("import-scl") {
        let params = app
            .state
            .pattern
            .track_params
            .get(track)
            .ok_or_else(|| format!("Scale edit track {track} does not exist"))?;
        let (scale_idx, current) = (params.get_fts_scale(), params.tuning());
        return import_scala_scale(app, track, scale_idx, &current);
    }
    let Some(command) = track_tuning_command(app, track, map)? else {
        return Ok((app::edit::EditOutcome::NoOp, Some(track)));
    };
    app::try_apply_command(app, command)
        .map(|outcome| (outcome, Some(track)))
        .map_err(|error| format!("could not apply scale edit: {error:?}"))
}

/// The `SetTrackTuning` one scale-editor edit (`{op, value?, label?,
/// degree?}`, any op but `import-scl`) makes against `track`'s current
/// tuning; `None` when it changes nothing. Shared by the scale editor and
/// the host kinds' `set-tuning`.
pub(super) fn track_tuning_command(
    app: &app::App,
    track: usize,
    map: &std::collections::HashMap<String, Rc<RefCell<Value>>>,
) -> Result<Option<app::AppCommand>, String> {
    use sequencer::scale::{self, TuningMode, MAX_SCALE_DEGREES};
    let op = map_string(map, "op").ok_or_else(|| "Scale edit operation was missing".to_string())?;
    let params = app
        .state
        .pattern
        .track_params
        .get(track)
        .ok_or_else(|| format!("Scale edit track {track} does not exist"))?;
    let value = map_number(map, "value").filter(|value| value.is_finite()).unwrap_or(0.0) as f32;
    let scale_idx = params.get_fts_scale();
    let current = params.tuning();
    let degree_count = scale::base_scale(scale_idx, &current)
        .map(|(base, _)| base.len().min(MAX_SCALE_DEGREES))
        .unwrap_or(0);
    let degree = || {
        map_usize(map, "degree")
            .filter(|degree| *degree < degree_count)
            .ok_or_else(|| "Scale edit degree was invalid".to_string())
    };
    let label = map_string(map, "label");
    let mut tuning = current.clone();
    let edit = match op.as_str() {
        "root" => {
            let root = match &label {
                Some(label) => TUNING_ROOT_NAMES
                    .iter()
                    .position(|name| name.eq_ignore_ascii_case(label))
                    .ok_or_else(|| format!("unknown scale root '{label}'"))?
                    as i32,
                None => value.round() as i32,
            };
            tuning.root = root.rem_euclid(12) as u8;
            app::TuningEdit::Root
        }
        "morph" => {
            tuning.morph = value.clamp(0.0, 1.0);
            app::TuningEdit::Morph
        }
        "mode" => {
            tuning.mode = match &label {
                Some(label) => TuningMode::from_label(label)
                    .ok_or_else(|| format!("unknown scale mapping '{label}'"))?,
                None if value != 0.0 => TuningMode::Map,
                None => TuningMode::Snap,
            };
            app::TuningEdit::Mode
        }
        "offset" => {
            let degree = degree()?;
            tuning.offsets[degree] = value.clamp(-1200.0, 1200.0);
            app::TuningEdit::Offset(degree)
        }
        "clear" => {
            let degree = degree()?;
            tuning.offsets[degree] = 0.0;
            app::TuningEdit::ClearDegree(degree)
        }
        "toggle" => {
            let degree = degree()?;
            tuning.disabled ^= 1 << degree;
            app::TuningEdit::ToggleDegree(degree)
        }
        "reset" => {
            tuning = tuning.without_degree_edits();
            app::TuningEdit::Reset
        }
        "just" => {
            tuning = scale::justify(scale_idx, &current);
            app::TuningEdit::Justify
        }
        "rand" => {
            let seed = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|elapsed| elapsed.as_nanos() as u64)
                .unwrap_or(0x9E37_79B9);
            tuning = scale::randomize(scale_idx, &current, value.abs().min(600.0), seed);
            app::TuningEdit::Randomize
        }
        "stretch" => {
            tuning = scale::stretch(scale_idx, &current, value.clamp(-600.0, 600.0));
            app::TuningEdit::Stretch
        }
        _ => return Err(format!("unknown scale edit operation {op}")),
    };
    if tuning == current {
        return Ok(None);
    }
    Ok(Some(app::AppCommand::SetTrackTuning {
        track,
        tuning: Box::new(tuning),
        scale_idx: None,
        edit,
    }))
}

/// Scale editor `.scl…`: pick a Scala file and make it the track's scale.
/// Turns the scale on when it was Off; both land as one undo step.
fn import_scala_scale(
    app: &mut app::App,
    track: usize,
    scale_idx: usize,
    current: &sequencer::scale::TrackTuning,
) -> Result<(app::edit::EditOutcome, Option<usize>), String> {
    let Some(path) = choose_scala_path()? else {
        return Ok((app::edit::EditOutcome::NoOp, Some(track)));
    };
    let text = std::fs::read_to_string(&path)
        .map_err(|error| format!("could not read {}: {error}", path.display()))?;
    let stem = path
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_else(|| "Scala".to_string());
    let custom = sequencer::scale::parse_scl(&text, &stem)
        .map_err(|error| format!("{}: {error}", path.display()))?;
    let scale_idx = if scale_idx == sequencer::scale::SCALE_OFF { 1 } else { scale_idx };
    let tuning = scala_tuning(current, custom);
    app::try_apply_command(
        app,
        app::AppCommand::SetTrackTuning {
            track,
            tuning: Box::new(tuning),
            scale_idx: Some(scale_idx),
            edit: app::TuningEdit::ImportScala,
        },
    )
    .map(|outcome| (outcome, Some(track)))
    .map_err(|error| format!("could not import Scala scale: {error:?}"))
}

/// The tuning an imported scale starts from: root and morph kept, degree
/// edits dropped, and Map for scales that are not 12-or-fewer-note.
fn scala_tuning(
    current: &sequencer::scale::TrackTuning,
    custom: sequencer::scale::CustomScale,
) -> sequencer::scale::TrackTuning {
    use sequencer::scale::{TrackTuning, TuningMode};
    TrackTuning {
        root: current.root,
        morph: current.morph,
        mode: if custom.cents.len() <= 12 && (custom.period - 1200.0).abs() < 0.5 {
            TuningMode::Snap
        } else {
            TuningMode::Map
        },
        custom: Some(std::sync::Arc::new(custom)),
        ..TrackTuning::DEFAULT
    }
}

#[cfg(target_os = "macos")]
fn choose_scala_path() -> Result<Option<std::path::PathBuf>, String> {
    crate::application_menu::choose_scala_path()
}

#[cfg(not(target_os = "macos"))]
fn choose_scala_path() -> Result<Option<std::path::PathBuf>, String> {
    Err("Scala import needs the macOS file picker".to_string())
}

pub(super) fn slice3_track_mixer_invalidation(payload: &Value) -> Option<TrackMixerInvalidation> {
    let Value::Map(map) = payload else {
        return None;
    };
    match map_string(map, "op")?.as_str() {
        "volume" => Some(TrackMixerInvalidation::Volume),
        "pan" => Some(TrackMixerInvalidation::Pan),
        "toggle-mute" | "set-mute" => Some(TrackMixerInvalidation::Mute),
        "toggle-solo" | "set-solo" => Some(TrackMixerInvalidation::Solo),
        _ => None,
    }
}

/// Bus-fader drags likewise skip the ui-epoch resync; discrete bus ops
/// (mute/solo toggles) keep it.
pub(super) fn bus_mixer_targeted_invalidation(payload: &Value) -> Option<BusMixerInvalidation> {
    let Value::Map(map) = payload else {
        return None;
    };
    match map_string(map, "op")?.as_str() {
        "volume" => Some(BusMixerInvalidation::Volume),
        "toggle-mute" | "set-mute" => Some(BusMixerInvalidation::Mute),
        "toggle-solo" | "set-solo" => Some(BusMixerInvalidation::Solo),
        _ => None,
    }
}

pub(super) fn apply_bus_mixer_history_host_command(
    app: &mut app::App,
    payload: &Value,
) -> Result<(app::edit::EditOutcome, usize), String> {
    let Value::Map(map) = payload else {
        return Err("Bus mixer edit payload was invalid".to_string());
    };
    let op = map_string(map, "op")
        .ok_or_else(|| "Bus mixer edit operation was missing".to_string())?;
    let requested_bus_idx = map_usize(map, "bus")
        .ok_or_else(|| "Bus mixer edit bus was invalid".to_string())?;
    let bus = map_string(map, "bus-id")
        .and_then(|value| value.parse::<u64>().ok())
        .map(sequencer::sequencer::BusId)
        .ok_or_else(|| "Bus mixer edit stable bus ID was invalid".to_string())?;
    let bus_idx = app
        .buses
        .iter()
        .position(|channel| channel.id == bus)
        .ok_or_else(|| {
            format!(
                "Bus mixer edit bus {requested_bus_idx} ({}) no longer exists",
                bus.0,
            )
        })?;
    let command = match op.as_str() {
        "volume" => app::AppCommand::SetBusVolume {
            bus,
            value: map_number(map, "value")
                .filter(|value| value.is_finite())
                .ok_or_else(|| "Bus mixer volume was invalid".to_string())?
                as f32,
        },
        "toggle-mute" => app::AppCommand::ToggleBusMute { bus },
        "toggle-solo" => app::AppCommand::ToggleBusSolo { bus },
        // Absolute (`seq-set-bus-mute`/`-solo`): toggle only when the bus
        // differs when the command lands.
        "set-mute" | "set-solo" => {
            let channel = &app.buses[bus_idx];
            let Some(command) = absolute_as_toggle(
                map,
                &op,
                (channel.mute, channel.solo),
                app::AppCommand::ToggleBusMute { bus },
                app::AppCommand::ToggleBusSolo { bus },
            ) else {
                return Ok((app::edit::EditOutcome::NoOp, bus_idx));
            };
            command
        }
        _ => return Err(format!("Unsupported bus mixer edit operation: {op}")),
    };
    app::try_apply_command(app, command)
        .map(|outcome| (outcome, bus_idx))
        .map_err(|error| format!("could not apply bus mixer edit: {error:?}"))
}

pub(super) fn map_usize_list(
    map: &std::collections::HashMap<String, Rc<RefCell<Value>>>,
    key: &str,
) -> Option<Vec<usize>> {
    let cell = map.get(key)?;
    let Value::List(values) = &*cell.borrow() else {
        return None;
    };
    values
        .iter()
        .map(|value| match &*value.borrow() {
            Value::Number(value)
                if value.is_finite() && *value >= 0.0 && *value <= usize::MAX as f64 =>
            {
                Some(*value as usize)
            }
            _ => None,
        })
        .collect()
}

pub(super) fn apply_piano_roll_history_host_command(
    app: &mut app::App,
    selection: &Arc<Mutex<HashSet<u64>>>,
    move_state: &Arc<Mutex<Option<PianoRollMoveState>>>,
    clipboard: &PianoRollClipboard,
    payload: &Value,
) -> Result<(app::edit::EditOutcome, String, usize), String> {
    let Value::Map(map) = payload else {
        return Err("piano-roll edit payload was invalid".to_string());
    };
    let track = map_usize(map, "track")
        .ok_or_else(|| "piano-roll edit track was invalid".to_string())?;
    if track >= app.state.active_track_count() {
        return Err(format!("piano-roll edit track {track} was out of range"));
    }
    let action = map
        .get("action")
        .map(|value| value.borrow().clone())
        .ok_or_else(|| "piano-roll edit action was missing".to_string())?;
    // The App is the authority on the edit target (clip-edit-target spec 3.2):
    // resolve the focus here, plan and apply against it, and record through
    // the focus-aware mutation so pool/take targets get pool-first writes.
    let focus = app.track_edit_focus(track);
    let lanes = PianoRollLanes::new(&app.state, track, PianoRollFocusSpec::from_focus(focus));
    let plan = piano_roll_history_plan(&lanes, &action, clipboard)?
        .ok_or_else(|| "piano-roll action is not recordable at this boundary".to_string())?;
    let mut status = None;
    let outcome = app::edit::apply_recorded_focus_step_mutation(
        app,
        focus,
        &plan.steps,
        plan.label,
        |app| {
            let lanes =
                PianoRollLanes::new(&app.state, track, PianoRollFocusSpec::from_focus(focus));
            status = Some(
                apply_piano_roll_action_with_clipboard(
                    &lanes,
                    selection,
                    move_state,
                    clipboard,
                    &action,
                )
                .map_err(app::edit::EditError::ReplayFailed)?,
            );
            Ok(())
        },
    )
    .map_err(|error| format!("could not apply piano-roll edit: {error:?}"))?;
    Ok((
        outcome,
        status.unwrap_or_else(|| "piano-roll edit made no change".to_string()),
        track,
    ))
}

pub(super) struct ActivePianoRollHistoryGesture {
    pub(super) kind: PianoRollDragKind,
    pub(super) track: usize,
    pub(super) transaction: app::edit::FocusStepGesture,
}

pub(super) fn piano_roll_host_action(payload: &Value) -> Result<(usize, Value), String> {
    let Value::Map(map) = payload else {
        return Err("piano-roll gesture payload was invalid".to_string());
    };
    let track = map_usize(map, "track")
        .ok_or_else(|| "piano-roll gesture track was invalid".to_string())?;
    let action = map
        .get("action")
        .map(|value| value.borrow().clone())
        .ok_or_else(|| "piano-roll gesture action was missing".to_string())?;
    Ok((track, action))
}

pub(super) fn apply_piano_roll_gesture_update(
    app: &mut app::App,
    selection: &Arc<Mutex<HashSet<u64>>>,
    move_state: &Arc<Mutex<Option<PianoRollMoveState>>>,
    active: &mut Option<ActivePianoRollHistoryGesture>,
    payload: &Value,
) -> Result<(String, usize), String> {
    let (track, action) = piano_roll_host_action(payload)?;
    if track >= app.state.active_track_count() {
        return Err(format!("piano-roll gesture track {track} was out of range"));
    }
    let Some(PianoRollGestureCommand::Update(kind)) = piano_roll_gesture_command(&action) else {
        return Err("piano-roll gesture update action was invalid".to_string());
    };
    // Resolve the focus authoritatively from the App (clip-edit-target spec
    // 3.2). A live gesture whose resolved focus moved — scene launch,
    // re-bind, invalidation — is rolled back rather than continued against
    // the wrong target (spec 3.3.3).
    let focus = app.track_edit_focus(track);
    if active.as_ref().is_some_and(|gesture| {
        gesture.kind != kind || gesture.track != track || gesture.transaction.focus() != focus
    }) {
        let previous = active.take().expect("active gesture disappeared");
        previous
            .transaction
            .rollback(app)
            .map_err(|error| format!("could not roll back interrupted gesture: {error:?}"))?;
        *move_state.lock().unwrap() = None;
    }
    let lanes = PianoRollLanes::new(&app.state, track, PianoRollFocusSpec::from_focus(focus));
    let touched = piano_roll_gesture_touched_steps(&lanes, move_state, &action)?;
    if active.is_none() {
        let label = match kind {
            PianoRollDragKind::Move => "Move piano-roll notes",
            PianoRollDragKind::Resize => "Resize piano-roll notes",
            PianoRollDragKind::Stretch => "Stretch piano-roll notes",
        };
        *active = Some(ActivePianoRollHistoryGesture {
            kind,
            track,
            transaction: app::edit::FocusStepGesture::begin(app, focus, &touched, label)
                .map_err(|error| format!("could not begin piano-roll gesture: {error:?}"))?,
        });
    } else if let Err(error) = active
        .as_mut()
        .expect("active gesture disappeared")
        .transaction
        .capture_additional_steps(app, &touched)
    {
        let gesture = active.take().expect("active gesture disappeared");
        let rollback = gesture.transaction.rollback(app);
        *move_state.lock().unwrap() = None;
        return match rollback {
            Ok(()) => Err(format!("could not extend piano-roll gesture: {error:?}")),
            Err(rollback_error) => Err(format!(
                "could not extend piano-roll gesture: {error:?}; rollback failed: {rollback_error:?}"
            )),
        };
    }
    let lanes = PianoRollLanes::new(&app.state, track, PianoRollFocusSpec::from_focus(focus));
    let status = match apply_piano_roll_action(
        &lanes,
        selection,
        move_state,
        &action,
    ) {
        Ok(status) => status,
        Err(error) => {
            let gesture = active.take().expect("active gesture disappeared");
            let rollback = gesture.transaction.rollback(app);
            *move_state.lock().unwrap() = None;
            return match rollback {
                Ok(()) => Err(error),
                Err(rollback_error) => Err(format!(
                    "{error}; gesture rollback failed: {rollback_error:?}"
                )),
            };
        }
    };
    app.state.publish_scheduler_snapshot();
    Ok((status, track))
}

pub(super) fn finish_piano_roll_gesture(
    app: &mut app::App,
    move_state: &Arc<Mutex<Option<PianoRollMoveState>>>,
    active: &mut Option<ActivePianoRollHistoryGesture>,
    payload: &Value,
) -> Result<(app::edit::EditOutcome, usize), String> {
    let (track, action) = piano_roll_host_action(payload)?;
    let Some(PianoRollGestureCommand::Finish(kind)) = piano_roll_gesture_command(&action) else {
        return Err("piano-roll gesture finish action was invalid".to_string());
    };
    let Some(gesture) = active.take() else {
        *move_state.lock().unwrap() = None;
        return Ok((app::edit::EditOutcome::NoOp, track));
    };
    if gesture.kind != kind || gesture.track != track {
        gesture
            .transaction
            .rollback(app)
            .map_err(|error| format!("could not roll back mismatched gesture: {error:?}"))?;
        *move_state.lock().unwrap() = None;
        return Err("piano-roll gesture finished with a different edit kind".to_string());
    }
    *move_state.lock().unwrap() = None;
    gesture
        .transaction
        .commit(app)
        .map(|outcome| (outcome, track))
        .map_err(|error| format!("could not commit piano-roll gesture: {error:?}"))
}

pub(super) fn map_u32(map: &std::collections::HashMap<String, Rc<RefCell<Value>>>, key: &str) -> Option<u32> {
    map_number(map, key).and_then(|value| {
        (value.is_finite() && value >= 0.0 && value <= u32::MAX as f64).then_some(value as u32)
    })
}

pub(super) fn map_u8_list(
    map: &std::collections::HashMap<String, Rc<RefCell<Value>>>,
    key: &str,
) -> Option<Vec<u8>> {
    let cell = map.get(key)?;
    let Value::List(items) = &*cell.borrow() else {
        return None;
    };
    Some(
        items
            .iter()
            .filter_map(|item| match &*item.borrow() {
                Value::Number(value) if *value >= 0.0 && *value <= u8::MAX as f64 => {
                    Some(*value as u8)
                }
                _ => None,
            })
            .collect(),
    )
}

pub(super) fn rack_slot_snapshot_for_host(
    state: &Arc<SequencerState>,
    track: usize,
    slot_idx: usize,
) -> Option<sequencer::sequencer::RackSlotSnapshot> {
    // `enabled` is what the playing scene plays (docs/rig-spec.md §3.2).
    state.resolved_live_rack_slot(track, slot_idx)
}

pub(super) fn rack_slot_effect_param_needs_panel_rebuild(
    state: &Arc<SequencerState>,
    track: usize,
    rack_slot: usize,
    effect_slot: usize,
    param_idx: usize,
) -> bool {
    rack_slot_snapshot_for_host(state, track, rack_slot)
        .and_then(|slot| slot.effect_descriptors.get(effect_slot).cloned())
        .and_then(|descriptor| descriptor.params.get(param_idx).cloned())
        .is_none_or(|param| param_change_needs_fx_rebuild(&param))
}

/// Whether a change of `param`'s value redefines model data the host kinds
/// derive (and so bumps `fx_epoch`). A param's own value, text and which
/// modulation source settings show (`param.visible`) are live fields, so an
/// option or toggle edit needs no rebuild; the sampler's `sens` and `slice`
/// mode re-derive the slice markers the waveform draws.
pub(super) fn param_change_needs_fx_rebuild(param: &sequencer::effects::ParamDescriptor) -> bool {
    matches!(param.name.as_str(), "sens" | "slice")
}

pub(super) struct QuantizeStepsOutcome {
    pub(super) outcome: app::edit::EditOutcome,
    pub(super) affected: Vec<(usize, Vec<usize>)>,
    pub(super) selection_update: Option<(usize, Vec<usize>)>,
    pub(super) status: String,
}

pub(super) fn apply_quantize_steps_host_command(
    app: &mut app::App,
    default_track: usize,
    selected_steps: &Arc<Mutex<HashSet<usize>>>,
    active_delete_target: &Arc<Mutex<Option<ActiveDeleteTarget>>>,
    payload: &Value,
) -> Result<QuantizeStepsOutcome, String> {
    use sequencer::quantize::{quantize_step_time, QuantizeGrid};
    use sequencer::sequencer::StepSnapshot;
    use std::collections::BTreeMap;

    let map = match payload {
        Value::Map(map) => Some(map),
        Value::Nil => None,
        _ => return Err("quantize-steps payload was invalid".to_string()),
    };

    let grid = match map.and_then(|m| map_string(m, "grid")) {
        Some(label) => QuantizeGrid::from_label(&label)
            .ok_or_else(|| format!("unknown quantize grid '{label}'"))?,
        None => QuantizeGrid::DEFAULT,
    };
    let amount = map
        .and_then(|m| map_number(m, "amount"))
        .filter(|value| value.is_finite())
        .unwrap_or(1.0)
        .clamp(0.0, 1.0);
    let quantize_all = map.is_some_and(|m| map_bool(m, "all"));
    let explicit_steps = map.and_then(|m| map_usize_list(m, "steps"));
    let primary_track = map
        .and_then(|m| map_usize(m, "track"))
        .unwrap_or(default_track);
    let track_count = app.state.active_track_count();
    if primary_track >= track_count {
        return Err(format!("quantize-steps track {primary_track} was out of range"));
    }

    let current_selection: Vec<usize> = {
        let guard = selected_steps.lock().unwrap();
        let mut steps = guard.iter().copied().collect::<Vec<_>>();
        steps.sort_unstable();
        steps
    };
    let follow_selection =
        !quantize_all && explicit_steps.is_none() && !current_selection.is_empty();

    let mut tracks = if let Some(explicit_tracks) = map.and_then(|m| map_usize_list(m, "tracks")) {
        explicit_tracks
            .into_iter()
            .filter(|track| *track < track_count)
            .collect::<Vec<_>>()
    } else if follow_selection {
        match active_delete_target.lock().unwrap().as_ref() {
            Some(ActiveDeleteTarget::TrackSteps { tracks }) if tracks.len() >= 2 => tracks
                .iter()
                .copied()
                .filter(|track| *track < track_count)
                .collect(),
            _ => vec![primary_track],
        }
    } else {
        vec![primary_track]
    };
    tracks.sort_unstable();
    tracks.dedup();
    if tracks.is_empty() {
        tracks.push(primary_track);
    }

    struct IncomingNote {
        source_step: usize,
        note: PianoRollNote,
    }
    struct TrackQuantizePlan {
        track: usize,
        /// Source steps (cleared before merging), with their undo snapshots.
        snapshots: HashMap<usize, StepSnapshot>,
        incoming: BTreeMap<usize, Vec<IncomingNote>>,
        affected_steps: Vec<usize>,
        selection_map: HashMap<usize, Vec<usize>>,
    }

    let mut plans = Vec::new();
    let mut total_moved_notes = 0usize;
    let mut total_active_notes = 0usize;

    for track in tracks {
        let num_steps = app.state.pattern.track_params[track]
            .get_num_steps()
            .min(MAX_STEPS);
        if num_steps == 0 {
            continue;
        }
        let timebase = app.state.pattern.track_params[track].get_timebase();
        let step_beats = timebase.step_beats(num_steps);
        let mut target_steps = if quantize_all {
            (0..num_steps).collect::<Vec<_>>()
        } else if let Some(steps) = &explicit_steps {
            steps
                .iter()
                .copied()
                .filter(|step| *step < num_steps)
                .collect::<Vec<_>>()
        } else if !current_selection.is_empty() {
            current_selection
                .iter()
                .copied()
                .filter(|step| *step < num_steps)
                .collect::<Vec<_>>()
        } else {
            (0..num_steps).collect::<Vec<_>>()
        };
        target_steps.sort_unstable();
        target_steps.dedup();

        let mut snapshots = HashMap::new();
        let mut incoming: BTreeMap<usize, Vec<IncomingNote>> = BTreeMap::new();
        let mut affected_steps = Vec::new();
        let mut moved_notes = 0usize;
        let mut selection_map: HashMap<usize, Vec<usize>> = HashMap::new();

        for step in target_steps {
            let snapshot = app.state.capture_step_snapshot(track, step);
            if !snapshot.active {
                continue;
            }
            let step_duration = snapshot.params[StepParam::Duration.index()]
                .max(PIANO_ROLL_MIN_DURATION);
            let source_notes: Vec<PianoRollNote> = if snapshot.chord.is_empty() {
                vec![PianoRollNote {
                    transpose: snapshot.params[StepParam::Transpose.index()],
                    duration: step_duration,
                    delay: piano_roll_sanitize_delay(snapshot.params[StepParam::Delay.index()]),
                    id: 0,
                }]
            } else {
                snapshot
                    .chord
                    .iter()
                    .enumerate()
                    .map(|(idx, transpose)| {
                        let duration = snapshot
                            .chord_durations
                            .get(idx)
                            .copied()
                            .unwrap_or(0.0);
                        let delay = snapshot.chord_delays.get(idx).copied().unwrap_or(0.0);
                        let id = snapshot.chord_ids.get(idx).copied().unwrap_or(0);
                        PianoRollNote {
                            transpose: *transpose,
                            duration: if duration > 0.0 {
                                duration
                            } else {
                                step_duration
                            },
                            delay: piano_roll_sanitize_delay(delay),
                            id,
                        }
                    })
                    .collect()
            };
            total_active_notes += source_notes.len();

            let quantized: Vec<(usize, PianoRollNote, bool)> = source_notes
                .into_iter()
                .map(|note| {
                    let (dest_step, dest_delay) = quantize_step_time(
                        step as f64 + note.delay as f64,
                        num_steps,
                        step_beats,
                        grid,
                        amount,
                        true,
                    );
                    let changed = dest_step != step || (dest_delay - note.delay).abs() > 1.0e-5;
                    (
                        dest_step,
                        PianoRollNote {
                            delay: dest_delay,
                            ..note
                        },
                        changed,
                    )
                })
                .collect();

            let changed_here = quantized.iter().filter(|(_, _, changed)| *changed).count();
            if changed_here == 0 {
                continue;
            }
            moved_notes += changed_here;
            affected_steps.push(step);
            snapshots.insert(step, snapshot);
            let mut dests = Vec::new();
            for (dest_step, note, _) in quantized {
                affected_steps.push(dest_step);
                dests.push(dest_step);
                incoming
                    .entry(dest_step)
                    .or_default()
                    .push(IncomingNote {
                        source_step: step,
                        note,
                    });
            }
            dests.sort_unstable();
            dests.dedup();
            selection_map.insert(step, dests);
        }

        if moved_notes > 0 {
            affected_steps.sort_unstable();
            affected_steps.dedup();
            total_moved_notes += moved_notes;
            plans.push(TrackQuantizePlan {
                track,
                snapshots,
                incoming,
                affected_steps,
                selection_map,
            });
        }
    }

    if total_moved_notes == 0 {
        let status = if total_active_notes == 0 {
            "no active steps to quantize".to_string()
        } else {
            format!("steps already quantized to {}", grid.label())
        };
        return Ok(QuantizeStepsOutcome {
            outcome: app::edit::EditOutcome::NoOp,
            affected: Vec::new(),
            selection_update: None,
            status,
        });
    }

    let targets: Vec<(usize, Vec<usize>)> = plans
        .iter()
        .map(|plan| (plan.track, plan.affected_steps.clone()))
        .collect();
    let outcome = app::edit::apply_recorded_multi_track_step_mutation(
        app,
        &targets,
        "Quantize steps",
        "Quantize steps on tracks",
        |app| {
            for plan in &plans {
                for &source_step in plan.snapshots.keys() {
                    app.state.clear_step_payload_no_publish(plan.track, source_step);
                }
                let lanes = PianoRollLanes::live(&app.state, plan.track);
                for (&dest_step, incoming_notes) in &plan.incoming {
                    let existing_active = app.state.pattern.patterns[plan.track].is_active(dest_step);
                    let first_source = incoming_notes[0].source_step;
                    let same_source = incoming_notes
                        .iter()
                        .all(|item| item.source_step == first_source);
                    if !existing_active && same_source {
                        let mut snap = plan.snapshots[&first_source].clone();
                        if snap.chord.is_empty() && incoming_notes.len() == 1 {
                            snap.params[StepParam::Delay.index()] = incoming_notes[0].note.delay;
                            app.state.restore_step_snapshot_no_publish(
                                plan.track,
                                dest_step,
                                &snap,
                            );
                        } else {
                            let notes: Vec<PianoRollNote> =
                                incoming_notes.iter().map(|item| item.note).collect();
                            snap.chord = notes.iter().map(|n| n.transpose).collect();
                            snap.chord_durations = notes.iter().map(|n| n.duration).collect();
                            snap.chord_delays = notes.iter().map(|n| n.delay).collect();
                            snap.chord_ids = notes.iter().map(|n| n.id).collect();
                            snap.params[StepParam::Transpose.index()] = notes[0].transpose;
                            snap.params[StepParam::Duration.index()] = notes
                                .iter()
                                .map(|n| n.duration)
                                .fold(PIANO_ROLL_MIN_DURATION, f32::max);
                            snap.params[StepParam::Delay.index()] = 0.0;
                            app.state.restore_step_snapshot_no_publish(
                                plan.track,
                                dest_step,
                                &snap,
                            );
                        }
                    } else {
                        if !existing_active {
                            let seed_source = incoming_notes
                                .iter()
                                .find(|item| item.source_step == dest_step)
                                .map(|item| item.source_step)
                                .unwrap_or(first_source);
                            let mut seed = plan.snapshots[&seed_source].clone();
                            seed.chord.clear();
                            seed.chord_durations.clear();
                            seed.chord_delays.clear();
                            seed.chord_ids.clear();
                            seed.params[StepParam::Delay.index()] = 0.0;
                            app.state.restore_step_snapshot_no_publish(
                                plan.track,
                                dest_step,
                                &seed,
                            );
                        }
                        let mut merged = if existing_active {
                            lanes.note_entries(dest_step)
                        } else {
                            Vec::new()
                        };
                        merged.extend(incoming_notes.iter().map(|item| item.note));
                        lanes.set_note_entries(dest_step, &merged);
                    }
                }
            }
            Ok(())
        },
    )
    .map_err(|error| format!("could not quantize steps: {error:?}"))?;

    let mut selection_update = None;
    if follow_selection && matches!(outcome, app::edit::EditOutcome::Applied(_)) {
        if let Some(primary_plan) = plans.iter().find(|plan| plan.track == primary_track) {
            let mut next_selected = HashSet::new();
            for &step in &current_selection {
                if let Some(dests) = primary_plan.selection_map.get(&step) {
                    next_selected.extend(dests.iter().copied());
                } else {
                    next_selected.insert(step);
                }
            }
            let mut guard = selected_steps.lock().unwrap();
            let mut changed: Vec<usize> =
                guard.symmetric_difference(&next_selected).copied().collect();
            changed.sort_unstable();
            if !changed.is_empty() {
                *guard = next_selected;
                selection_update = Some((primary_track, changed));
            }
        }
    }

    let status = sequencer::quantize::quantize_summary(total_moved_notes, grid, amount);
    let affected = plans
        .into_iter()
        .map(|plan| (plan.track, plan.affected_steps))
        .collect();
    Ok(QuantizeStepsOutcome {
        outcome,
        affected,
        selection_update,
        status,
    })
}

pub(super) struct AgentDraftApplyResult {
    pub(super) track_index: usize,
    pub(super) created_track: bool,
}

pub(super) struct AgentFinalizeResult {
    pub(super) track_index: usize,
    pub(super) instrument_name: String,
}

pub(super) struct AgentEffectApplyResult {
    pub(super) track_index: usize,
    pub(super) slot_index: usize,
}

pub(super) struct AgentEffectFinalizeResult {
    pub(super) track_index: Option<usize>,
    pub(super) slot_index: Option<usize>,
    pub(super) effect_name: String,
}
