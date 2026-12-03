use crate::*;

/// Drum rack v2 polish commands (docs/drum-rack-v2-spec.md, "Polish"): the
/// per-member-row pad chrome (pad note + choke group), the pad grid's live
/// hits, and kits as browser objects. Everything here addresses a rack by its
/// stable `GroupId` and a pad by its note — never by track index, which moves
/// under track delete/reindex.
pub(super) const COMMANDS: &[&str] = &[
    "trigger-rack-pad",
    "save-rack-as-kit",
    "load-kit",
    "audition-sound-on-rack",
    "attach-rack-sequencer",
    "detach-rack-sequencer",
    "move-sequencer-into-rack",
    // Rack clips (docs/rack-clips-and-break-kits-spec.md §4.2-§4.4, §6.3).
    "convert-rack-to-clips",
    "launch-rack-clip",
    "save-rack-clip-as",
    "delete-rack-clip",
    "rename-rack-clips-in-order",
    // Kits on/off per bank (docs/rig-spec.md §6).
    "set-kit-parked",
];

/// How long a pad-grid hit sounds before its note-off. The pad grid is a
/// performance view, not a latch: a click is a hit, exactly as a key press is.
const PAD_HIT_DURATION: Duration = Duration::from_millis(180);

/// `convert-rack-to-clips {:group-id}`'s model edit (recorded), with the
/// status it reports.
fn convert_rack_to_clips(payload: &Value, app: &mut app::App) -> Result<String, String> {
    let group_id = extract_usize_from_payload(payload, "group-id")
        .map(|id| id as u64)
        .ok_or("convert-rack-to-clips needs a group id")?;
    let created = app.convert_rack_to_clips_recorded(group_id)?;
    Ok(format!(
        "{} now has {created} clip(s)",
        group_name(app, group_id).unwrap_or_else(|| "Rack".to_string())
    ))
}

/// `set-kit-parked {:group-id :value :bank}`'s model edit (recorded); no
/// `:bank` means the bank of the playing scene.
fn set_kit_parked(payload: &Value, app: &mut app::App) -> Result<(), String> {
    let group_id = extract_usize_from_payload(payload, "group-id")
        .map(|id| id as u64)
        .ok_or("set-kit-parked needs a group id")?;
    let parked = extract_bool_from_payload(payload, "value");
    let bank = super::scene_banks::scene_bank_id(payload);
    app.set_kit_parked_in_bank_recorded(group_id, parked, bank)
        .map(|_| ())
        .map_err(|error| format!("Could not switch the kit: {error}"))
}

/// In-flight background DSP precompilation for a `.kit` load triggered from the
/// UI (`load-kit`). While `job` runs off-thread on a bounded worker pool, the
/// event loop polls [`poll_pending_kit_load`] non-blockingly and updates the
/// loading toast so the window never freezes.
pub(crate) struct PendingKitLoad {
    kit: sequencer::project::ProjectKitPreset,
    fallback_name: String,
    display_name: String,
    target: PendingKitLoadTarget,
    job: sequencer::app::project_precompile::ProjectPrecompileJob,
}

enum PendingKitLoadTarget {
    AsRack,
    OntoRack(u64),
}

pub(crate) fn poll_pending_kit_load(
    app: &mut app::App,
    editor: &mut Editor,
    ctx: &mut LoopCtx<'_>,
) {
    if app.has_pending_project_load() {
        if ctx.sessions.pending_kit_load.take().is_some() {
            editor.dismiss_loading_toast();
        }
        return;
    }
    let Some(pending) = ctx.sessions.pending_kit_load.as_mut() else {
        return;
    };
    match pending.job.poll_nonblocking() {
        sequencer::app::project_precompile::PrecompilePoll::Pending => {
            let (msg, progress) =
                pending.job.toast_progress(&format!("Loading {}", pending.display_name));
            editor.show_loading_toast(msg, Some(progress));
        }
        sequencer::app::project_precompile::PrecompilePoll::Done
        | sequencer::app::project_precompile::PrecompilePoll::Failed(_) => {
            if let Some(pending) = ctx.sessions.pending_kit_load.take() {
                finish_kit_load(
                    pending.kit,
                    &pending.fallback_name,
                    pending.target,
                    app,
                    editor,
                    ctx,
                );
            }
        }
    }
}

