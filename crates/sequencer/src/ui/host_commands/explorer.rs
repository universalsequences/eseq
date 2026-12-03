//! Host commands exposing the Synth Explorer's async compute and live-audition
//! primitives to Lisp (`content/packages/alez.explorer`).

use crate::*;
use std::collections::BTreeMap;

pub(super) const COMMANDS: &[&str] = &[
    "explorer-prepare-pool",
    "explorer-prepare-target",
    "explorer-eval-batch",
    "explorer-gpu-refine",
    "explorer-cancel",
    "explorer-preview-params",
    "explorer-audition-note",
    "explorer-audition-sample",
    "explorer-stop-audio",
    "explorer-apply",
    "explorer-revert",
    "explorer-save-sound",
    "explorer-set-map-mode",
    "explorer-toggle-param-role",
    "explorer-clear-param-role",
];

fn extract_f64(payload: &Value, key: &str) -> Option<f64> {
    let Value::Map(map) = payload else {
        return None;
    };
    let cell = map.get(key)?;
    match &*cell.borrow() {
        Value::Number(n) if n.is_finite() => Some(*n),
        _ => None,
    }
}

fn extract_opt_bool(payload: &Value, key: &str, default: bool) -> bool {
    let Value::Map(map) = payload else {
        return default;
    };
    let Some(cell) = map.get(key) else {
        return default;
    };
    match &*cell.borrow() {
        Value::Bool(b) => *b,
        Value::Number(n) => *n != 0.0,
        _ => default,
    }
}

fn extract_value(payload: &Value, key: &str) -> Value {
    let Value::Map(map) = payload else {
        return Value::Nil;
    };
    map.get(key)
        .map(|cell| cell.borrow().clone())
        .unwrap_or(Value::Nil)
}

fn extract_param_map(val: &Value) -> BTreeMap<String, f32> {
    let mut out = BTreeMap::new();
    let Value::Map(map) = val else {
        return out;
    };
    for (k, cell) in map {
        if let Value::Number(n) = &*cell.borrow() {
            if n.is_finite() {
                out.insert(k.clone(), *n as f32);
            }
        }
    }
    out
}

