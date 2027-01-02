use crate::*;

#[cfg(test)]
#[path = "project_tests.rs"]
mod tests;

pub(super) const COMMANDS: &[&str] = &[
    "move-saved-instrument",
    "move-saved-effect",
    "load-instrument-preset",
    "step-instrument-preset",
    "preview-instrument-preset",
    "end-instrument-preset-preview",
    "save-preset",
    "overwrite-preset",
    "new-project",
    "save-project",
    "promote-preset-to-sound",
    "save-track-to-collection",
    "rename-preset",
    "load-project",
];

#[allow(clippy::too_many_lines)]
pub(super) fn handle(
    name: &str,
    payload: Value,
    mut app: &mut app::App,
    mut editor: &mut Editor,
    ctx: &mut LoopCtx<'_>,
) {
    let state = ctx.shared.state.clone();
    let lg_raw = ctx.shared.lg_raw;
    let current_track = ctx.shared.current_track.clone();
    let selected_steps = ctx.shared.selected_steps.clone();
    let piano_roll_selection = ctx.shared.piano_roll_selection.clone();
    let ui_epoch = ctx.shared.ui_epoch.clone();
    let fx_epoch = ctx.shared.fx_epoch.clone();
    let ui_invalidations = ctx.shared.ui_invalidations.clone();
    let track_pan_ids = ctx.shared.track_pan_ids.clone();
    let track_collapsed = ctx.shared.track_collapsed.clone();
    let bus_state = ctx.shared.bus_state.clone();
    let bus_node_ids = ctx.shared.bus_node_ids.clone();
    let track_groups = ctx.shared.track_groups.clone();
    let record_armed = ctx.shared.record_armed.clone();
    let accumulator_names = ctx.shared.accumulator_names.clone();
    let arrangement_clipboard = ctx.shared.arrangement_clipboard.clone();
    match name {
        "move-saved-instrument" => {
            let name = extract_string_from_payload(&payload, "name");
            let folder = extract_string_from_payload(&payload, "folder");
            match (name, folder) {
                (Some(name), Some(folder)) => {
                    match sequencer::lisp_host::move_saved_instrument(&name, &folder) {
                        Ok(new_name) => {
                            // Its bank moved along; the new name may be
                            // remembered as having none.
                            sequencer::lisp_host::clear_instrument_preset_bank_cache();
                            crate::instrument_favorites::rename_favorite_instrument(&name, &new_name);
                            if let Err(error) = editor
                                .runtime_mut()
                                .eval_str("(eseq.browser/refresh-buffer)")
                            {
                                eprintln!(
                                    "instrument browser: failed to refresh after move: {error:?}"
                                );
                            }
                            editor.refresh_runtime_side_effects();
                            editor.handle_host_event(HostEvent::Status(format!(
                                "Moved instrument: {new_name}"
                            )));
                            editor.mark_needs_redraw();
                        }
                        Err(error) => {
                            editor.handle_host_event(HostEvent::Status(format!(
                                "Error moving instrument: {error}"
                            )));
                        }
                    }
                }
                _ => editor.handle_host_event(HostEvent::Status(
                    "Instrument move is missing a name or folder".to_string(),
                )),
            }
        }
        "move-saved-effect" => {
            let name = extract_string_from_payload(&payload, "name");
            let folder = extract_string_from_payload(&payload, "folder");
            match (name, folder) {
                (Some(name), Some(folder)) => {
                    match sequencer::lisp_host::move_saved_effect(&name, &folder) {
                        Ok(new_name) => {
                            reload_custom_instrument_ui(editor);
                            if let Err(error) = editor
                                .runtime_mut()
                                .eval_str("(eseq.browser/refresh-buffer)")
                            {
                                eprintln!(
                                    "audio effect browser: failed to refresh after move: {error:?}"
                                );
                            }
                            editor.refresh_runtime_side_effects();
                            editor.handle_host_event(HostEvent::Status(format!(
                                "Moved effect: {new_name}"
                            )));
                            editor.mark_needs_redraw();
                        }
                        Err(error) => {
                            editor.handle_host_event(HostEvent::Status(format!(
                                "Error moving effect: {error}"
                            )));
                        }
                    }
                }
                _ => editor.handle_host_event(HostEvent::Status(
                    "Effect move is missing a name or folder".to_string(),
                )),
            }
        }
        "load-instrument-preset" => {
            if let Value::Map(ref map) = payload {
                let preset_name =
                    map.get("name").and_then(|cell| match &*cell.borrow() {
                        Value::String(name) => Some(name.clone()),
                        _ => None,
                    });
                if let Some(preset_name) = preset_name {
                    let rack_slot = extract_usize_from_payload(&payload, "rack-slot");
                    let track = if rack_slot.is_some() {
                        extract_usize_from_payload(&payload, "track")
                            .unwrap_or_else(|| current_track.load(Ordering::Relaxed))
                    } else {
                        current_track.load(Ordering::Relaxed)
                    };
                    let is_rack = app.graph.track_instrument_types.get(track)
                        == Some(&sequencer::sequencer::InstrumentType::Rack);
                    let pad_target = extract_pad_variant_target_from_payload(&payload)
                        .filter(|_| !(is_rack && rack_slot.is_none()));
                    // Committing a live preview: put the pre-preview values
                    // back first, so the recorded load's undo entry returns
                    // to them rather than to the last previewed preset. A
                    // preview left running on another target ends the same
                    // way rather than staying behind unrecorded.
                    let ended_pad_variant = app
                        .preset_preview
                        .as_ref()
                        .is_some_and(sequencer::app::edit::PresetPreviewCheckpoint::is_pad_variant);
                    let _ = sequencer::app::edit::end_preset_preview(app);
                    let load_result = if let Some((group_id, pad_note)) = pad_target {
                        if let Some(slot) = rack_slot {
                            let instrument = extract_string_from_payload(&payload, "instrument")
                                .unwrap_or_default();
                            load_rack_slot_preset_into_pad_variant(
                                app,
                                track,
                                slot,
                                &instrument,
                                group_id,
                                pad_note,
                                &preset_name,
                            )
                        } else {
                            load_instrument_preset_into_pad_variant(
                                app,
                                track,
                                group_id,
                                pad_note,
                                &preset_name,
                            )
                        }
                    } else if let Some(slot) = rack_slot {
                        let instrument = extract_string_from_payload(&payload, "instrument")
                            .unwrap_or_default();
                        load_instrument_preset_into_rack_slot(app, track, slot, &instrument, &preset_name)
                    } else if is_rack {
                        app.load_rack_preset_onto_track(track, &preset_name)
                    } else {
                        load_instrument_preset_into_track(&mut app, track, &preset_name)
                    };
                    match load_result {
                        Ok(()) => {
                            if pad_target.is_some() {
                                super::drum_rack_v2::sync_rack_pad_map(
                                    app,
                                    editor,
                                    &track_groups,
                                    &ui_epoch,
                                );
                                editor.handle_host_event(HostEvent::Status(format!(
                                    "Pad-locked preset '{preset_name}'"
                                )));
                            } else {
                                if ended_pad_variant {
                                    *track_groups.lock().unwrap() = app.groups.clone();
                                }
                                if is_rack && rack_slot.is_none() {
                                    super::initialize_loaded_rack_view(app, editor, track);
                                    sync_after_instrument_track_apply(
                                        &mut app,
                                        &mut editor,
                                        ctx.shared,
                                        track,
                                        &mut *ctx.track_names,
                                    );
                                    fx_epoch.fetch_add(1, Ordering::Relaxed);
                                } else {
                                    let rt = editor.runtime_mut();
                                    sync_sidebar_browser(&app, track);
                                    rt.run_reactive_cycle();
                                    editor.refresh_runtime_side_effects();
                                    ui_epoch.fetch_add(1, Ordering::Relaxed);
                                }
                                editor.handle_host_event(HostEvent::Status(format!(
                                    "Loaded preset '{preset_name}'"
                                )));
                            }
                        }
                        Err(e) => {
                            if ended_pad_variant {
                                super::drum_rack_v2::sync_rack_pad_map(
                                    app,
                                    editor,
                                    &track_groups,
                                    &ui_epoch,
                                );
                            }
                            editor.handle_host_event(HostEvent::Status(format!(
                                "Error loading preset: {e}"
                            )));
                        }
                    }
                }
            }
        }
        // Live preset browsing: load a preset without an undo entry, after
        // checkpointing the instrument's (or variant pad's) values on the
        // first preview. A later `load-instrument-preset` commits (one undo
        // step); ending the preview without one restores the checkpoint.
        // Whole-rack presets rebuild the rack and are not previewed.
        "preview-instrument-preset" => {
            let Some(preset_name) = extract_string_from_payload(&payload, "name") else {
                return;
            };
            let rack_slot = extract_usize_from_payload(&payload, "rack-slot");
            let track = if rack_slot.is_some() {
                extract_usize_from_payload(&payload, "track")
                    .unwrap_or_else(|| current_track.load(Ordering::Relaxed))
            } else {
                current_track.load(Ordering::Relaxed)
            };
            let is_rack = app.graph.track_instrument_types.get(track)
                == Some(&sequencer::sequencer::InstrumentType::Rack);
            if is_rack && rack_slot.is_none() {
                return;
            }
            let pad_target = extract_pad_variant_target_from_payload(&payload);
            let ended_pad_variant = app
                .preset_preview
                .as_ref()
                .is_some_and(sequencer::app::edit::PresetPreviewCheckpoint::is_pad_variant);
            if let Some((group_id, pad_note)) = pad_target {
                if let Err(error) = sequencer::app::edit::begin_pad_variant_preset_preview(
                    app, track, group_id, pad_note,
                ) {
                    editor.handle_host_event(HostEvent::Status(format!(
                        "Error previewing preset: {error:?}"
                    )));
                    return;
                }
                let result = if let Some(slot) = rack_slot {
                    let instrument = extract_string_from_payload(&payload, "instrument")
                        .unwrap_or_default();
                    load_rack_slot_preset_into_pad_variant_as(
                        app,
                        track,
                        slot,
                        &instrument,
                        group_id,
                        pad_note,
                        &preset_name,
                        false,
                    )
                } else {
                    load_instrument_preset_into_pad_variant_as(
                        app,
                        track,
                        group_id,
                        pad_note,
                        &preset_name,
                        false,
                    )
                };
                if let Err(error) = result {
                    editor.handle_host_event(HostEvent::Status(format!(
                        "Error previewing preset: {error}"
                    )));
                    return;
                }
                super::drum_rack_v2::sync_rack_pad_map(app, editor, &track_groups, &ui_epoch);
                return;
            }
            if let Err(error) = sequencer::app::edit::begin_preset_preview(app, track, rack_slot) {
                editor.handle_host_event(HostEvent::Status(format!(
                    "Error previewing preset: {error:?}"
                )));
                return;
            }
            let result = if let Some(slot) = rack_slot {
                let instrument = extract_string_from_payload(&payload, "instrument").unwrap_or_default();
                load_instrument_preset_into_rack_slot_as(app, track, slot, &instrument, &preset_name, false)
            } else {
                load_instrument_preset_into_track_as(app, track, &preset_name, false)
            };
            if let Err(error) = result {
                editor.handle_host_event(HostEvent::Status(format!("Error previewing preset: {error}")));
                return;
            }
            if ended_pad_variant {
                *track_groups.lock().unwrap() = app.groups.clone();
            }
            sync_after_preset_preview(app, editor, track, &ui_epoch);
        }
        "end-instrument-preset-preview" => {
            let was_pad_variant = app
                .preset_preview
                .as_ref()
                .is_some_and(sequencer::app::edit::PresetPreviewCheckpoint::is_pad_variant);
            let Some((track, restored)) = sequencer::app::edit::end_preset_preview(app) else {
                return;
            };
            if let Err(error) = restored {
                editor.handle_host_event(HostEvent::Status(format!("Error restoring sound: {error:?}")));
            }
            if was_pad_variant {
                super::drum_rack_v2::sync_rack_pad_map(app, editor, &track_groups, &ui_epoch);
            } else {
                sync_after_preset_preview(app, editor, track, &ui_epoch);
            }
        }
        // Groovebox-style preset stepping: load the preset before (-1) or
        // after (+1) the track's loaded one in its preset list, wrapping.
        "step-instrument-preset" => {
            let track = extract_usize_from_payload(&payload, "track")
                .unwrap_or_else(|| current_track.load(Ordering::Relaxed));
            let delta = match &payload {
                Value::Map(map) => match map.get("delta").map(|cell| cell.borrow().clone()) {
                    Some(Value::Number(n)) if n < 0.0 => -1i64,
                    _ => 1,
                },
                _ => 1,
            };
            let items = visible_preset_items_for_track(app, track);
            if items.is_empty() {
                editor.handle_host_event(HostEvent::Status("No presets for this track".to_string()));
                return;
            }
            let loaded = app.state.pattern.track_sound_state.lock().unwrap()
                .get(track)
                .and_then(|meta| meta.loaded_preset.clone())
                .unwrap_or_default();
            let len = items.len() as i64;
            let next = match items.iter().position(|item| *item == loaded) {
                Some(index) => (index as i64 + delta).rem_euclid(len),
                None if delta < 0 => len - 1,
                None => 0,
            } as usize;
            // load-instrument-preset loads onto the current track.
            ctx.shared.select_single_track(track, app.tracks.len());
            let mut map = std::collections::HashMap::new();
            map.insert(
                "name".to_string(),
                std::rc::Rc::new(std::cell::RefCell::new(Value::String(items[next].clone()))),
            );
            handle("load-instrument-preset", Value::Map(map), app, editor, ctx);
        }
        "save-preset" => {
            if let Value::Map(ref map) = payload {
                let preset_name =
                    map.get("name").and_then(|cell| match &*cell.borrow() {
                        Value::String(s) => Some(s.clone()),
                        _ => None,
                    });
                let overwrite = map
                    .get("overwrite")
                    .map(|cell| match &*cell.borrow() {
                        Value::Bool(b) => *b,
                        _ => false,
                    })
                    .unwrap_or(false);
                if let Some(name) = preset_name {
                    let name = name.trim().to_string();
                    if name.is_empty() {
                        editor.handle_host_event(HostEvent::Status(
                            "Preset name cannot be empty".to_string(),
                        ));
                    } else {
                        let track = current_track.load(Ordering::Relaxed);
                        app.ui.cursor_track = track;
                        // A rack slot's own preset menu saves that slot's
                        // instrument preset, not a preset of the whole rack.
                        let save_result = match extract_usize_from_payload(&payload, "rack-slot") {
                            Some(slot) => app.save_rack_slot_instrument_preset(track, slot, &name, overwrite),
                            None => app.save_current_track_as_preset(&name, overwrite),
                        };
                        // Refresh sidebar presets list
                        let rt = editor.runtime_mut();
                        sync_sidebar_browser(&app, track);
                        rt.run_reactive_cycle();
                        editor.refresh_runtime_side_effects();
                        match save_result {
                            Ok(()) => editor.handle_host_event(HostEvent::Status(
                                format!("Saved preset '{name}'"),
                            )),
                            Err(error) => editor.handle_host_event(HostEvent::Status(
                                format!("Error saving preset: {error}"),
                            )),
                        }
                    }
                }
            }
        }
        "overwrite-preset" => {
            let track = current_track.load(Ordering::Relaxed);
            app.ui.cursor_track = track;
            app.overwrite_loaded_preset();
            let rt = editor.runtime_mut();
            sync_sidebar_browser(&app, track);
            rt.run_reactive_cycle();
            editor.refresh_runtime_side_effects();
        }
        "new-project" => {
            app.start_new_project();
            if let Err(error) = clear_project_script_tabs(&mut editor) {
                editor.handle_host_event(HostEvent::Status(error));
            }
            push_project_scratch_to_named_buffer(&mut editor, &app);
            push_project_views_to_ui(&mut editor, &app);
            // Drop the outgoing project's VM instance records and view buffers
            // immediately so a follow-up `instance-create` cannot collide with
            // a stale same-numbered instance before the next reactive tick.
            sequencer::lisp_host::drop_all_instance_records(editor.runtime_mut());
            sequencer::lisp_host::sync_instance_records(editor.runtime_mut(), &app.instances);
            super::instances::sync_instance_views(&mut editor, &app.instances, true);
            ctx.frame.prev_instance_key.3 = app.instances.generation;
            if let Err(error) =
                evaluate_project_scratch_on_ui_runtime(&mut editor, &app)
            {
                editor.handle_host_event(HostEvent::Status(format!(
                    "Scratch UI eval error: {error}"
                )));
            }
            selected_steps.lock().unwrap().clear();
            piano_roll_selection.lock().unwrap().clear();
            // The arrangement clipboard stores pattern/take IDS, not content:
            // kept across a project switch it would paste whatever happens to
            // carry those ids now (region spec 5.1).
            *arrangement_clipboard.lock().unwrap() = None;
            *ctx.track_names = app.tracks.clone();
            sync_shared_track_collapsed(&track_collapsed, &app);
            ctx.shared.select_single_track(0, app.tracks.len());
            {
                let mut pan_ids = track_pan_ids.lock().unwrap();
                *pan_ids = app.graph.track_node_ids.iter().map(|ids| ids.pan_id).collect();
                push_solo_mutes(lg_raw, app, &state);
            }
            *bus_node_ids.lock().unwrap() = app.graph.bus_node_ids.clone();
            *record_armed.lock().unwrap() = app.graph.record_armed.clone();
            // Keep the shared bus mirror in sync so pull_shared_bus_state
            // can't restore the previous project's buses.
            *bus_state.lock().unwrap() = app.buses.clone();
            // Clear group state so the new project starts ungrouped and
            // the frame diff doesn't restore the previous project's groups.
            *track_groups.lock().unwrap() = app.groups.clone();
            *accumulator_names.lock().unwrap() = build_accumulator_names(&app);
            ctx.meters.cached_track_peak_levels =
                read_track_peak_levels(app.graph.lg, &app.graph.track_node_ids);
            ctx.meters.cached_bus_peak_levels =
                read_bus_peak_levels(app.graph.lg, app);
            (ctx.meters.cached_modulator_phases, ctx.meters.cached_modulator_levels) =
                read_modulator_display_values(app.graph.lg, &app);
            ctx.meters.last_meter_poll_at = Instant::now();

            let bpm = state.transport.bpm.load(Ordering::Relaxed);
            let playing = state.transport.playing.load(Ordering::Relaxed);
            let rt = editor.runtime_mut();
            sync_project_replacement(rt, &state);
            record_preset_listings();
            // New projects have default tracks; publish their real topology,
            // rather than leaving live input and the UI with empty mirrors.
            sync_track_topology_state(
                rt,
                app,
                &state,
                ctx.track_names,
                0,
                &accumulator_names,
            );
            sync_sidebar_browser(&app, 0);
            rt.clear_subtree_effects_for_named_target("*sequencer*");
            rt.run_reactive_cycle();
            editor.refresh_runtime_side_effects();
            refresh_visible_track_topology_layouts(&mut editor);
            super::packages::refresh_package_listings(&mut editor, ctx);

            ctx.frame.prev_current_track = 0;
            ctx.frame.prev_playhead = 0;
            ctx.frame.prev_bpm = bpm;
            ctx.frame.prev_playing = playing;
            ctx.frame.prev_pattern_epoch = state.transport.pattern_epoch.load(Ordering::Relaxed);
            ctx.frame.prev_track_playheads = track_playheads_snapshot(&state, &app);
            ctx.frame.prev_track_button_states = track_button_state_snapshot(&state);
            ctx.frame.prev_ui_epoch = ui_epoch.fetch_add(1, Ordering::Relaxed) + 1;

            editor.handle_host_event(HostEvent::Status("New project".to_string()));
        }
        "save-project" => {
            // The project about to be written may pin the release the open
            // instrument editor is amending: its next Save cuts a new one
            // (docs/patcher-workspace-spec.md §5.2).
            if let Some(session) = ctx.sessions.instrument_edit_session.as_mut() {
                session.project_saved_since_release = true;
            }
            let _ = current_track_for_app(&mut app, &current_track);
            pull_named_scratch_buffer_into_project(&editor, &mut app);
            pull_views_state_into_project(&mut editor, &mut app);
            let requested_name = if let Value::Map(ref map) = payload {
                map.get("name").and_then(|cell| match &*cell.borrow() {
                    Value::String(name) => Some(name.clone()),
                    _ => None,
                })
            } else {
                None
            };
            // `:then "new-project"` / `:then "quit"` chain the unsaved-changes
            // prompt's Save; they run only after the write succeeded so a
            // failed save never discards the project. An empty `:then` (File >
            // Save forwards one, the save dialog defaults to one) chains nothing.
            let then = if let Value::Map(ref map) = payload {
                map.get("then").and_then(|cell| match &*cell.borrow() {
                    Value::String(name) if !name.is_empty() => Some(name.clone()),
                    _ => None,
                })
            } else {
                None
            };
            // A plain save writes on a worker thread and reports through
            // `report_finished_project_saves`; a chained one must know the
            // write landed before it continues, so it waits.
            if then.is_none() {
                match app.begin_project_save(requested_name.as_deref()) {
                    Ok(save_name) => {
                        editor.handle_host_event(HostEvent::Status(format!(
                            "Saving project '{save_name}'…"
                        )));
                    }
                    Err(error) => report_project_save_failure(editor, &error),
                }
                return;
            }
            let saved = match app.save_project_and_wait(requested_name.as_deref()) {
                Ok(outcomes) => report_project_save_outcomes(editor, outcomes),
                Err(error) => {
                    report_project_save_failure(editor, &error);
                    false
                }
            };
            if saved {
                match then.as_deref() {
                    Some("new-project") => handle("new-project", Value::Nil, app, editor, ctx),
                    Some("quit") => editor.request_quit(),
                    _ => {}
                }
            }
        }
        "promote-preset-to-sound" => {
            let track = extract_usize_from_payload(&payload, "track")
                .or_else(|| current_track_for_app(&mut app, &current_track));
            let preset_name = extract_string_from_payload(&payload, "name");
            match (track, preset_name) {
                (Some(track), Some(name)) if !name.trim().is_empty() => {
                    app.ui.cursor_track = track;
                    match app.promote_preset_to_sound(track, &name) {
                        Ok(_) => {
                            let rt = editor.runtime_mut();
                            record_preset_listings();
                            rt.run_reactive_cycle();
                            editor.refresh_runtime_side_effects();
                            editor.handle_host_event(HostEvent::Status(format!(
                                "Added preset '{name}' to Sounds"
                            )));
                        }
                        Err(error) => editor.handle_host_event(HostEvent::Status(
                            format!("Error adding preset to Sounds: {error}"),
                        )),
                    }
                }
                _ => editor.handle_host_event(HostEvent::Status(
                    "Preset promotion requires a track and preset name".to_string(),
                )),
            }
        }
        // `{:track :name :color}`: the track as it stands becomes a Sound in
        // the collection of that palette color. A taken name gets a number,
        // so this never asks and never replaces a Sound.
        "save-track-to-collection" => {
            let track = extract_usize_from_payload(&payload, "track")
                .or_else(|| current_track_for_app(&mut app, &current_track));
            let name = extract_string_from_payload(&payload, "name")
                .map(|name| name.trim().to_string())
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| "Sound".to_string());
            let color = extract_usize_from_payload(&payload, "color");
            let Some(track) = track else {
                editor.handle_host_event(HostEvent::Status(
                    "save-track-to-collection needs a track".to_string(),
                ));
                return;
            };
            let sounds_dir = sequencer::app_paths::app_paths().sounds_dir();
            let name = crate::collections::unused_name(&name, |candidate| {
                let file = sequencer::project::sanitize_project_name(candidate);
                sounds_dir.join(format!("{file}.sound")).exists()
            });
            match app.save_track_as_sound(track, &name) {
                Ok(path) => {
                    if let Some(color) = color.and_then(|color| u8::try_from(color).ok()) {
                        crate::collections::set_color(
                            &format!("sound:{}", path.to_string_lossy()),
                            Some(color),
                        );
                    }
                    let rt = editor.runtime_mut();
                    record_preset_listings();
                    rt.run_reactive_cycle();
                    editor.refresh_runtime_side_effects();
                    editor.handle_host_event(HostEvent::Status(format!("Saved Sound '{name}'")));
                }
                Err(error) => editor.handle_host_event(HostEvent::Status(format!(
                    "Could not save the Sound: {error}"
                ))),
            }
        }
        // `{:path :name :kind}`: rename a saved Sound or kit (`:kind` is
        // "sound" or "kit"); its collection color goes with it.
        "rename-preset" => {
            let path = extract_string_from_payload(&payload, "path").unwrap_or_default();
            let name = extract_string_from_payload(&payload, "name").unwrap_or_default();
            let kind = extract_string_from_payload(&payload, "kind").unwrap_or_else(|| "sound".into());
            match sequencer::project::rename_user_preset(std::path::Path::new(&path), &name) {
                Ok(renamed) => {
                    crate::collections::move_key(
                        &format!("{kind}:{path}"),
                        &format!("{kind}:{}", renamed.to_string_lossy()),
                    );
                    let rt = editor.runtime_mut();
                    record_preset_listings();
                    rt.run_reactive_cycle();
                    editor.refresh_runtime_side_effects();
                    editor.handle_host_event(HostEvent::Status(format!("Renamed to '{}'", name.trim())));
                }
                Err(error) => {
                    let message = format!("Could not rename: {error}");
                    editor.show_toast(message.clone(), eseqlisp::ToastKind::Error);
                    editor.handle_host_event(HostEvent::Status(message));
                }
            }
        }
        "load-project" => {
            let requested_name = if let Value::Map(ref map) = payload {
                map.get("name").and_then(|cell| match &*cell.borrow() {
                    Value::String(name) => Some(name.clone()),
                    _ => None,
                })
            } else {
                None
            };
            let Some(project_name) =
                requested_name.filter(|name| !name.trim().is_empty())
            else {
                editor.handle_host_event(HostEvent::Status(
                    "Error loading project: missing project name".to_string(),
                ));
                return;
            };
            eprintln!("metal_seq: host load-project name={project_name}");
            ui_invalidations.clear();
            match app.queue_project_load_named(&project_name) {
                Ok(()) => {
                    eprintln!("metal_seq: queued project load name={project_name}");
                    editor.handle_host_event(HostEvent::Status(format!(
                        "Opening project '{project_name}'..."
                    )));
                }
                Err(error) => {
                    eprintln!(
                        "metal_seq: queue project load failed name={} error={}",
                        project_name, error
                    );
                    editor.handle_host_event(HostEvent::Status(format!(
                        "Error loading project: {error}"
                    )));
                }
            }
        }
        _ => {}
    }
}

