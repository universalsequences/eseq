use crate::*;

/// Instance lifecycle commands (docs/instance-kinds-spec.md §5, §8.3). The
/// Packages tab and the rack panel call these; each is one recorded,
/// undoable project edit.
///
/// - `instance-create` `{:kind "alez/neural:neural" [:group-id gid] [:label s]}`
///   (a `:group-id` makes the rack the owner)
/// - `instance-delete` `{:id n}` (also deletes the tracks and buses the
///   instance owns, in the same undo step)
/// - `instance-own` `{:id n [:track index] [:bus bus-id]}`: the instance
///   owns an existing track / bus (spores-spec §5.5)
/// - `instance-add-owned-track` `{:id n [:type "sampler"|"empty"|"audio"] [:count c]}`
///   and `instance-add-owned-bus` `{:id n [:name s]}`: create tracks / a bus
///   the instance owns, one undo step each
/// - `instance-duplicate` `{:id n}`
/// - `instance-rename` `{:id n :label s}` (also what `(set! self.label v)`
///   queues)
/// - `instance-move` `{:id n [:group-id gid] [:bank-id b]}`: "Move to rack" with a
///   `:group-id`, "Give back to project" without one
/// - `instance-open` `{:id n}`: show the instance's view tab (reopening it
///   if its × closed it); not an edit
///
/// Project-owned sequencers on/off per bank (docs/rig-spec.md §10):
///
/// - `set-instance-parked` `{:id n :value parked [:bank-id b]}`: switch a
///   project-owned instance off (`:value` true) or on in every scene of the
///   bank (the playing scene's without one), one undo step
/// - `instance-activate` `{:id n :from-scene s [:bank-id b]}`: switch it on
///   in the bank with the settings (document, graph overrides) it has in
///   scene `s` (0-based), one undo step; `:from-bank-id` in place of
///   `:from-scene` takes the first scene of that bank that plays it
/// - `instance-purge-unused` `{[:confirmed true]}`: delete every
///   project-owned instance every scene switches off, after a confirm that
///   names them, one undo step
///
/// Create and duplicate also open the new instance's tab. A create (and a
/// move giving an instance back to the project) takes the viewed bank's
/// `:bank-id`: a project-owned instance plays only there (the playing
/// scene's bank without one).
pub(super) const COMMANDS: &[&str] = &[
    "instance-create",
    "instance-delete",
    "instance-duplicate",
    "instance-rename",
    "instance-move",
    "instance-open",
    "set-instance-parked",
    "instance-activate",
    "instance-purge-unused",
    "instance-own",
    "instance-add-owned-track",
    "instance-add-owned-bus",
];

pub(super) fn handle(
    name: &str,
    payload: Value,
    app: &mut app::App,
    editor: &mut Editor,
    ctx: &mut LoopCtx<'_>,
) {
    let tracks_before = (app.tracks.len(), app.buses.len());
    apply_on_editor(name, payload, app, editor);
    // Owned tracks / buses came or went: republish track and bus topology.
    if (app.tracks.len(), app.buses.len()) != tracks_before {
        super::drum_rack_v2::sync_after_rack_structure_change(app, editor, ctx, None);
    }
}

/// [`handle`] without the event loop: apply one instance command, mirror
/// the list into the UI VM (records, view buffers, tabs), run a fresh
/// instance's `:on-create`, and open a new instance's tab. Headless capture
/// runs fixture-queued instance commands through here too.
pub(crate) fn apply_on_editor(name: &str, payload: Value, app: &mut app::App, editor: &mut Editor) {
    if name == "instance-open" {
        let result = payload_id(&payload, name).and_then(|id| {
            sync_instances_to_editor(app, editor);
            open_instance_view(editor, id)
        });
        if let Err(error) = result {
            editor.handle_host_event(HostEvent::Status(error));
        }
        return;
    }
    if name == "instance-purge-unused" && !extract_bool_from_payload(&payload, "confirmed") {
        ask_to_purge_unused(app, editor);
        return;
    }
    // A `:singleton` kind the project already holds opens that instance
    // instead of creating a second (spores-spec §8.1).
    if name == "instance-create" {
        let existing = extract_string_from_payload(&payload, "kind").and_then(|kind| {
            sequencer::lisp_host::singleton_instance(editor.runtime(), &app.instances, kind.trim())
        });
        if let Some(id) = existing {
            sync_instances_to_editor(app, editor);
            if let Err(error) = open_instance_view(editor, id) {
                editor.handle_host_event(HostEvent::Status(error));
            }
            return;
        }
    }
    let before = instance_ids(app);
    match apply_instance_command(name, &payload, app) {
        Ok(status) => {
            after_instance_command(name, &before, app, editor);
            if !status.is_empty() {
                editor.handle_host_event(HostEvent::Status(status));
            }
        }
        Err(error) => editor.handle_host_event(HostEvent::Status(error)),
    }
}

