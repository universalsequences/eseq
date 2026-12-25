//! The Spore kind (`content/packages/alez.spore`): a joystick module owning one
//! scene-scoped project macro per quadrant. Dragging the orb drives the
//! quadrant it is in with its distance from the centre and the others with 0;
//! letting go springs the orb home with a jiggle (the kind's `:on-tick`), the
//! quadrants following it down to 0.

use super::views::distro;
use super::*;
use crate::values::map_value;

fn render(h: &mut Harness) {
    h.drain();
    h.sync();
    h.show_all();
}

fn create_spore(h: &mut Harness) -> (u64, String) {
    h.eval("(import alez.spore.kind)");
    let before = crate::host_commands::instances::instance_ids(&h.app);
    h.command(
        "instance-create",
        map_value([("kind", Value::String("alez/spore:spore".to_string()))]),
    );
    let created = crate::host_commands::instances::instance_ids(&h.app);
    let id = *created.difference(&before).next().expect("a spore instance");
    // Drain the :on-create macro-ensure commands and render twice so kinds sync.
    render(h);
    render(h);
    (id, sequencer::lisp_host::instance_view_buffer_name("spore", "spore 1"))
}

/// The instance's quadrant macro values, quadrant 1 (up right) first.
fn quadrant_values(h: &Harness, inst_id: u64) -> Vec<(String, f32)> {
    (1..=4)
        .map(|n| {
            let key = format!("instance/{inst_id}/q-{n}");
            let m = h
                .app
                .macro_engine
                .macros()
                .iter()
                .find(|m| m.owner_instance_id == Some(inst_id) && m.key.as_deref() == Some(key.as_str()))
                .unwrap_or_else(|| panic!("missing quadrant macro {key}"));
            (m.name.clone(), m.value)
        })
        .collect()
}

fn pointer(h: &mut Harness, inst_id: u64, phase: &str, x: f64, y: f64) {
    h.eval(&format!(
        "(alez.spore.kind/spore-pointer (instance-ref {inst_id}) (dict :phase :{phase} :x {x} :y {y}))"
    ));
    render(h);
}

/// Run the UI frames after a release until the spore's `:on-tick` sleeps
/// (at most `frames` frames of 1/60 s), rendering after each so the
/// macro writes land. Returns each frame's quadrant values.
fn settle(h: &mut Harness, inst_id: u64, frames: usize) -> Vec<Vec<f32>> {
    let t0 = std::time::Instant::now();
    let mut history = Vec::new();
    for frame in 0..frames {
        let now = t0 + std::time::Duration::from_secs_f64(frame as f64 / 60.0);
        let ran = h.editor.runtime_mut().run_instance_ticks(now);
        render(h);
        history.push(quadrant_values(h, inst_id).into_iter().map(|(_, v)| v).collect());
        if !ran && !h.editor.runtime().instance_ticks_active() {
            break;
        }
    }
    history
}

#[test]
fn spore_kind_owns_one_scene_scoped_macro_per_quadrant_with_a_laid_out_panel() {
    let mut h = distro();
    let (inst_id, buffer) = create_spore(&mut h);

    let names: Vec<_> = quadrant_values(&h, inst_id).into_iter().map(|(name, _)| name).collect();
    assert_eq!(names, ["Up Right", "Up Left", "Down Left", "Down Right"]);
    for n in 1..=4 {
        let key = format!("instance/{inst_id}/q-{n}");
        let m = h.app.macro_engine.macros().iter()
            .find(|m| m.key.as_deref() == Some(key.as_str())).unwrap();
        assert_eq!(m.scene_slot.as_deref(), Some(format!("%instance/{inst_id}/q-{n}")).as_deref());
    }

    h.eval(&format!("(set-layout (list :buf \"{buffer}\" :hide-status true))"));
    h.editor.set_layout_viewport(140, 44);
    let id = h.editor.buffers.iter().find(|b| b.name == buffer).expect("spore buffer").id;
    h.editor.set_active_buffer(id);
    render(&mut h);
    let layout = h.editor.widget_layout().expect("layout");
    assert_laid_out(find_debug(&layout, "spore-orb").expect("the orb"), "spore orb");
    for n in 1..=4 {
        assert_laid_out(find_debug(&layout, &format!("spore-quadrant-{n}")).expect("card"), "quadrant card");
        assert_laid_out(find_debug(&layout, &format!("spore-quadrant-map-{n}")).expect("map"), "map button");
    }
}

