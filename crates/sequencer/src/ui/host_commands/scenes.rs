use crate::*;
use sequencer::quantized_launch::{LaunchQuantize, PatternLaunchTarget, QuantizedLaunchOwner};

fn adjacent_scene_index(state: &SequencerState, delta: i32) -> Option<usize> {
    use sequencer::quantized_launch::{PatternLaunchTarget, QuantizedLaunchOwner};
    let current = match state.quantized_launches().pending_target(QuantizedLaunchOwner::Transport) {
        Some(PatternLaunchTarget::Scene { scene } | PatternLaunchTarget::SceneTracks { scene, .. }) => scene,
        _ => state.current_scene_index(),
    };
    let target = current.checked_add_signed(delta as isize)?;
    (target < state.scene_count()).then_some(target)
}

/// `{:idx scene :quantize "off"}`, an immediate `switch-pattern` payload.
fn switch_now_payload(scene: usize) -> Value {
    Value::Map(
        [
            ("idx".to_string(), Value::Number(scene as f64)),
            ("quantize".to_string(), Value::String("off".to_string())),
            // Structural callers need the scene current when this returns,
            // not at the scheduler's frontier (see `make_payload_scene_current`).
            ("now".to_string(), Value::Bool(true)),
        ]
        .into_iter()
        .map(|(key, value)| (key, Rc::new(RefCell::new(value))))
        .collect(),
    )
}

/// `clone-pattern` / `delete-pattern` act on the current scene; an `:idx` in
/// the payload names another one, which is made current first (an immediate
/// launch, as `switch-pattern` with `:quantize "off"`). Returns the scene
/// that was current before, or `Err(())` when the payload's scene is out of
/// range or could not be launched (a status says why).
fn make_payload_scene_current(
    payload: &Value,
    app: &mut app::App,
    editor: &mut Editor,
    ctx: &mut LoopCtx<'_>,
) -> Result<usize, ()> {
    let previous = app.state.current_scene_index();
    let Some(idx) = extract_usize_from_payload(payload, "idx") else {
        return Ok(previous);
    };
    if idx >= app.state.scene_count() {
        editor.handle_host_event(HostEvent::Status(format!(
            "Scene {} does not exist",
            idx + 1
        )));
        return Err(());
    }
    if idx != previous {
        handle("switch-pattern", switch_now_payload(idx), app, editor, ctx);
    }
    if app.state.current_scene_index() == idx {
        Ok(previous)
    } else {
        Err(())
    }
}

pub(super) const COMMANDS: &[&str] = &[
    "set-scene-launch-quantize",
    "fork-track-pattern",
    "clone-track-pattern",
    "duplicate-track-pattern",
    "move-track-pattern-slot",
    "rename-track-pattern",
    "copy-track-pattern",
    "paste-track-pattern",
    "insert-empty-track-pattern",
    "delete-track-pattern",
    "delete-track-patterns",
    "set-scene-cell",
    "clear-scene-cell",
    "launch-track-pattern",
    "focus-track-pattern",
    "switch-pattern",
    "switch-pattern-relative",
    "rename-scene",
    "reorder-scene",
    "propagate-current-track-to-all-patterns",
    "clone-pattern",
    "copy-scene-to-new-bank",
    "delete-pattern",
];

/// `set-scene-cell` / `clear-scene-cell` addressed by stable ids
/// (`launch-cell!`, `stop-track-cell!`): `:track-id`
/// resolved to the track's position when the command lands, and no
/// `:scene` meaning the current scene. Legacy payloads (`:scene :track`)
/// pass through unchanged.
fn scene_cell_by_ids(app: &app::App, payload: Value) -> Result<Value, String> {
    let Value::Map(map) = &payload else {
        return Ok(payload);
    };
    let Some(id) = map.get("track-id") else {
        return Ok(payload);
    };
    let id = super::track_settings::value_id(&id.borrow()).ok_or("track-id takes a track id")?;
    let track =
        live_track_index(app, sequencer::sequencer::TrackId(id)).ok_or("the track is gone")?;
    let number = |n: usize| Rc::new(RefCell::new(Value::Number(n as f64)));
    let mut map = map.clone();
    map.insert("track".to_string(), number(track));
    if !map.contains_key("scene") {
        map.insert("scene".to_string(), number(app.state.current_scene_index()));
    }
    Ok(Value::Map(map))
}

/// The transport launch quantize named `label`.
fn launch_quantize(label: &str) -> Result<LaunchQuantize, String> {
    LaunchQuantize::from_transport_label(label)
        .ok_or_else(|| format!("Unknown scene launch quantization: {label}"))
}

/// The payload's `:quantize` label (absent: off), parsed. A stopped
/// transport has no boundary to wait for, so it launches now: off.
fn payload_launch_quantize(payload: &Value, playing: bool) -> Result<LaunchQuantize, String> {
    let quantize =
        launch_quantize(&extract_string_from_payload(payload, "quantize").unwrap_or_else(|| "off".to_string()))?;
    Ok(if playing { quantize } else { LaunchQuantize::Off })
}

/// `payload_launch_quantize`, or `None` after an error event naming it.
fn launch_quantize_from_payload(
    payload: &Value,
    playing: bool,
    editor: &mut Editor,
) -> Option<LaunchQuantize> {
    payload_launch_quantize(payload, playing)
        .map_err(|error| editor.handle_host_event(HostEvent::Error(error)))
        .ok()
}

/// Queue `target` at `quantize` under `track`'s `TrackClip` owner (a
/// re-click on the same track replaces its pending launch). The status
/// names it as track `track`'s `what` ("clip 7", "stop").
fn queue_track_clip_launch(
    state: &SequencerState,
    target: PatternLaunchTarget,
    quantize: LaunchQuantize,
    track: usize,
    what: &str,
) -> Result<String, String> {
    let owner = QuantizedLaunchOwner::TrackClip(track as u32);
    match state.schedule_quantized_pattern_launch(target, quantize, owner) {
        Ok(token) => Ok(format!(
            "Queued track {} {what} at {} (launch {token})",
            track + 1,
            quantize.transport_label(),
        )),
        Err(error) => Err(format!("Could not queue track {} {what}: {error:?}", track + 1)),
    }
}

/// Report a status (`Ok`) or an error.
/// Point the piano roll at `track`'s new edit focus within this command, so
/// natives later in the same tick read it. The reactive tick's projection
/// then sees no change, so the stale note selection (whose ids address the
/// old source) is dropped here instead, as the tick would.
fn project_piano_roll_focus(app: &app::App, ctx: &LoopCtx<'_>, track: usize) {
    let focus = super::super::piano_roll::PianoRollFocusSpec::from_focus(app.track_edit_focus(track));
    let changed = std::mem::replace(&mut *ctx.shared.piano_roll_focus.lock().unwrap(), focus) != focus;
    if changed {
        let had_selection = {
            let mut selection = ctx.shared.piano_roll_selection.lock().unwrap();
            let had_selection = !selection.is_empty();
            selection.clear();
            had_selection
        };
        *ctx.shared.piano_roll_move_state.lock().unwrap() = None;
        if had_selection {
            ctx.shared.fx_epoch.fetch_add(1, Ordering::Relaxed);
        }
    }
}

fn report(editor: &mut Editor, result: Result<String, String>) {
    editor.handle_host_event(match result {
        Ok(status) => HostEvent::Status(status),
        Err(error) => HostEvent::Error(error),
    });
}

/// `clear-scene-cell {:scene :track}` (or by `:track-id`, see
/// `scene_cell_by_ids`): clear that cell, one undo step. With `:stop true`
/// (the mixer's clip stop, `stop-track-cell!`) a cell of the current scene
/// stops its lane too, at the payload's `:quantize`: unquantized at once,
/// else the cell clears now and a `TrackStop` launch silences the lane at
/// the boundary. While the arrangement plays, the stop hands the track back
/// to it at once instead, and no cell changes. Returns the status to report. The live handler and the
/// capture harness both run it.
pub(crate) fn clear_scene_cell_command(app: &mut app::App, payload: Value) -> Result<String, String> {
    let payload = scene_cell_by_ids(app, payload).map_err(|error| format!("clear-scene-cell: {error}"))?;
    let (Some(scene), Some(track)) = (
        extract_usize_from_payload(&payload, "scene"),
        extract_usize_from_payload(&payload, "track"),
    ) else {
        return Err("Scene cell clear failed: missing scene or track".to_string());
    };
    let stop = extract_bool_from_payload(&payload, "stop");
    let current = scene == app.state.current_scene_index();
    let mut quantize = LaunchQuantize::Off;
    if stop {
        // Over the playing arrangement a clip is an override: stopping it
        // hands the track back to the timeline, as the arrangement's lit
        // override tile and an audio track's stop do. The scene keeps its
        // cell: its cells are the arrangement's rows, and clearing one would
        // silence the lane wherever a row resolves this scene.
        if current && (app.song_playback_authority_active() || app.pending_capture_active()) {
            return app.set_arrangement_hold(track, true);
        }
        quantize = payload_launch_quantize(&payload, app.state.is_playing())?;
    }
    let queued = current && quantize != LaunchQuantize::Off;
    let mode = match (stop, queued) {
        (false, _) => sequencer::sequencer::SceneCellClear::Edit,
        (true, false) => sequencer::sequencer::SceneCellClear::StopNow,
        (true, true) => sequencer::sequencer::SceneCellClear::StopAtBoundary,
    };
    let num_tracks = app.tracks.len();
    let cleared = app.apply_recorded_scene_structure_mutation("Clear scene cell", |app| {
        app.state
            .clear_scene_cell_as(
                scene,
                track,
                num_tracks,
                &app.graph.track_buffer_ids,
                &app.graph.track_sample_rates,
                &app.tracks,
                &app.graph.track_instrument_types,
                mode,
            )
            .ok_or_else(|| format!("Could not clear scene {} track {}", scene + 1, app.track_number(track)))
    });
    let Ok(pattern_id) = cleared else {
        return Err(format!("Scene cell clear failed: scene {}, track {}", scene + 1, app.track_number(track)));
    };
    if queued {
        return queue_track_clip_launch(
            &app.state,
            PatternLaunchTarget::TrackStop { track },
            quantize,
            track,
            "stop",
        );
    }
    if stop && current {
        // A stop now also drops the track's pending clip launch, which
        // would otherwise restart the lane at its boundary.
        let _ = app.state.quantized_launches().cancel_owner(QuantizedLaunchOwner::TrackClip(track as u32));
    }
    Ok(format!("Cleared scene {} track {} pattern {}", scene + 1, app.track_number(track), pattern_id.0))
}