fn finish_kit_load(
    kit: sequencer::project::ProjectKitPreset,
    fallback_name: &str,
    target: PendingKitLoadTarget,
    app: &mut app::App,
    editor: &mut Editor,
    ctx: &mut LoopCtx<'_>,
) {
    match target {
        PendingKitLoadTarget::OntoRack(group_id) => {
            match app.load_kit_preset_onto_rack(group_id, kit, fallback_name) {
                Ok(name) => {
                    // Share the rebuilt rack and publish the track
                    // topology BEFORE running its scripts: a rack-owned
                    // script reads its rack's group (its tab wears the
                    // rack's name) and must see the members it now has.
                    let ids = rack_instance_ids(app, group_id);
                    let failures = finish_imported_racks(app, editor, ctx, &[group_id], &ids, None);
                    let mut status = format!("Auditioned kit '{name}'");
                    if !failures.is_empty() {
                        status = format!("{status} ({})", failures.join("; "));
                    }
                    editor.show_toast(format!("Loaded kit '{name}'"), eseqlisp::ToastKind::Success);
                    editor.handle_host_event(HostEvent::Status(status));
                }
                Err(error) => {
                    editor.show_toast(
                        format!("Couldn't load kit: {error}"),
                        eseqlisp::ToastKind::Error,
                    );
                    editor.handle_host_event(HostEvent::Status(error));
                }
            }
        }
        PendingKitLoadTarget::AsRack => {
            let tracks_before = app.tracks.len();
            match app.load_kit_preset_as_rack_recorded(kit, fallback_name) {
                Ok((group_id, mut failures)) => {
                    let name = group_name(app, group_id).unwrap_or_else(|| "Kit".to_string());
                    let focus = (app.tracks.len() > tracks_before).then(|| app.tracks.len() - 1);
                    // The App recorded the kit's sequencers but cannot run
                    // Lisp; evaluating each recorded source under the new
                    // rack is the host half of the import (§7.3). A module
                    // that is not installed is reported and its entry stays
                    // recorded, so a later re-import brings it back.
                    //
                    // The new rack is shared with the UI runtime FIRST: a
                    // rack-owned script reads its rack's group on evaluation
                    // (its tab is named after the rack), and a group the
                    // runtime has not heard of yet fails that eval, which
                    // rolls the script's panel and tab back while the
                    // def-sequencer it already published stays behind.
                    let ids = rack_instance_ids(app, group_id);
                    failures.extend(finish_imported_racks(
                        app,
                        editor,
                        ctx,
                        &[group_id],
                        &ids,
                        focus,
                    ));
                    let status = if failures.is_empty() {
                        format!("Loaded kit '{name}'")
                    } else {
                        format!("Loaded kit '{name}' ({})", failures.join("; "))
                    };
                    editor.show_toast(format!("Loaded kit '{name}'"), eseqlisp::ToastKind::Success);
                    editor.handle_host_event(HostEvent::Status(status));
                }
                Err(error) => {
                    editor.show_toast(
                        format!("Couldn't load kit: {error}"),
                        eseqlisp::ToastKind::Error,
                    );
                    editor.handle_host_event(HostEvent::Status(error));
                }
            }
        }
    }
}

/// The model edit of kit command `name` (`set-kit-parked`,
/// `convert-rack-to-clips`), without the live handler's UI follow-up: the
/// capture harness's route. `None` for any other command.
pub(crate) fn apply_kit_command(
    name: &str,
    payload: &Value,
    app: &mut app::App,
) -> Option<Result<(), String>> {
    match name {
        "convert-rack-to-clips" => Some(convert_rack_to_clips(payload, app).map(|_| ())),
        "set-kit-parked" => Some(set_kit_parked(payload, app)),
        _ => None,
    }
}