/// The ids of every project instance, to tell which ones a command created.
pub(crate) fn instance_ids(app: &app::App) -> std::collections::HashSet<u64> {
    app.instances.list.iter().map(|instance| instance.id).collect()
}

/// What follows an applied instance command `name` (`before` = the ids
/// before it): mirror the list into the UI VM, run each fresh instance's
/// `:on-create` (a duplicate already carries its source's document), and
/// open the new instances' tabs.
pub(crate) fn after_instance_command(
    name: &str,
    before: &std::collections::HashSet<u64>,
    app: &mut app::App,
    editor: &mut Editor,
) {
    sync_instances_to_editor(app, editor);
    if !matches!(name, "instance-create" | "instance-duplicate") {
        return;
    }
    let created: Vec<u64> = app
        .instances
        .list
        .iter()
        .map(|instance| instance.id)
        .filter(|id| !before.contains(id))
        .collect();
    for id in created {
        if name == "instance-create" {
            run_on_create(editor, id);
        }
        // A kind without a :view has no tab; nothing to show.
        let _ = open_instance_view(editor, id);
    }
}

fn payload_id(payload: &Value, command: &str) -> Result<u64, String> {
    extract_usize_from_payload(payload, "id")
        .map(|id| id as u64)
        .ok_or_else(|| format!("{command} needs an instance :id"))
}

