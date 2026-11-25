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
    h.eval(&format!("(let ((m (instance-ref {id}))) (set! m.scope {gid}))"));
    render(&mut h);
    let (tree, _) = h.buffer_tree(&buffer);
    assert_eq!(names(&tree, "mixer-strip-drop-"), vec!["mixer-strip-drop-1"], "the rack's pad only");
    assert!(!names(&tree, "group-bus-strip-").is_empty(), "the rack's own channel");

    // Buses on: the sends and the main bus stand after it.
    h.eval(&format!("(let ((m (instance-ref {id}))) (set! m.buses \"on\"))"));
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

/// Devices instead of clips: each strip lists its chain, the clip pads gone.
#[test]
fn a_mixer_panel_can_show_devices_in_place_of_clips() {
    let mut h = distro();
    h.add_effect(0, "Filter");
    let (id, buffer) = create(&mut h);
    let (tree, _) = h.buffer_tree(&buffer);
    assert!(names(&tree, "mixer-track-0-dev-").is_empty(), "clips to start with");
    assert!(!names(&tree, "track-pattern-cell-0-").is_empty());

    h.eval(&format!("(let ((m (instance-ref {id}))) (set! m.clips \"devices\"))"));
    // The device lists are pushed once a view reads them: a second pass.
    render(&mut h);
    render(&mut h);
    let (tree, _) = h.buffer_tree(&buffer);
    let devices = h.eval("(import eseq.kinds :refer (track)) (let ((t (track 0))) (len t.devices))");
    assert!(
        !names(&tree, "mixer-track-0-dev-").is_empty(),
        "track 1's instrument at least ({} devices)", format_lisp_value(&devices)
    );
    assert!(names(&tree, "track-pattern-cell-0-").is_empty(), "no clip area with devices");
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
    // Devices from the menu: it replaces clips, and the menu closes.
    h.eval(&format!(
        "(let ((self (instance-ref {id})))
           (alez.mixer.kind/show! self \"devices\")
           (list self.clips))"
    ));
    assert_eq!(h.eval(&format!("(let ((m (instance-ref {id}))) m.clips)")), Value::String("devices".into()));
}