/// The controls icon hides the knobs and the mapping toggle: the spore alone
/// fills the panel, and the icon stays to bring them back.
#[test]
fn hiding_the_controls_leaves_the_spore_filling_the_panel() {
    let mut h = distro();
    let (inst_id, buffer) = create_spore(&mut h);
    h.eval(&format!("(set-layout (list :buf \"{buffer}\" :hide-status true))"));
    h.editor.set_layout_viewport(140, 44);
    let id = h.editor.buffers.iter().find(|b| b.name == buffer).expect("spore buffer").id;
    h.editor.set_active_buffer(id);
    render(&mut h);
    let layout = h.editor.widget_layout().expect("layout");
    let shown_height = find_debug(&layout, "spore-orb").expect("the orb").rect.height;
    let icon = find_debug(&layout, "spore-toggle-controls").expect("the controls icon");
    assert!(icon.props.contains_key("on-click"), "the icon toggles");

    h.eval(&format!("(let ((s (instance-ref {inst_id}))) (set! s.hide-knobs true))"));
    render(&mut h);
    render(&mut h);
    let layout = h.editor.widget_layout().expect("layout");
    let orb = find_debug(&layout, "spore-orb").expect("the orb");
    assert_laid_out(orb, "spore orb");
    assert!(orb.rect.height > shown_height, "the spore fills the panel: {:?} vs {shown_height}", orb.rect);
    assert_laid_out(find_debug(&layout, "spore-toggle-controls").expect("icon stays"), "controls icon");
    for gone in ["spore-quadrant-1", "spore-quadrant-map-1", "spore-toggle-mappings"] {
        assert!(find_debug(&layout, gone).is_none(), "{gone} hidden");
    }
}

#[test]
fn dragging_the_orb_drives_only_its_quadrant_and_release_springs_back_to_zero() {
    let mut h = distro();
    let (inst_id, _buffer) = create_spore(&mut h);
    let value = |h: &Harness, n: usize| quadrant_values(h, inst_id)[n - 1].1;

    // Grab at the centre; drag up and to the right (shader y points down) past
    // full reach: up right is fully on, the rest off.
    pointer(&mut h, inst_id, "down", 0.0, 0.0);
    pointer(&mut h, inst_id, "drag", 0.6, -0.45);
    assert!((value(&h, 1) - 1.0).abs() < 1e-4, "{:?}", quadrant_values(&h, inst_id));
    for n in 2..=4 {
        assert_eq!(value(&h, n), 0.0, "{:?}", quadrant_values(&h, inst_id));
    }

    // Halfway out toward down left: that quadrant at about half, up right
    // back to 0.
    let half = 0.13 / 0.4706;
    pointer(&mut h, inst_id, "drag", -half * 0.6, half * 0.8);
    assert!((value(&h, 3) - 0.5).abs() < 0.01, "{:?}", quadrant_values(&h, inst_id));
    assert_eq!(value(&h, 1), 0.0);

    // Letting go: the orb springs home and overshoots (a jiggle), so the
    // opposite quadrant (up right) lights on the way; then everything
    // settles to 0 and the tick goes to sleep.
    pointer(&mut h, inst_id, "up", -half * 0.6, half * 0.8);
    assert!((value(&h, 3) - 0.5).abs() < 0.01, "release starts where the orb is");
    let history = settle(&mut h, inst_id, 240);
    assert!(history.len() < 240, "the spring settles and the tick sleeps");
    assert!(history.iter().any(|v| v[0] > 0.05), "overshoot jiggles into up right");
    assert!(history[1][2] < 0.5, "down left falls as the orb returns");
    assert_eq!(history.last().unwrap(), &vec![0.0; 4]);
    assert!(!h.editor.runtime().instance_ticks_active());
}