/// Apply one instance command to the project and return its status line
/// (empty for a quiet no-op, such as a rename to the current label).
/// Split from [`handle`] so tests drive it without an event loop.
pub(crate) fn apply_instance_command(
    name: &str,
    payload: &Value,
    app: &mut app::App,
) -> Result<String, String> {
    match name {
        "instance-create" => {
            let kind = extract_string_from_payload(payload, "kind")
                .map(|kind| kind.trim().to_string())
                .filter(|kind| !kind.is_empty())
                .ok_or("instance-create needs a :kind")?;
            let owner = match extract_usize_from_payload(payload, "group-id") {
                Some(group_id) => sequencer::project::ProjectInstanceOwner::Rack(group_id as u64),
                None => sequencer::project::ProjectInstanceOwner::Project,
            };
            let label = extract_string_from_payload(payload, "label");
            let bank = super::scene_banks::scene_bank_id(payload);
            let id = app.create_instance_in_bank_recorded(&kind, owner, label, bank)?;
            Ok(format!("Created {}", instance_label(app, id)))
        }
        "instance-delete" => {
            let id = payload_id(payload, name)?;
            let removed = app.delete_instance_with_owned_recorded(id)?;
            Ok(format!("Deleted {}", removed.label))
        }
        "instance-own" => {
            let id = payload_id(payload, name)?;
            if let Some(track) = extract_usize_from_payload(payload, "track") {
                let track_id = app
                    .track_registry
                    .id_at(track)
                    .ok_or_else(|| format!("Track {} does not exist", track + 1))?;
                app.instance_own_recorded(id, app::OwnedResource::Track(track_id))?;
            }
            if let Some(bus) = extract_usize_from_payload(payload, "bus") {
                app.instance_own_recorded(
                    id,
                    app::OwnedResource::Bus(sequencer::sequencer::BusId(bus as u64)),
                )?;
            }
            Ok(String::new())
        }
        "instance-add-owned-track" => {
            let id = payload_id(payload, name)?;
            let kind = match extract_string_from_payload(payload, "type").as_deref() {
                Some("empty") => app::OwnedTrackKind::Empty,
                Some("audio") => app::OwnedTrackKind::Audio,
                _ => app::OwnedTrackKind::Sampler,
            };
            let count = extract_usize_from_payload(payload, "count").unwrap_or(1).max(1);
            for _ in 0..count {
                app.add_owned_track_of(id, kind)?;
            }
            Ok(format!("Added {count} track(s) for {}", instance_label(app, id)))
        }
        "instance-add-owned-bus" => {
            let id = payload_id(payload, name)?;
            let bus_name = extract_string_from_payload(payload, "name")
                .filter(|name| !name.trim().is_empty())
                .unwrap_or_else(|| instance_label(app, id));
            app.add_owned_bus_recorded(id, bus_name)?;
            Ok(format!("Added a bus for {}", instance_label(app, id)))
        }
        "instance-duplicate" => {
            let id = payload_id(payload, name)?;
            let new_id = app.duplicate_instance_recorded(id)?;
            Ok(format!("Duplicated as {}", instance_label(app, new_id)))
        }
        "instance-rename" => {
            let id = payload_id(payload, name)?;
            let label = extract_string_from_payload(payload, "label")
                .ok_or("instance-rename needs a :label string")?;
            let unchanged = app
                .instances
                .get(id)
                .is_some_and(|instance| instance.label == label.trim());
            app.rename_instance_recorded(id, &label)?;
            if unchanged {
                return Ok(String::new());
            }
            Ok(format!("Renamed to {}", label.trim()))
        }
        "instance-move" => {
            let id = payload_id(payload, name)?;
            let owner = match extract_usize_from_payload(payload, "group-id") {
                Some(group_id) => sequencer::project::ProjectInstanceOwner::Rack(group_id as u64),
                None => sequencer::project::ProjectInstanceOwner::Project,
            };
            let bank = super::scene_banks::scene_bank_id(payload);
            move_instance_status(app, id, owner, bank)
        }
        "set-instance-parked" => {
            let id = payload_id(payload, name)?;
            let parked = extract_bool_from_payload(payload, "value");
            let bank = super::scene_banks::scene_bank_id(payload);
            let changed = app.set_instance_parked_in_bank_recorded(id, parked, bank)?;
            if !changed {
                return Ok(String::new());
            }
            Ok(format!(
                "{} {} in bank {}",
                instance_label(app, id),
                if parked { "off" } else { "on" },
                bank_label(app, bank)
            ))
        }
        "instance-activate" => {
            let id = payload_id(payload, name)?;
            // `:from-bank-id`: the first scene of that bank that plays it.
            let from = match extract_usize_from_payload(payload, "from-scene") {
                Some(scene) => scene,
                None => {
                    let from_bank = extract_usize_from_payload(payload, "from-bank-id")
                        .ok_or("instance-activate needs a :from-scene or :from-bank-id")?;
                    app.instance_settings_scene_in_bank(
                        id,
                        sequencer::sequencer::SceneBankId(from_bank as u64),
                    )?
                }
            };
            let bank = super::scene_banks::scene_bank_id(payload);
            app.activate_instance_in_bank_from_scene_recorded(id, bank, from)?;
            Ok(format!(
                "{} on in bank {} with scene {}'s settings",
                instance_label(app, id),
                bank_label(app, bank),
                from + 1
            ))
        }
        "instance-purge-unused" => {
            let removed = app.purge_unused_instances_recorded()?;
            Ok(match removed.len() {
                0 => "No unused sequencers".to_string(),
                1 => format!("Deleted {}", removed[0].label),
                count => format!("Deleted {count} unused sequencers"),
            })
        }
        _ => Err(format!("Unknown instance command {name}")),
    }
}

