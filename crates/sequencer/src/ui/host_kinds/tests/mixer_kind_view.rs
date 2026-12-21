//! The Mixer kind (content/packages/alez.mixer): a mixer panel of its own,
//! scoped to every track or to one rack, whose strips fill the tile's height.

use super::views::{distro, widgets_with_prop};
use super::*;
use crate::values::map_value;
use eseqlisp::vm::format_lisp_value;

fn render(h: &mut Harness) {
    h.drain();
    h.sync();
    h.show_all();
}

/// Make a mixer; its id and view buffer.
fn create(h: &mut Harness) -> (u64, String) {
    let choice = h.eval(
        "(first (filter (lambda (k) (and (= (get k :name) \"mixer\") (get k :view?)))
                        (seq-package-kind-choices)))",
    );
    let Value::Map(fields) = &choice else {
        panic!("New Tab does not list the mixer kind: {}", format_lisp_value(&choice));
    };
    let Value::String(kind) = fields["kind"].borrow().clone() else { panic!("kind id") };
    h.eval("(import alez.mixer.kind)");
    let before = crate::host_commands::instances::instance_ids(&h.app);
    h.command("instance-create", map_value([("kind", Value::String(kind.to_string()))]));
    let created = crate::host_commands::instances::instance_ids(&h.app);
    let id = *created.difference(&before).next().expect("an instance");
    render(h);
    render(h);
    (id, sequencer::lisp_host::instance_view_buffer_name("mixer", "mixer 1"))
}

fn names(tree: &Value, prefix: &str) -> Vec<String> {
    let mut keyed = Vec::new();
    widgets_with_prop(tree, "key", &mut keyed);
    let mut found: Vec<String> = keyed
        .iter()
        .filter_map(|w| match w.get("key") {
            Some(Value::String(key)) if key.starts_with(prefix) => Some(key.to_string()),
            _ => None,
        })
        .collect();
    found.sort();
    found.dedup();
    found
}

fn keyed<'a>(node: &'a eseqlisp::layout::LayoutNode, key: &str) -> Option<&'a eseqlisp::layout::LayoutNode> {
    if node.stable_key.as_deref().is_some_and(|k| k.ends_with(key)) {
        return Some(node);
    }
    node.children.iter().find_map(|child| keyed(child, key))
}

#[test]
fn a_mixer_panel_shows_its_scope_and_its_strips_fill_the_tile() {
    let mut h = distro();
    let (group, _) = h.app.create_drum_rack_recorded(None).expect("rack");
    h.app.assign_rack_pad_track_recorded(group, 36, 1).expect("track 2 is the rack's pad");
    h.share_buses_and_groups();
    h.shared.ui_epoch.fetch_add(1, Ordering::Relaxed);
    render(&mut h);
    let (id, buffer) = create(&mut h);

    // Every track, no buses, to start with.
    let (tree, _) = h.buffer_tree(&buffer);
    let strips = names(&tree, "mixer-strip-drop-");
    assert_eq!(strips, vec!["mixer-strip-drop-0", "mixer-strip-drop-1"], "both tracks");
    assert!(names(&tree, "bus-strip-").is_empty(), "no buses until asked");

    // The strips follow the tile's height: the same strip in a taller tile
    // is taller by the same amount, its label staying at its bottom.
    let strip_rows = |h: &mut Harness, rows: u16| {
        let (tree, _) = h.buffer_tree(&buffer);
        let layout = eseqlisp::layout::LayoutEngine::new(200, rows, 0.5).layout(&tree).expect("layout");
        let strip = keyed(&layout, "mixer-v2-track-0").expect("track 1's strip");
        let label = keyed(&layout, "mixer-v2-strip-label-0").expect("its label");
        assert!(
            label.rect.row + label.rect.height <= strip.rect.row + strip.rect.height,
            "the label is inside the strip at {rows} rows: {:?} in {:?}",
            label.rect, strip.rect
        );
        (strip.rect.height, strip.rect.row + strip.rect.height)
    };
    let (short, short_bottom) = strip_rows(&mut h, 24);
    let (tall, tall_bottom) = strip_rows(&mut h, 44);
    assert!((tall - short - 20.0).abs() < 0.5, "24 rows: {short}, 44 rows: {tall}");
    assert!(short_bottom <= 24.0 && tall_bottom <= 44.0, "{short_bottom} {tall_bottom}");

    // Scoped to the rack: its container alone; the other track is gone.
    let gid = group;
    h.eval(&format!("(alez.mixer.kind/set-scope! (instance-ref {id}) {gid})"));
    render(&mut h);
    let (tree, _) = h.buffer_tree(&buffer);
    assert_eq!(names(&tree, "mixer-strip-drop-"), vec!["mixer-strip-drop-1"], "the rack's pad only");
    assert!(!names(&tree, "group-bus-strip-").is_empty(), "the rack's own channel");

    // Buses on: the sends and the main bus stand after it.
    h.eval(&format!("(alez.mixer.kind/toggle-buses! (instance-ref {id}))"));
    render(&mut h);
    let (tree, _) = h.buffer_tree(&buffer);
    assert!(names(&tree, "bus-strip-").len() >= 2, "{:?}", names(&tree, "bus-strip-"));

    // Shown with a track outside the rack selected, it takes the selection
    // to its rack; with one of the rack's tracks selected it leaves it.
    h.eval("(set! eseq.seq-core-state/selected-bus -1)");
    h.eval("(set! selection.track (track 0))");
    h.eval(&format!("(alez.mixer.kind/focus-scope (instance-ref {id}))"));
    let bus = h.eval("eseq.seq-core-state/selected-bus");
    assert!(matches!(bus, Value::Number(n) if n >= 0.0), "the rack's bus is selected: {bus:?}");
    h.eval("(set! eseq.seq-core-state/selected-bus -1)");
    h.eval("(set! selection.track (track 1))");
    render(&mut h);
    h.eval(&format!("(alez.mixer.kind/focus-scope (instance-ref {id}))"));
    assert_eq!(h.eval("eseq.seq-core-state/selected-bus"), Value::Number(-1.0));

    // The same on its view coming up: a view holding the panel, shown with
    // a track outside the rack selected.
    h.eval("(setopt eseq.seq-layout/views-rail true)");
    h.eval("(set! selection.track (track 0))");
    render(&mut h);
    h.eval(&format!(
        "(eseq.views/add-view \"rack-mix\" \"Rack mix\" (list :rows 0.4 \"*sequencer*\" 0.6 \"{buffer}\"))"
    ));
    h.eval("(eseq.views/show-view \"rack-mix\")");
    let bus = h.eval("eseq.seq-core-state/selected-bus");
    assert!(matches!(bus, Value::Number(n) if n >= 0.0), "showing the view selects the rack: {bus:?}");
}