pub(super) fn handle(
    name: &str,
    payload: Value,
    app: &mut app::App,
    editor: &mut Editor,
    ctx: &mut LoopCtx<'_>,
) {
    let ui_epoch = ctx.shared.ui_epoch.clone();
    let track_groups = ctx.shared.track_groups.clone();
    let keyboard_tx = ctx.shared.keyboard_tx.clone();
    match name {
        // Pad grid hit: the same live path a pad key takes — the pad's member
        // track at base pitch (transpose 0), so choke groups and the member's
        // own fx chain apply exactly as they do from the keyboard.
        // The pad by its note, or (`trigger-pad!`) by its member track's
        // stable id, resolved now: a gone rack or pad is then an error, as
        // with the kinds' setters (the grid's note hit stays silent).
        "trigger-rack-pad" => {
            let group_id = extract_usize_from_payload(&payload, "group-id").map(|id| id as u64);
            let group = group_id.and_then(|id| app.groups.iter().find(|group| group.id == id));
            // The pad's variant plays (and is captured) too:
            // `trigger-pad!` names it as `:variant`, a grid hit by its note.
            let variant = extract_usize_from_payload(&payload, "variant").unwrap_or(0) as u32;
            let target = match extract_usize_from_payload(&payload, "track-id") {
                Some(tid) => {
                    let pad = group.ok_or("the rack is gone").and_then(|group| {
                        live_track_index(app, sequencer::sequencer::TrackId(tid as u64))
                            .filter(|track| {
                                let member = group.members.iter().position(|m| m == track);
                                (group.rack.as_ref().zip(member))
                                    .and_then(|(rack, member)| {
                                        rack.pad_index_for_variant(member, variant)
                                    })
                                    .is_some()
                            })
                            .ok_or("the pad is gone")
                    });
                    match pad {
                        Ok(track) => Some((track, variant)),
                        Err(error) => {
                            editor.handle_host_event(HostEvent::Error(format!("{name}: {error}")));
                            return;
                        }
                    }
                }
                None => group.and_then(|group| {
                    extract_i32_from_payload(&payload, "pad-note")
                        .and_then(|pad_note| group.rack_pad_target(pad_note))
                }),
            };
            let Some((track, variant)) = target else {
                return;
            };
            release_matching_key_lock_auditions(
                &mut ctx.sessions.pending_key_lock_auditions,
                &keyboard_tx,
                track,
                0.0,
            );
            if keyboard_tx
                .send(sequencer::sequencer::LiveInputEvent::Note(KeyboardTrigger {
                    generation: 0,
                source: None,
                    track,
                    transpose: 0.0,
                    velocity: 1.0,
                    note_off: false,
                    variant,
                }))
                .is_ok()
            {
                if let Some(id) = app.track_registry.id_at(track) {
                    app.retrospective.trig(id, 0.0, Some(variant), Instant::now(), PAD_HIT_DURATION);
                }
                ctx.sessions
                    .pending_key_lock_auditions
                    .push(PendingKeyLockAudition {
                        track,
                        transpose: 0.0,
                        release_at: Instant::now() + PAD_HIT_DURATION,
                    });
            }
        }
        // Save the rack as a kit browser object: group config + one Sound per
        // pad, no patterns.
        "save-rack-as-kit" => {
            let group_id = extract_usize_from_payload(&payload, "group-id").map(|id| id as u64);
            let Some(group_id) = group_id else {
                editor.handle_host_event(HostEvent::Status(
                    "save-rack-as-kit needs a group id".to_string(),
                ));
                return;
            };
            let name = extract_string_from_payload(&payload, "name")
                .map(|name| name.trim().to_string())
                .filter(|name| !name.is_empty())
                .or_else(|| group_name(app, group_id))
                .unwrap_or_else(|| "Kit".to_string());
            let overwrite = extract_bool_from_payload(&payload, "overwrite");
            // `:color` puts the kit in that collection, and then a taken name
            // gets a number instead of an error (the mixer's one-click save).
            let color = extract_usize_from_payload(&payload, "color");
            let name = if color.is_some() && !overwrite {
                crate::collections::unused_name(&name, |candidate| {
                    sequencer::project::kit_preset_path(candidate).exists()
                })
            } else {
                name
            };
            // The scene checklist (§7.2). Absent/empty = today's kit: pads and
            // bus chain only, no clips.
            let scenes = crate::state_values::extract_usize_list_from_payload(&payload, "scenes");
            match app.save_rack_as_kit(group_id, &name, overwrite, &scenes) {
                Ok((path, warnings)) => {
                    if let Some(color) = color.and_then(|color| u8::try_from(color).ok()) {
                        crate::collections::set_color(
                            &format!("kit:{}", path.to_string_lossy()),
                            Some(color),
                        );
                    }
                    let rt = editor.runtime_mut();
                    record_kit_presets();
                    rt.run_reactive_cycle();
                    editor.refresh_runtime_side_effects();
                    sync_rack_pad_map(app, editor, &track_groups, &ui_epoch);
                    let mut status = format!("Saved kit '{name}' to {}", path.display());
                    if !warnings.is_empty() {
                        status = format!("{status} ({})", warnings.join("; "));
                    }
                    editor.handle_host_event(HostEvent::Status(status));
                }
                Err(error) => editor.handle_host_event(HostEvent::Status(error)),
            }
        }
        // Evaluate a Lisp form (`(load "path")`, `(import pkg)` or script
        // text) with every graph def-sequencer it publishes owned by the rack,
        // and record each new instance so it comes back on project open
        // (docs/rack-clips-and-break-kits-spec.md §5.1).
        "attach-rack-sequencer" => {
            let group_id = extract_usize_from_payload(&payload, "group-id").map(|id| id as u64);
            let source = extract_string_from_payload(&payload, "source")
                .map(|source| source.trim().to_string())
                .filter(|source| !source.is_empty());
            let (Some(group_id), Some(source)) = (group_id, source) else {
                editor.handle_host_event(HostEvent::Status(
                    "attach-rack-sequencer needs a group id and a source form".to_string(),
                ));
                return;
            };
            if !app.groups.iter().any(|group| group.id == group_id && group.rack.is_some()) {
                editor.handle_host_event(HostEvent::Status(
                    format!("Track group {group_id} is not a drum rack"),
                ));
                return;
            }
            let attached = match evaluate_rack_sequencer_source(editor, app, group_id, &source) {
                Ok(attached) => attached,
                Err(error) => {
                    editor.handle_host_event(HostEvent::Status(error));
                    return;
                }
            };
            if attached.is_empty() {
                editor.handle_host_event(HostEvent::Status(
                    "The source published no graph sequencer; nothing attached".to_string(),
                ));
                return;
            }
            let mut names = Vec::new();
            for (id, name) in attached {
                if let Err(error) = app.attach_rack_sequencer_recorded(group_id, id, &name, &source) {
                    editor.handle_host_event(HostEvent::Status(error));
                    return;
                }
                names.push(name);
            }
            sync_rack_pad_map(app, editor, &track_groups, &ui_epoch);
            editor.handle_host_event(HostEvent::Status(format!(
                "Attached {} to {}",
                names.join(", "),
                group_name(app, group_id).unwrap_or_else(|| "rack".to_string())
            )));
        }
        "detach-rack-sequencer" => {
            let group_id = extract_usize_from_payload(&payload, "group-id").map(|id| id as u64);
            let sequencer_id = extract_usize_from_payload(&payload, "sequencer-id").map(|id| id as u64);
            let (Some(group_id), Some(sequencer_id)) = (group_id, sequencer_id) else {
                editor.handle_host_event(HostEvent::Status(
                    "detach-rack-sequencer needs a group id and a sequencer id".to_string(),
                ));
                return;
            };
            // A kind instance is project data: giving it back is an owner
            // move, with nothing to re-run (instance-kinds spec §5).
            if app.instances.contains(sequencer_id) {
                let owner = sequencer::project::ProjectInstanceOwner::Project;
                match super::instances::move_instance_status(app, sequencer_id, owner, super::scene_banks::scene_bank_id(&payload)) {
                    Ok(status) => {
                        super::instances::sync_instances_to_editor(app, editor);
                        sync_rack_pad_map(app, editor, &track_groups, &ui_epoch);
                        if !status.is_empty() {
                            editor.handle_host_event(HostEvent::Status(status));
                        }
                    }
                    Err(error) => editor.handle_host_event(HostEvent::Status(error)),
                }
                return;
            }
            match app.detach_rack_sequencer_recorded(group_id, sequencer_id) {
                Ok((name, source)) => {
                    sync_rack_pad_map(app, editor, &track_groups, &ui_epoch);
                    let mut status = format!("Detached '{name}'; its routes are plain tracks again");
                    // Re-run the module now that no rack owns it, so the
                    // project-owned instance and its UI come straight back.
                    if !source.trim().is_empty() {
                        if let Err(error) = reevaluate_sequencer_source(editor, &source) {
                            status = format!("{status}; re-running the script failed: {error}");
                        }
                    }
                    editor.handle_host_event(HostEvent::Status(status));
                }
                Err(error) => editor.handle_host_event(HostEvent::Status(error)),
            }
        }
        "move-sequencer-into-rack" => {
            let group_id = extract_usize_from_payload(&payload, "group-id").map(|id| id as u64);
            let sequencer_id = extract_usize_from_payload(&payload, "sequencer-id").map(|id| id as u64);
            // The UI passes the script's source PATH (from the step-tab
            // registry); a declared, resolvable module is recorded as an
            // import, while a plain script keeps its load semantics.
            let source_path = extract_string_from_payload(&payload, "source-path")
                .map(|path| path.trim().to_string())
                .unwrap_or_default();
            let source = source_form_for_script_path(&source_path);
            let (Some(group_id), Some(sequencer_id)) = (group_id, sequencer_id) else {
                editor.handle_host_event(HostEvent::Status(
                    "move-sequencer-into-rack needs a group id and a sequencer id".to_string(),
                ));
                return;
            };
            if app.instances.contains(sequencer_id) {
                let owner = sequencer::project::ProjectInstanceOwner::Rack(group_id);
                match super::instances::move_instance_status(app, sequencer_id, owner, super::scene_banks::scene_bank_id(&payload)) {
                    Ok(status) => {
                        super::instances::sync_instances_to_editor(app, editor);
                        sync_rack_pad_map(app, editor, &track_groups, &ui_epoch);
                        if !status.is_empty() {
                            editor.handle_host_event(HostEvent::Status(status));
                        }
                    }
                    Err(error) => editor.handle_host_event(HostEvent::Status(error)),
                }
                return;
            }
            match app.move_sequencer_into_rack_recorded(group_id, sequencer_id, &source) {
                Ok(_) => {
                    sync_rack_pad_map(app, editor, &track_groups, &ui_epoch);
                    let rack = group_name(app, group_id).unwrap_or_else(|| "rack".to_string());
                    let mut status = format!("{rack} now owns the sequencer; routes are its members");
                    // LEGACY plain scripts only (kind instances returned
                    // above). Re-run the script now that the rack owns it, so
                    // its tab and route dropdown switch over right away. The scope
                    // pins the owner explicitly: a module source would find
                    // it in the published owner map, but a `(load …)` scratch
                    // script has no module and would otherwise republish a
                    // second, project-owned instance under the same name,
                    // making every graph read by name ambiguous and the
                    // tab's node rows disappear.
                    if !source.is_empty() {
                        let rerun = sequencer::lisp_host::with_graph_owner_rack(Some(group_id), || {
                            reevaluate_sequencer_source(editor, &source)
                        });
                        if let Err(error) = rerun {
                            status = format!("{status}; re-running the script failed: {error}");
                        }
                    }
                    editor.handle_host_event(HostEvent::Status(status));
                }
                Err(error) => editor.handle_host_event(HostEvent::Status(error)),
            }
        }
        // Legacy rack -> clips, once (§4.3). One undoable patch, no audible
        // change: every scene keeps playing exactly what it played.
        "convert-rack-to-clips" => match convert_rack_to_clips(&payload, app) {
            Ok(status) => {
                sync_rack_pad_map(app, editor, &track_groups, &ui_epoch);
                editor.handle_host_event(HostEvent::Status(status));
            }
            Err(error) => editor.handle_host_event(HostEvent::Status(error)),
        },
        // Clip launch (§4.4): set the pointer in the current scene, then
        // relaunch the current scene through the ordinary scene-launch path,
        // so it rides quantized launch with no new boundary code.
        "launch-rack-clip" => {
            let group_id = extract_usize_from_payload(&payload, "group-id").map(|id| id as u64);
            let clip_id = extract_usize_from_payload(&payload, "clip-id").map(|id| id as u64);
            let Some(group_id) = group_id else {
                editor.handle_host_event(HostEvent::Status(
                    "launch-rack-clip needs a group id".to_string(),
                ));
                return;
            };
            // clip-id < 0 (absent) means "silence this rack in this scene".
            let clip = clip_id.filter(|id| *id > 0);
            if let Err(error) = app.set_current_rack_clip_recorded(group_id, clip) {
                editor.handle_host_event(HostEvent::Status(error));
                return;
            }
            let quantize = extract_string_from_payload(&payload, "quantize")
                .unwrap_or_else(|| "off".to_string());
            let scene = ctx.shared.state.current_scene_index();
            let relaunch = Value::Map(
                [
                    ("idx".to_string(), Value::Number(scene as f64)),
                    ("quantize".to_string(), Value::String(quantize)),
                ]
                .into_iter()
                .map(|(key, value)| (key, std::rc::Rc::new(std::cell::RefCell::new(value))))
                .collect(),
            );
            super::scenes::handle("switch-pattern", relaunch, app, editor, ctx);
        }
        // Switch a kit off (`:value` true) or on in every scene of the
        // viewed bank (`:bank-id`, else the playing scene's), one undo step.
        "set-kit-parked" => match set_kit_parked(&payload, app) {
            Ok(()) => {
                let rt = editor.runtime_mut();
                rt.run_reactive_cycle();
                editor.refresh_runtime_side_effects();
            }
            Err(error) => editor.handle_host_event(HostEvent::Status(error)),
        },
        "save-rack-clip-as" => {
            let group_id = extract_usize_from_payload(&payload, "group-id").map(|id| id as u64);
            let name = extract_string_from_payload(&payload, "name").unwrap_or_default();
            let Some(group_id) = group_id else {
                editor.handle_host_event(HostEvent::Status(
                    "save-rack-clip-as needs a group id".to_string(),
                ));
                return;
            };
            match app.save_rack_clip_as_recorded(group_id, &name) {
                Ok(_) => {
                    sync_rack_pad_map(app, editor, &track_groups, &ui_epoch);
                    editor.handle_host_event(HostEvent::Status("Saved rack clip".to_string()));
                }
                Err(error) => editor.handle_host_event(HostEvent::Status(error)),
            }
        }
        "delete-rack-clip" => {
            let group_id = extract_usize_from_payload(&payload, "group-id").map(|id| id as u64);
            let clip_id = extract_usize_from_payload(&payload, "clip-id").map(|id| id as u64);
            let (Some(group_id), Some(clip_id)) = (group_id, clip_id) else {
                editor.handle_host_event(HostEvent::Status(
                    "delete-rack-clip needs a group id and a clip id".to_string(),
                ));
                return;
            };
            match app.delete_rack_clip_recorded(group_id, clip_id) {
                Ok(()) => sync_rack_pad_map(app, editor, &track_groups, &ui_epoch),
                Err(error) => editor.handle_host_event(HostEvent::Status(error)),
            }
        }
        // Bulk rename (Finder-style): "<prefix> 1..N" in bank order; a blank
        // prefix clears every name back to the clip's position.
        "rename-rack-clips-in-order" => {
            let group_id = extract_usize_from_payload(&payload, "group-id").map(|id| id as u64);
            let prefix = extract_string_from_payload(&payload, "prefix").unwrap_or_default();
            let Some(group_id) = group_id else {
                editor.handle_host_event(HostEvent::Status(
                    "rename-rack-clips-in-order needs a group id".to_string(),
                ));
                return;
            };
            match app.rename_rack_clips_in_order_recorded(group_id, &prefix) {
                Ok(()) => editor.handle_host_event(HostEvent::Status("Renamed rack clips".to_string())),
                Err(error) => editor.handle_host_event(HostEvent::Status(error)),
            }
        }
        // With a selected rack, activating a kit swaps that rack's complete
        // pad/sound assignment in one undo entry. With no addressed rack the
        // browser's create behavior remains: append a new rack.
        "load-kit" => {
            if ctx.sessions.pending_kit_load.is_some() {
                editor.show_toast("A kit is already loading", eseqlisp::ToastKind::Error);
                return;
            }
            let Some(path) = extract_path_from_payload(&payload) else {
                editor.handle_host_event(HostEvent::Status(
                    "Kit drop is missing a path".to_string(),
                ));
                return;
            };
            let selected_rack = extract_usize_from_payload(&payload, "group-id")
                .map(|id| id as u64);
            let target = match selected_rack {
                Some(group_id) => PendingKitLoadTarget::OntoRack(group_id),
                None => PendingKitLoadTarget::AsRack,
            };
            let kit_path = Path::new(&path);
            let kit = match sequencer::project::load_kit_preset(kit_path) {
                Ok(kit) => kit,
                Err(error) => {
                    let message = error.to_string();
                    editor.show_toast(
                        format!("Couldn't load kit: {message}"),
                        eseqlisp::ToastKind::Error,
                    );
                    editor.handle_host_event(HostEvent::Status(message));
                    return;
                }
            };
            let fallback_name = kit_path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .unwrap_or("Kit")
                .to_string();
            let display_name = if kit.metadata.name.trim().is_empty() {
                fallback_name.clone()
            } else {
                kit.metadata.name.trim().to_string()
            };
            let tasks = sequencer::app::project_precompile::collect_kit_precompile_tasks(&kit);
            if tasks.is_empty() {
                finish_kit_load(kit, &fallback_name, target, app, editor, ctx);
                return;
            }
            let job = sequencer::app::project_precompile::ProjectPrecompileJob::start(
                tasks,
                app.editor.dylib_cache.clone(),
                app.graph.sample_rate,
            );
            let (msg, progress) = job.toast_progress(&format!("Loading {display_name}"));
            editor.show_loading_toast(msg, Some(progress));
            ctx.sessions.pending_kit_load = Some(PendingKitLoad {
                kit,
                fallback_name,
                display_name,
                target,
                job,
            });
        }
        "audition-sound-on-rack" => {
            let group_id = extract_usize_from_payload(&payload, "group-id").map(|id| id as u64);
            let path = extract_path_from_payload(&payload);
            let (Some(group_id), Some(path)) = (group_id, path) else {
                editor.handle_host_event(HostEvent::Status(
                    "Sound audition needs a drum rack and path".to_string(),
                ));
                return;
            };
            match app.replace_rack_with_sound(group_id, Path::new(&path)) {
                Ok(track) => {
                    super::initialize_loaded_rack_view(app, editor, track);
                    // The selected entity is now an ordinary track, not the
                    // removed rack's bus. Move the shared Lisp selection onto
                    // that track before rebuilding browser/sidebar state.
                    if let Err(error) = editor.runtime_mut().eval_str(
                        "(set! eseq.seq-core-state/selected-bus -1)",
                    ) {
                        editor.handle_host_event(HostEvent::Status(format!(
                            "Sound loaded, but rack selection could not be cleared: {error:?}"
                        )));
                    }
                    sync_after_rack_structure_change(app, editor, ctx, Some(track));
                    editor.handle_host_event(HostEvent::Status(
                        "Auditioned Sound on drum rack".to_string(),
                    ));
                }
                Err(error) => editor.handle_host_event(HostEvent::Status(error)),
            }
        }
        _ => {}
    }
}