/// Toast and status line for every background save that landed since the
/// last frame (`save-project` starts them; see `app::project_save`).
pub(crate) fn report_finished_project_saves(app: &mut app::App, editor: &mut Editor) {
    report_project_save_outcomes(editor, app.poll_project_saves());
}

/// Block until every in-flight save has landed, then report them.
pub(crate) fn wait_and_report_project_saves(app: &mut app::App, editor: &mut Editor) {
    report_project_save_outcomes(editor, app.wait_for_project_saves());
}

/// Report each outcome; true when the last (newest) one succeeded.
fn report_project_save_outcomes(editor: &mut Editor, outcomes: Vec<app::ProjectSaveOutcome>) -> bool {
    let mut last_ok = false;
    for outcome in outcomes {
        last_ok = match outcome.result {
            Ok(_) => {
                report_project_saved(editor, &outcome.name);
                true
            }
            Err(error) => {
                report_project_save_failure(editor, &error);
                false
            }
        };
    }
    last_ok
}

fn report_project_saved(editor: &mut Editor, save_name: &str) {
    editor.runtime_mut().run_reactive_cycle();
    editor.refresh_runtime_side_effects();
    editor.handle_host_event(HostEvent::Status(format!("Saved project '{save_name}'")));
    editor.show_toast(format!("Saved {save_name}"), eseqlisp::ToastKind::Success);
}

fn report_project_save_failure(editor: &mut Editor, error: &str) {
    editor.handle_host_event(HostEvent::Status(format!("Error saving project: {error}")));
    editor.show_toast(format!("Save failed: {error}"), eseqlisp::ToastKind::Error);
}

/// The panel and sidebar refresh a preset load runs, for preview writes.
fn sync_after_preset_preview(
    app: &app::App,
    editor: &mut Editor,
    track: usize,
    ui_epoch: &std::sync::atomic::AtomicUsize,
) {
    sync_sidebar_browser(app, track);
    editor.runtime_mut().run_reactive_cycle();
    editor.refresh_runtime_side_effects();
    ui_epoch.fetch_add(1, Ordering::Relaxed);
}