#[test]
fn a_spore_added_after_new_project_gets_its_macros_and_its_view() {
    let mut h = distro();
    let (_first, _) = create_spore(&mut h);
    h.command("new-project", Value::Nil);
    // What the app's reactive tick does when the instance list is replaced
    // (crates/sequencer/src/ui/reactive_tick.rs): fresh records and views.
    sequencer::lisp_host::drop_all_instance_records(h.editor.runtime_mut());
    sequencer::lisp_host::sync_instance_records(h.editor.runtime_mut(), &h.app.instances);
    crate::host_commands::instances::sync_instance_views(&mut h.editor, &h.app.instances, true);
    render(&mut h);
    render(&mut h);
    assert!(
        h.app.macro_engine.macros().is_empty(),
        "new-project must clear the old project's macros, left {:?}",
        h.app.macro_engine.macros().iter().map(|m| &m.name).collect::<Vec<_>>()
    );

    let before = crate::host_commands::instances::instance_ids(&h.app);
    h.command(
        "instance-create",
        map_value([("kind", Value::String("alez/spore:spore".to_string()))]),
    );
    let created = crate::host_commands::instances::instance_ids(&h.app);
    let second = *created.difference(&before).next().expect("a second spore instance");
    render(&mut h);
    render(&mut h);
    let owned = h.app.macro_engine.macros().iter().filter(|m| m.owner_instance_id == Some(second)).count();
    let buffers: Vec<_> = h.editor.buffers.iter().map(|b| b.name.clone()).collect();
    assert_eq!(owned, 4, "the second spore's quadrant macros");
    let buffer = buffers.iter().find(|name| name.starts_with("*spore")).expect("a spore view buffer").clone();
    let (tree, _) = h.buffer_tree(&buffer);
    assert!(super::views::widget_keyed(&tree, &format!("spore-orb-{second}")).is_some(),
        "the second spore's panel renders its orb");
}

#[test]
fn shift_pins_a_quadrant_while_the_orb_drives_another() {
    let mut h = distro();
    let (inst_id, _buffer) = create_spore(&mut h);
    let values = |h: &Harness| quadrant_values(h, inst_id).into_iter().map(|(_, v)| v).collect::<Vec<_>>();
    let modifiers = |h: &mut Harness, shift: bool| {
        h.eval(&format!(
            "(alez.spore.kind/spore-pointer (instance-ref {inst_id}) (dict :phase :modifiers :shift {shift}))"
        ));
        render(h);
    };

    // Drags say :shift false throughout, as the app reported them before
    // drags carried live modifiers: the pin must come from the Shift key
    // events alone, not from what the pointer was holding at the press.
    // Up right at full reach, then Shift with the pointer still: pinned.
    pointer(&mut h, inst_id, "down", 0.0, 0.0);
    pointer(&mut h, inst_id, "drag", 0.6, -0.45);
    modifiers(&mut h, true);
    // Drag to halfway down left: the pin keeps up right on.
    let half = 0.13 / 0.4706;
    h.eval(&format!(
        "(alez.spore.kind/spore-pointer (instance-ref {inst_id}) (dict :phase :drag :x {} :y {} :shift false))",
        -half * 0.6, half * 0.8
    ));
    render(&mut h);
    let v = values(&h);
    assert!((v[0] - 1.0).abs() < 1e-4 && (v[2] - 0.5).abs() < 0.01 && v[1] == 0.0 && v[3] == 0.0, "{v:?}");

    // Releasing Shift lifts the pin: back to the orb's quadrant alone.
    modifiers(&mut h, false);
    let v = values(&h);
    assert!(v[0] == 0.0 && (v[2] - 0.5).abs() < 0.01, "{v:?}");

    // Shift again pins the current spot (down left, half); dragging back up
    // right with Shift held plays both; letting go clears everything.
    modifiers(&mut h, true);
    h.eval(&format!(
        "(alez.spore.kind/spore-pointer (instance-ref {inst_id}) (dict :phase :drag :x 0.6 :y -0.45 :shift false))"
    ));
    render(&mut h);
    let v = values(&h);
    assert!((v[0] - 1.0).abs() < 1e-4 && (v[2] - 0.5).abs() < 0.01, "{v:?}");
    pointer(&mut h, inst_id, "up", 0.0, 0.0);
    settle(&mut h, inst_id, 240);
    assert_eq!(values(&h), vec![0.0; 4]);
}