/// Preserve the source's actual loading contract. Only named modules that
/// resolve to this file can be imported; living under a load root alone does
/// not make a plain script a module. Factory loads use portable `@/` paths.
pub(crate) fn source_form_for_script_path(path: &str) -> String {
    if path.is_empty() {
        return String::new();
    }
    match module_name_for_script_path(path) {
        Some(module) => format!("(import {module})"),
        None => {
            let factory = sequencer::app_paths::app_paths().factory_root();
            let load_path = Path::new(path).strip_prefix(&factory)
                .map(|relative| format!("@/{}", relative.display()))
                .unwrap_or_else(|_| path.to_string());
            format!("(load {load_path:?})")
        }
    }
}

/// Evaluate a recorded sequencer source in a fresh pass. Imports are
/// load-once per pass, so this re-runs the module even though the scratch
/// imported it earlier; the current owner map decides who owns the result.
pub(crate) fn reevaluate_sequencer_source(editor: &mut Editor, source: &str) -> Result<(), String> {
    let overlays = editor.snapshot_file_backed_sources();
    let report = editor.runtime_mut().eval_source_transactional(None, source, overlays);
    if report.success {
        editor.refresh_runtime_side_effects();
        Ok(())
    } else {
        Err(report.failure_message())
    }
}

/// The declared module name, provided the production resolver selects this
/// file. This also respects scoped package prefixes and module shadowing.
pub(crate) fn module_name_for_script_path(path: &str) -> Option<String> {
    let script = std::fs::canonicalize(path).ok()?;
    let source = std::fs::read_to_string(&script).ok()?;
    let (module, _) = eseqlisp::modules::inspect_exports(&source).ok()?;
    let module = module?;
    let mut sources = eseqlisp::hot_reload::SourceManager::new();
    sources.set_scoped_module_load_roots(sequencer::app_paths::app_paths().module_load_roots().0);
    let resolved = sources.load_module_source(
        &module, &eseqlisp::modules::module_relative_file_candidates(&module),
    )?.ok()?;
    (resolved.path == script).then_some(module)
}