/// A clip pad's right-click menu deletes its clip: the pad draws no delete
/// target, so the menu is where Delete lives.
#[test]
fn a_clip_pads_menu_deletes_its_track_clip() {
    let mut h = distro();
    h.command("clone-pattern", Value::Nil);
    render(&mut h);
    h.eval("(import eseq.mixer) (import eseq.kinds :refer (track)) (def t0 (track 0))");
    let Value::Number(before) = h.eval("(len t0.cells)") else { panic!("cells") };
    assert!(before >= 2.0, "a cloned scene gives track 1 a second clip");
    // The menu on a clip that is not playing, then its Delete.
    h.eval(
        "(let ((m eseq.mixer/clip-pad-menu))
           (set! m.cell (first (filter (lambda (c) (not c.active)) t0.cells)))
           (set! m.clip nil)
           (set! m.open true))",
    );
    h.eval(
        "((eseq.mixer/clip-pad-menu-action eseq.mixer/delete-track-pattern-cell
                                           eseq.kinds/delete-rack-clip!) nil)",
    );
    render(&mut h);
    assert_eq!(h.eval("(len t0.cells)"), Value::Number(before - 1.0));
    assert_eq!(h.eval("(let ((m eseq.mixer/clip-pad-menu)) m.open)"), Value::Bool(false));
}

/// Clips and devices are each on or off: with both, a strip's clip pads
/// stand over its device chain; with devices alone the pads are gone.
#[test]
fn a_mixer_panel_shows_clips_devices_or_both() {
    let mut h = distro();
    h.add_effect(0, "Filter");
    let (id, buffer) = create(&mut h);
    let (tree, _) = h.buffer_tree(&buffer);
    assert!(names(&tree, "mixer-track-0-dev-").is_empty(), "clips to start with");
    assert!(!names(&tree, "track-pattern-cell-0-").is_empty());

    h.eval(&format!("(alez.mixer.kind/show! (instance-ref {id}) \"devices\")"));
    // The device lists are pushed once a view reads them: a second pass.
    render(&mut h);
    render(&mut h);
    let (tree, _) = h.buffer_tree(&buffer);
    let devices = h.eval("(import eseq.kinds :refer (track)) (let ((t (track 0))) (len t.devices))");
    assert!(
        !names(&tree, "mixer-track-0-dev-").is_empty(),
        "track 1's instrument at least ({} devices)", format_lisp_value(&devices)
    );
    assert!(!names(&tree, "track-pattern-cell-0-").is_empty(), "the clips stay: both are on");

    // Both: the pads above the chain, each inside the strip.
    let layout = eseqlisp::layout::LayoutEngine::new(200, 44, 0.5).layout(&tree).expect("layout");
    let strip = keyed(&layout, "mixer-v2-track-0").expect("track 1's strip").rect;
    let pad_key = names(&tree, "track-pattern-cell-0-")[0].clone();
    let device_key = names(&tree, "mixer-track-0-dev-")[0].clone();
    let pad = keyed(&layout, &pad_key).expect("a clip pad").rect;
    let device = keyed(&layout, &device_key).expect("a device row").rect;
    assert!(pad.row + pad.height <= device.row + 0.01, "pads above devices: {pad:?} {device:?}");
    assert!(pad.row >= strip.row && device.row + device.height <= strip.row + strip.height);

    // Clips off: devices alone.
    h.eval(&format!("(alez.mixer.kind/show! (instance-ref {id}) \"clips\")"));
    render(&mut h);
    let (tree, _) = h.buffer_tree(&buffer);
    assert!(!names(&tree, "mixer-track-0-dev-").is_empty());
    assert!(names(&tree, "track-pattern-cell-0-").is_empty(), "no clip pads with clips off");
}

/// The panel has no toolbar: its settings are a context menu, shown for the
/// mixer it was opened on.
#[test]
fn a_mixer_panels_settings_are_a_context_menu() {
    let mut h = distro();
    let (id, buffer) = create(&mut h);
    let (tree, _) = h.buffer_tree(&buffer);
    assert!(names(&tree, "mixer-panel-scope").is_empty(), "no toolbar");
    assert!(names(&tree, "mixer-menu-").is_empty(), "closed: no items built");

    h.eval(&format!(
        "(let ((m alez.mixer.kind/panel-menu)) (set! m.owner (instance-ref {id})) (set! m.open true))"
    ));
    render(&mut h);
    let (tree, _) = h.buffer_tree(&buffer);
    let items = names(&tree, "mixer-menu-");
    for key in ["mixer-menu-scope", "mixer-menu-clips", "mixer-menu-devices", "mixer-menu-buses"] {
        assert!(items.iter().any(|item| item == key), "{key} in {items:?}");
    }
    // Devices from the menu: on beside the clips.
    h.eval(&format!(
        "(alez.mixer.kind/show! (instance-ref {id}) \"devices\")"
    ));
    assert_eq!(
        h.eval(&format!("(alez.mixer.kind/show-of (instance-ref {id}))")),
        Value::String("both".into())
    );
}