/// Move instance `id` to `owner` and describe it; empty for a move to the
/// current owner. Shared with the rack menu's attach/detach entries, which
/// route an instance's sequencer id here.
pub(crate) fn move_instance_status(
    app: &mut app::App,
    id: u64,
    owner: sequencer::project::ProjectInstanceOwner,
    bank: Option<sequencer::sequencer::SceneBankId>,
) -> Result<String, String> {
    let unchanged = app.instances.get(id).is_some_and(|instance| instance.owner == owner);
    app.move_instance_owner_in_bank_recorded(id, owner, bank)?;
    if unchanged {
        return Ok(String::new());
    }
    let label = instance_label(app, id);
    Ok(match owner.rack() {
        Some(group_id) => format!(
            "{} now owns {label}; its routes are rack members",
            super::drum_rack_v2::group_name(app, group_id).unwrap_or_else(|| "The rack".to_string())
        ),
        None => format!("{label} belongs to the project; its routes are plain tracks"),
    })
}

/// One row of `project.instances`: `{:id :kind :label :owner-rack :owner-label
/// :registered?}` per project instance, in list order. `:owner-rack` is nil
/// for a project-owned instance; `:owner-label` is "project" or the rack's
/// name; `:registered?` is false for a placeholder whose kind has not
/// registered (package missing or not attached yet, spec §5).
///
/// Per bank on/off of a project-owned instance (docs/rig-spec.md §10), in
/// the shape a kit's group fields have (`ParkedSet` rows,
/// `host_kinds::bank_position_list`): `:parked` (off in the playing scene),
/// `:parked-banks` / `:mixed-banks` (the banks whose every / some scenes
/// switch it off) and `:unused` (off in every scene: listed for purge). A
/// rack-owned instance follows its kit and reads on everywhere.
///
/// `:owned-tracks` (current track indices, ascending creation order) and
/// `:owned-buses` (bus ids): the resources the instance owns
/// (`instance-own`, `instance-add-owned-track`, spores-spec §5.5), so a
/// package can find the rig it built.
struct InstanceRow {
    id: u64,
    owned_tracks: Vec<usize>,
    owned_buses: Vec<u64>,
    kind: String,
    label: String,
    owner_rack: Option<u64>,
    owner_label: String,
    registered: bool,
    parking: sequencer::sequencer::BankParkingRow,
}

fn instance_rows(app: &app::App) -> Vec<InstanceRow> {
    let parking: Vec<sequencer::sequencer::BankParkingRow> = app.state.with_project_scenes(|scenes| {
        let ranges = scenes.bank_ranges();
        app.instances
            .list
            .iter()
            .map(|instance| match instance.owner.rack() {
                Some(_) => Default::default(),
                None => scenes.bank_parking_row(sequencer::sequencer::ParkedSet::Instances, instance.id, &ranges),
            })
            .collect()
    });
    app.instances
        .list
        .iter()
        .zip(parking)
        .map(|(instance, parking)| {
            let owner_rack = instance.owner.rack();
            let (owned_tracks, owned_buses) = app.instance_owned_resources(instance.id);
            InstanceRow {
                id: instance.id,
                owned_tracks,
                owned_buses,
                kind: instance.kind.clone(),
                label: instance.label.clone(),
                owner_rack,
                owner_label: match owner_rack {
                    Some(group_id) => super::drum_rack_v2::group_name(app, group_id)
                        .unwrap_or_else(|| format!("rack {group_id}")),
                    None => "project".to_string(),
                },
                registered: sequencer::lisp_host::kind_is_registered(&instance.kind),
                parking,
            }
        })
        .collect()
}

fn instance_row_value(row: &InstanceRow, bank_ids: &[Option<eseqlisp::vm::InstanceId>]) -> Value {
    crate::values::map_value(vec![
        ("id", Value::Number(row.id as f64)),
        ("kind", Value::String(row.kind.clone())),
        ("label", Value::String(row.label.clone())),
        (
            "owner-rack",
            row.owner_rack.map(|gid| Value::Number(gid as f64)).unwrap_or(Value::Nil),
        ),
        ("owner-label", Value::String(row.owner_label.clone())),
        ("registered?", Value::Bool(row.registered)),
        ("parked", Value::Bool(row.parking.parked)),
        ("parked-banks", crate::host_kinds::bank_position_list(bank_ids, &row.parking.off_banks)),
        ("mixed-banks", crate::host_kinds::bank_position_list(bank_ids, &row.parking.mixed_banks)),
        ("unused", Value::Bool(row.parking.unused)),
        (
            "owned-tracks",
            crate::values::list_value(row.owned_tracks.iter().map(|t| Value::Number(*t as f64))),
        ),
        (
            "owned-buses",
            crate::values::list_value(row.owned_buses.iter().map(|b| Value::Number(*b as f64))),
        ),
    ])
}