/// Evaluate `source` on the UI runtime with every graph def-sequencer it
/// publishes owned by `group_id`. Returns the (id, name) of each graph
/// sequencer the evaluation newly published under that owner.
pub(crate) fn evaluate_rack_sequencer_source(
    editor: &mut Editor,
    app: &app::App,
    group_id: u64,
    source: &str,
) -> Result<Vec<(u64, String)>, String> {
    let before: std::collections::HashSet<u64> = app
        .state
        .published_sequencers()
        .iter()
        .map(|published| published.id)
        .collect();
    let overlays = editor.snapshot_file_backed_sources();
    let report = sequencer::lisp_host::with_graph_owner_rack(Some(group_id), || {
        editor.runtime_mut().eval_source_transactional(None, source, overlays)
    });
    let failure = (!report.success).then(|| report.failure_message());
    // Project reopen can restore only rack sources (with empty scratch).
    // Materialize their buffers and tab operations here, independent of any
    // later scratch report or reactive tick, and retain reload diagnostics.
    editor.process_lisp_reload_report(report);
    if let Some(failure) = failure {
        return Err(format!("Rack sequencer source failed: {failure}"));
    }
    Ok(app
        .state
        .published_sequencers()
        .into_iter()
        .filter(|published| !before.contains(&published.id))
        .filter(|published| {
            published
                .graph
                .as_ref()
                .is_some_and(|manifest| manifest.owner_rack == Some(group_id))
        })
        .map(|published| (published.id, published.name))
        .collect())
}