#[allow(clippy::too_many_lines)]
pub(super) fn handle(
    name: &str,
    payload: Value,
    mut app: &mut app::App,
    editor: &mut Editor,
    ctx: &mut LoopCtx<'_>,
) {
    let state = ctx.shared.state.clone();
    let current_track = ctx.shared.current_track.clone();
    let ui_epoch = ctx.shared.ui_epoch.clone();
    let active_delete_target = ctx.shared.active_delete_target.clone();
    let active_delete_target_version = ctx.shared.active_delete_target_version.clone();
    let track_collapsed = ctx.shared.track_collapsed.clone();
    let accumulator_names = ctx.shared.accumulator_names.clone();
    // `copy-scene-to-new-bank {:idx s}`: `clone-pattern` of scene s into a
    // new (appended) scene bank, created inside the same recorded mutation:
    // one undo entry, and a clone that fails leaves no empty bank behind.
    let (name, into_new_bank) = match name {
        "copy-scene-to-new-bank" => ("clone-pattern", true),
        _ => (name, false),
    };
    let payload = match name {
        "set-scene-cell" => match scene_cell_by_ids(app, payload) {
            Ok(payload) => payload,
            Err(error) => {
                editor.handle_host_event(HostEvent::Error(format!("{name}: {error}")));
                return;
            }
        },
        _ => payload,
    };
    // An audio track's cells are its session clips
    // (docs/audio-session-clips-spec.md §9).
    if matches!(
        name,
        "set-scene-cell" | "launch-track-pattern" | "clear-scene-cell" | "delete-track-pattern" | "switch-pattern"
    ) {
        let routed = match name {
            "clear-scene-cell" => scene_cell_by_ids(app, payload.clone()).ok(),
            _ => Some(payload.clone()),
        };
        if routed.is_some_and(|routed| super::audio_clips::route_scene_command(name, &routed, app, editor)) {
            return;
        }
    }
    match name {
        "set-scene-launch-quantize" => {
            let Value::String(label) = payload else {
                editor.handle_host_event(HostEvent::Error(
                    "Scene launch quantization selection was invalid".to_string(),
                ));
                return;
            };
            let quantize = match launch_quantize(&label) {
                Ok(quantize) => quantize,
                Err(error) => {
                    editor.handle_host_event(HostEvent::Error(error));
                    return;
                }
            };
            // UI state of record (not saved); the host kinds push it as
            // `transport.launch-quantize` at the next sync.
            ctx.frame.host_kinds.set_scene_launch_quantize(quantize);
            editor.mark_needs_redraw();
        }
        "fork-track-pattern" => {
            let track = match payload {
                Value::Map(ref map) => map
                    .get("track")
                    .and_then(|cell| match &*cell.borrow() {
                        Value::Number(n) => Some(*n as usize),
                        _ => None,
                    })
                    .unwrap_or_else(|| current_track.load(Ordering::Relaxed)),
                Value::Number(n) => n as usize,
                _ => current_track.load(Ordering::Relaxed),
            };
            let num_tracks = app.tracks.len();
            if track >= num_tracks {
                editor.handle_host_event(HostEvent::Status(format!(
                    "Track pattern fork failed: track {} is out of range",
                    app.track_number(track)
                )));
                return;
            }
            let forked = app.apply_recorded_scene_structure_mutation(
                "Fork track pattern",
                |app| app.state.fork_current_track_pattern(
                    track,
                    num_tracks,
                    &app.graph.track_buffer_ids,
                    &app.graph.track_sample_rates,
                    &app.tracks,
                    &app.graph.track_instrument_types,
                ).ok_or_else(|| format!("Could not fork track {} pattern", app.track_number(track))),
            );
            let Ok(pattern_id) = forked else {
                editor.handle_host_event(HostEvent::Status(format!(
                    "Track pattern fork failed for track {}",
                    app.track_number(track)
                )));
                return;
            };
            editor.handle_host_event(HostEvent::Status(format!(
                "Forked track {} pattern {}",
                app.track_number(track),
                pattern_id.0
            )));
        }
        "clone-track-pattern" => {
            let (track, source_pattern_id) = match payload {
                Value::Map(ref map) => (
                    map.get("track")
                        .and_then(|cell| match &*cell.borrow() {
                            Value::Number(n) if *n >= 0.0 => Some(*n as usize),
                            _ => None,
                        })
                        .unwrap_or_else(|| current_track.load(Ordering::Relaxed)),
                    map.get("pattern-id")
                        .or_else(|| map.get("pattern_id"))
                        .and_then(|cell| match &*cell.borrow() {
                            Value::Number(n) if *n >= 0.0 => Some(PatternId(*n as u64)),
                            _ => None,
                        }),
                ),
                Value::Number(n) => (n as usize, None),
                _ => (current_track.load(Ordering::Relaxed), None),
            };
            let num_tracks = app.tracks.len();
            if track >= num_tracks {
                editor.handle_host_event(HostEvent::Status(format!(
                    "Track pattern clone failed: track {} is out of range",
                    app.track_number(track)
                )));
                return;
            }
            let cloned = app.apply_recorded_scene_structure_mutation(
                "Clone track pattern",
                |app| {
                    let cloned = if let Some(source_id) = source_pattern_id {
                        app.state.clone_track_pattern_id_into_current_scene(
                            track,
                            source_id,
                            num_tracks,
                            &app.graph.track_buffer_ids,
                            &app.graph.track_sample_rates,
                            &app.tracks,
                            &app.graph.track_instrument_types,
                        )
                    } else {
                        app.state.clone_current_scene_track_pattern(
                            track,
                            num_tracks,
                            &app.graph.track_buffer_ids,
                            &app.graph.track_sample_rates,
                            &app.tracks,
                            &app.graph.track_instrument_types,
                        )
                    };
                    cloned.ok_or_else(|| format!(
                        "Could not clone track {} pattern", app.track_number(track)
                    ))
                },
            );
            let Ok(pattern_id) = cloned else {
                editor.handle_host_event(HostEvent::Status(format!(
                    "Track pattern clone failed for track {}",
                    app.track_number(track)
                )));
                return;
            };
            let sample_ids = app.state.effective_pattern_sample_ids(num_tracks);
            app.graph_controller().apply_sample_ids(&sample_ids);
            if let Err(error) = app
                .graph_controller()
                .sync_track_instrument_run_modes_from_live_state()
            {
                app.editor.status_message = Some((
                    format!("Track pattern clone failed: {error}"),
                    Instant::now(),
                ));
            }
            app.push_all_restored_defaults();
            {
                let mut guard = active_delete_target.lock().unwrap();
                *guard = Some(ActiveDeleteTarget::TrackPattern { track, pattern_id });
            }
            active_delete_target_version.fetch_add(1, Ordering::Relaxed);
            ui_epoch.fetch_add(1, Ordering::Relaxed);
            editor.handle_host_event(HostEvent::Status(format!(
                "Cloned track {} pattern {}",
                app.track_number(track),
                pattern_id.0
            )));
        }
        "duplicate-track-pattern" => {
            let Value::Map(ref map) = payload else {
                editor.handle_host_event(HostEvent::Status(
                    "Track pattern duplicate failed: invalid payload".to_string(),
                ));
                return;
            };
            let track = map.get("track").and_then(|cell| match &*cell.borrow() {
                Value::Number(n) if *n >= 0.0 => Some(*n as usize),
                _ => None,
            });
            let pattern_id = map
                .get("pattern-id")
                .or_else(|| map.get("pattern_id"))
                .and_then(|cell| match &*cell.borrow() {
                    Value::Number(n) if *n >= 1.0 => Some(PatternId(*n as u64)),
                    _ => None,
                });
            let (Some(track), Some(source_id)) = (track, pattern_id) else {
                editor.handle_host_event(HostEvent::Status(
                    "Track pattern duplicate failed: missing track or pattern id".to_string(),
                ));
                return;
            };
            let num_tracks = app.tracks.len();
            let duplicated = app.apply_recorded_scene_structure_mutation(
                "Duplicate pattern clip",
                |app| {
                    app.state
                        .duplicate_track_pattern_to_next_slot(
                            track,
                            source_id,
                            num_tracks,
                            &app.graph.track_buffer_ids,
                            &app.graph.track_sample_rates,
                            &app.tracks,
                            &app.graph.track_instrument_types,
                        )
                        .ok_or_else(|| {
                            format!(
                                "Could not duplicate track {} pattern {}",
                                app.track_number(track),
                                source_id.0
                            )
                        })
                },
            );
            let new_id = match duplicated {
                Ok(new_id) => new_id,
                Err(error) => {
                    editor.handle_host_event(HostEvent::Status(error));
                    return;
                }
            };
            {
                let mut guard = active_delete_target.lock().unwrap();
                *guard = Some(ActiveDeleteTarget::TrackPattern {
                    track,
                    pattern_id: new_id,
                });
            }
            active_delete_target_version.fetch_add(1, Ordering::Relaxed);
            ui_epoch.fetch_add(1, Ordering::Relaxed);
            editor.handle_host_event(HostEvent::Status(format!(
                "Duplicated track {} pattern {}",
                app.track_number(track),
                new_id.0
            )));
        }
        "move-track-pattern-slot" => {
            let Value::Map(ref map) = payload else {
                editor.handle_host_event(HostEvent::Status(
                    "Move pattern clip failed: invalid payload".to_string(),
                ));
                return;
            };
            let track = map.get("track").and_then(|cell| match &*cell.borrow() {
                Value::Number(n) if *n >= 0.0 => Some(*n as usize),
                _ => None,
            });
            let pattern_id = map
                .get("pattern-id")
                .or_else(|| map.get("pattern_id"))
                .and_then(|cell| match &*cell.borrow() {
                    Value::Number(n) if *n >= 1.0 => Some(PatternId(*n as u64)),
                    _ => None,
                });
            let slot = map.get("slot").and_then(|cell| match &*cell.borrow() {
                Value::Number(n) if *n >= 0.0 => Some(*n as usize),
                _ => None,
            });
            let (Some(track), Some(pattern_id)) = (track, pattern_id) else {
                editor.handle_host_event(HostEvent::Status(
                    "Move pattern clip failed: missing track or pattern id".to_string(),
                ));
                return;
            };
            let moved = app.apply_recorded_scene_structure_mutation("Move pattern clip", |app| {
                if app.state.move_track_pattern_slot(track, pattern_id, slot) {
                    Ok(())
                } else {
                    Err(format!(
                        "Could not move track {} pattern {}",
                        app.track_number(track),
                        pattern_id.0
                    ))
                }
            });
            if let Err(error) = moved {
                editor.handle_host_event(HostEvent::Status(error));
                return;
            }
            {
                let mut guard = active_delete_target.lock().unwrap();
                *guard = Some(ActiveDeleteTarget::TrackPattern { track, pattern_id });
            }
            active_delete_target_version.fetch_add(1, Ordering::Relaxed);
            ui_epoch.fetch_add(1, Ordering::Relaxed);
        }
        "rename-track-pattern" => {
            let Value::Map(ref map) = payload else {
                editor.handle_host_event(HostEvent::Status(
                    "Rename pattern clip failed: invalid payload".to_string(),
                ));
                return;
            };
            let track = map.get("track").and_then(|cell| match &*cell.borrow() {
                Value::Number(n) if *n >= 0.0 => Some(*n as usize),
                _ => None,
            });
            let pattern_id = map
                .get("pattern-id")
                .or_else(|| map.get("pattern_id"))
                .and_then(|cell| match &*cell.borrow() {
                    Value::Number(n) if *n >= 1.0 => Some(PatternId(*n as u64)),
                    _ => None,
                });
            let name = map
                .get("name")
                .and_then(|cell| match &*cell.borrow() {
                    Value::String(s) => Some(s.clone()),
                    _ => None,
                })
                .unwrap_or_default();
            let (Some(track), Some(pattern_id)) = (track, pattern_id) else {
                editor.handle_host_event(HostEvent::Status(
                    "Rename pattern clip failed: missing track or pattern id".to_string(),
                ));
                return;
            };
            let renamed = app.apply_recorded_scene_structure_mutation("Rename pattern clip", |app| {
                if app.state.rename_track_pattern(track, pattern_id, name.clone()) {
                    Ok(())
                } else {
                    Err(format!(
                        "Could not rename track {} pattern {}",
                        app.track_number(track),
                        pattern_id.0
                    ))
                }
            });
            if let Err(error) = renamed {
                editor.handle_host_event(HostEvent::Status(error));
                return;
            }
            ui_epoch.fetch_add(1, Ordering::Relaxed);
        }
        "copy-track-pattern" => {
            let Value::Map(ref map) = payload else {
                editor.handle_host_event(HostEvent::Status(
                    "Copy pattern clip failed: invalid payload".to_string(),
                ));
                return;
            };
            let track = map.get("track").and_then(|cell| match &*cell.borrow() {
                Value::Number(n) if *n >= 0.0 => Some(*n as usize),
                _ => None,
            });
            let pattern_id = map
                .get("pattern-id")
                .or_else(|| map.get("pattern_id"))
                .and_then(|cell| match &*cell.borrow() {
                    Value::Number(n) if *n >= 1.0 => Some(PatternId(*n as u64)),
                    _ => None,
                });
            let (Some(track), Some(pattern_id)) = (track, pattern_id) else {
                editor.handle_host_event(HostEvent::Status(
                    "Copy pattern clip failed: missing track or pattern id".to_string(),
                ));
                return;
            };
            match app.copy_pattern_clip_to_clipboard(track, pattern_id) {
                Ok(label) => {
                    // Also populate the arrangement clipboard so Cmd+C in the
                    // mixer can paste straight onto the arrangement timeline.
                    if let Ok(arr) = app.pattern_clip_copy(track, pattern_id) {
                        *ctx.shared.arrangement_clipboard.lock().unwrap() = Some(arr);
                    }
                    editor.handle_host_event(HostEvent::Status(format!("Copied {label}")));
                }
                Err(error) => editor.handle_host_event(HostEvent::Status(error)),
            }
        }
        "paste-track-pattern" => {
            let Value::Map(ref map) = payload else {
                editor.handle_host_event(HostEvent::Status(
                    "Paste pattern clip failed: invalid payload".to_string(),
                ));
                return;
            };
            let track = map.get("track").and_then(|cell| match &*cell.borrow() {
                Value::Number(n) if *n >= 0.0 => Some(*n as usize),
                _ => None,
            });
            let slot = map.get("slot").and_then(|cell| match &*cell.borrow() {
                Value::Number(n) if *n >= 0.0 => Some(*n as usize),
                _ => None,
            });
            let Some(track) = track else {
                editor.handle_host_event(HostEvent::Status(
                    "Paste pattern clip failed: missing track".to_string(),
                ));
                return;
            };
            match app.paste_pattern_clip_from_clipboard(track, slot) {
                Ok(new_id) => {
                    {
                        let mut guard = active_delete_target.lock().unwrap();
                        *guard = Some(ActiveDeleteTarget::TrackPattern {
                            track,
                            pattern_id: new_id,
                        });
                    }
                    active_delete_target_version.fetch_add(1, Ordering::Relaxed);
                    ui_epoch.fetch_add(1, Ordering::Relaxed);
                    editor.handle_host_event(HostEvent::Status(format!(
                        "Pasted pattern {} on track {}",
                        new_id.0,
                        app.track_number(track)
                    )));
                }
                Err(error) => editor.handle_host_event(HostEvent::Status(error)),
            }
        }
        "insert-empty-track-pattern" => {
            let Value::Map(ref map) = payload else {
                editor.handle_host_event(HostEvent::Status(
                    "Insert empty clip failed: invalid payload".to_string(),
                ));
                return;
            };
            let track = map.get("track").and_then(|cell| match &*cell.borrow() {
                Value::Number(n) if *n >= 0.0 => Some(*n as usize),
                _ => None,
            });
            let slot = map.get("slot").and_then(|cell| match &*cell.borrow() {
                Value::Number(n) if *n >= 0.0 => Some(*n as usize),
                _ => None,
            });
            let Some(track) = track else {
                editor.handle_host_event(HostEvent::Status(
                    "Insert empty clip failed: missing track".to_string(),
                ));
                return;
            };
            match app.insert_empty_pattern_clip(track, slot) {
                Ok(new_id) => {
                    {
                        let mut guard = active_delete_target.lock().unwrap();
                        *guard = Some(ActiveDeleteTarget::TrackPattern {
                            track,
                            pattern_id: new_id,
                        });
                    }
                    active_delete_target_version.fetch_add(1, Ordering::Relaxed);
                    if app.set_session_clip_edit_focus(track, Some(new_id)) {
                        project_piano_roll_focus(app, ctx, track);
                    }
                    ui_epoch.fetch_add(1, Ordering::Relaxed);
                    editor.handle_host_event(HostEvent::Status(format!(
                        "Inserted empty pattern {} on track {}",
                        new_id.0,
                        app.track_number(track)
                    )));
                }
                Err(error) => editor.handle_host_event(HostEvent::Status(error)),
            }
        }
        "delete-track-pattern" => {
            let Value::Map(ref map) = payload else {
                editor.handle_host_event(HostEvent::Status(
                    "Track pattern delete failed: invalid payload".to_string(),
                ));
                return;
            };
            let track = map.get("track").and_then(|cell| match &*cell.borrow() {
                Value::Number(n) => Some(*n as usize),
                _ => None,
            });
            let pattern_id = map
                .get("pattern-id")
                .or_else(|| map.get("pattern_id"))
                .and_then(|cell| match &*cell.borrow() {
                    Value::Number(n) if *n >= 1.0 => Some(*n as u64),
                    _ => None,
                });
            let (Some(track), Some(pattern_id)) = (track, pattern_id) else {
                editor.handle_host_event(HostEvent::Status(
                    "Track pattern delete failed: missing track or pattern id"
                        .to_string(),
                ));
                return;
            };
            let num_tracks = app.tracks.len();
            let deleted = app.apply_recorded_scene_structure_mutation(
                "Delete track pattern",
                |app| {
                    app.state.delete_track_pattern(
                        track,
                        PatternId(pattern_id),
                        num_tracks,
                        &app.graph.track_buffer_ids,
                        &app.graph.track_sample_rates,
                        &app.tracks,
                        &app.graph.track_instrument_types,
                    )?;
                    // The live sample arrays must match the restored
                    // replacement pattern before the wrapper
                    // re-snapshots live state into it, or the old
                    // sample clobbers the pattern's sample_id.
                    let sample_ids =
                        app.state.effective_pattern_sample_ids(num_tracks);
                    app.graph_controller().apply_sample_ids(&sample_ids);
                    Ok(())
                },
            );
            if let Err(error) = deleted {
                editor.handle_host_event(HostEvent::Status(format!(
                    "Track pattern delete failed: {error}"
                )));
                return;
            }
            if let Err(error) = app
                .graph_controller()
                .sync_track_instrument_run_modes_from_live_state()
            {
                app.editor.status_message = Some((
                    format!("Track pattern delete failed: {error}"),
                    Instant::now(),
                ));
            }
            app.push_all_restored_defaults();
            app.clear_session_clip_edit_focus_if_pattern(track, PatternId(pattern_id));
            {
                let mut guard = active_delete_target.lock().unwrap();
                if matches!(
                    guard.as_ref(),
                    Some(ActiveDeleteTarget::TrackPattern { track: t, pattern_id: p })
                        if *t == track && p.0 == pattern_id
                ) {
                    *guard = None;
                    active_delete_target_version.fetch_add(1, Ordering::Relaxed);
                }
            }
            editor.handle_host_event(HostEvent::Status(format!(
                "Deleted track {} pattern {}",
                app.track_number(track),
                pattern_id
            )));
        }
        // Several mixer clips (the `TrackPatterns` delete target): every one
        // in one recorded mutation, so one undo restores them all. A clip
        // that cannot go (a song row uses it, it is gone already) is skipped
        // and named in the status; the rest still go.
        "delete-track-patterns" => {
            let cells = match &payload {
                Value::Map(map) => map.get("cells").map(|cells| {
                    crate::natives::parse_track_pattern_cells(&cells.borrow())
                }),
                _ => None,
            };
            let Some(Ok(cells)) = cells else {
                editor.handle_host_event(HostEvent::Status(
                    "Clip delete failed: expects :cells ((track pattern-id) ...)".to_string(),
                ));
                return;
            };
            let cells: Vec<(usize, PatternId)> = cells
                .into_iter()
                .filter(|(track, _)| !app.is_audio_track(*track))
                .collect();
            let num_tracks = app.tracks.len();
            let mut skipped: Vec<String> = Vec::new();
            let deleted = app.apply_recorded_scene_structure_mutation(
                "Delete clips",
                |app| {
                    let mut deleted = Vec::new();
                    for &(track, pattern_id) in &cells {
                        match app.state.delete_track_pattern(
                            track,
                            pattern_id,
                            num_tracks,
                            &app.graph.track_buffer_ids,
                            &app.graph.track_sample_rates,
                            &app.tracks,
                            &app.graph.track_instrument_types,
                        ) {
                            Ok(()) => deleted.push((track, pattern_id)),
                            Err(error) => skipped.push(error),
                        }
                    }
                    if deleted.is_empty() {
                        return Err(skipped.first().cloned().unwrap_or_else(|| "no clips".to_string()));
                    }
                    // As the single delete: the live sample arrays must
                    // match the replacement patterns before the wrapper
                    // re-snapshots live state.
                    let sample_ids = app.state.effective_pattern_sample_ids(num_tracks);
                    app.graph_controller().apply_sample_ids(&sample_ids);
                    Ok(deleted)
                },
            );
            let deleted = match deleted {
                Ok(deleted) => deleted,
                Err(error) => {
                    editor.handle_host_event(HostEvent::Status(format!(
                        "Clip delete failed: {error}"
                    )));
                    return;
                }
            };
            if let Err(error) = app
                .graph_controller()
                .sync_track_instrument_run_modes_from_live_state()
            {
                app.editor.status_message = Some((
                    format!("Clip delete failed: {error}"),
                    Instant::now(),
                ));
            }
            app.push_all_restored_defaults();
            for &(track, pattern_id) in &deleted {
                app.clear_session_clip_edit_focus_if_pattern(track, pattern_id);
            }
            {
                let mut guard = active_delete_target.lock().unwrap();
                if matches!(
                    guard.as_ref(),
                    Some(ActiveDeleteTarget::TrackPatterns { .. })
                        | Some(ActiveDeleteTarget::TrackPattern { .. })
                ) {
                    *guard = None;
                    active_delete_target_version.fetch_add(1, Ordering::Relaxed);
                }
            }
            let message = match skipped.first() {
                None => format!("Deleted {} clips", deleted.len()),
                Some(first) => format!(
                    "Deleted {} clips; kept {} ({first})",
                    deleted.len(),
                    skipped.len()
                ),
            };
            editor.handle_host_event(HostEvent::Status(message));
        }
        "set-scene-cell" => {
            let Value::Map(ref map) = payload else {
                editor.handle_host_event(HostEvent::Status(
                    "Scene cell share failed: invalid payload".to_string(),
                ));
                return;
            };
            let scene = map.get("scene").and_then(|cell| match &*cell.borrow() {
                Value::Number(n) => Some(*n as usize),
                _ => None,
            });
            let track = map.get("track").and_then(|cell| match &*cell.borrow() {
                Value::Number(n) => Some(*n as usize),
                _ => None,
            });
            let pattern_id = map
                .get("pattern-id")
                .or_else(|| map.get("pattern_id"))
                .and_then(|cell| match &*cell.borrow() {
                    Value::Number(n) if *n >= 1.0 => Some(*n as u64),
                    _ => None,
                });
            let (Some(scene), Some(track), Some(pattern_id)) =
                (scene, track, pattern_id)
            else {
                editor.handle_host_event(HostEvent::Status(
                    "Scene cell share failed: missing scene, track, or pattern id"
                        .to_string(),
                ));
                return;
            };
            // During song playback authority a clip click is a PERFORMANCE,
            // not an edit: assigning the scene cell would retroactively
            // rewrite every committed row that resolves this scene (the
            // launched clip visually appearing in unrelated regions of the
            // timeline). Delegate to the non-destructive override launch —
            // it latches the lane and records into an active capture; the
            // scene's cell assignment is untouched.
            if app.song_playback_authority_active()
                && scene == app.state.current_scene_index()
            {
                handle("launch-track-pattern", payload, app, editor, ctx);
                return;
            }
            // Clip launches follow the same transport launch-quantize as
            // scene launches (`switch-pattern`): assign the cell now (the
            // edit), defer the audible restore to the quantized boundary via
            // a SceneTracks launch — the scheduler applies it with the same
            // chunk split scene launches use. Only a click into the CURRENT
            // scene is a launch; other scenes stay a plain edit.
            let Some(quantize) = launch_quantize_from_payload(&payload, state.is_playing(), editor) else {
                return;
            };
            if scene == app.state.current_scene_index() && quantize != LaunchQuantize::Off {
                let num_tracks = app.tracks.len();
                let queued = app.apply_recorded_scene_structure_mutation(
                    "Assign scene cell",
                    |app| {
                        if !app.state.set_scene_cell_queued(
                            scene,
                            track,
                            PatternId(pattern_id),
                            num_tracks,
                            &app.graph.track_buffer_ids,
                            &app.graph.track_sample_rates,
                            &app.tracks,
                            &app.graph.track_instrument_types,
                        ) {
                            return Err(format!(
                                "Could not assign scene {} track {}",
                                scene + 1,
                                app.track_number(track)
                            ));
                        }
                        Ok(())
                    },
                );
                if queued.is_err() {
                    editor.handle_host_event(HostEvent::Status(format!(
                        "Scene cell share failed: scene {}, track {}, pattern {}",
                        scene + 1,
                        app.track_number(track),
                        pattern_id
                    )));
                    return;
                }
                let queued = queue_track_clip_launch(
                    &state,
                    PatternLaunchTarget::SceneTracks { scene, tracks: vec![track] },
                    quantize,
                    track,
                    &format!("clip {pattern_id}"),
                );
                report(editor, queued);
                return;
            }
            let profile = pattern_switch_profile_enabled();
            let profile_started = Instant::now();
            let num_tracks = app.tracks.len();
            let shared = app.apply_recorded_scene_structure_mutation(
                "Assign scene cell",
                |app| {
                    if !app.state.set_scene_cell(
                        scene,
                        track,
                        PatternId(pattern_id),
                        num_tracks,
                        &app.graph.track_buffer_ids,
                        &app.graph.track_sample_rates,
                        &app.tracks,
                        &app.graph.track_instrument_types,
                    ) {
                        return Err(format!(
                            "Could not assign scene {} track {}",
                            scene + 1,
                            app.track_number(track)
                        ));
                    }
                    // The live sample arrays must match the restored
                    // pattern before the wrapper re-snapshots live
                    // state into it, or the old sample clobbers the
                    // pattern's sample_id.
                    let sample_ids =
                        app.state.effective_pattern_sample_ids(num_tracks);
                    app.graph_controller().apply_sample_ids(&sample_ids);
                    Ok(())
                },
            );
            if shared.is_err() {
                editor.handle_host_event(HostEvent::Status(format!(
                    "Scene cell share failed: scene {}, track {}, pattern {}",
                    scene + 1,
                    app.track_number(track),
                    pattern_id
                )));
                return;
            }
            let mutation_elapsed = profile_started.elapsed();
            let run_modes_started = Instant::now();
            if let Err(error) = app
                .graph_controller()
                .sync_track_instrument_run_modes_from_live_state()
            {
                app.editor.status_message =
                    Some((format!("Scene cell share failed: {error}"), Instant::now()));
            }
            let run_modes_elapsed = run_modes_started.elapsed();
            let defaults_started = Instant::now();
            app.push_all_restored_defaults();
            let defaults_elapsed = defaults_started.elapsed();
            let launch_observe_started = Instant::now();
            // Clicking a clip in the mixer grid IS the clip-launch gesture
            // (`launch-track-pattern` is a dead command — this is the live
            // path): latch the lane during song playback (takes spec 10,
            // the intentional way to claim a lane, take lanes included)
            // and record the launch into an active arrangement capture.
            // Only an assignment into the CURRENT scene is audible.
            if scene == app.state.current_scene_index() {
                app.observe_manual_clip_launch(track, PatternId(pattern_id));
            }
            let launch_observe_elapsed = launch_observe_started.elapsed();
            let fx_resync_started = Instant::now();
            // Assigning into the current scene live-restores the pattern's
            // params + sample: the panels bind the params' live values (the
            // host kinds), so there is no fx panel state to resync here.
            if profile {
                eprintln!(
                    "[set-scene-cell-profile] total={:.2}ms mutation={:.2}ms run_modes={:.2}ms defaults={:.2}ms launch_observe={:.2}ms fx_resync={:.2}ms",
                    duration_ms(profile_started.elapsed()),
                    duration_ms(mutation_elapsed),
                    duration_ms(run_modes_elapsed),
                    duration_ms(defaults_elapsed),
                    duration_ms(launch_observe_elapsed),
                    duration_ms(fx_resync_started.elapsed()),
                );
            }
            editor.handle_host_event(HostEvent::Status(format!(
                "Shared track {} pattern {} into scene {}",
                app.track_number(track),
                pattern_id,
                scene + 1
            )));
        }
        "clear-scene-cell" => match clear_scene_cell_command(app, payload) {
            Ok(status) => editor.handle_host_event(HostEvent::Status(status)),
            Err(error) => editor.handle_host_event(HostEvent::Error(error)),
        },
        "launch-track-pattern" => {
            // Spec 7.3: manual track-pattern launches are rejected while song
            // playback is the launch authority.
            if let Some(message) = app.manual_launch_rejection() {
                editor.handle_host_event(HostEvent::Error(message.to_string()));
                return;
            }
            let Value::Map(ref map) = payload else {
                editor.handle_host_event(HostEvent::Status(
                    "Track pattern launch failed: invalid payload".to_string(),
                ));
                return;
            };
            let track = map.get("track").and_then(|cell| match &*cell.borrow() {
                Value::Number(n) => Some(*n as usize),
                _ => None,
            });
            let pattern_id = map
                .get("pattern-id")
                .or_else(|| map.get("pattern_id"))
                .and_then(|cell| match &*cell.borrow() {
                    Value::Number(n) if *n >= 1.0 => Some(*n as u64),
                    _ => None,
                });
            let (Some(track), Some(pattern_id)) = (track, pattern_id) else {
                editor.handle_host_event(HostEvent::Status(
                    "Track pattern launch failed: missing track or pattern id"
                        .to_string(),
                ));
                return;
            };
            let num_tracks = app.tracks.len();
            if track >= num_tracks {
                editor.handle_host_event(HostEvent::Status(format!(
                    "Track pattern launch failed: track {} is out of range",
                    app.track_number(track)
                )));
                return;
            }
            // Override launches (the clip-click path during song playback
            // authority — `set-scene-cell` delegates here with the click's
            // quantize label) follow the transport launch quantize too. The
            // deferred apply runs through the central launch seam
            // (`apply_pattern_launch_at` via the due drain), which latches
            // the lane and records the capture event at the boundary beat.
            let Some(quantize) = launch_quantize_from_payload(&payload, state.is_playing(), editor) else {
                return;
            };
            if quantize != LaunchQuantize::Off {
                let queued = queue_track_clip_launch(
                    &state,
                    PatternLaunchTarget::TrackPattern { track, pattern: pattern_id },
                    quantize,
                    track,
                    &format!("clip {pattern_id}"),
                );
                report(editor, queued);
                return;
            }
            // Unquantized over the playing arrangement: the scheduler
            // switches the lane at its frontier, and no other track's hits
            // are dropped.
            if app.song_playback_authority_active() {
                let target = PatternLaunchTarget::TrackPattern { track, pattern: pattern_id };
                match app.try_queue_live_pattern_launch(&target) {
                    Ok(true) => {
                        report(editor, Ok(format!("Track {}: clip {pattern_id}", app.track_number(track))));
                        return;
                    }
                    Ok(false) => {}
                    Err(error) => {
                        report(editor, Err(format!("Track pattern launch failed: {error:?}")));
                        return;
                    }
                }
            }
            let launched = app.state.launch_track_pattern(
                track,
                PatternId(pattern_id),
                num_tracks,
                &app.graph.track_buffer_ids,
                &app.graph.track_sample_rates,
                &app.tracks,
                &app.graph.track_instrument_types,
            );
            if !launched {
                editor.handle_host_event(HostEvent::Status(format!(
                    "Track pattern launch failed: pattern id {} is unavailable",
                    pattern_id
                )));
                return;
            }

            let sample_ids = app.state.effective_pattern_sample_ids(num_tracks);
            app.graph_controller().apply_sample_ids(&sample_ids);
            if let Err(error) = app
                .graph_controller()
                .sync_track_instrument_run_modes_from_live_state()
            {
                app.editor.status_message = Some((
                    format!("Track pattern launch failed: {error}"),
                    Instant::now(),
                ));
            }
            app.push_all_restored_defaults();
            // Clip launches are performance gestures too: latch the lane
            // during song playback (takes spec 10 — the intentional way to
            // claim a lane, take lanes included) and record the launch into
            // an active arrangement capture.
            app.observe_manual_clip_launch(track, PatternId(pattern_id));
            // Stopped too: the pattern plays over whatever is arranged there
            // from the next Play (the arrangement's override tile).
            app.state.latch_song_manual_override([track]);
            app.clear_session_clip_edit_focus_for_track(track);

            let ct = current_track_for_app(&mut app, &current_track).unwrap_or(track);
            let rt = editor.runtime_mut();
            sync_shared_track_collapsed(&track_collapsed, &app);
            refresh_track_names_cache(&mut *ctx.track_names, &app);
            sync_scene_slot_state(rt, &state);
            *accumulator_names.lock().unwrap() = build_accumulator_names(&app);
            sync_sidebar_browser(&app, ct);
            rt.run_reactive_cycle();
            editor.refresh_runtime_side_effects();
            if editor_has_visible_mixer_buffer(editor) {
                refresh_visible_mixer_layouts(editor);
            }
            ctx.frame.prev_pattern_epoch = state.transport.pattern_epoch.load(Ordering::Relaxed);
            ctx.frame.prev_track_button_states = track_button_state_snapshot(&state);
            ctx.frame.prev_track_playheads = track_playheads_snapshot(&state, &app);
            ui_epoch.fetch_add(1, Ordering::Relaxed);
            editor.handle_host_event(HostEvent::Status(format!(
                "Launched track {} pattern {}",
                app.track_number(track),
                pattern_id
            )));
        }
        "focus-track-pattern" => {
            let Value::Map(ref map) = payload else {
                return;
            };
            let track = map.get("track").and_then(|cell| match &*cell.borrow() {
                Value::Number(n) if *n >= 0.0 => Some(*n as usize),
                _ => None,
            });
            let pattern_id = map
                .get("pattern-id")
                .or_else(|| map.get("pattern_id"))
                .and_then(|cell| match &*cell.borrow() {
                    Value::Number(n) if *n >= 1.0 => Some(PatternId(*n as u64)),
                    _ => None,
                });
            let Some(track) = track else {
                return;
            };
            if track >= app.tracks.len() {
                return;
            }
            if app.set_session_clip_edit_focus(track, pattern_id) {
                project_piano_roll_focus(app, ctx, track);
                ui_epoch.fetch_add(1, Ordering::Relaxed);
            }
        }
        "switch-pattern" | "switch-pattern-relative" => {
            let profile_switch = pattern_switch_profile_enabled();
            let profile_total_started = Instant::now();
            if let Value::Map(ref map) = payload {
                let idx = if name == "switch-pattern-relative" {
                    map.get("delta").and_then(|cell| match &*cell.borrow() {
                        Value::Number(n) if *n == -1.0 || *n == 1.0 =>
                            adjacent_scene_index(&state, *n as i32),
                        _ => None,
                    })
                } else {
                    map.get("idx").and_then(|cell| match &*cell.borrow() {
                        Value::Number(n) => Some(*n as usize),
                        _ => None,
                    })
                };
                if let Some(idx) = idx {
                    // Spec 7.3: the song is the only launch authority during
                    // song playback.
                    if let Some(message) = app.manual_launch_rejection() {
                        editor.handle_host_event(HostEvent::Error(message.to_string()));
                        return;
                    }
                    let Some(quantize) = launch_quantize_from_payload(&payload, state.is_playing(), editor) else {
                        return;
                    };
                    if quantize != LaunchQuantize::Off {
                        match state.schedule_quantized_pattern_launch(
                            sequencer::quantized_launch::PatternLaunchTarget::Scene {
                                scene: idx,
                            },
                            quantize,
                            sequencer::quantized_launch::QuantizedLaunchOwner::Transport,
                        ) {
                            Ok(token) => editor.handle_host_event(HostEvent::Status(
                                format!(
                                    "Queued scene {} at {} (launch {})",
                                    idx + 1,
                                    quantize.transport_label(),
                                    token
                                ),
                            )),
                            Err(error) => editor.handle_host_event(HostEvent::Error(
                                format!("Could not queue scene launch: {error:?}"),
                            )),
                        }
                        return;
                    }
                    let now = extract_bool_from_payload(&payload, "now");
                    if !now && state.is_playing() {
                        // A live switch: hits already scheduled play out as
                        // this scene and the new one starts right after them;
                        // the UI follows when the scheduler's mirror lands.
                        match app.try_queue_live_pattern_launch(
                            &sequencer::quantized_launch::PatternLaunchTarget::Scene { scene: idx },
                        ) {
                            Ok(true) => {
                                editor.handle_host_event(HostEvent::Status(format!(
                                    "Switching to scene {}",
                                    idx + 1
                                )));
                                return;
                            }
                            Ok(false) => {}
                            Err(error) => {
                                editor.handle_host_event(HostEvent::Error(format!(
                                    "Could not switch scene: {error:?}"
                                )));
                                return;
                            }
                        }
                    }
                    let switch_bus_elapsed = Duration::ZERO;
                    let state_switch_elapsed;
                    let apply_samples_elapsed = Duration::ZERO;
                    let restored_defaults_elapsed = Duration::ZERO;
                    let mut sync_names_pattern_elapsed = Duration::ZERO;
                    let mut sync_fx_lists_elapsed = Duration::ZERO;
                    let mut sync_accumulators_elapsed = Duration::ZERO;
                    let mut sync_plocks_sidebar_elapsed = Duration::ZERO;
                    let mut reactive_elapsed = Duration::ZERO;
                    let mut side_effects_elapsed = Duration::ZERO;
                    let started = Instant::now();
                    let switched = app.apply_manual_pattern_launch(
                        &sequencer::quantized_launch::PatternLaunchTarget::Scene {
                            scene: idx,
                        },
                    );
                    state_switch_elapsed = started.elapsed();
                    let pattern_changed = switched.is_ok();
                    if switched.is_ok() {
                        let ct = current_track.load(Ordering::Relaxed);
                        let rt = editor.runtime_mut();
                        let started = Instant::now();
                        sync_shared_track_collapsed(&track_collapsed, &app);
                        refresh_track_names_cache(&mut *ctx.track_names, &app);
                        sync_scene_slot_state(rt, &state);
                        sync_names_pattern_elapsed = started.elapsed();
                        let started = Instant::now();
                        let sub_started = Instant::now();
                        *accumulator_names.lock().unwrap() = build_accumulator_names(&app);
                        sync_accumulators_elapsed = sub_started.elapsed();
                        sync_fx_lists_elapsed = started.elapsed();
                        let started = Instant::now();
                        sync_sidebar_browser(&app, ct);
                        sync_plocks_sidebar_elapsed = started.elapsed();
                        let started = Instant::now();
                        rt.run_reactive_cycle();
                        reactive_elapsed = started.elapsed();
                        let started = Instant::now();
                        editor.refresh_runtime_side_effects();
                        side_effects_elapsed = started.elapsed();
                        if editor_has_visible_mixer_buffer(editor) {
                            refresh_visible_mixer_layouts(editor);
                        }
                        ctx.frame.prev_pattern_epoch =
                            state.transport.pattern_epoch.load(Ordering::Relaxed);
                        ctx.frame.prev_track_button_states = track_button_state_snapshot(&state);
                        ctx.frame.prev_track_playheads = track_playheads_snapshot(&state, &app);
                    }
                    if profile_switch {
                        eprintln!(
                            "[pattern-switch-profile][host] idx={} changed={} total={:.2}ms switch_bus={:.2}ms state_switch={:.2}ms apply_samples={:.2}ms defaults={:.2}ms names_pattern={:.2}ms fx_lists={:.2}ms accumulators={:.2}ms plocks_sidebar={:.2}ms reactive={:.2}ms side_effects={:.2}ms",
                            idx,
                            pattern_changed,
                            duration_ms(profile_total_started.elapsed()),
                            duration_ms(switch_bus_elapsed),
                            duration_ms(state_switch_elapsed),
                            duration_ms(apply_samples_elapsed),
                            duration_ms(restored_defaults_elapsed),
                            duration_ms(sync_names_pattern_elapsed),
                            duration_ms(sync_fx_lists_elapsed),
                            duration_ms(sync_accumulators_elapsed),
                            duration_ms(sync_plocks_sidebar_elapsed),
                            duration_ms(reactive_elapsed),
                            duration_ms(side_effects_elapsed),
                        );
                    }
                }
            }
        }
        "rename-scene" => {
            let Value::Map(ref map) = payload else {
                editor.handle_host_event(HostEvent::Status(
                    "Could not rename scene: invalid payload".to_string(),
                ));
                return;
            };
            let scene = map.get("scene").and_then(|cell| match &*cell.borrow() {
                Value::Number(n) if *n >= 0.0 => Some(*n as usize),
                _ => None,
            });
            let name = map.get("name").and_then(|cell| match &*cell.borrow() {
                Value::String(name) => Some(name.clone()),
                _ => None,
            });
            let renamed = match (scene, name) {
                (Some(scene), Some(name)) => app.apply_recorded_scene_structure_mutation(
                    "Rename scene",
                    |app| app.state.rename_scene(scene, name)
                        .then_some(())
                        .ok_or_else(|| "Scene name or index is invalid".to_string()),
                ),
                _ => Err("Scene or name is missing".to_string()),
            };
            match renamed {
                Ok(()) => {
                    let rt = editor.runtime_mut();
                    sync_scene_slot_state(rt, &state);
                    rt.run_reactive_cycle();
                    editor.refresh_runtime_side_effects();
                    ui_epoch.fetch_add(1, Ordering::Relaxed);
                }
                Err(error) => editor.handle_host_event(HostEvent::Status(format!(
                    "Could not rename scene: {error}"
                ))),
            }
        }
        "reorder-scene" => {
            let source = extract_usize_from_payload(&payload, "source");
            let target = extract_usize_from_payload(&payload, "target");
            match (source, target) {
                (Some(source), Some(target)) => {
                    let reordered = app.apply_recorded_scene_structure_mutation(
                        "Reorder scene",
                        |app| {
                            let current = app.state.reorder_scene(source, target)
                                .ok_or_else(|| "Scene index is out of range".to_string())?;
                            app.handle_scene_reordered(source, target);
                            Ok(current)
                        },
                    );
                    if reordered.is_ok() {
                        let rt = editor.runtime_mut();
                        sync_scene_slot_state(rt, &state);
                        rt.run_reactive_cycle();
                        editor.refresh_runtime_side_effects();
                        ui_epoch.fetch_add(1, Ordering::Relaxed);
                        editor.handle_host_event(HostEvent::Status(format!(
                            "Moved scene {} to {}",
                            source + 1,
                            target + 1
                        )));
                    } else {
                        editor.handle_host_event(HostEvent::Status(
                            "Could not reorder scenes: scene index out of range"
                                .to_string(),
                        ));
                    }
                }
                _ => editor.handle_host_event(HostEvent::Status(
                    "Could not reorder scenes: invalid drag payload".to_string(),
                )),
            }
        }
        "propagate-current-track-to-all-patterns" => {
            let track = match payload {
                Value::Number(n) => n as usize,
                _ => current_track.load(Ordering::Relaxed),
            };
            let num_patterns = state.scene_count();
            if track >= app.tracks.len() {
                editor.handle_host_event(HostEvent::Status(format!(
                    "Track {} is out of range",
                    app.track_number(track)
                )));
            } else if num_patterns <= 1 {
                editor.handle_host_event(HostEvent::Status(
                    "Nothing to propagate: only one pattern exists".to_string(),
                ));
            } else if app.apply_recorded_scene_structure_mutation(
                "Propagate track pattern",
                |app| app.state.propagate_track_to_all_patterns(
                    track,
                    app.tracks.len(),
                    &app.graph.track_buffer_ids,
                    &app.graph.track_sample_rates,
                    &app.tracks,
                    &app.graph.track_instrument_types,
                ).then_some(()).ok_or_else(|| format!(
                    "Could not propagate track {}", app.track_number(track)
                )),
            ).is_ok() {
                editor.handle_host_event(HostEvent::Status(format!(
                    "Propagated track {} to {} patterns",
                    app.track_number(track),
                    num_patterns
                )));
            } else {
                editor.handle_host_event(HostEvent::Status(format!(
                    "Failed to propagate track {}",
                    app.track_number(track)
                )));
            }
        }
        "clone-pattern" => {
            // `:idx`: clone that scene (into its bank) instead of the current one.
            let explicit_source = extract_usize_from_payload(&payload, "idx").is_some();
            if make_payload_scene_current(&payload, app, editor, ctx).is_err() {
                return;
            }
            let requested_bank = ["bank-id", "bank_id"]
                .iter()
                .find_map(|key| extract_usize_from_payload(&payload, key))
                .and_then(|id| {
                    (id != 0).then_some(sequencer::sequencer::SceneBankId(id as u64))
                });
            let insert_position = ["insert-position", "insert_position"]
                .iter()
                .find_map(|key| extract_usize_from_payload(&payload, key));
            let target_bank = match requested_bank {
                Some(bank) => {
                    if insert_position.is_some_and(|position| {
                        app.state.scene_bank_insert_position(bank) != Some(position)
                    }) {
                        Err("Insert position is not the end of the requested scene bank".to_string())
                    } else {
                        Ok(bank)
                    }
                }
                None => match insert_position {
                    Some(position) => app.state.scene_bank_for_insert_position(position),
                    None => app
                        .state
                        .scene_bank_containing(app.state.current_scene_index())
                        .ok_or_else(|| "The current scene does not belong to a scene bank".to_string()),
                },
            };
            // `None`: a new bank, created inside the mutation.
            let target_bank = match target_bank {
                _ if into_new_bank => None,
                Ok(bank) => Some(bank),
                Err(error) => {
                    editor.handle_host_event(HostEvent::Status(format!(
                        "Could not create scene: {error}"
                    )));
                    return;
                }
            };

            let num_tracks = app.tracks.len();
            let created = app.apply_recorded_scene_structure_mutation(
                if into_new_bank { "Copy scene to new bank" } else { "Create scene" },
                |app| {
                    let target_bank = match target_bank {
                        Some(bank) => bank,
                        None => app.state.create_scene_bank()?,
                    };
                    let old_scene_count = app.state.scene_count();
                    // Swap state (docs/rig-spec.md §3.3): a clone or a copy
                    // to a new bank takes its source's; the transport's `+`
                    // (a bank, no source scene) takes the bank's own.
                    let inheritance = if requested_bank.is_some() && !explicit_source && !into_new_bank {
                        sequencer::sequencer::SceneSwapInheritance::BankNeighbour
                    } else {
                        sequencer::sequencer::SceneSwapInheritance::Source(
                            app.state.playing_scene(),
                        )
                    };
                    let new_idx = app.state.clone_pattern_in_scene_bank(
                        target_bank,
                        inheritance,
                        num_tracks,
                        &app.graph.track_buffer_ids,
                        &app.graph.track_sample_rates,
                        &app.tracks,
                        &app.graph.track_instrument_types,
                    )?;
                    if new_idx != old_scene_count {
                        app.handle_scene_reordered(old_scene_count, new_idx);
                    }
                    app.set_song_clip_selection(None);
                    app.graph_controller().sync_current_pattern_mod_routes();
                    // ProjectScenes::new_scene_in_bank cloned the source
                    // scene's bus pattern before inserting it. Re-reading by
                    // the old source index here would be wrong when insertion
                    // shifted that source to the right.
                    Ok(new_idx)
                },
            );
            let new_idx = match created {
                Ok(new_idx) => new_idx,
                Err(error) => {
                    editor.handle_host_event(HostEvent::Status(format!(
                        "Could not create scene: {error}"
                    )));
                    return;
                }
            };
            let rt = editor.runtime_mut();
            sync_scene_slot_state(rt, &state);
            rt.run_reactive_cycle();
            editor.refresh_runtime_side_effects();
            ui_epoch.fetch_add(1, Ordering::Relaxed);
            editor.handle_host_event(HostEvent::Status(format!(
                "Cloned pattern {}",
                new_idx + 1
            )));
        }
        "delete-pattern" => {
            // `:idx`: delete that scene, then return to the one that was
            // playing (its index shifts down when it came after).
            let Ok(previous) = make_payload_scene_current(&payload, app, editor, ctx) else {
                return;
            };
            let num_tracks = app.tracks.len();
            let deleted_pattern = app.state.current_scene_index();
            let deleted = app.apply_recorded_scene_structure_mutation(
                "Delete scene",
                |app| {
                    let sample_ids = app.state.delete_pattern(
                        num_tracks,
                        &app.graph.track_buffer_ids,
                        &app.graph.track_sample_rates,
                        &app.tracks,
                        &app.graph.track_instrument_types,
                    )?;
                    app.handle_scene_deleted(deleted_pattern);
                    app.graph_controller().apply_sample_ids(&sample_ids);
                    app.graph_controller().sync_current_pattern_mod_routes();
                    app.push_all_restored_defaults();
                    let new_pattern = app.state.current_scene_index();
                    app.delete_bus_pattern_at(deleted_pattern, new_pattern);
                    Ok(())
                },
            );
            if let Err(error) = &deleted {
                editor.handle_host_event(HostEvent::Status(format!(
                    "Scene delete failed: {error}"
                )));
            }
            if deleted.is_ok() {
                let ct = current_track.load(Ordering::Relaxed);
                let rt = editor.runtime_mut();
                sync_shared_track_collapsed(&track_collapsed, &app);
                refresh_track_names_cache(&mut *ctx.track_names, &app);
                sync_scene_slot_state(rt, &state);
                *accumulator_names.lock().unwrap() = build_accumulator_names(&app);
                sync_sidebar_browser(&app, ct);
                rt.run_reactive_cycle();
                editor.refresh_runtime_side_effects();
                ui_epoch.fetch_add(1, Ordering::Relaxed);
                if previous != deleted_pattern {
                    let back = if previous > deleted_pattern {
                        previous - 1
                    } else {
                        previous
                    };
                    handle("switch-pattern", switch_now_payload(back), app, editor, ctx);
                }
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::{BTreeSet, HashSet};
    use std::rc::Rc;
    use std::sync::atomic::{AtomicBool, AtomicI32, AtomicUsize};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    #[test]
    fn relative_scene_navigation_follows_pending_launch_and_stops_at_edges() {
        use sequencer::quantized_launch::{LaunchQuantize, PatternLaunchTarget, QuantizedLaunchOwner};
        let state = SequencerState::new(1, vec![sequencer::sequencer::default_empty_effect_chain()]);
        state.replace_pattern_repository(
            (0..3).map(|_| sequencer::sequencer::PatternSnapshot::new_default(1, &[])).collect(), 0);
        assert_eq!(adjacent_scene_index(&state, -1), None);
        assert_eq!(adjacent_scene_index(&state, 1), Some(1));
        state.schedule_quantized_pattern_launch(
            PatternLaunchTarget::Scene { scene: 1 }, LaunchQuantize::Bar,
            QuantizedLaunchOwner::Transport).unwrap();
        assert_eq!(adjacent_scene_index(&state, 1), Some(2));
        assert_eq!(adjacent_scene_index(&state, -1), Some(0));
        state.schedule_quantized_pattern_launch(
            PatternLaunchTarget::Scene { scene: 2 }, LaunchQuantize::Bar,
            QuantizedLaunchOwner::Transport).unwrap();
        assert_eq!(adjacent_scene_index(&state, 1), None);
        assert_eq!(adjacent_scene_index(&state, -1), Some(1));
    }

    fn scene_cell_payload(scene: f64, track: f64, pattern_id: f64, quantize: &str) -> Value {
        Value::Map(
            [
                ("scene".to_string(), Value::Number(scene)),
                ("track".to_string(), Value::Number(track)),
                ("pattern-id".to_string(), Value::Number(pattern_id)),
                ("quantize".to_string(), Value::String(quantize.to_string())),
            ]
            .into_iter()
            .map(|(key, value)| (key, Rc::new(RefCell::new(value))))
            .collect(),
        )
    }

    /// The real host-command seam for one-track tests: an `App` over
    /// `state`, an `Editor` and a `LoopCtx`, handed to `run`.
    fn with_one_track_host(
        state: Arc<sequencer::sequencer::SequencerState>,
        run: impl FnOnce(&mut app::App, &mut Editor, &mut LoopCtx<'_>),
    ) {
        let (keyboard_tx, _keyboard_rx) = std::sync::mpsc::channel();
        let mut app = app::App::new(
            state.clone(),
            sequencer::audiograph::LiveGraphPtr(std::ptr::null_mut()),
            44_100,
            app::AudioBuses {
                bus_l_id: 0,
                bus_r_id: 0,
                default_bus_nodes: Vec::new(),
                bus_effect_runtime: Arc::new(Mutex::new(Arc::new(Vec::new()))),
                reverb_bus_id: 0,
                reverb_node_id: 0,
            },
            Arc::new(sequencer::recorder::MasterRecorder::new(44_100, 2)),
            keyboard_tx.clone(),
        );
        app.tracks = vec!["Track 1".to_string()];
        app.track_registry =
            sequencer::sequencer::TrackRegistry::for_legacy_track_count(1).unwrap();

        let runtime = Runtime::new();
        let mut editor = Editor::new(runtime, eseqlisp::EditorConfig::default());

        let current_track = Arc::new(AtomicUsize::new(0));
        let sample_db = sequencer::sample_db::SampleDb::open_in_memory().expect("open in-memory sample db");
        let shared = SharedHandles {
            state: state.clone(),
            lg_raw: std::ptr::null_mut(),
            current_track: current_track.clone(),
            selected_tracks: Arc::new(Mutex::new(HashSet::new())),
            selected_steps: Arc::new(Mutex::new(HashSet::new())),
            selected_neural_neurons: Arc::new(Mutex::new(BTreeSet::new())),
            piano_roll_selection: Arc::new(Mutex::new(HashSet::new())),
            piano_roll_move_state: Arc::new(Mutex::new(None)),
            piano_roll_focus: super::super::super::new_shared_piano_roll_focus(),
            step_clipboard: Arc::new(Mutex::new(None)),
            ui_epoch: Arc::new(AtomicUsize::new(0)),
            fx_epoch: Arc::new(AtomicUsize::new(0)),
            ui_invalidations: Arc::new(UiInvalidationQueue::new()),
            active_delete_target: Arc::new(Mutex::new(None)),
            active_delete_target_version: Arc::new(AtomicUsize::new(0)),
            auto_follow_override_until: Arc::new(Mutex::new(None)),
            track_pan_ids: Arc::new(Mutex::new(Vec::new())),
            track_collapsed: Arc::new(Mutex::new(app.track_collapsed.clone())),
            bus_state: Arc::new(Mutex::new(app.buses.clone())),
            bus_node_ids: Arc::new(Mutex::new(app.graph.bus_node_ids.clone())),
            track_groups: Arc::new(Mutex::new(app.groups.clone())),
            record_armed: Arc::new(Mutex::new(vec![false])),
            armed_rack: Arc::new(Mutex::new(None)),
            recording: Arc::new(AtomicBool::new(false)),
            master_recording: Arc::new(AtomicBool::new(false)),
            held_notes: Arc::new(Mutex::new(Vec::new())),
            roll_record: Arc::new(Mutex::new(RollRecordBuffer::default())),
                step_print: Arc::new(Mutex::new(StepPrintState::default())),
            keyboard_octave: Arc::new(AtomicI32::new(0)),
            sample_browser: Rc::new(RefCell::new(DebouncedSampleBrowser::new(
                sample_db,
                Duration::from_millis(100),
            ))),
            keyboard_tx,
            accumulator_names: Arc::new(Mutex::new(Vec::new())),
            piano_roll_clipboard: super::super::super::new_piano_roll_clipboard(),
            arrangement_clipboard: app::song_region::new_arrangement_clipboard(),
        };
        let mut sessions = EditSessionState::default();
        let mut frame = FrameDiffState::default();
        let mut gesture = GestureState::default();
        let mut meters = MeterCache {
            cached_peak_l_level: 0.0,
            cached_peak_r_level: 0.0,
            cached_track_peak_levels: vec![[0.0; 2]],
            cached_bus_peak_levels: Vec::new(),
            cached_modulator_phases: Vec::new(),
            cached_modulator_levels: Vec::new(),
            cached_mod_port_levels: Default::default(),
            cached_mod_display_values: Default::default(),
            watched_display_modulators: std::collections::HashSet::new(),
            mod_display_poll_fx_epoch: usize::MAX,
                mod_display_poll_track: None,
            cached_cpu_load_bits: 0.0f32.to_bits(),
            last_meter_poll_at: Instant::now(),
            last_cpu_ui_poll_at: Instant::now(),
            last_voice_count_log_at: Instant::now(),
        };
        let mut track_names = vec!["Track 1".to_string()];
        let mut ctx = LoopCtx {
            sessions: &mut sessions,
            meters: &mut meters,
            frame: &mut frame,
            gesture: &mut gesture,
            track_names: &mut track_names,
            shared: &shared,
        };

        run(&mut app, &mut editor, &mut ctx);
    }

    /// The mixer's clip stop (`stop-track-cell!` -> `clear-scene-cell
    /// :stop true` by `:track-id`) through the real host-command seam:
    /// unquantized it clears the current scene's cell and silences the lane
    /// at once; quantized it clears the cell now but leaves the lane playing
    /// until the queued `TrackStop` launch applies. Either way it is one
    /// undo step that restores the cell AND makes the lane audible again.
    #[test]
    fn clip_stop_clears_the_current_cell_quantized_and_undoes_in_one_step() {
        use sequencer::quantized_launch::{PatternLaunchTarget, QuantizedLaunchOwner};
        const TRACK: usize = 0;

        let state = Arc::new(sequencer::sequencer::SequencerState::new(
            1,
            vec![sequencer::sequencer::default_empty_effect_chain()],
        ));
        let mut playing = sequencer::sequencer::PatternSnapshot::new_default(1, &[]);
        playing.track_bits[TRACK][0] |= 1u64 << 4;
        state.replace_pattern_repository(vec![playing], 0);
        state.restore_current_pattern_from_repository().unwrap();
        let cell = state.scene_track_pattern_id(0, TRACK).expect("scene 0 has a cell");
        assert!(state.pattern.patterns[TRACK].is_active(4));
        // Quantized launches wait only while the transport plays.
        state.transport.playing.store(true, std::sync::atomic::Ordering::Relaxed);

        with_one_track_host(state.clone(), |app, editor, ctx| {
            let tid = app.track_registry.id_at(TRACK).expect("track id").0;
            let stop = |quantize: &str| {
                Value::Map(HashMap::from([
                    ("track-id".into(), Rc::new(RefCell::new(Value::Number(tid as f64)))),
                    ("stop".into(), Rc::new(RefCell::new(Value::Bool(true)))),
                    ("quantize".into(), Rc::new(RefCell::new(Value::String(quantize.into())))),
                ]))
            };
            let undo_once = |app: &mut app::App| {
                assert!(matches!(
                    sequencer::app::edit::undo(app),
                    sequencer::app::history::HistoryReplay::Applied(_)
                ));
            };
            let assert_audible = |why: &str| {
                assert_eq!(state.scene_track_pattern_id(0, TRACK), Some(cell), "{why}: the cell");
                assert!(!state.is_scene_silenced(TRACK), "{why}: the lane is not silenced");
                assert!(state.pattern.patterns[TRACK].is_active(4), "{why}: the pattern plays");
            };

            // Quantize off: cleared and silent at once.
            dispatch_custom_host_command("clear-scene-cell", stop("off"), app, editor, ctx);
            assert_eq!(state.scene_track_pattern_id(0, TRACK), None, "the cell clears");
            assert!(state.is_scene_silenced(TRACK), "an unquantized stop silences now");
            assert!(!state.pattern.patterns[TRACK].is_active(4));
            assert_eq!(
                state.quantized_launches().pending_target(QuantizedLaunchOwner::TrackClip(TRACK as u32)),
                None
            );
            undo_once(app);
            assert_audible("undoing an unquantized stop");

            // Quantized: the edit lands now, the silence at the boundary.
            dispatch_custom_host_command("clear-scene-cell", stop("1 bar"), app, editor, ctx);
            assert_eq!(state.scene_track_pattern_id(0, TRACK), None, "the cell clears now");
            assert!(!state.is_scene_silenced(TRACK), "the lane plays until the boundary");
            assert!(state.pattern.patterns[TRACK].is_active(4));
            let target = PatternLaunchTarget::TrackStop { track: TRACK };
            assert_eq!(
                state.quantized_launches().pending_target(QuantizedLaunchOwner::TrackClip(TRACK as u32)),
                Some(target.clone()),
                "the stop queues an explicit TrackStop launch"
            );
            // The boundary's control-side apply of that launch stops the lane.
            app.apply_pattern_launch(&target).expect("a TrackStop applies");
            assert!(state.is_scene_silenced(TRACK), "the boundary silences the lane");
            assert!(!state.pattern.patterns[TRACK].is_active(4));
            undo_once(app);
            assert_audible("one undo step after the boundary");
        });
    }

    /// Generic masked `SceneTracks` launches (scene macros) keep requiring
    /// every masked cell: an empty one is `MissingSceneCell`, not a stop.
    /// And an unquantized clip stop silences a lane playing an override
    /// other than its cell, the override included.
    #[test]
    fn masked_launch_of_an_empty_cell_fails_and_a_stop_drops_the_override() {
        use sequencer::quantized_launch::PatternLaunchTarget;
        const TRACK: usize = 0;

        let state = Arc::new(sequencer::sequencer::SequencerState::new(
            1,
            vec![sequencer::sequencer::default_empty_effect_chain()],
        ));
        let first = sequencer::sequencer::PatternSnapshot::new_default(1, &[]);
        let mut second = sequencer::sequencer::PatternSnapshot::new_default(1, &[]);
        second.track_bits[TRACK][0] |= 1u64 << 4;
        state.replace_pattern_repository(vec![first, second], 0);
        state.restore_current_pattern_from_repository().unwrap();
        let other = state.scene_track_pattern_id(1, TRACK).unwrap();

        with_one_track_host(state.clone(), |app, editor, ctx| {
            // The lane plays scene 1's pattern as an override over its cell.
            let launch = scene_cell_payload(0.0, TRACK as f64, other.0 as f64, "off");
            dispatch_custom_host_command("launch-track-pattern", launch, app, editor, ctx);
            assert!(state.pattern.patterns[TRACK].is_active(4), "the override plays");

            let tid = app.track_registry.id_at(TRACK).expect("track id").0;
            let stop = Value::Map(HashMap::from([
                ("track-id".into(), Rc::new(RefCell::new(Value::Number(tid as f64)))),
                ("stop".into(), Rc::new(RefCell::new(Value::Bool(true)))),
                ("quantize".into(), Rc::new(RefCell::new(Value::String("off".into())))),
            ]));
            dispatch_custom_host_command("clear-scene-cell", stop, app, editor, ctx);
            assert_eq!(state.scene_track_pattern_id(0, TRACK), None);
            assert!(state.is_scene_silenced(TRACK), "the stop silences the override too");
            assert!(!state.pattern.patterns[TRACK].is_active(4));

            let masked = PatternLaunchTarget::SceneTracks { scene: 0, tracks: vec![TRACK] };
            assert!(
                matches!(
                    app.apply_pattern_launch(&masked),
                    Err(sequencer::app::PatternLaunchError::MissingSceneCell { scene: 0, track: TRACK })
                ),
                "a masked launch of an empty cell stays an error"
            );
            assert!(
                state.preflight_pattern_launch_snapshot(&masked).is_none(),
                "and does not preflight"
            );
            assert!(
                state
                    .preflight_pattern_launch_snapshot(&PatternLaunchTarget::TrackStop { track: TRACK })
                    .is_some_and(|snapshot| snapshot.tracks[TRACK].scene_silenced),
                "a TrackStop preflights the lane silent"
            );
        });
    }

    /// Drives the REAL `dispatch_custom_host_command` -> `scenes::handle`
    /// seam for a mixer clip click (`set-scene-cell` into the current scene)
    /// with the transport launch quantize set: the cell assignment must land
    /// as an edit, the audible restore must NOT happen, and a `SceneTracks`
    /// launch must be pending under the per-track `TrackClip` owner. With
    /// quantize off the legacy immediate restore must be untouched.
    /// A stopped transport has no boundary to wait for: a clip click with
    /// launch quantize set (the transport defaults to 1/16) restores the
    /// pattern now and queues nothing.
    #[test]
    fn quantized_clip_click_while_stopped_launches_now() {
        const TRACK: usize = 0;

        let state = Arc::new(sequencer::sequencer::SequencerState::new(
            1,
            vec![sequencer::sequencer::default_empty_effect_chain()],
        ));
        let first = sequencer::sequencer::PatternSnapshot::new_default(1, &[]);
        let mut second = sequencer::sequencer::PatternSnapshot::new_default(1, &[]);
        second.track_bits[TRACK][0] |= 1u64 << 4;
        state.replace_pattern_repository(vec![first, second], 0);
        state.restore_current_pattern_from_repository().unwrap();
        let target_id = state.scene_track_pattern_id(1, TRACK).unwrap();
        assert!(!state.is_playing());

        with_one_track_host(state.clone(), |app, editor, ctx| {
            dispatch_custom_host_command(
                "set-scene-cell",
                scene_cell_payload(0.0, TRACK as f64, target_id.0 as f64, "1/16"),
                app,
                editor,
                ctx,
            );
            assert!(
                state.pattern.patterns[TRACK].is_active(4),
                "a stopped transport launches the clip now"
            );
            assert_eq!(
                state.quantized_launches().pending_target(
                    sequencer::quantized_launch::QuantizedLaunchOwner::TrackClip(TRACK as u32)
                ),
                None,
            );
        });
    }

    #[test]
    fn quantized_clip_click_defers_the_audible_launch_and_queues_scene_tracks() {
        const TRACK: usize = 0;

        let state = Arc::new(sequencer::sequencer::SequencerState::new(
            1,
            vec![sequencer::sequencer::default_empty_effect_chain()],
        ));
        // Scene 0: empty pattern (current). Scene 1: pattern with step 4 set.
        let first = sequencer::sequencer::PatternSnapshot::new_default(1, &[]);
        let mut second = sequencer::sequencer::PatternSnapshot::new_default(1, &[]);
        second.track_bits[TRACK][0] |= 1u64 << 4;
        state.replace_pattern_repository(vec![first, second], 0);
        state.restore_current_pattern_from_repository().unwrap();
        let target_id = state.scene_track_pattern_id(1, TRACK).unwrap();
        assert!(!state.pattern.patterns[TRACK].is_active(4));
        // Quantized launches wait only while the transport plays.
        state.transport.playing.store(true, std::sync::atomic::Ordering::Relaxed);

        with_one_track_host(state.clone(), |app, editor, ctx| {
            dispatch_custom_host_command(
                "set-scene-cell",
                scene_cell_payload(0.0, TRACK as f64, target_id.0 as f64, "1 bar"),
                app,
                editor,
                ctx,
            );

            // The edit landed but nothing sounded: cell assigned, live grid
            // still empty, and the launch is pending under the TrackClip owner.
            assert_eq!(state.scene_track_pattern_id(0, TRACK), Some(target_id));
            assert!(
                !state.pattern.patterns[TRACK].is_active(4),
                "a quantized clip click must not restore the pattern immediately"
            );
            assert_eq!(
                state.quantized_launches().pending_target(
                    sequencer::quantized_launch::QuantizedLaunchOwner::TrackClip(TRACK as u32)
                ),
                Some(
                    sequencer::quantized_launch::PatternLaunchTarget::SceneTracks {
                        scene: 0,
                        tracks: vec![TRACK],
                    }
                ),
                "the clip click must queue a SceneTracks launch under its track's owner"
            );

            // Quantize off: the legacy immediate restore.
            dispatch_custom_host_command(
                "set-scene-cell",
                scene_cell_payload(0.0, TRACK as f64, target_id.0 as f64, "off"),
                app,
                editor,
                ctx,
            );
            assert!(
                state.pattern.patterns[TRACK].is_active(4),
                "an unquantized clip click must restore the pattern immediately"
            );

            // The override-launch path (`launch-track-pattern` — where
            // `set-scene-cell` delegates during song playback authority) must
            // quantize through the same seam: with quantize set the pool
            // pattern is NOT launched immediately and a TrackPattern launch is
            // pending; with quantize off it launches immediately.
            let original_id = {
                let cells = state.track_pattern_cells(TRACK);
                cells
                    .iter()
                    .map(|cell| cell.pattern_id)
                    .find(|id| *id != target_id)
                    .expect("the original scene-0 pattern stays in the pool")
            };
            dispatch_custom_host_command(
                "launch-track-pattern",
                scene_cell_payload(0.0, TRACK as f64, original_id.0 as f64, "1 bar"),
                app,
                editor,
                ctx,
            );
            assert!(
                state.pattern.patterns[TRACK].is_active(4),
                "a quantized override launch must not swap the live pattern immediately"
            );
            assert_eq!(
                state.quantized_launches().pending_target(
                    sequencer::quantized_launch::QuantizedLaunchOwner::TrackClip(TRACK as u32)
                ),
                Some(
                    sequencer::quantized_launch::PatternLaunchTarget::TrackPattern {
                        track: TRACK,
                        pattern: original_id.0,
                    }
                ),
                "the override launch must queue a TrackPattern target under its track's owner"
            );
            dispatch_custom_host_command(
                "launch-track-pattern",
                scene_cell_payload(0.0, TRACK as f64, original_id.0 as f64, "off"),
                app,
                editor,
                ctx,
            );
            assert!(
                !state.pattern.patterns[TRACK].is_active(4),
                "an unquantized override launch must swap the live pattern immediately"
            );

            // Hardware scene buttons enqueue relative commands. Exercise the real
            // command registry/handler in a batch, with no UI sync between presses.
            // Movement follows the pending scene and does not wrap at either edge.
            for (delta, expected) in [(1.0, 1), (1.0, 1), (-1.0, 0), (-1.0, 0)] {
                let payload = Value::Map(HashMap::from([
                    ("delta".into(), Rc::new(RefCell::new(Value::Number(delta)))),
                    ("quantize".into(), Rc::new(RefCell::new(Value::String("1 bar".into())))),
                ]));
                dispatch_custom_host_command(
                    "switch-pattern-relative", payload, app, editor, ctx);
                assert_eq!(state.current_scene_index(), 0);
                assert_eq!(state.quantized_launches().pending_target(
                    sequencer::quantized_launch::QuantizedLaunchOwner::Transport),
                    Some(sequencer::quantized_launch::PatternLaunchTarget::Scene { scene: expected }));
            }
            // Stopped (playing, an unquantized switch goes to the
            // scheduler's frontier instead of applying here).
            state.transport.playing.store(false, std::sync::atomic::Ordering::Relaxed);
            let payload = Value::Map(HashMap::from([
                ("delta".into(), Rc::new(RefCell::new(Value::Number(1.0)))),
                ("quantize".into(), Rc::new(RefCell::new(Value::String("off".into())))),
            ]));
            dispatch_custom_host_command(
                "switch-pattern-relative", payload, app, editor, ctx);
            assert_eq!(state.current_scene_index(), 1, "quantization off launches immediately");
        });
    }
}