/// `project.instances` (rows in list order) and `project.instances-by-id`
/// (the same rows keyed by their id as a string, for `instance-row`).
fn instances_values(rows: &[InstanceRow], bank_ids: &[Option<eseqlisp::vm::InstanceId>]) -> (Value, Value) {
    let rows: Vec<(u64, std::rc::Rc<std::cell::RefCell<Value>>)> = rows
        .iter()
        .map(|row| (row.id, std::rc::Rc::new(std::cell::RefCell::new(instance_row_value(row, bank_ids)))))
        .collect();
    let by_id = Value::Map(rows.iter().map(|(id, row)| (id.to_string(), row.clone())).collect());
    (Value::List(rows.into_iter().map(|(_, row)| row).collect()), by_id)
}

/// `project.instances` and `project.instances-by-id` when they differ from
/// the ones `last` fingerprints (updating `last`; `None` always differs),
/// else `None`. Runs every host kinds sync they are observed, so the
/// fingerprint borrows instead of building rows: each instance's fields, its
/// owner rack's name, ONE registry version read (which moves whenever any
/// kind's registration does) for `:registered?`, and a parking digest (every
/// scene's parked instances, the bank spans, the playing scene and the bank
/// instances) for the per-bank fields. Rows are only built on a change.
pub(crate) fn instances_value_if_changed(
    app: &app::App,
    bank_ids: &[Option<eseqlisp::vm::InstanceId>],
    last: &mut Option<u64>,
) -> Option<(Value, Value)> {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    sequencer::lisp_host::kind_registry_version().hash(&mut hasher);
    app.state.with_project_scenes(|scenes| {
        scenes.current_scene.hash(&mut hasher);
        for scene in &scenes.scenes {
            scene.parked_instances.hash(&mut hasher);
        }
        for bank in scenes.scene_banks() {
            bank.len.hash(&mut hasher);
        }
    });
    bank_ids.hash(&mut hasher);
    for instance in &app.instances.list {
        let owner_rack = instance.owner.rack();
        let owner_name = owner_rack.and_then(|group_id| {
            app.groups.iter().find(|group| group.id == group_id).map(|group| group.name.as_str())
        });
        (instance.id, &instance.kind, &instance.label, owner_rack, owner_name).hash(&mut hasher);
        app.instance_owned_resources(instance.id).hash(&mut hasher);
    }
    app.instances.list.len().hash(&mut hasher);
    let fingerprint = hasher.finish();
    if *last == Some(fingerprint) {
        return None;
    }
    *last = Some(fingerprint);
    Some(instances_values(&instance_rows(app), bank_ids))
}

/// A bank's label for a status line: its auto label (A, B, …), the playing
/// scene's bank for `None`.
fn bank_label(app: &app::App, bank: Option<sequencer::sequencer::SceneBankId>) -> String {
    app.state.with_project_scenes(|scenes| {
        let bank = bank.or_else(|| scenes.scene_bank_containing(scenes.current_scene));
        scenes
            .scene_banks()
            .iter()
            .position(|b| Some(b.id) == bank)
            .map(sequencer::sequencer::scene_bank_auto_label)
            .unwrap_or_default()
    })
}

/// "Delete 2 unused sequencers (density 1, jaki 2)?" (`instance-purge-unused`).
pub(crate) fn purge_confirm_message(labels: &[String]) -> String {
    match labels {
        [one] => format!("Delete the unused sequencer {one}? It is off in every scene."),
        _ => format!(
            "Delete {} unused sequencers ({})? They are off in every scene.",
            labels.len(),
            labels.join(", ")
        ),
    }
}