/// Evaluate every source a rack has recorded, under that rack, and report the
/// ones that failed by name. This is the host half of a break-kit import
/// (§7.3) and of a break-kit audition: the App records the entries, only the
/// host can run Lisp. The recorded entry survives a failure on purpose, so a
/// project that later installs the missing package gets the instance back.
fn evaluate_rack_sequencers(
    editor: &mut Editor,
    app: &app::App,
    group_id: u64,
) -> Vec<String> {
    let recorded = app.rack_sequencers(group_id);
    let mut failures = Vec::new();
    for sequencer in recorded {
        if sequencer.source.trim().is_empty() {
            continue;
        }
        if let Err(error) =
            evaluate_rack_sequencer_source(editor, app, group_id, &sequencer.source)
        {
            failures.push(format!("{}: {error}", sequencer.sequencer_name));
        }
    }
    failures
}

/// The host half of loading a kit's instances (instance-kinds spec §9):
/// every kind the rack's instances use whose package is installed gets its
/// defining module attached to the project (idempotent: already attached is
/// fine), so the kind registers now and on every reopen. A kind no installed
/// package declares, and that is not registered, is reported: its instance
/// stays a placeholder and publishes once the package is installed and
/// attached. The instances are then published and mirrored into the UI
/// (records, view buffers, tabs) right away.
fn attach_instance_packages(
    editor: &mut Editor,
    app: &mut app::App,
    instances: &[sequencer::project::ProjectInstance],
) -> Vec<String> {
    let mut notes = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for instance in instances {
        if !seen.insert(instance.kind.clone()) {
            continue;
        }
        match sequencer::lisp_host::declared_module_for_kind(&instance.kind) {
            Some(module) => {
                if let Err(error) = super::packages::attach_module(
                    editor,
                    app,
                    &module,
                    super::packages::AttachmentDestination::Scratch,
                ) {
                    notes.push(format!("{}: {error}", instance.label));
                }
            }
            None if sequencer::lisp_host::registered_kind(&instance.kind).is_none() => {
                notes.push(format!(
                    "'{}' waits for package {} (not installed)",
                    instance.label,
                    sequencer::lisp_host::kind_package_of(&instance.kind)
                ));
            }
            None => {}
        }
    }
    if !instances.is_empty() {
        super::instances::sync_instances_to_editor(app, editor);
    }
    notes
}