/// Main's layout is built, not kept: a panel docked into it is a buffer
/// name in eseq.seq-layout/main-docked, laid out right of the step tile.
#[test]
fn a_spore_docks_into_main_beside_the_step_sequencer_and_undocks_on_close() {
    let mut h = distro();
    let (_id, buffer) = create_spore(&mut h);
    let fmt = |v: &Value| eseqlisp::vm::format_lisp_value(v);
    // As a tile (the step tile's tab list names it too, as a tab).
    let tile = format!("(:buf \"{buffer}\"");
    h.eval("(eseq.views/show-view \"main\")");
    h.eval(&format!("(eseq.views/dock-buffer-in-main \"{buffer}\" true)"));
    render(&mut h);

    let spec = fmt(&h.eval("eseq.seq-layout/main-layout-spec"));
    // The step tile shows the sequencer again, the spore in a column after it.
    let step = spec.find("(:buf \"*sequencer*\"").unwrap_or_else(|| panic!("the step tile shows *sequencer*: {spec}"));
    let docked = spec.find(&format!("(:buf \"{buffer}\"")).unwrap_or_else(|| panic!("{buffer} not in Main's layout: {spec}"));
    assert!(docked > step, "the dock column comes after the step tile: {spec}");
    assert_eq!(spec.matches(&format!("(:buf \"{buffer}\"")).count(), 1, "shown once: {spec}");
    let shown = fmt(&h.eval("(view-buffers \"main\")"));
    assert!(shown.contains(&buffer), "Main's tiles show it: {shown}");

    // A relayout (what selecting a track or opening a panel does) keeps it.
    h.eval("(eseq.seq-layout/refresh-current-layout)");
    render(&mut h);
    assert!(fmt(&h.eval("eseq.seq-layout/main-layout-spec")).contains(&tile));

    // It is saved with the project's views and comes back on open.
    h.eval("(def spore-test-saved-views (eseq.views/saved-state))");
    h.eval("(eseq.views/restore-state nil)");
    render(&mut h);
    assert!(!fmt(&h.eval("eseq.seq-layout/main-layout-spec")).contains(&tile), "a new project starts undocked");
    h.eval("(eseq.views/restore-state spore-test-saved-views)");
    render(&mut h);
    assert!(fmt(&h.eval("eseq.seq-layout/main-layout-spec")).contains(&tile), "restored with the project");

    // Closing its tile in Main undocks it.
    h.eval(&format!("(eseq.views/close-tile \"{buffer}\")"));
    render(&mut h);
    assert!(!fmt(&h.eval("eseq.seq-layout/main-layout-spec")).contains(&tile));
    assert_eq!(fmt(&h.eval("eseq.seq-layout/main-docked")), "()");
}

/// A module's tile that lands among Main's tiles some other way than its
/// tab (the editor docking a tile dropped on the sequencer's edge leaves it
/// in Main's tree, outside the factory layout) joins the dock, so the next
/// relayout keeps it instead of dropping it.
#[test]
fn a_module_tile_dropped_among_mains_tiles_joins_the_dock() {
    let mut h = distro();
    let (_id, buffer) = create_spore(&mut h);
    h.eval("(eseq.views/show-view \"main\")");
    h.eval("(eseq.seq-step-tabs/seq-select-main-step-tab-by-buffer \"*sequencer*\")");
    render(&mut h);
    h.eval(&format!("(split-window-right \"{buffer}\")"));
    h.eval("(run-hook \"view-tiles-changed\")");
    render(&mut h);
    let docked = eseqlisp::vm::format_lisp_value(&h.eval("eseq.seq-layout/main-docked"));
    assert_eq!(docked, format!("(\"{buffer}\")"));
    h.eval("(eseq.seq-layout/refresh-current-layout)");
    render(&mut h);
    let spec = eseqlisp::vm::format_lisp_value(&h.eval("eseq.seq-layout/main-layout-spec"));
    assert!(spec.contains(&format!("(:buf \"{buffer}\"")), "kept through a relayout: {spec}");
}