/// Ask before purging: the confirm names every instance it would delete
/// (§10 "explicit purge"); its OK re-sends the command confirmed.
fn ask_to_purge_unused(app: &app::App, editor: &mut Editor) {
    let labels: Vec<String> = app
        .unused_instances()
        .into_iter()
        .map(|id| instance_label(app, id))
        .collect();
    if labels.is_empty() {
        editor.handle_host_event(HostEvent::Status("No unused sequencers".to_string()));
        return;
    }
    super::file_menu::activate_dialog_tile(editor);
    let form = format!(
        "(eseq.file-dialogs/open-confirm {} (lambda () (host-command \"instance-purge-unused\" (dict :confirmed true))))",
        super::file_menu::lisp_string(&purge_confirm_message(&labels)),
    );
    if let Err(error) = editor.runtime_mut().eval_str(&form) {
        editor.show_transient_message(format!("Could not ask to purge: {error:?}"));
    }
    editor.refresh_runtime_side_effects();
    editor.mark_needs_redraw();
}

fn instance_label(app: &app::App, id: u64) -> String {
    app.instances
        .get(id)
        .map(|instance| instance.label.clone())
        .unwrap_or_else(|| format!("instance {id}"))
}

/// Publish instance sequencers and mirror the list into the UI VM's
/// records and view buffers right away, instead of waiting for the next
/// reactive tick.
pub(crate) fn sync_instances_to_editor(app: &app::App, editor: &mut Editor) {
    app.publish_instance_sequencers();
    let mut changed =
        sequencer::lisp_host::sync_instance_records(editor.runtime_mut(), &app.instances);
    changed |= sync_instance_views(editor, &app.instances, false);
    if changed {
        editor.runtime_mut().run_reactive_cycle();
        editor.refresh_runtime_side_effects();
    }
    editor.mark_needs_redraw();
}

/// Run the kind's `:on-create` for the fresh instance `id` in the UI VM
/// (spec §11), then let the views re-render the defaults it wrote. A
/// failing hook leaves the instance in place and reports it. The defaults
/// it writes through the legacy `graph-*` natives belong to the creation:
/// their history commands (eseq-0l17.53) are dropped, so they record no
/// entry of their own.
pub(crate) fn run_on_create(editor: &mut Editor, id: u64) {
    let queued = editor.drain_host_commands();
    let result = sequencer::lisp_host::run_instance_on_create(editor.runtime_mut(), id);
    let hook = editor.drain_host_commands().into_iter().filter(|command| {
        !matches!(command, HostCommand::Custom { name, .. }
            if name == sequencer::lisp_host::GRAPH_OVERRIDE_HISTORY_COMMAND)
    });
    for command in queued.into_iter().chain(hook) {
        editor.runtime_mut().enqueue_host_command(command);
    }
    match result {
        Ok(false) => {}
        Ok(true) => {
            editor.runtime_mut().run_reactive_cycle();
            editor.refresh_runtime_side_effects();
            editor.mark_needs_redraw();
        }
        Err(error) => editor.handle_host_event(HostEvent::Status(error)),
    }
}

/// The mode an instance view gets when its kind declares no `:keymap`:
/// `content/ui/sequencer-keys.lisp`'s base mode, which binds only the keys
/// every sequencer-pane view answers.
const DEFAULT_INSTANCE_VIEW_KEYMAP: &str = "eseq.sequencer-keys/view-keys";