/// Settle the UI runtime after rack scripts were evaluated as a follow-up to a
/// topology sync: the panels and tabs those scripts registered need a
/// reactive cycle and a side-effect flush to appear.
fn refresh_after_rack_scripts(editor: &mut Editor) {
    editor.runtime_mut().run_reactive_cycle();
    editor.refresh_runtime_side_effects();
}

/// The host half of loading kits (a `.kit` file, or a controlled import,
/// docs/rig-spec.md §8): republish the topology first (a rack-owned script
/// reads its rack's group), then attach the packages `instances` need (a
/// kind no installed package declares is reported: its instance waits as a
/// placeholder), evaluate each kit's recorded scripts and settle the UI.
/// Returns what failed.
pub(crate) fn finish_imported_racks(
    app: &mut app::App,
    editor: &mut Editor,
    ctx: &mut LoopCtx<'_>,
    groups: &[u64],
    instances: &[u64],
    focus: Option<usize>,
) -> Vec<String> {
    sync_after_rack_structure_change(app, editor, ctx, focus);
    let records: Vec<sequencer::project::ProjectInstance> = app
        .instances
        .list
        .iter()
        .filter(|instance| instances.contains(&instance.id))
        .cloned()
        .collect();
    let mut failures = attach_instance_packages(editor, app, &records);
    for group_id in groups {
        if app.groups.iter().any(|group| group.id == *group_id && group.is_rack()) {
            failures.extend(evaluate_rack_sequencers(editor, app, *group_id));
        }
    }
    refresh_after_rack_scripts(editor);
    // The attaches above edited the import record; re-list the Packages
    // surfaces the way an explicit attach does.
    super::packages::refresh_package_listings(editor, ctx);
    failures
}

fn rack_instance_ids(app: &app::App, group_id: u64) -> Vec<u64> {
    app.rack_instances(group_id).iter().map(|instance| instance.id).collect()
}