/// The mixer's tile in Main's tree while the spec no longer has it (the
/// arrangement just hid it, or is handing it back) is a layout still
/// landing, not a drop: it must not join the dock, which would show a
/// second mixer right of the step sequencer once the session view returns.
#[test]
fn a_core_panel_out_of_step_with_mains_spec_is_not_docked() {
    let mut h = distro();
    let fmt = |v: &Value| eseqlisp::vm::format_lisp_value(v);
    h.eval("(eseq.views/show-view \"main\")");
    render(&mut h);
    assert!(fmt(&h.eval("(view-buffers \"main\")")).contains("*mixer*"), "the mixer starts shown");
    // The spec moves on without the mixer; the tiles have not caught up.
    h.eval("(set! eseq.seq-core-state/mixer-panel-visible false)");
    h.eval("(set! eseq.seq-layout/main-layout-spec (eseq.seq-layout/lower-panel-layout-spec \"*fx*\" 0.33 11.5 11.5))");
    h.eval("(run-hook \"view-tiles-changed\")");
    assert_eq!(fmt(&h.eval("eseq.seq-layout/main-docked")), "()");
    // A mixer docked by an older build is not drawn twice while the
    // factory layout shows it.
    h.eval("(set! eseq.seq-core-state/mixer-panel-visible true)");
    h.eval("(eseq.seq-layout/restore-main-docked! (list \"*mixer*\"))");
    h.eval("(eseq.seq-layout/refresh-current-layout)");
    render(&mut h);
    let spec = fmt(&h.eval("eseq.seq-layout/main-layout-spec"));
    assert_eq!(spec.matches("(:buf \"*mixer*\"").count(), 1, "one mixer: {spec}");
}

/// Main's layout is rebuilt on every transport toggle; a docked tile the
/// user arranged keeps its place relative to the factory tiles through
/// that, falls back to the column while its neighbour is hidden, returns
/// when it shows again, and is saved with the project.
#[test]
fn an_arranged_docked_tile_survives_relayouts_and_hidden_neighbours() {
    arranged_docked_tile_survives(false);
}

#[test]
fn an_arranged_docked_tile_survives_relayouts_with_the_views_rail() {
    arranged_docked_tile_survives(true);
}