/// Host-created per-instance buffers and tabs (docs/instance-kinds-spec.md
/// §7): reconcile the UI VM's bound view buffers with the instance list,
/// then mirror each change into the editor and the step-tab registry. A new
/// binding gets its buffer (with the kind's `:keymap`) and a tab; a rename
/// renames the buffer in place and updates the tab (a closed tab stays
/// closed); a removal drops the tab, then the buffer. `reset` (project open
/// / new project) starts every view afresh. Run after
/// `sync_instance_records`, whose records the views render. Returns whether
/// anything changed.
pub(crate) fn sync_instance_views(
    editor: &mut Editor,
    instances: &sequencer::project::ProjectInstances,
    reset: bool,
) -> bool {
    use sequencer::lisp_host::InstanceViewChange;
    let (changes, views) =
        sequencer::lisp_host::sync_instance_view_buffers(editor.runtime_mut(), instances, reset);
    let mut removed = Vec::new();
    for change in &changes {
        match change {
            InstanceViewChange::Removed { id, buffer } => {
                eval_step_tabs(editor, &format!("(eseq.seq-step-tabs/seq-unregister-instance-tab {id})"));
                removed.push(buffer.clone());
            }
            InstanceViewChange::Renamed { old, view } => {
                editor.rename_buffer(old, &view.buffer);
                eval_step_tabs(
                    editor,
                    &format!(
                        "(eseq.seq-step-tabs/seq-update-instance-tab {} \"{}\" \"{}\")",
                        view.id,
                        crate::edit_sessions::escape_lisp_string(&view.label),
                        crate::edit_sessions::escape_lisp_string(&view.buffer),
                    ),
                );
            }
            InstanceViewChange::SidebarAdded { id, buffer } => {
                editor.ensure_view_buffer(buffer, None);
                eval_step_tabs(
                    editor,
                    &format!(
                        "(eseq.views/set-instance-sidebar {id} \"{}\")",
                        crate::edit_sessions::escape_lisp_string(buffer),
                    ),
                );
            }
            InstanceViewChange::SidebarRemoved { id, buffer } => {
                eval_step_tabs(editor, &format!("(eseq.views/set-instance-sidebar {id} nil)"));
                removed.push(buffer.clone());
            }
            InstanceViewChange::Added(view) => {
                editor.ensure_view_buffer(&view.buffer, None);
                eval_step_tabs(
                    editor,
                    &format!(
                        "(eseq.seq-step-tabs/seq-register-instance-tab {} \"{}\" \"{}\")",
                        view.id,
                        crate::edit_sessions::escape_lisp_string(&view.label),
                        crate::edit_sessions::escape_lisp_string(&view.buffer),
                    ),
                );
            }
        }
    }
    // The kind's :keymap may have changed with a reload; reapply it to
    // every view (cheap: this runs only when the instance key moves).
    // A kind without one gets the pane's base keys (the command palette),
    // so no instance tab is a dead end for `/`.
    for view in &views {
        let keymap = view.keymap.as_deref().unwrap_or(DEFAULT_INSTANCE_VIEW_KEYMAP);
        editor.ensure_view_buffer(&view.buffer, Some(keymap));
    }
    if !removed.is_empty() {
        // The tab unregistration queued `set-window-buffer-for` onto the
        // factory grid; apply it before the buffers go away.
        editor.refresh_runtime_side_effects();
        for buffer in removed {
            if !views
                .iter()
                .any(|view| view.buffer == buffer || view.sidebar.as_deref() == Some(buffer.as_str()))
            {
                editor.remove_buffer_by_name(&buffer);
            }
        }
    }
    !changes.is_empty()
}

/// Show instance `id`'s view tab, reopening it if needed.
pub(crate) fn open_instance_view(editor: &mut Editor, id: u64) -> Result<(), String> {
    let Some((buffer, label)) = editor
        .runtime()
        .bound_view_buffers()
        .into_iter()
        .find_map(|(target, view)| match view {
            eseqlisp::vm::BoundView::Instance(bound) if bound == id => {
                let label = match editor.runtime().instance_field(id, "label") {
                    Ok(Value::String(label)) => label,
                    _ => format!("instance {id}"),
                };
                Some((target, label))
            }
            _ => None,
        })
    else {
        return Err(format!("instance {id} has no view"));
    };
    eval_step_tabs(
        editor,
        &format!(
            "(eseq.seq-step-tabs/seq-open-instance-tab {id} \"{}\" \"{}\")",
            crate::edit_sessions::escape_lisp_string(&label),
            crate::edit_sessions::escape_lisp_string(&buffer),
        ),
    );
    editor.runtime_mut().run_reactive_cycle();
    editor.refresh_runtime_side_effects();
    editor.mark_needs_redraw();
    Ok(())
}