/// A project saved while scope / clips / buses were the kind's :document
/// still carries them in the instance's document slots: a mixer with no
/// saved settings row reopens from those, and its first change takes over.
#[test]
fn a_mixer_saved_with_document_settings_reopens_with_them() {
    let mut h = distro();
    let (id, _) = create(&mut h);
    let read = |h: &mut Harness| {
        format_lisp_value(&h.eval(&format!(
            "(let ((m (instance-ref {id})))
               (list (alez.mixer.kind/scope-of m) (alez.mixer.kind/show-of m) (alez.mixer.kind/buses? m)))"
        )))
    };
    assert_eq!(read(&mut h), "(0 \"clips\" false)", "nothing saved: the defaults");
    for (field, value) in [
        ("scope", sequencer::process::ProcessLiteral::Number(7.0)),
        ("clips", sequencer::process::ProcessLiteral::String("devices".into())),
        ("buses", sequencer::process::ProcessLiteral::String("on".into())),
    ] {
        h.app
            .state
            .write_current_scene_slot(sequencer::lisp_host::instance_document_slot(id, field), value)
            .expect("document slot");
    }
    assert_eq!(read(&mut h), "(7 \"devices\" true)", "the old document's settings");

    h.eval(&format!("(alez.mixer.kind/toggle-buses! (instance-ref {id}))"));
    assert_eq!(read(&mut h), "(7 \"devices\" false)", "a change keeps the rest and takes over");
}

/// A mixer's settings are the project's, not a scene's: they hold across a
/// scene change, and are saved and restored with the project's views.
#[test]
fn a_mixer_panels_settings_hold_across_scenes_and_are_saved_with_the_project() {
    let mut h = distro();
    let (group, _) = h.app.create_drum_rack_recorded(None).expect("rack");
    h.share_buses_and_groups();
    h.shared.ui_epoch.fetch_add(1, Ordering::Relaxed);
    render(&mut h);
    let (id, buffer) = create(&mut h);
    h.eval(&format!(
        "(let ((m (instance-ref {id})))
           (alez.mixer.kind/set-scope! m {group})
           (alez.mixer.kind/show! m \"devices\")
           (alez.mixer.kind/toggle-buses! m))"
    ));
    render(&mut h);
    let read = |h: &mut Harness| {
        format_lisp_value(&h.eval(&format!(
            "(let ((m (instance-ref {id})))
               (list (alez.mixer.kind/scope-of m) (alez.mixer.kind/show-of m) (alez.mixer.kind/buses? m)))"
        )))
    };
    let set = read(&mut h);
    assert_eq!(set, format!("({group} \"both\" true)"));

    // A new scene, and back to the first.
    let scenes = h.app.state.scene_count();
    h.command("clone-pattern", Value::Nil);
    render(&mut h);
    assert_eq!(h.app.state.scene_count(), scenes + 1, "a second scene, now current");
    assert_eq!(read(&mut h), set, "the same mixer in the new scene");
    let (tree, _) = h.buffer_tree(&buffer);
    assert!(!names(&tree, "bus-strip-").is_empty(), "still showing its buses");

    // Saved with the views, and back after another project's settings.
    let saved = format_lisp_value(&h.eval("(eseq.views/saved-state)"));
    h.eval("(eseq.views/restore-state nil)");
    assert_eq!(read(&mut h), "(0 \"clips\" false)", "a project that saved none: the defaults");
    h.eval(&format!("(eseq.views/restore-state '{saved})"));
    assert_eq!(read(&mut h), set);
}