fn arranged_docked_tile_survives(rail: bool) {
    let mut h = distro();
    if rail {
        h.eval("(setopt eseq.seq-layout/views-rail true) (eseq.seq-layout/refresh-current-layout)");
        render(&mut h);
    }
    let fmt = |v: &Value| eseqlisp::vm::format_lisp_value(v);
    let (_id, buffer) = create_spore(&mut h);
    h.eval("(eseq.views/show-view \"main\")");
    h.eval("(eseq.seq-step-tabs/seq-select-main-step-tab-by-buffer \"*sequencer*\")");
    h.eval(&format!("(eseq.views/dock-buffer-in-main \"{buffer}\" true)"));
    render(&mut h);
    let below_mixer = format!("(:rows 0.6 \"*mixer*\" 0.4 \"{buffer}\")");
    // The user drags it under the mixer: the tree changes, the spec not.
    h.eval(&format!(
        "(def spore-test-under-mixer (lambda (s)
           (if (and (list? s) (= (first s) :buf) (= (nth s 1) \"*mixer*\"))
             (list :rows 0.6 s 0.4 \"{buffer}\")
             (if (and (list? s) (not (= (first s) :buf)))
               (map spore-test-under-mixer
                    (filter (lambda (c) (not (and (list? c) (= (first c) :buf) (= (nth c 1) \"{buffer}\")))) s))
               s))))"
    ));
    h.eval(&format!(
        "(set-layout (eseq.seq-layout/with-views-rail (spore-test-under-mixer
           (eseq.seq-layout/lower-panel-layout-spec \"*fx*\" 0.33 11.5 11.5))))"
    ));
    render(&mut h);
    let tree = fmt(&h.eval("(view-arrangement \"main\")"));
    assert!(tree.contains(&below_mixer), "set up under the mixer: {tree}");
    // Any relayout (the sidebar toggle here) keeps it there.
    h.eval("(eseq.seq-layout/refresh-current-layout)");
    render(&mut h);
    let tree = fmt(&h.eval("(view-arrangement \"main\")"));
    assert!(tree.contains(&below_mixer), "kept through a relayout: {tree}");
    assert_eq!(
        fmt(&h.eval("eseq.seq-layout/main-dock-places")),
        format!("((\"{buffer}\" (\"*mixer*\") :below 0.4))")
    );
    // The mixer hidden: the spore goes to the column; shown: back under it.
    h.eval("(eseq.seq-panels/seq-toggle-mixer-panel)");
    render(&mut h);
    let tree = fmt(&h.eval("(view-arrangement \"main\")"));
    assert!(!tree.contains("*mixer*") && tree.contains(&buffer), "in the column: {tree}");
    h.eval("(eseq.seq-panels/seq-toggle-mixer-panel)");
    render(&mut h);
    let tree = fmt(&h.eval("(view-arrangement \"main\")"));
    assert!(tree.contains(&below_mixer), "back under the mixer: {tree}");
    // Saved and restored with the project.
    h.eval("(def spore-test-saved (eseq.views/saved-state))");
    h.eval("(eseq.views/restore-state nil)");
    render(&mut h);
    h.eval("(eseq.views/restore-state spore-test-saved)");
    render(&mut h);
    let tree = fmt(&h.eval("(view-arrangement \"main\")"));
    assert!(tree.contains(&below_mixer), "restored under the mixer: {tree}");
}

/// Main's tab menu offers Hide Title Bars like any view; it takes the
/// headers off the modules docked into Main.
#[test]
fn main_can_hide_its_docked_modules_title_bars() {
    let mut h = distro();
    h.eval("(setopt eseq.seq-layout/views-rail true) (eseq.seq-layout/refresh-current-layout)");
    render(&mut h);
    let fmt = |v: &Value| eseqlisp::vm::format_lisp_value(v);
    let (_id, buffer) = create_spore(&mut h);
    h.eval("(eseq.views/show-view \"main\")");
    h.eval(&format!("(eseq.views/dock-buffer-in-main \"{buffer}\" true)"));
    render(&mut h);
    let labels = fmt(&h.eval("(eseq.views/tab-menu-entries (eseq.views/find-view \"main\"))"));
    assert!(labels.contains("Hide Title Bars"), "{labels}");
    let headed = |h: &Harness| {
        let host = (h.editor.tile_root.content_leaf_ids().into_iter())
            .find(|id| h.editor.buffers[h.editor.tile_root.find_leaf(*id).unwrap().buffer_idx].name == buffer)
            .expect("the spore's tile in Main");
        h.editor.tile_root.header_of(host).is_some()
    };
    assert!(headed(&h), "headed at first");
    h.eval("(eseq.views/toggle-view-headers \"main\")");
    render(&mut h);
    assert!(!headed(&h), "the header is off");
    h.eval("(eseq.views/toggle-view-headers \"main\")");
    render(&mut h);
    assert!(headed(&h), "and back on");
}

/// A project's dock is restored before its modules' views exist (they come
/// up a tick later, one by one): each docked tile takes its saved place
/// as it arrives, and a tile arriving late does not reorder the others.
#[test]
fn docked_modules_arriving_after_a_restore_take_their_saved_places() {
    let mut h = distro();
    let fmt = |v: &Value| eseqlisp::vm::format_lisp_value(v);
    h.eval("(setopt eseq.seq-layout/views-rail true) (eseq.seq-layout/refresh-current-layout)");
    h.eval("(import alez.analyzer.kind)");
    render(&mut h);
    let analyzer = sequencer::lisp_host::instance_view_buffer_name("analyzer", "analyzer 1");
    let spore = sequencer::lisp_host::instance_view_buffer_name("spore", "spore 1");
    // Saved: the analyzer under the sequencer's row, the spore beside the
    // sequencer within it (placed in that order).
    h.eval(&format!(
        "(eseq.seq-layout/restore-main-docked!
           (list (list \"{analyzer}\" (list \"*sequencer*\") :below 0.2)
                 (list \"{spore}\" (list \"*sequencer*\") :right 0.35)))
         (eseq.seq-layout/refresh-current-layout)"
    ));
    render(&mut h);
    // Made here, a module opens in a tab of its own; a project's come up
    // while Main shows, so Main is shown again after each.
    create_spore(&mut h);
    h.eval("(eseq.views/show-view \"main\")");
    render(&mut h);
    h.command(
        "instance-create",
        map_value([("kind", Value::String("alez/analyzer:analyzer".to_string()))]),
    );
    h.eval("(eseq.views/show-view \"main\")");
    render(&mut h);
    render(&mut h);
    let tree = fmt(&h.eval("(view-arrangement \"main\")"));
    let nested = format!("(:rows 0.8 (:cols 0.65 \"*sequencer*\" 0.35 \"{spore}\") 0.2 \"{analyzer}\")");
    assert!(tree.contains(&nested), "both in their saved places: {tree}");
    assert_eq!(
        fmt(&h.eval("eseq.seq-layout/main-docked")),
        format!("(\"{analyzer}\" \"{spore}\")"),
        "the dock keeps its order"
    );
}

// ── The look (alez.spore.kit) ──────────────────────────────────────────────

const LOOK: &str = "spore-look";

fn package_source(file: &str) -> (std::path::PathBuf, String) {
    let path = sequencer::app_paths::app_paths()
        .factory_packages_dir()
        .join("alez.spore/src")
        .join(file);
    let text = std::fs::read_to_string(&path).expect("package source");
    (path, text)
}

fn look_shader() -> String {
    eseqlisp::widget_render::sdf_widget::sdf_widget_shader_source(LOOK).expect("the look's shader")
}

/// Hot-reload `file` of the package as if it had been saved with `from`
/// replaced by `to`.
fn reload_edited(h: &mut Harness, file: &str, from: &str, to: &str) -> eseqlisp::ReloadReport {
    let (path, text) = package_source(file);
    assert!(text.contains(from), "{file} has {from}");
    let overlay = eseqlisp::SourceOverlay {
        path: path.clone(),
        text: text.replacen(from, to, 1),
        dirty: true,
        revision: 1,
    };
    let started = std::time::Instant::now();
    let report = h.editor.runtime_mut().reload_paths_transactional(vec![path], vec![overlay]);
    eprintln!("reload of {file}: {:?}", started.elapsed());
    report
}

#[test]
fn editing_a_layer_or_the_look_rebuilds_the_running_spore() {
    let mut h = distro();
    create_spore(&mut h);
    let before = look_shader();

    // A layer lives in another module than the look that paints with it.
    let report = reload_edited(&mut h, "layers.lisp", "(* 5.1 noise)", "(* 6.125 noise)");
    assert!(report.success, "{:?}", report.diagnostics);
    assert!(!before.contains("6.125") && look_shader().contains("6.125"), "the layer edit reached the look");

    let report = reload_edited(&mut h, "orb.lisp", "   (spore/pin   :rate pin-rate)", "   spore/film");
    assert!(report.success, "{:?}", report.diagnostics);
    let layers = h.eval("(get (alez.spore.kit/look-named \"spore-look\") :layers)");
    assert_eq!(eseqlisp::vm::format_lisp_value(&layers), r#"("spore/halo" "spore/skin" "spore/glass" "spore/film")"#);
}

#[test]
fn a_broken_look_is_refused_and_the_running_one_stays() {
    let mut h = distro();
    create_spore(&mut h);
    let running = look_shader();
    for (from, to, complaint) in [
        // An option the layer does not take.
        (":fog fog", ":frog fog", "spore/glass has no option :frog"),
        // A name nothing binds, and a shape mismatch: only the GPU compiler
        // sees these.
        (":spin rim-spin", ":spin rim-spim", "rim_spim"),
        ("(reach     (length stick))", "(reach     (mix stick (vec3 1 2 3) 0.5))", "shader error"),
    ] {
        let report = reload_edited(&mut h, "orb.lisp", from, to);
        let said = report.diagnostics.join("\n");
        if complaint != "spore/glass has no option :frog" && !cfg!(target_os = "macos") {
            continue;
        }
        assert!(!report.success, "{to} is refused");
        assert!(said.contains(complaint), "{to}: {said}");
        assert_eq!(look_shader(), running, "{to}: the running look stays");
    }
    let report = reload_edited(&mut h, "orb.lisp", ":fog fog", ":fog 3.0625");
    assert!(report.success, "a good edit still lands: {:?}", report.diagnostics);
    assert!(look_shader().contains("3.0625"));
}

#[test]
fn turning_a_knob_feeds_the_shader_and_saving_writes_the_source() {
    let mut h = distro();
    let (inst_id, buffer) = create_spore(&mut h);
    h.eval(&format!("(set-layout (list :buf \"{buffer}\" :hide-status true))"));
    h.editor.set_layout_viewport(140, 60);
    let id = h.editor.buffers.iter().find(|b| b.name == buffer).expect("spore buffer").id;
    h.editor.set_active_buffer(id);
    h.eval(&format!("(let ((s (instance-ref {inst_id}))) (set! s.show-look true))"));
    render(&mut h);
    render(&mut h);
    let layout = h.editor.widget_layout().expect("layout");
    for name in ["spore-orb", "look-panel", "look-solo-0", "look-knob-goo", "look-knob-accent"] {
        assert_laid_out(find_debug(&layout, name).unwrap_or_else(|| panic!("no {name}")), name);
    }

    let dials = |h: &mut Harness| match h.eval("(alez.spore.kit/live \"spore-look\")") {
        Value::List(items) => items
            .iter()
            .map(|item| match &*item.borrow() {
                Value::Number(n) => *n,
                other => panic!("a dial is a number, not {other:?}"),
            })
            .collect::<Vec<f64>>(),
        other => panic!("dials: {other:?}"),
    };
    let before = dials(&mut h);
    let turn = "(let ((named (lambda (n) (first (filter (lambda (s) (= s.name n)) \
                (get (alez.spore.kit/look-named \"spore-look\") :knobs)))))) \
                (do (alez.spore.kit/set-knob! \"spore-look\" (named \"goo\") 0.4375) \
                    (alez.spore.kit/set-knob! \"spore-look\" (named \"accent\") (list 1 0.5 0 1))))";
    h.eval(turn);
    render(&mut h);
    let after = dials(&mut h);
    let moved = before.iter().zip(&after).filter(|(a, b)| a != b).count();
    assert_eq!((before.len(), moved), (after.len(), 4), "goo and accent's r, g, b");
    let layout = h.editor.widget_layout().expect("layout");
    let orb = find_debug(&layout, "spore-orb").expect("the orb");
    assert!(format!("{:?}", orb.props.get("look-dials")).contains("0.4375"), "the widget gets the dials");

    // Saving writes only those two defaults; the tweaks then become the look.
    let (_, source) = package_source("orb.lisp");
    let dir = tempfile::tempdir().expect("temp dir");
    let copy = dir.path().join("orb.lisp");
    std::fs::write(&copy, &source).expect("copy");
    let saved = h.eval(&format!(
        "(look-file-save \"{}\" \"spore-look\" (alez.spore.kit/edits \"spore-look\"))",
        copy.display()
    ));
    assert_eq!(saved, Value::Bool(true));
    let written = std::fs::read_to_string(&copy).expect("written");
    let changed: Vec<_> = source.lines().zip(written.lines()).filter(|(a, b)| a != b).map(|(_, b)| b).collect();
    assert_eq!(source.lines().count(), written.lines().count());
    assert_eq!(changed.len(), 2, "{changed:?}");
    assert!(changed[0].contains("(goo        0.4375"), "{changed:?}");
    assert!(changed[1].contains("(accent     (rgba 1.000 0.500 0.000 1.000)"), "{changed:?}");

    h.eval("(alez.spore.kit/adopt-tweaks! \"spore-look\")");
    render(&mut h);
    assert_eq!(dials(&mut h), after, "saving changes nothing on screen");
    assert_eq!(h.eval("(len (alez.spore.kit/edits \"spore-look\"))"), Value::Number(0.0));
}