pub(super) fn group_name(app: &app::App, group_id: u64) -> Option<String> {
    app.groups
        .iter()
        .find(|group| group.id == group_id)
        .map(|group| group.name.clone())
}

/// Republishes what a pad-map edit can change: the group value the grid reads
/// its pad badges and choke selectors from, and the groups snapshot the live
/// keyboard's pad routing reads.
pub(super) fn sync_rack_pad_map(
    app: &mut app::App,
    editor: &mut Editor,
    track_groups: &Arc<Mutex<Vec<sequencer::project::ProjectTrackGroup>>>,
    ui_epoch: &Arc<AtomicUsize>,
) {
    *track_groups.lock().unwrap() = app.groups.clone();
    editor.runtime_mut().run_reactive_cycle();
    editor.refresh_runtime_side_effects();
    ui_epoch.fetch_add(1, Ordering::Relaxed);
}

/// Republishes everything a rack-shaped topology edit can touch: groups,
/// buses, track vectors, meters and the current sidebar. Kit creation only
/// grows topology, while rack audition can both add and delete member tracks,
/// so rebuilding from `App` is the single safe synchronization path.
/// `focus` is an explicit resulting track (a rack-to-Sound swap); otherwise
/// the existing current track is retained and clamped after reindexing.
pub(super) fn sync_after_rack_structure_change(
    app: &mut app::App,
    editor: &mut Editor,
    ctx: &mut LoopCtx<'_>,
    focus: Option<usize>,
) {
    let state = ctx.shared.state.clone();
    let prev = ctx.shared.current_track.load(Ordering::Relaxed);
    let current = focus.unwrap_or(prev)
        .min(app.tracks.len().saturating_sub(1));
    if focus.is_some() || current != prev {
        ctx.shared.select_single_track(current, app.tracks.len());
    } else {
        ctx.shared.prune_selected_tracks(app.tracks.len());
    }
    app.ui.cursor_track = current;
    *ctx.shared.track_pan_ids.lock().unwrap() = app.graph.track_node_ids.iter()
        .map(|ids| ids.pan_id).collect();
    *ctx.shared.record_armed.lock().unwrap() = app.graph.record_armed.clone();
    *ctx.shared.bus_state.lock().unwrap() = app.buses.clone();
    *ctx.shared.bus_node_ids.lock().unwrap() = app.graph.bus_node_ids.clone();
    *ctx.shared.track_groups.lock().unwrap() = app.groups.clone();
    natives::prune_stale_group_references(
        &ctx.shared.armed_rack,
        &ctx.shared.active_delete_target,
        &ctx.shared.active_delete_target_version,
        &app.groups,
    );
    push_solo_mutes(ctx.shared.lg_raw, app, &state);
    ctx.meters.cached_track_peak_levels =
        read_track_peak_levels(app.graph.lg, &app.graph.track_node_ids);
    ctx.meters.cached_bus_peak_levels =
        read_bus_peak_levels(app.graph.lg, app);
    (ctx.meters.cached_modulator_phases, ctx.meters.cached_modulator_levels) =
        read_modulator_display_values(app.graph.lg, app);
    ctx.meters.last_meter_poll_at = Instant::now();

    let rt = editor.runtime_mut();
    sync_track_topology_state(
        rt,
        app,
        &state,
        ctx.track_names,
        current,
        &ctx.shared.accumulator_names,
    );
    rt.clear_subtree_effects_for_named_target("*sequencer*");
    rt.run_reactive_cycle();
    editor.refresh_runtime_side_effects();
    refresh_visible_track_topology_layouts(editor);
    ctx.frame.prev_track_playheads = track_playheads_snapshot(&state, app);
    ctx.frame.prev_track_button_states = track_button_state_snapshot(&state);
    ctx.shared.ui_epoch.fetch_add(1, Ordering::Relaxed);
}

#[cfg(test)]
mod tests {
    use super::{module_name_for_script_path, source_form_for_script_path};

    #[test]
    fn package_scripts_record_their_import_and_plain_files_record_a_load() {
        let factory = sequencer::app_paths::app_paths().factory_root();
        let module = factory.join("packages/alez.tracker/src/ui.lisp");
        let module = module.to_str().unwrap();
        assert_eq!(source_form_for_script_path(module), "(import alez.tracker.ui)");
        assert_eq!(
            module_name_for_script_path(module).as_deref(), Some("alez.tracker.ui")
        );
        let script = factory.join("scripts/sequencers/graph-neural-variable-reset-demo.lisp");
        assert_eq!(module_name_for_script_path(script.to_str().unwrap()), None);
        assert_eq!(
            source_form_for_script_path(script.to_str().unwrap()),
            "(load \"@/scripts/sequencers/graph-neural-variable-reset-demo.lisp\")"
        );
        assert_eq!(
            source_form_for_script_path("/elsewhere/scripts/x.lisp"),
            "(load \"/elsewhere/scripts/x.lisp\")"
        );
        assert_eq!(module_name_for_script_path("/elsewhere/scripts/x.lisp"), None);
        assert_eq!(source_form_for_script_path(""), "");
    }
}