fn extract_u64_list(val: &Value) -> Vec<u64> {
    match val {
        Value::Number(n) if n.is_finite() && *n >= 0.0 => vec![*n as u64],
        Value::List(items) => items
            .iter()
            .filter_map(|cell| match &*cell.borrow() {
                Value::Number(n) if n.is_finite() && *n >= 0.0 => Some(*n as u64),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

fn report_callback_error(editor: &mut Editor, callback: Value, err: String) {
    if !matches!(callback, Value::Nil) {
        let arg = Value::Map(std::collections::HashMap::from([
            ("ok".to_string(), Rc::new(RefCell::new(Value::Bool(false)))),
            ("error".to_string(), Rc::new(RefCell::new(Value::String(err.clone())))),
        ]));
        let _ = editor.runtime_mut().invoke(callback, vec![arg]);
    }
    editor.handle_host_event(HostEvent::Status(err));
}

pub(super) fn handle(
    name: &str,
    payload: Value,
    app: &mut app::App,
    editor: &mut Editor,
    ctx: &mut LoopCtx<'_>,
) {
    match name {
        "explorer-prepare-pool" => {
            let callback = extract_value(&payload, "callback");
            let track = extract_usize_from_payload(&payload, "track")
                .filter(|&t| t < app.tracks.len())
                .or_else(|| current_track_for_app(app, &ctx.shared.current_track));
            let Some(track) = track else {
                report_callback_error(
                    editor,
                    callback,
                    "Select a synth track before exploring".to_string(),
                );
                return;
            };
            if let Err(err) =
                crate::explorer::start_prepare_pool(app, ctx.sessions, track, callback.clone())
            {
                report_callback_error(editor, callback, err);
            }
        }

        "explorer-prepare-target" => {
            let callback = extract_value(&payload, "callback");
            let Some(path_str) = extract_string_from_payload(&payload, "path")
                .or_else(|| extract_path_from_payload(&payload))
                .filter(|s| !s.is_empty())
            else {
                report_callback_error(
                    editor,
                    callback,
                    "Drop a WAV sample onto the Synth Explorer".to_string(),
                );
                return;
            };
            let resolved = sequencer::app_paths::resolve_sample_ref(Path::new(&path_str));
            if !resolved.is_file() {
                report_callback_error(
                    editor,
                    callback,
                    format!("Sample not found: {}", resolved.display()),
                );
                return;
            }
            let title = extract_string_from_payload(&payload, "name")
                .or_else(|| extract_string_from_payload(&payload, "label"))
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .or_else(|| sequencer::sample_db::display_title_for_sample_path(&resolved))
                .or_else(|| {
                    resolved
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .map(str::to_string)
                })
                .unwrap_or_else(|| "Sample".to_string());

            if let Err(err) = crate::explorer::start_prepare_target(
                app,
                ctx.sessions,
                resolved,
                title,
                callback.clone(),
            ) {
                report_callback_error(editor, callback, err);
            }
        }

        "explorer-eval-batch" => {
            let callback = extract_value(&payload, "callback");
            let Some(pool_id) = extract_f64(&payload, "pool-id").map(|v| v as u64) else {
                report_callback_error(editor, callback, "Missing pool-id".to_string());
                return;
            };
            let target_ids = extract_u64_list(&extract_value(&payload, "targets"));
            let candidates_val = extract_value(&payload, "candidates");
            let candidates = match candidates_val {
                Value::List(items) => items
                    .iter()
                    .map(|cell| extract_param_map(&cell.borrow()))
                    .collect::<Vec<_>>(),
                _ => Vec::new(),
            };
            let pitch_hz = extract_f64(&payload, "pitch-hz").unwrap_or(110.0) as f32;
            let gate_frames = extract_usize_from_payload(&payload, "gate-frames").unwrap_or(8192);
            let total_frames =
                extract_usize_from_payload(&payload, "total-frames").unwrap_or(32_768);
            let mode = match extract_string_from_payload(&payload, "mode")
                .unwrap_or_else(|| "full".to_string())
                .as_str()
            {
                "band" | "band-only" => sequencer::explorer::ScoreMode::BandOnly,
                _ => sequencer::explorer::ScoreMode::Full,
            };
            let backend = extract_string_from_payload(&payload, "backend")
                .unwrap_or_else(|| "auto".to_string());

            if let Err(err) = crate::explorer::start_eval_batch(
                ctx.sessions,
                pool_id,
                &target_ids,
                candidates,
                pitch_hz,
                gate_frames,
                total_frames,
                mode,
                backend,
                callback.clone(),
            ) {
                report_callback_error(editor, callback, err);
            }
        }

        "explorer-gpu-refine" => {
            let callback = extract_value(&payload, "callback");
            let Some(pool_id) = extract_f64(&payload, "pool-id").map(|v| v as u64) else {
                report_callback_error(editor, callback, "Missing pool-id".to_string());
                return;
            };
            let target_ids = extract_u64_list(&extract_value(&payload, "targets"));
            let candidates = match extract_value(&payload, "candidates") {
                Value::List(items) => items
                    .iter()
                    .map(|cell| extract_param_map(&cell.borrow()))
                    .collect::<Vec<_>>(),
                _ => Vec::new(),
            };
            let learnable = match extract_value(&payload, "learnable") {
                Value::List(items) => {
                    let names: Vec<String> = items
                        .iter()
                        .filter_map(|cell| match &*cell.borrow() {
                            Value::String(s) | Value::Keyword(s) if !s.is_empty() => {
                                Some(s.clone())
                            }
                            _ => None,
                        })
                        .collect();
                    if names.is_empty() { None } else { Some(names) }
                }
                _ => None,
            };
            let pitch_hz = extract_f64(&payload, "pitch-hz").unwrap_or(110.0) as f32;
            let gate_frames = extract_usize_from_payload(&payload, "gate-frames").unwrap_or(8192);
            let total_frames =
                extract_usize_from_payload(&payload, "total-frames").unwrap_or(16_384);
            let steps = extract_usize_from_payload(&payload, "steps").unwrap_or(40);
            let lr = extract_f64(&payload, "lr").unwrap_or(0.008) as f32;

            if let Err(err) = crate::explorer::start_gpu_refine(
                ctx.sessions,
                pool_id,
                &target_ids,
                candidates,
                learnable,
                pitch_hz,
                gate_frames,
                total_frames,
                steps,
                lr,
                callback.clone(),
            ) {
                report_callback_error(editor, callback, err);
            }
        }

        "explorer-cancel" => {
            ctx.sessions.explorer.cancel_all_tasks();
            crate::explorer::release_explorer_preview_note(ctx.sessions, ctx.shared);
            sequencer::audio::preview::stop();
            editor.mark_needs_redraw();
        }

        "explorer-preview-params" => {
            let Some(track) = extract_usize_from_payload(&payload, "track")
                .filter(|&t| t < app.tracks.len())
                .or_else(|| current_track_for_app(app, &ctx.shared.current_track))
            else {
                return;
            };
            let params = extract_param_map(&extract_value(&payload, "params"));
            let force_snapshot = extract_opt_bool(&payload, "force-snapshot", true);
            let trigger = extract_opt_bool(&payload, "trigger", false);
            let pitch_hz = extract_f64(&payload, "pitch-hz").unwrap_or(110.0) as f32;
            let decay_ms = extract_f64(&payload, "decay-ms").unwrap_or(320.0) as f32;

            if let Err(err) = crate::explorer::preview_explorer_params_on_track(
                app,
                ctx.sessions,
                ctx.shared,
                track,
                &params,
                force_snapshot,
            ) {
                editor.handle_host_event(HostEvent::Status(err));
                return;
            }
            let transport_playing = ctx.shared.state.transport.playing.load(Ordering::Relaxed);
            if trigger && !transport_playing {
                crate::explorer::trigger_explorer_preview_note(
                    ctx.sessions,
                    ctx.shared,
                    track,
                    pitch_hz,
                    decay_ms,
                );
            }
        }

        "explorer-audition-note" => {
            let Some(track) = extract_usize_from_payload(&payload, "track")
                .filter(|&t| t < app.tracks.len())
                .or_else(|| current_track_for_app(app, &ctx.shared.current_track))
            else {
                return;
            };
            let pitch_hz = extract_f64(&payload, "pitch-hz").unwrap_or(110.0) as f32;
            let decay_ms = extract_f64(&payload, "decay-ms").unwrap_or(320.0) as f32;
            crate::explorer::trigger_explorer_preview_note(
                ctx.sessions,
                ctx.shared,
                track,
                pitch_hz,
                decay_ms,
            );
        }

        "explorer-audition-sample" => {
            let Some(path_str) = extract_string_from_payload(&payload, "path")
                .filter(|s| !s.is_empty())
            else {
                return;
            };
            let resolved = sequencer::app_paths::resolve_sample_ref(Path::new(&path_str));
            if let Err(err) = crate::explorer::audition_explorer_sample_path(&resolved) {
                editor.handle_host_event(HostEvent::Status(err));
            }
        }

        "explorer-stop-audio" => {
            crate::explorer::release_explorer_preview_note(ctx.sessions, ctx.shared);
            sequencer::audio::preview::stop();
        }

        "explorer-apply" => {
            let Some(track) = extract_usize_from_payload(&payload, "track")
                .filter(|&t| t < app.tracks.len())
                .or_else(|| current_track_for_app(app, &ctx.shared.current_track))
            else {
                return;
            };
            let params = extract_param_map(&extract_value(&payload, "params"));
            match crate::explorer::apply_explorer_patch_to_track(
                app,
                ctx.sessions,
                ctx.shared,
                track,
                &params,
            ) {
                Ok(()) => {
                    editor.handle_host_event(HostEvent::Status(
                        "Applied explored patch to track".to_string(),
                    ));
                }
                Err(err) => editor.handle_host_event(HostEvent::Status(err)),
            }
        }

        "explorer-revert" => {
            crate::explorer::release_explorer_preview_note(ctx.sessions, ctx.shared);
            crate::explorer::restore_explorer_original_defaults(app, ctx.sessions, ctx.shared);
            editor.handle_host_event(HostEvent::Status(
                "Reverted track to pre-exploration patch".to_string(),
            ));
        }

        "explorer-save-sound" => {
            let Some(track) = extract_usize_from_payload(&payload, "track")
                .filter(|&t| t < app.tracks.len())
                .or_else(|| current_track_for_app(app, &ctx.shared.current_track))
            else {
                editor.handle_host_event(HostEvent::Status("No active explorer track".to_string()));
                return;
            };
            let params = extract_param_map(&extract_value(&payload, "params"));
            if !params.is_empty() {
                if let Err(err) = crate::explorer::apply_explorer_patch_to_track(
                    app,
                    ctx.sessions,
                    ctx.shared,
                    track,
                    &params,
                ) {
                    editor.handle_host_event(HostEvent::Status(err));
                    return;
                }
            }
            let sound_name = extract_string_from_payload(&payload, "name")
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "Explored Sound".to_string());
            match app.save_track_as_sound(track, &sound_name) {
                Ok(_) => {
                    ctx.shared.ui_epoch.fetch_add(1, Ordering::Relaxed);
                    ctx.shared.fx_epoch.fetch_add(1, Ordering::Relaxed);
                    editor.handle_host_event(HostEvent::Status(format!(
                        "Saved Sound '{sound_name}'"
                    )));
                }
                Err(err) => editor.handle_host_event(HostEvent::Status(format!(
                    "Could not save Sound: {err}"
                ))),
            }
        }

        "explorer-set-map-mode" | "explorer-toggle-param-role" | "explorer-clear-param-role" => {
            if apply_explorer_role_command(name, &payload, &mut ctx.sessions.explorer) {
                crate::explorer::sync_roles_to_view(editor, &ctx.sessions.explorer);
                ctx.shared.fx_epoch.fetch_add(1, Ordering::Relaxed);
            }
        }

        _ => {}
    }
}

/// Apply pure role-mapping state commands (`explorer-set-map-mode`,
/// `explorer-toggle-param-role`, `explorer-clear-param-role`) to an
/// [`ExplorerSessionState`]. Shared by the live host loop and headless UI
/// capture fixtures.
pub(crate) fn apply_explorer_role_command(
    name: &str,
    payload: &Value,
    state: &mut crate::explorer::ExplorerSessionState,
) -> bool {
    match name {
        "explorer-set-map-mode" => {
            let mode = extract_string_from_payload(payload, "mode").unwrap_or_default();
            if state.map_mode == mode {
                state.map_mode.clear();
            } else {
                state.map_mode = mode;
            }
            true
        }
        "explorer-toggle-param-role" => {
            let Some(param) =
                extract_string_from_payload(payload, "param").filter(|s| !s.is_empty())
            else {
                return true;
            };
            let role = extract_string_from_payload(payload, "role")
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| state.map_mode.clone());
            match role.as_str() {
                "lock" => {
                    if !state.roles.locked.remove(&param) {
                        state.roles.locked.insert(param);
                    }
                }
                "focus" => {
                    if !state.roles.focus.remove(&param) {
                        state.roles.focus.insert(param);
                    }
                }
                "pitch" => {
                    let was_manual = state.roles.pitch.remove(&param);
                    let prev_len = state.detected_pitch_params.len();
                    state.detected_pitch_params.retain(|p| p != &param);
                    let was_detected = state.detected_pitch_params.len() != prev_len;
                    if !was_manual && !was_detected {
                        state.roles.pitch.insert(param);
                    }
                }
                "decay" => {
                    let was_manual = state.roles.decay.remove(&param);
                    let prev_len = state.detected_decay_params.len();
                    state.detected_decay_params.retain(|p| p != &param);
                    let was_detected = state.detected_decay_params.len() != prev_len;
                    if !was_manual && !was_detected {
                        state.roles.decay.insert(param);
                    }
                }
                _ => {}
            }
            true
        }
        "explorer-clear-param-role" => {
            let role = extract_string_from_payload(payload, "role").unwrap_or_default();
            match role.as_str() {
                "lock" => state.roles.locked.clear(),
                "focus" => state.roles.focus.clear(),
                "pitch" => {
                    state.roles.pitch.clear();
                    state.detected_pitch_params.clear();
                }
                "decay" => {
                    state.roles.decay.clear();
                    state.detected_decay_params.clear();
                }
                "" | "all" => {
                    state.roles.locked.clear();
                    state.roles.focus.clear();
                    state.roles.pitch.clear();
                    state.roles.decay.clear();
                    state.detected_pitch_params.clear();
                    state.detected_decay_params.clear();
                }
                _ => {}
            }
            true
        }
        _ => false,
    }
}