/// Run a step-tab registry call. A runtime without the UI modules (a
/// headless test editor) has no registry; the view buffers still work.
fn eval_step_tabs(editor: &mut Editor, source: &str) {
    if let Err(error) = editor.runtime_mut().eval_str(source) {
        if std::env::var("ESEQ_INSTANCE_TRACE").is_ok_and(|value| value != "0") {
            eprintln!("[instance-views] {source}: {error:?}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_app() -> app::App {
        let state = std::sync::Arc::new(sequencer::sequencer::SequencerState::new(
            1,
            vec![sequencer::sequencer::default_empty_effect_chain()],
        ));
        let (keyboard_tx, _keyboard_rx) = std::sync::mpsc::channel();
        let mut app = app::App::new(
            state,
            sequencer::audiograph::LiveGraphPtr(std::ptr::null_mut()),
            44_100,
            app::AudioBuses {
                bus_l_id: 0,
                bus_r_id: 0,
                default_bus_nodes: Vec::new(),
                bus_effect_runtime: std::sync::Arc::new(std::sync::Mutex::new(
                    std::sync::Arc::new(Vec::new()),
                )),
                reverb_bus_id: 0,
                reverb_node_id: 0,
            },
            std::sync::Arc::new(sequencer::recorder::MasterRecorder::new(44_100, 2)),
            keyboard_tx,
        );
        app.tracks = vec!["Track 1".to_string()];
        app.track_registry =
            sequencer::sequencer::TrackRegistry::for_legacy_track_count(1).unwrap();
        app
    }

    fn payload(fields: Vec<(&'static str, Value)>) -> Value {
        crate::values::map_value(fields)
    }

    #[test]
    fn instance_commands_round_trip_through_dispatch() {
        sequencer::lisp_host::clear_kind_registry();
        sequencer::lisp_host::register_kind(sequencer::lisp_host::KindDefinition {
            routes: Vec::new(),
            tags: Vec::new(),
            id: "scratch:tst".to_string(),
            name: "tst".to_string(),
            package: None,
            module: None,
            sequencer: None,
            generator: None,
            document: Vec::new(),
            state_fields: Vec::new(),
            has_view: false,
            keymap: None,
        });
        let mut app = test_app();

        let status = apply_instance_command(
            "instance-create",
            &payload(vec![("kind", Value::String("scratch:tst".into()))]),
            &mut app,
        )
        .expect("create");
        assert_eq!(status, "Created tst 1");
        let id = app.instances.list[0].id;
        let by_id = |extra: Vec<(&'static str, Value)>| {
            let mut fields = vec![("id", Value::Number(id as f64))];
            fields.extend(extra);
            payload(fields)
        };

        let status = apply_instance_command(
            "instance-rename",
            &by_id(vec![("label", Value::String(" Kit A ".into()))]),
            &mut app,
        )
        .expect("rename");
        assert_eq!(status, "Renamed to Kit A");
        let status = apply_instance_command(
            "instance-rename",
            &by_id(vec![("label", Value::String("Kit A".into()))]),
            &mut app,
        )
        .expect("writing the current label back is not an error");
        assert!(status.is_empty(), "and shows no status: {status:?}");

        // Moving to the current owner is quiet; a group that is not a rack
        // is refused.
        let status = apply_instance_command("instance-move", &by_id(Vec::new()), &mut app)
            .expect("already project-owned");
        assert!(status.is_empty(), "{status:?}");
        assert!(apply_instance_command(
            "instance-move",
            &by_id(vec![("group-id", Value::Number(99.0))]),
            &mut app
        )
        .is_err());

        let status = apply_instance_command("instance-duplicate", &by_id(Vec::new()), &mut app)
            .expect("duplicate");
        assert_eq!(status, "Duplicated as tst 1");
        assert_eq!(app.instances.list.len(), 2);

        let status =
            apply_instance_command("instance-delete", &by_id(Vec::new()), &mut app).expect("delete");
        assert_eq!(status, "Deleted Kit A");
        assert!(!app.instances.contains(id));

        assert!(apply_instance_command("instance-delete", &by_id(Vec::new()), &mut app).is_err());
        assert!(apply_instance_command("instance-create", &payload(Vec::new()), &mut app).is_err());
        assert!(apply_instance_command("instance-bogus", &by_id(Vec::new()), &mut app).is_err());
    }
}