/// Double-clicking a device in a strip's chain gives it a tile of its own:
/// the mixer's pane splits, the device's panel beside it.
#[test]
fn a_device_double_clicked_in_a_mixer_panel_opens_in_a_tile_beside_it() {
    let mut h = distro();
    h.add_effect(0, "Filter");
    let (id, buffer) = create(&mut h);
    h.eval(&format!("(alez.mixer.kind/show! (instance-ref {id}) \"devices\")"));
    h.eval("(setopt eseq.seq-layout/views-rail true) (eseq.seq-layout/refresh-current-layout)");
    h.eval(&format!(
        "(eseq.views/add-view \"x\" \"X\" (list :rows 0.4 \"*sequencer*\" 0.6 \"{buffer}\"))
         (eseq.views/show-view \"x\")"
    ));
    render(&mut h);
    render(&mut h);

    // The Filter's row carries the double-click.
    let (tree, _) = h.buffer_tree(&buffer);
    let mut rows = Vec::new();
    widgets_with_prop(&tree, "on-double-click", &mut rows);
    let row = rows
        .iter()
        .find(|w| matches!(w.get("key"), Some(Value::String(key)) if key.starts_with("mixer-track-0-dev-")))
        .expect("a device row with a double-click");
    h.fire_and_show(row, "on-double-click", Value::Nil);
    render(&mut h);

    let body = format_lisp_value(&h.eval("(eseq.views/view-body (eseq.views/find-view \"x\"))"));
    let device = body.split('"').find(|part| part.starts_with("*device track ")).unwrap_or_else(|| panic!("{body}"));
    // The mixer's pane is what split: the sequencer keeps its row.
    assert!(
        body.starts_with("(:rows 0.4 \"*sequencer*\" 0.6 (:cols 0.6 "),
        "the mixer pane alone splits: {body}"
    );
    let (tile, _) = h.buffer_tree(device);
    assert!(
        format_lisp_value(&tile).contains("eseq.effects.effect-panels/fx-panel"),
        "the Filter's own panel draws in its tile"
    );
    // Again: the tile is already there.
    h.fire_and_show(row, "on-double-click", Value::Nil);
    render(&mut h);
    assert_eq!(format_lisp_value(&h.eval("(eseq.views/view-body (eseq.views/find-view \"x\"))")), body);
}

/// A device tile is saved with its view, and a project opened afresh (no
/// panel of it defined yet) draws the device in it again.
#[test]
fn a_device_tile_draws_again_after_the_project_is_reopened() {
    let mut h = distro();
    h.add_effect(0, "Filter");
    let (id, buffer) = create(&mut h);
    h.eval("(setopt eseq.seq-layout/views-rail true) (eseq.seq-layout/refresh-current-layout)");
    h.eval(&format!(
        "(eseq.views/add-view \"x\" \"X\" (list :rows 0.4 \"*sequencer*\" 0.6 \"{buffer}\"))
         (eseq.views/show-view \"x\")"
    ));
    render(&mut h);
    h.eval(&format!(
        "(let ((t (first (eseq.kinds/tracks))))
           (alez.mixer.kind/pop-device (instance-ref {id}) (first (filter (lambda (d) (= d.name \"Filter\")) t.devices))))"
    ));
    render(&mut h);
    let body = format_lisp_value(&h.eval("(eseq.views/view-body (eseq.views/find-view \"x\"))"));
    let device = body.split('"').find(|part| part.starts_with("*device track ")).unwrap_or_else(|| panic!("{body}")).to_string();
    let saved = format_lisp_value(&h.eval("(eseq.views/saved-state)"));
    // Saved by the device's place in its chain: an effect's id is new in
    // every session.
    assert!(
        saved.contains(&format!("(\"alez.mixer.tiles\" ((\"{device}\" \"track\" 1 \"effect\" 0)))")),
        "{saved}"
    );

    // The session ends: nothing draws the tile any more. The views file was
    // also edited along the way and reloaded, after the mixer registered
    // with it.
    h.eval("(eseq.views/show-view \"main\")");
    h.eval(&format!("(eseq.views/undef-panel \"{device}\")"));
    let views = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../content/ui/views.lisp");
    let report = h.editor.runtime_mut().reload_paths_transactional(vec![views], Vec::new());
    assert!(report.success, "{:?}", report.diagnostics);
    h.eval(&format!("(eseq.views/restore-state '{saved})"));
    h.eval("(eseq.views/show-view \"x\")");
    render(&mut h);
    render(&mut h);
    let (tile, _) = h.buffer_tree(&device);
    assert!(
        format_lisp_value(&tile).contains("eseq.effects.effect-panels/fx-panel"),
        "the Filter's panel draws in its tile again: {}",
        format_lisp_value(&tile).chars().take(300).collect::<String>()
    );
}

/// A knob in a device tile opens its "Clear p-locks" menu in that tile (not
/// in *fx*, which the view may not hold), on the device's own track.
#[test]
fn a_device_tiles_knob_opens_its_p_lock_menu_in_the_tile() {
    let mut h = distro();
    h.add_effect(1, "Filter");
    let (id, buffer) = create(&mut h);
    h.eval("(setopt eseq.seq-layout/views-rail true) (eseq.seq-layout/refresh-current-layout)");
    h.eval(&format!(
        "(eseq.views/add-view \"x\" \"X\" (list :rows 0.4 \"*sequencer*\" 0.6 \"{buffer}\"))
         (eseq.views/show-view \"x\")"
    ));
    render(&mut h);
    h.eval(&format!(
        "(let ((t (nth (eseq.kinds/tracks) 1)))
           (alez.mixer.kind/pop-device (instance-ref {id}) (first (filter (lambda (d) (= d.name \"Filter\")) t.devices))))"
    ));
    render(&mut h);
    render(&mut h);
    let body = format_lisp_value(&h.eval("(eseq.views/view-body (eseq.views/find-view \"x\"))"));
    let device = body.split('"').find(|part| part.starts_with("*device track ")).unwrap_or_else(|| panic!("{body}")).to_string();

    // The Filter is on the second track; the first is the selected one.
    let target = format_lisp_value(&h.eval(
        "(let ((t (nth (eseq.kinds/tracks) 1)))
           (let ((fx (eseq.effects.panel-data/fx-panel-of (first (filter (lambda (d) (= d.name \"Filter\")) t.devices)))))
             (list (eseq.effects.devices/current-track-index)
                   (get (eseq.effects.param-controls/param-plock-menu-target fx (nth (get fx :params) 0)) :track))))",
    ));
    assert_eq!(target, "(0 1)", "the locks cleared are the device's track's");

    // A right-click in the tile, on a param with locks.
    let tile = (h.editor.tile_root.content_leaf_ids().into_iter())
        .find(|id| h.editor.buffers[h.editor.tile_root.find_leaf(*id).unwrap().buffer_idx].name == device)
        .expect("the device's tile");
    h.editor.switch_active_tile(tile);
    h.eval(
        "(eseq.effects.param-controls/open-target-plock-menu
           (dict :col 4 :row 3 :at (dict :col 4 :row 3))
           (dict :track 1 :target \"effect\" :slot-idx 0 :rack-slot 0 :param-idx 0) true)",
    );
    render(&mut h);
    let open = format_lisp_value(&h.eval(&format!(
        "(list (eseq.effects.param-controls/param-plock-menu-open-in? \"{device}\")
               (eseq.effects.param-controls/param-plock-menu-open-in? \"fx\"))"
    )));
    assert_eq!(open, "(true false)");
    let (tree, _) = h.buffer_tree(&device);
    assert!(format_lisp_value(&tree).contains("Clear p-locks"), "the tile draws the menu");
}

/// Cmd+W's command closes the tile the keyboard is in, when it is one of the
/// showing view's own; never the sidebar, and nothing in Main.
#[test]
fn close_tile_closes_the_selected_tile_of_the_showing_view_only() {
    let mut h = distro();
    let (_, buffer) = create(&mut h);
    h.eval("(setopt eseq.seq-layout/views-rail true) (eseq.seq-layout/refresh-current-layout)");
    h.eval(&format!(
        "(eseq.views/add-view \"x\" \"X\" (list :rows 0.4 \"*sequencer*\" 0.6 \"{buffer}\"))
         (eseq.views/show-view \"x\")"
    ));
    render(&mut h);
    render(&mut h);
    let body = |h: &mut Harness| format_lisp_value(&h.eval("(eseq.views/view-body (eseq.views/find-view \"x\"))"));
    let whole = body(&mut h);

    // The keyboard in a tile outside the view's body: nothing closes.
    let outside = (h.editor.tile_root.content_leaf_ids().into_iter()).find(|id| {
        let name = &h.editor.buffers[h.editor.tile_root.find_leaf(*id).unwrap().buffer_idx].name;
        *name != buffer && name != "*sequencer*"
    });
    if let Some(outside) = outside {
        h.editor.switch_active_tile(outside);
        h.eval("(eseq.views/close-current-tile)");
        render(&mut h);
        assert_eq!(body(&mut h), whole, "not a tile of this view");
    }

    // In the mixer's tile: that tile goes, the sequencer stays.
    let mixer_tile = (h.editor.tile_root.content_leaf_ids().into_iter())
        .find(|id| h.editor.buffers[h.editor.tile_root.find_leaf(*id).unwrap().buffer_idx].name == buffer)
        .expect("the mixer's tile");
    h.editor.switch_active_tile(mixer_tile);
    h.eval("(eseq.views/close-current-tile)");
    render(&mut h);
    assert_eq!(body(&mut h), "\"*sequencer*\"");
}

/// Cmd+Right / Cmd+Left step the scene from any tile, not only the
/// sequencer's: here with the keyboard in a mixer module, then the browser.
#[test]
fn cmd_arrows_step_the_scene_from_any_tile() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let mut h = distro();
    h.command("clone-pattern", Value::Nil);
    render(&mut h);
    let (_, buffer) = create(&mut h);
    h.eval("(setopt eseq.seq-layout/views-rail true) (eseq.seq-layout/refresh-current-layout)");
    h.eval(&format!(
        "(eseq.views/add-view \"x\" \"X\" (list :rows 0.4 \"*sequencer*\" 0.6 \"{buffer}\"))
         (eseq.views/show-view \"x\")"
    ));
    render(&mut h);
    render(&mut h);
    let last = h.app.state.current_scene_index();
    assert!(last >= 1, "the cloned scene is current");
    let mut press = |h: &mut Harness, tile: &str, code: KeyCode| {
        let id = (h.editor.tile_root.content_leaf_ids().into_iter())
            .find(|id| h.editor.buffers[h.editor.tile_root.find_leaf(*id).unwrap().buffer_idx].name == tile)
            .unwrap_or_else(|| panic!("no tile shows {tile}"));
        h.editor.switch_active_tile(id);
        h.editor.handle_key(KeyEvent::new(code, KeyModifiers::SUPER));
        render(h);
        h.app.state.current_scene_index()
    };
    assert_eq!(press(&mut h, &buffer, KeyCode::Left), last - 1, "from the mixer module");
    assert_eq!(press(&mut h, &buffer, KeyCode::Right), last);
    let sidebar = (h.editor.tile_root.content_leaf_ids().into_iter())
        .map(|id| h.editor.buffers[h.editor.tile_root.find_leaf(id).unwrap().buffer_idx].name.clone())
        .find(|name| *name != buffer && name != "*sequencer*");
    if let Some(sidebar) = sidebar {
        assert_eq!(press(&mut h, &sidebar, KeyCode::Left), last - 1, "from {sidebar}");
    }
}

/// Cmd+B shows and hides the sidebar from any tile; it does not bring up the
/// transport.
#[test]
fn cmd_b_toggles_the_sidebar_from_any_tile() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let mut h = distro();
    let (_, buffer) = create(&mut h);
    h.eval("(setopt eseq.seq-layout/views-rail true) (eseq.seq-layout/refresh-current-layout)");
    h.eval(&format!(
        "(eseq.views/add-view \"x\" \"X\" (list :rows 0.4 \"*sequencer*\" 0.6 \"{buffer}\"))
         (eseq.views/show-view \"x\")"
    ));
    render(&mut h);
    render(&mut h);
    // The sidebar itself: whether a tile on screen shows the browser.
    let shown = |h: &mut Harness| {
        let editor = &h.editor;
        (editor.tile_root.leaf_ids().into_iter())
            .any(|id| editor.buffers[editor.tile_root.find_leaf(id).unwrap().buffer_idx].name == "*samples*")
    };
    assert!(shown(&mut h), "the sidebar shows to begin with");
    let before = shown(&mut h);
    for tile in ["*sequencer*", buffer.as_str()] {
        let id = (h.editor.tile_root.content_leaf_ids().into_iter())
            .find(|id| h.editor.buffers[h.editor.tile_root.find_leaf(*id).unwrap().buffer_idx].name == tile)
            .unwrap_or_else(|| panic!("no tile shows {tile}"));
        h.editor.switch_active_tile(id);
        h.editor.handle_key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::SUPER));
        render(&mut h);
        assert_ne!(shown(&mut h), before, "Cmd+B in {tile} flips the sidebar");
        assert_ne!(h.editor.active_buffer().name, "*transport*");
        h.editor.handle_key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::SUPER));
        render(&mut h);
        assert_eq!(shown(&mut h), before, "and again puts it back");
    }
}

/// A rack's panel shows the rack's own selected slot whatever track is
/// selected: in a device tile it does not empty when the selection moves on.
#[test]
fn a_racks_panel_keeps_its_selected_slot_while_another_track_is_selected() {
    let mut h = distro();
    h.rack_track();
    h.sync();
    let read = |h: &mut Harness| {
        format_lisp_value(&h.eval_all(
            "(let ((t (track 2)) (other (track 0)))
               (list selection.rack-slot t.rack-slot other.rack-slot
                     (get (eseq.effects.panel-data/instrument-panel-of t (first t.devices)) :selected-slot)))",
        ))
    };
    assert_eq!(read(&mut h), "(-1 0 -1 0)", "another track is current: the rack still has its slot");
}

/// The sidebar is one column for every tab: dragged wider in one, it is that
/// wide in the others, and going back does not bring an older width back.
#[test]
fn the_sidebar_dragged_in_one_tab_is_that_wide_in_every_tab() {
    use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    let mut h = distro();
    let (_, buffer) = create(&mut h);
    h.eval("(setopt eseq.seq-layout/views-rail true) (eseq.seq-layout/refresh-current-layout)");
    h.eval(&format!(
        "(eseq.views/add-view \"x\" \"X\" (list :rows 0.4 \"*sequencer*\" 0.6 \"{buffer}\"))
         (eseq.views/add-view \"y\" \"Y\" \"*sequencer*\")"
    ));
    let width = |h: &mut Harness| {
        render(h);
        render(h);
        h.editor.update_tile_rects(480, 100);
        let editor = &h.editor;
        let id = (editor.tile_root.leaf_ids().into_iter())
            .find(|id| editor.buffers[editor.tile_root.find_leaf(*id).unwrap().buffer_idx].name == "*samples*")
            .expect("the sidebar shows");
        let rect = editor.tile_rect(id).expect("the sidebar has a rect");
        // The divider is at the left edge of what is beside the sidebar.
        let beside = (editor.tile_rects().iter())
            .filter(|(_, other)| other.col > rect.col + rect.width - 0.5 && other.row > rect.row)
            .map(|(_, other)| other.col)
            .fold(f32::MAX, f32::min);
        (beside, rect.row + rect.height * 0.5, rect.width)
    };
    let drag = |h: &mut Harness, by: f32| {
        let (edge, row, _) = width(h);
        for (kind, col) in [
            (MouseEventKind::Down(MouseButton::Left), edge),
            (MouseEventKind::Drag(MouseButton::Left), edge + by),
            (MouseEventKind::Up(MouseButton::Left), edge + by),
        ] {
            let event =
                MouseEvent { kind, column: col.floor() as u16, row: row.floor() as u16, modifiers: KeyModifiers::NONE };
            h.editor.handle_tiled_mouse_precise(event, col, row, 0);
        }
    };
    let show = |h: &mut Harness, name: &str| h.eval(&format!("(eseq.views/show-view \"{name}\")"));

    show(&mut h, "x");
    let start = width(&mut h).2;
    drag(&mut h, 12.0);
    let in_x = width(&mut h).2;
    assert!(in_x > start + 6.0, "the drag widened the sidebar: {start} -> {in_x}");
    show(&mut h, "y");
    assert_eq!(width(&mut h).2, in_x, "tab y has the width dragged in tab x");
    drag(&mut h, -22.0);
    let in_y = width(&mut h).2;
    assert!(in_y < in_x - 2.0, "the drag narrowed the sidebar: {in_x} -> {in_y}");
    show(&mut h, "x");
    assert_eq!(width(&mut h).2, in_y, "tab x has the width dragged in tab y");
    show(&mut h, "main");
    assert_eq!(width(&mut h).2, in_y, "and so has Main");
}

/// Right-clicking an empty clip slot on an instrument/MIDI track offers
/// "Insert empty clip" alongside "Paste", inserting an empty pattern at that
/// slot with the track's sound (and no leaked step p-locks), focusing it for
/// editing, and supporting undo/redo.
#[test]
fn empty_slot_context_menu_inserts_empty_clip_for_instrument_tracks() {
    let mut h = distro();
    // Seed step content and an effect step p-lock on Pattern 1 so we verify
    // the inserted empty clip starts clean while keeping the track's device.
    h.app.state.toggle_step_and_clear_plocks(0, 0);
    h.add_effect(0, "Filter");
    h.app.state.pattern.effect_chains[0][0].plocks.set(0, 0, 0.25);
    h.app.set_arrangement_view_visible(false);
    render(&mut h);

    let cells_before = h.app.state.track_pattern_cells(0);
    assert_eq!(cells_before.len(), 1, "track 0 starts with Pattern 1");
    let orig_pid = cells_before[0].pattern_id;

    // Right-click empty slot row 2 on track 0 via its rendered widget callback.
    let (tree, _) = h.buffer_tree("*mixer*");
    let layout = eseqlisp::layout::LayoutEngine::new(200, 44, 0.5)
        .layout(&tree)
        .expect("mixer layout before right-click");
    let empty_slot = keyed(&layout, "pattern-clip-slot-0-2")
        .expect("empty slot at row 2 on track 0")
        .clone();
    assert!(
        empty_slot.rect.width.is_finite()
            && empty_slot.rect.width > 0.0
            && empty_slot.rect.height.is_finite()
            && empty_slot.rect.height > 0.0,
        "empty slot should have finite nonzero rect: {:?}",
        empty_slot.rect
    );
    let on_right_click = empty_slot
        .props
        .get("on-right-click")
        .expect("empty slot on-right-click")
        .clone();
    let event = h.eval("(dict :at (dict :col 10 :row 8))");
    h.editor
        .runtime_mut()
        .invoke(on_right_click, vec![event])
        .expect("invoke empty slot right-click");
    render(&mut h);

    // The open context menu must lay out both Insert empty clip and Paste with
    // finite nonzero geometry.
    let (menu_tree, _) = h.buffer_tree("*mixer*");
    let menu_layout = eseqlisp::layout::LayoutEngine::new(200, 44, 0.5)
        .layout(&menu_tree)
        .expect("mixer layout with menu open");
    let insert_item = keyed(&menu_layout, "clip-pad-menu-insert-empty")
        .expect("Insert empty clip menu item")
        .clone();
    let paste_item = keyed(&menu_layout, "clip-pad-menu-paste")
        .expect("Paste menu item")
        .clone();
    for (label, node) in [("insert-empty", &insert_item), ("paste", &paste_item)] {
        assert!(
            node.rect.width.is_finite()
                && node.rect.width > 0.0
                && node.rect.height.is_finite()
                && node.rect.height > 0.0,
            "{label} menu item should have finite nonzero rect: {:?}",
            node.rect
        );
    }

    // Select "Insert empty clip".
    let on_select = insert_item
        .props
        .get("on-select")
        .expect("insert-empty on-select")
        .clone();
    h.editor
        .runtime_mut()
        .invoke(on_select, vec![Value::Nil])
        .expect("invoke Insert empty clip");
    render(&mut h);

    assert_eq!(
        h.eval("(let ((m eseq.mixer/clip-pad-menu)) m.open)"),
        Value::Bool(false),
        "menu closes after selecting Insert empty clip"
    );

    let cells_after = h.app.state.track_pattern_cells(0);
    assert_eq!(cells_after.len(), 2, "track 0 now has 2 pattern clips");
    let inserted = cells_after
        .iter()
        .find(|c| c.pattern_id != orig_pid)
        .expect("newly inserted clip");
    assert_eq!(inserted.slot, Some(2), "inserted clip lands in clicked row 2");
    assert!(!inserted.active_effective, "inserting does not launch or replace the active clip");
    assert!(
        cells_after
            .iter()
            .any(|c| c.pattern_id == orig_pid && c.active_effective),
        "original Pattern 1 remains active"
    );

    // Verify empty sequence + preserved device chain + cleared step p-locks.
    let inserted_data = h
        .app
        .state
        .with_project_scenes(|scenes| scenes.track_pools[0].get(inserted.pattern_id))
        .expect("inserted pattern data");
    assert!(
        inserted_data.track_bits.iter().all(|&w| w == 0),
        "inserted clip has no active steps"
    );
    assert!(
        inserted_data.chord_snapshot.steps.iter().all(|s| s.is_empty()),
        "inserted clip has no chord notes"
    );
    let orig_data = h
        .app
        .state
        .with_project_scenes(|scenes| scenes.track_pools[0].get(orig_pid))
        .expect("original pattern data");
    assert!(
        inserted_data.effect_slots[0].num_params > 0
            && inserted_data.effect_slots[0].defaults == orig_data.effect_slots[0].defaults,
        "inserted clip preserves the track's effect chain defaults"
    );
    assert!(
        !orig_data.effect_slots[0].plocks.is_empty(),
        "original Pattern 1 keeps its step p-lock"
    );
    assert!(
        inserted_data.effect_slots[0].plocks.is_empty(),
        "inserted clip clears step p-locks from the template sound"
    );

    // Selection and piano-roll edit focus point at the new clip.
    assert_eq!(
        *h.shared.active_delete_target.lock().unwrap(),
        Some(crate::ActiveDeleteTarget::TrackPattern {
            track: 0,
            pattern_id: inserted.pattern_id,
        })
    );
    assert_eq!(
        h.app.track_edit_focus(0),
        sequencer::app::focus::EditFocus::Pattern {
            track: 0,
            pattern: inserted.pattern_id,
        }
    );

    // Re-inserting into an already-occupied slot fails without clobbering.
    assert!(
        h.app.insert_empty_pattern_clip(0, Some(2)).is_err(),
        "occupied slot must reject Insert empty clip"
    );
    assert_eq!(h.app.state.track_pattern_cells(0).len(), 2);

    // Undo removes the inserted clip; redo restores it at slot 2.
    assert!(matches!(
        sequencer::app::edit::undo(&mut h.app),
        sequencer::app::history::HistoryReplay::Applied(_)
    ));
    let cells_undone = h.app.state.track_pattern_cells(0);
    assert_eq!(cells_undone.len(), 1);
    assert_eq!(cells_undone[0].pattern_id, orig_pid);

    assert!(matches!(
        sequencer::app::edit::redo(&mut h.app),
        sequencer::app::history::HistoryReplay::Applied(_)
    ));
    let cells_redone = h.app.state.track_pattern_cells(0);
    assert_eq!(cells_redone.len(), 2);
    let redone = cells_redone
        .iter()
        .find(|c| c.pattern_id == inserted.pattern_id)
        .expect("redo restores same clip id");
    assert_eq!(redone.slot, Some(2));
}

/// Empty slots on audio tracks keep only Paste (no Insert empty clip), and
/// the host rejects inserting an empty MIDI/pattern clip onto an audio track.
#[test]
fn empty_slot_context_menu_omits_insert_empty_clip_for_audio_tracks() {
    let mut h = distro();
    let audio_track = h.app.add_audio_track().expect("add audio track");
    render(&mut h);

    let (tree, _) = h.buffer_tree("*mixer*");
    let layout = eseqlisp::layout::LayoutEngine::new(200, 44, 0.5)
        .layout(&tree)
        .expect("mixer layout");
    let empty_slot = keyed(&layout, &format!("audio-clip-slot-{audio_track}-1"))
        .expect("empty audio clip slot at row 1")
        .clone();
    let on_right_click = empty_slot
        .props
        .get("on-right-click")
        .expect("audio empty slot on-right-click")
        .clone();
    let event = h.eval("(dict :at (dict :col 10 :row 8))");
    h.editor
        .runtime_mut()
        .invoke(on_right_click, vec![event])
        .expect("invoke audio empty slot right-click");
    render(&mut h);

    let (menu_tree, _) = h.buffer_tree("*mixer*");
    let menu_layout = eseqlisp::layout::LayoutEngine::new(200, 44, 0.5)
        .layout(&menu_tree)
        .expect("mixer layout with audio menu open");
    let paste_item = keyed(&menu_layout, "audio-clip-menu-paste")
        .expect("audio empty slot still offers Paste");
    assert!(
        paste_item.rect.width.is_finite()
            && paste_item.rect.width > 0.0
            && paste_item.rect.height.is_finite()
            && paste_item.rect.height > 0.0
    );
    assert!(
        keyed(&menu_layout, "clip-pad-menu-insert-empty").is_none(),
        "audio empty slot must not offer Insert empty clip"
    );
    assert!(
        h.app.insert_empty_pattern_clip(audio_track, Some(1)).is_err(),
        "host rejects inserting an empty pattern clip on an audio track"
    );
}

#[test]
fn scoped_mixer_panel_auto_scrolls_on_scene_and_tab_switch_and_rack_scroll_autohides() {
    let mut h = distro();
    let (gid, _) = h
        .app
        .create_drum_rack_recorded(Some("Synths".into()))
        .expect("create drum rack");
    let pad_track = h
        .app
        .graph_controller()
        .add_blank_sampler_track()
        .expect("pad track");
    h.app
        .assign_rack_pad_track_recorded(
            gid,
            sequencer::sequencer::DRUM_RACK_FIRST_PAD_NOTE,
            pad_track,
        )
        .expect("assign rack pad");
    h.app
        .convert_rack_to_clips_recorded(gid)
        .expect("convert rack to clips");
    h.share_buses_and_groups();
    render(&mut h);

    // Clone 18 more scenes (19 scenes total: rows 0..18) so the clip list overflows.
    for _ in 0..18 {
        h.command("clone-pattern", Value::Nil);
    }
    h.share_buses_and_groups();
    h.eval("(host-command \"switch-pattern\" (dict :idx 0 :quantize \"off\" :now true))");
    render(&mut h);

    // Create an added mixer panel scoped to the drum rack, with clips shown,
    // mounted in its own custom tab.
    let (id, buffer) = create(&mut h);
    h.eval(&format!("(alez.mixer.kind/set-scope! (instance-ref {id}) {gid})"));
    h.eval("(setopt eseq.seq-layout/views-rail true)");
    h.eval(&format!(
        "(eseq.views/add-view \"synths-tab\" \"Synths\" (list :rows 0.4 \"*sequencer*\" 0.6 \"{buffer}\"))"
    ));
    h.eval("(eseq.views/show-view \"synths-tab\")");
    render(&mut h);
    h.editor.refresh_runtime_side_effects();

    // Build a frame where the mixer panel tile has realistic height (~20 rows)
    // so the 19-row clip list overflows and requires scrolling.
    h.editor.runtime_mut().set_layout_aspect(2.0);
    let frame0 = eseqlisp::frame::build_tiled_render_frame_borderless(&mut h.editor, 180, 60);
    let panel0 = frame0
        .tiles
        .iter()
        .find(|t| t.frame.buffer_name == buffer)
        .expect("mixer panel tile in custom tab");
    let layout0 = panel0.frame.widget_layout.as_deref().expect("panel layout");

    // 1. Rack clip scroll uses `:scrollbar :auto` (not always visible) and `:edge-fade false`.
    let rack_scroll = keyed(layout0, &format!("/rack-clip-scroll-{gid}")).unwrap_or_else(|| {
        panic!(
            "missing /rack-clip-scroll-{gid} in tile.rect={:?} layout.rect={:?}",
            panel0.rect, layout0.rect
        );
    });
    assert_eq!(
        rack_scroll.props.get("scrollbar"),
        Some(&Value::Keyword("auto".into())),
        "rack clip scroll must auto-hide scrollbar"
    );
    assert_eq!(
        rack_scroll.props.get("edge-fade"),
        Some(&Value::Bool(false)),
        "rack clip scroll should disable edge fade like clip slot lists"
    );

    // 2. Member track clip scroll uses this mixer panel's own per-instance scroll group.
    let member_scroll = keyed(layout0, &format!("/pattern-clip-slots-{pad_track}"))
        .expect("member track pattern-clip-slots scroll");
    let expected_group = format!("mixer-clip-slots-{id}");
    assert_eq!(
        member_scroll.props.get("scroll-group"),
        Some(&Value::String(expected_group)),
        "added mixer panel must use its own scroll group rather than colliding with *mixer*"
    );

    // 3. Switching to scene 17 while on the custom tab auto-scrolls the scoped mixer panel
    //    so row 17's active clip is fully inside the member track's scroll viewport.
    h.eval("(host-command \"switch-pattern\" (dict :idx 17 :quantize \"off\" :now true))");
    render(&mut h);
    h.editor.refresh_runtime_side_effects();
    let frame17 = eseqlisp::frame::build_tiled_render_frame_borderless(&mut h.editor, 180, 60);
    let panel17 = frame17
        .tiles
        .iter()
        .find(|t| t.frame.buffer_name == buffer)
        .expect("mixer panel tile after scene 17");
    let layout17 = panel17.frame.widget_layout.as_deref().expect("panel layout 17");
    let scroll17 = keyed(layout17, &format!("/pattern-clip-slots-{pad_track}")).unwrap();
    let state17 = eseqlisp::widget_render::scroll::get_scroll_state(
        eseqlisp::widget_render::scroll::scroll_state_key(scroll17),
    );
    let slot17 = keyed(layout17, &format!("/pattern-clip-slot-{pad_track}-17"))
        .expect("row 17 clip slot");
    let top17 = slot17.rect.row - scroll17.rect.row;
    let bot17 = top17 + slot17.rect.height;
    assert!(
        state17.offset_y > 0.0,
        "scoped mixer panel must scroll down to reveal row 17: {state17:?}"
    );
    assert!(
        top17 >= state17.offset_y - 0.05
            && bot17 <= state17.offset_y + state17.viewport_height + 0.05,
        "row 17 [{top17}, {bot17}] must be fully visible in scoped panel [{}, {}]",
        state17.offset_y,
        state17.offset_y + state17.viewport_height
    );

    // 4. Switch to Main, switch back to scene 0 there, then switch back to the custom tab:
    //    the custom tab's view-shown hook must reveal row 0 on return!
    h.eval("(eseq.views/show-view \"main\")");
    render(&mut h);
    h.eval("(host-command \"switch-pattern\" (dict :idx 0 :quantize \"off\" :now true))");
    render(&mut h);
    let _ = eseqlisp::frame::build_tiled_render_frame_borderless(&mut h.editor, 180, 60);

    h.eval("(eseq.views/show-view \"synths-tab\")");
    render(&mut h);
    h.editor.refresh_runtime_side_effects();
    let frame_back = eseqlisp::frame::build_tiled_render_frame_borderless(&mut h.editor, 180, 60);
    let panel_back = frame_back
        .tiles
        .iter()
        .find(|t| t.frame.buffer_name == buffer)
        .expect("mixer panel tile on return to custom tab");
    let layout_back = panel_back.frame.widget_layout.as_deref().unwrap();
    let scroll_back = keyed(layout_back, &format!("/pattern-clip-slots-{pad_track}")).unwrap();
    let state_back = eseqlisp::widget_render::scroll::get_scroll_state(
        eseqlisp::widget_render::scroll::scroll_state_key(scroll_back),
    );
    let slot0 = keyed(layout_back, &format!("/pattern-clip-slot-{pad_track}-0"))
        .expect("row 0 clip slot");
    let top0 = slot0.rect.row - scroll_back.rect.row;
    let bot0 = top0 + slot0.rect.height;
    assert!(
        top0 >= state_back.offset_y - 0.05
            && bot0 <= state_back.offset_y + state_back.viewport_height + 0.05,
        "returning to custom tab after scene 0 switch must reveal row 0 [{top0}, {bot0}] in [{}, {}]",
        state_back.offset_y,
        state_back.offset_y + state_back.viewport_height
    );
}
