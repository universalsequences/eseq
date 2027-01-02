//! The factory transport, scene banks and MIDI capture views, ported to the
//! kinds (kind-bindings spec §13 stage 8, eseq-0l17.12).

use super::views::{assert_ported, distro, instance_bindings, legacy_forms, widgets_with_prop};
use super::*;

/// The ported views' sources.
const PORTED: [(&str, &str); 3] = [
    (
        "ui/transport.lisp",
        include_str!("../../../../../../content/ui/transport.lisp"),
    ),
    (
        "ui/scene-banks.lisp",
        include_str!("../../../../../../content/ui/scene-banks.lisp"),
    ),
    (
        "ui/retrospective.lisp",
        include_str!("../../../../../../content/ui/retrospective.lisp"),
    ),
];

#[test]
fn ported_transport_views_use_no_legacy_binding_forms() {
    assert_ported(&PORTED);
    // The scanner sees through comments, never strings.
    assert_eq!(
        legacy_forms(";; SEQ.playing (bind-seq \"x\")\n(label \"SEQ.x\")"),
        Vec::<&str>::new()
    );
    assert_eq!(legacy_forms("(if SEQ.playing 1 0)"), ["SEQ."]);
    assert_eq!(
        legacy_forms("(defwidget w :state (a) :bindable (a))"),
        [":bindable"]
    );
    // The generic `(bind "NS" field)`, not a surface's `(bind name)`.
    assert_eq!(legacy_forms("(bind \"SEQV\" (field gid))"), ["(bind "]);
    assert_eq!(
        legacy_forms("(def bind (name) 0) (knob :value (bind \"x\") :y (bind name))"),
        Vec::<&str>::new()
    );
}

#[test]
fn the_transport_binds_its_host_state_through_kinds_and_only_repaints_on_playback() {
    let mut h = distro();
    // The controls and scene pills render in the *transport* row; the
    // window titlebar keeps the panel and view toggles.
    let (tree, revision) = h.buffer_tree("*transport*");
    let (titlebar_tree, titlebar_revision) = h.buffer_tree("*titlebar*");
    let (mut bound, mut legacy) = (Vec::new(), Vec::new());
    instance_bindings(&tree, &mut bound, &mut legacy);
    instance_bindings(&titlebar_tree, &mut bound, &mut legacy);
    assert_eq!(legacy, Vec::<String>::new(), "legacy bindings");
    let (transport, master, engine, song) = (
        h.singleton(TRANSPORT),
        h.singleton(MASTER),
        h.singleton(ENGINE),
        h.singleton(SONG),
    );
    for (id, field) in [
        (transport, "playing"),
        (transport, "recording"),
        (transport, "position"),
        (transport, "metronome"),
        (transport, "roll-mode"),
        (master, "recording"),
        (master, "peak-l"),
        (master, "peak-r"),
        (engine, "cpu-load"),
        (engine, "latency-ms"),
        (engine, "overloaded"),
        (song, "cursor"),
        (song, "manual-latch"),
    ] {
        assert!(
            bound.contains(&(id, field.to_string())),
            "{field} is bound: {bound:?}"
        );
    }
    // Each scene pill binds its scene's `active`.
    let scenes = h.eval("(scenes)");
    let scenes = h.instances(scenes);
    assert!(!scenes.is_empty());
    for scene in &scenes {
        assert!(bound.contains(&(*scene, "active".to_string())));
    }
    let mut pills = Vec::new();
    widgets_with_prop(&tree, "drag-type", &mut pills);
    assert_eq!(
        pills.len(),
        scenes.len(),
        "a pill per scene of the viewed bank"
    );

    // Playback, the CPU readout and the master meter repaint; the transport
    // never re-renders for them.
    h.shared
        .state
        .transport
        .playing
        .store(true, Ordering::Relaxed);
    h.meters.cached_cpu_load_bits = 37.0f32.to_bits();
    assert!(h.sync());
    h.show_all();
    h.editor.refresh_runtime_side_effects();
    assert_eq!(h.eval("transport.playing"), Value::Bool(true));
    assert_eq!(
        h.buffer_tree("*transport*").1,
        revision,
        "playback only repaints"
    );
    assert_eq!(
        h.buffer_tree("*titlebar*").1,
        titlebar_revision,
        "playback only repaints the titlebar"
    );
}

#[test]
fn a_loaded_project_shows_the_bank_of_its_playing_scene() {
    let mut h = distro();
    let mut project = h.app.capture_export_project().unwrap();
    // Two banks with the saved current scene in the second.
    project.patterns = vec![project.patterns[0].clone(); 28];
    project.scene_banks = vec![
        sequencer::project::ProjectSceneBank {
            id: 1,
            name: None,
            len: 10,
        },
        sequencer::project::ProjectSceneBank {
            id: 2,
            name: None,
            len: 18,
        },
    ];
    project.current_pattern = 11;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("bank-load.json");
    std::fs::write(&path, serde_json::to_vec(&project).unwrap()).unwrap();
    let viewed = |h: &mut Harness| h.eval("(eseq.scene-banks/scene-viewed-bank-index)");
    for _ in 0..2 {
        h.eval("(eseq.transport/select-scene-bank \"A\")");
        assert_eq!(viewed(&mut h), Value::Number(0.0));
        h.app
            .queue_project_load_from_path("bank-load", &path)
            .unwrap();
        while h.app.has_pending_project_load() {
            h.app.advance_pending_project_load().unwrap();
        }
        assert_eq!(h.app.state.current_scene_index(), 11);
        // Reloading (the same file too) replaces the bank instances, so the
        // strip shows the loaded scene's bank again.
        h.sync();
        h.show_all();
        assert_eq!(viewed(&mut h), Value::Number(1.0));
        let (tree, _) = h.buffer_tree("*transport*");
        let mut pills = Vec::new();
        widgets_with_prop(&tree, "drag-type", &mut pills);
        assert_eq!(pills.len(), 18, "bank B's scenes");
        assert!(pills
            .iter()
            .any(|pill| pill.get("scene") == Some(&Value::Number(11.0))));
    }
}

#[test]
fn cmd_arrows_step_scenes_across_banks_without_wrapping() {
    let mut h = distro();
    let mut project = h.app.capture_export_project().unwrap();
    // Banks A = scenes 0..2, B = scenes 2..4.
    project.patterns = vec![project.patterns[0].clone(); 4];
    project.scene_banks = vec![
        sequencer::project::ProjectSceneBank { id: 1, name: None, len: 2 },
        sequencer::project::ProjectSceneBank { id: 2, name: None, len: 2 },
    ];
    project.current_pattern = 0;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("scene-step.json");
    std::fs::write(&path, serde_json::to_vec(&project).unwrap()).unwrap();
    h.app.queue_project_load_from_path("scene-step", &path).unwrap();
    while h.app.has_pending_project_load() {
        h.app.advance_pending_project_load().unwrap();
    }
    h.sync();
    h.show_all();
    let viewed = |h: &mut Harness| h.eval("(eseq.scene-banks/scene-viewed-bank-index)");
    let step = |h: &mut Harness, verb: &str| {
        h.eval(&format!("(eseq.sequencer-keys/{verb})"));
        h.drain();
        h.sync();
        (h.app.state.current_scene_index(), viewed(h))
    };
    assert_eq!(viewed(&mut h), Value::Number(0.0));
    // No wrap at the start of the list.
    assert_eq!(step(&mut h, "scene-previous"), (0, Value::Number(0.0)));
    assert_eq!(step(&mut h, "scene-next"), (1, Value::Number(0.0)));
    // The end of bank A steps to bank B's first scene, and the strip follows.
    assert_eq!(step(&mut h, "scene-next"), (2, Value::Number(1.0)));
    assert_eq!(step(&mut h, "scene-next"), (3, Value::Number(1.0)));
    // The end of the last bank stays put.
    assert_eq!(step(&mut h, "scene-next"), (3, Value::Number(1.0)));
    assert_eq!(step(&mut h, "scene-previous"), (2, Value::Number(1.0)));
    assert_eq!(step(&mut h, "scene-previous"), (1, Value::Number(0.0)));
}

#[test]
fn bank_steps_show_the_neighbouring_bank_without_launching() {
    let mut h = distro();
    h.command("create-scene-bank", Value::Nil);
    h.command("create-scene-bank", Value::Nil);
    h.sync();
    h.show_all();
    h.eval("(eseq.scene-banks/view-scene-bank! (first (banks)))");
    let scene = h.app.state.current_scene_index();
    let step = |h: &mut Harness, verb: &str| {
        h.eval(&format!("(eseq.sequencer-keys/{verb})"));
        h.drain();
        h.sync();
        assert_eq!(h.app.state.current_scene_index(), scene, "{verb} launches nothing");
        h.eval("(eseq.scene-banks/scene-viewed-bank-index)")
    };
    // No wrap at either end.
    assert_eq!(step(&mut h, "bank-previous"), Value::Number(0.0));
    assert_eq!(step(&mut h, "bank-next"), Value::Number(1.0));
    assert_eq!(step(&mut h, "bank-next"), Value::Number(2.0));
    assert_eq!(step(&mut h, "bank-next"), Value::Number(2.0));
    assert_eq!(step(&mut h, "bank-previous"), Value::Number(1.0));
}

#[test]
fn a_scene_launch_only_repaints_the_transport() {
    let mut h = distro();
    h.command("clone-pattern", Value::Nil);
    h.eval("(launch! (first (scenes)))");
    h.drain();
    h.sync();
    h.show_all();
    assert_eq!(h.app.state.current_scene_index(), 0);
    let (_, revision) = h.buffer_tree("*transport*");
    // The pills bind `s.active`: a launch moves the lit pill by repainting.
    h.eval("(launch! (nth (scenes) 1))");
    h.drain();
    assert_eq!(h.app.state.current_scene_index(), 1);
    h.sync();
    h.show_all();
    assert_eq!(
        h.eval("(let ((s (nth (scenes) 1))) s.active)"),
        Value::Bool(true)
    );
    assert_eq!(
        h.buffer_tree("*transport*").1,
        revision,
        "a launch only repaints"
    );
}

#[test]
fn a_removed_viewed_bank_falls_back_to_the_previous_one() {
    // scene-banks spec §4: a structural edit (here an undo) that removes the
    // viewed bank shows the bank at its index, clamped: the previous one.
    let mut h = distro();
    h.command("create-scene-bank", Value::Nil);
    h.command("create-scene-bank", Value::Nil);
    h.sync();
    h.show_all();
    let viewed = |h: &mut Harness| h.eval("(eseq.scene-banks/scene-viewed-bank-index)");
    h.eval("(eseq.transport/select-scene-bank \"C\")");
    assert_eq!(viewed(&mut h), Value::Number(2.0));
    assert!(matches!(
        sequencer::app::edit::undo(&mut h.app),
        sequencer::app::history::HistoryReplay::Applied(_)
    ));
    h.sync();
    h.show_all();
    assert_eq!(h.eval("(len (banks))"), Value::Number(2.0));
    assert_eq!(
        viewed(&mut h),
        Value::Number(1.0),
        "bank B, not the playing A"
    );
}

/// The scene launch quantization round-trips through the host kinds' UI
/// state of record (eseq-0l17.78; it was `SEQ.scene-launch-quantize`):
/// `set-scene-launch-quantize` sets `HostKinds`, the next sync pushes
/// `transport.launch-quantize`, an unknown label changes nothing, and a
/// new project keeps it (it is not saved in the project).
#[test]
fn scene_launch_quantize_round_trips_through_the_host_kinds_field() {
    use sequencer::quantized_launch::LaunchQuantize;
    let mut h = Harness::new();
    h.sync();
    assert_eq!(h.frame.host_kinds.scene_launch_quantize(), LaunchQuantize::Bar);
    assert_eq!(h.eval("transport.launch-quantize"), Value::String("1 bar".into()));
    for (label, quantize, shown) in [
        ("off", LaunchQuantize::Off, "off"),
        ("1/4", LaunchQuantize::Quarter, "1/4"),
        ("bar", LaunchQuantize::Bar, "1 bar"),
        ("1/16", LaunchQuantize::Sixteenth, "1/16"),
    ] {
        h.command("set-scene-launch-quantize", Value::String(label.into()));
        assert_eq!(h.frame.host_kinds.scene_launch_quantize(), quantize, "{label}");
        h.sync();
        assert_eq!(
            h.eval("transport.launch-quantize"),
            Value::String(shown.into()),
            "{label}"
        );
    }
    h.command("set-scene-launch-quantize", Value::String("1/3".into()));
    assert_eq!(
        h.frame.host_kinds.scene_launch_quantize(),
        LaunchQuantize::Sixteenth,
        "an unknown label changes nothing"
    );
    h.command("new-project", Value::Nil);
    h.sync();
    assert_eq!(
        h.eval("transport.launch-quantize"),
        Value::String("1/16".into()),
        "a new project keeps the UI setting"
    );
}

#[test]
fn titlebar_loop_and_roll_buttons_support_session_loop_selector_and_shift_hold_roll() {
    use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

    let mut h = distro();
    // Enable the titlebar transport layout (views-rail + titlebar-corner).
    h.eval("(set! eseq.seq-layout/titlebar-corner true)");
    h.eval("(set! eseq.seq-layout/views-rail true)");
    h.sync();
    h.show_all();
    h.editor.refresh_runtime_side_effects();

    // Render *titlebar* into a real layout so we can hit-test and verify
    // finite nonzero geometry for both controls.
    h.eval("(set-layout (list :buf \"*titlebar*\" :hide-status true))");
    h.editor.set_layout_viewport(160, 2);
    let titlebar_id = h
        .editor
        .buffers
        .iter()
        .find(|item| item.name == "*titlebar*")
        .expect("*titlebar* buffer")
        .id;
    h.editor.set_active_buffer(titlebar_id);

    let layout_titlebar = |h: &mut Harness| {
        h.sync();
        h.show_all();
        h.editor.refresh_runtime_side_effects();
        h.editor.refresh_visible_layouts_for_buffer_named("*titlebar*");
        h.editor.widget_layout().expect("*titlebar* layout")
    };
    fn find_node<'a>(
        node: &'a eseqlisp::layout::LayoutNode,
        name: &str,
    ) -> Option<&'a eseqlisp::layout::LayoutNode> {
        if node.props.get("debug-name") == Some(&Value::String(name.to_string())) {
            return Some(node);
        }
        for child in &node.children {
            if let Some(found) = find_node(child, name) {
                return Some(found);
            }
        }
        None
    }
    let mouse = |h: &mut Harness, kind: MouseEventKind, col: f32, row: f32, mods: KeyModifiers| {
        h.editor.handle_mouse_precise(
            MouseEvent { kind, column: col as u16, row: row as u16, modifiers: mods },
            0, 0, 160, 2, col, row,
        );
        h.drain();
    };

    let layout = layout_titlebar(&mut h);
    let loop_rect = find_node(&layout, "rail-loop-toggle").expect("rail-loop-toggle").rect;
    let roll_rect = find_node(&layout, "rail-roll-toggle").expect("rail-roll-toggle").rect;
    assert!(find_node(&layout, "rail-roll-rate").is_none(), "off, the square shows its slashes");
    for (name, r) in [("loop", loop_rect), ("roll", roll_rect)] {
        assert!(r.width.is_finite() && r.width > 0.0, "{name} width: {r:?}");
        assert!(r.height.is_finite() && r.height > 0.0, "{name} height: {r:?}");
    }
    // Loop-icon binds live loop progress via `#'` refs so playback only repaints *titlebar*.
    let (tb_tree, tb_rev) = h.buffer_tree("*titlebar*");
    let (mut tb_bound, mut tb_legacy) = (Vec::new(), Vec::new());
    instance_bindings(&tb_tree, &mut tb_bound, &mut tb_legacy);
    assert!(tb_legacy.is_empty(), "no legacy bindings in *titlebar*: {tb_legacy:?}");
    let (song_id, tr_id) = (h.singleton(SONG), h.singleton(TRANSPORT));
    for (id, field) in [
        (song_id, "loop"),
        (song_id, "manual-latch"),
        (song_id, "position"),
        (song_id, "loop-start"),
        (song_id, "loop-end"),
        (tr_id, "playing"),
    ] {
        assert!(
            tb_bound.contains(&(id, field.to_string())),
            "loop-chip must reactively bind {field}: {tb_bound:?}"
        );
    }
    h.shared.state.transport.playing.store(true, Ordering::Relaxed);
    h.sync();
    h.show_all();
    h.editor.refresh_runtime_side_effects();
    assert_eq!(h.buffer_tree("*titlebar*").1, tb_rev, "playback only repaints *titlebar*");
    h.shared.state.transport.playing.store(false, Ordering::Relaxed);
    h.sync();

    // 1. Plain click on Loop in session mode places a 1-bar loop at cursor (beat 6 -> [4, 8)).
    h.app.set_arrangement_view_visible(false);
    h.app.arrangement_cursor_beat = 6.0;
    let (lx, ly) = (loop_rect.col + loop_rect.width * 0.5, loop_rect.row + loop_rect.height * 0.5);
    mouse(&mut h, MouseEventKind::Down(MouseButton::Left), lx, ly, KeyModifiers::NONE);
    mouse(&mut h, MouseEventKind::Up(MouseButton::Left), lx, ly, KeyModifiers::NONE);
    let arr = h.app.state.committed_arrangement().expect("arrangement");
    assert!(arr.loop_enabled, "plain click enables loop");
    assert_eq!(arr.loop_window(), (4.0, 8.0), "default session loop is 1bar around cursor");

    // 2. Shift+click (tap without drag) turns the loop button into the inline
    // 1/4, 1/2, 1bar length selector; clicking 1/2 updates the active loop live.
    mouse(&mut h, MouseEventKind::Down(MouseButton::Left), lx, ly, KeyModifiers::SHIFT);
    mouse(&mut h, MouseEventKind::Up(MouseButton::Left), lx, ly, KeyModifiers::SHIFT);
    let layout = layout_titlebar(&mut h);
    let half_rect = find_node(&layout, "rail-loop-length-1/2").expect("1/2 option").rect;
    assert!(find_node(&layout, "rail-loop-length-1/4").is_some(), "1/4 option rendered");
    assert!(find_node(&layout, "rail-loop-length-1bar").is_some(), "1bar option rendered");
    assert!(half_rect.width > 0.0 && half_rect.height > 0.0);
    let (hx, hy) = (half_rect.col + half_rect.width * 0.5, half_rect.row + half_rect.height * 0.5);
    mouse(&mut h, MouseEventKind::Down(MouseButton::Left), hx, hy, KeyModifiers::NONE);
    mouse(&mut h, MouseEventKind::Up(MouseButton::Left), hx, hy, KeyModifiers::NONE);
    let arr = h.app.state.committed_arrangement().expect("arrangement");
    assert_eq!(arr.loop_window(), (6.0, 8.0), "picking 1/2 updates active session loop to 2 beats");
    let layout = layout_titlebar(&mut h);
    assert!(find_node(&layout, "rail-loop-toggle").is_some(), "selector closes back to loop icon");

    // 3. Shift+hold + drag on Loop scrubs length (1/2 -> 1/4) live and closes on release.
    let loop_rect = find_node(&layout, "rail-loop-toggle").expect("loop icon").rect;
    let (lx, ly) = (loop_rect.col + loop_rect.width * 0.5, loop_rect.row + loop_rect.height * 0.5);
    mouse(&mut h, MouseEventKind::Down(MouseButton::Left), lx, ly, KeyModifiers::SHIFT);
    // Drag down ~3 rows (below the 2.5 jump guard per step) to move 1/2 -> 1/4.
    mouse(&mut h, MouseEventKind::Drag(MouseButton::Left), lx, ly + 1.5, KeyModifiers::SHIFT);
    mouse(&mut h, MouseEventKind::Drag(MouseButton::Left), lx, ly + 3.0, KeyModifiers::SHIFT);
    mouse(&mut h, MouseEventKind::Up(MouseButton::Left), lx, ly + 3.0, KeyModifiers::SHIFT);
    let arr = h.app.state.committed_arrangement().expect("arrangement");
    assert_eq!(arr.loop_window(), (6.0, 7.0), "Shift+drag to 1/4 updates session loop to 1 beat");
    let layout = layout_titlebar(&mut h);
    assert!(find_node(&layout, "rail-loop-toggle").is_some(), "drag release returns to loop icon");

    // 4. Shift+hold on Roll button starts momentary sequence roll (independent
    // of roll-mode), dragging changes roll rate live, and release stops it.
    let roll_rect = find_node(&layout, "rail-roll-toggle").expect("rail-roll-toggle").rect;
    let (rx, ry) = (roll_rect.col + roll_rect.width * 0.5, roll_rect.row + roll_rect.height * 0.5);
    assert!(!h.shared.state.transport.roll_mode.load(Ordering::Relaxed));
    assert!(!h.shared.state.transport.sequence_rolling.load(Ordering::Relaxed));
    h.shared.state.set_roll_rate(sequencer::sequencer::Timebase::EighthTriplet);
    h.sync();
    mouse(&mut h, MouseEventKind::Down(MouseButton::Left), rx, ry, KeyModifiers::SHIFT);
    assert!(
        h.shared.state.transport.sequence_rolling.load(Ordering::Acquire),
        "Shift+down starts sequence roll"
    );
    assert!(
        !h.shared.state.transport.roll_mode.load(Ordering::Acquire),
        "Shift+hold sequence roll does not toggle roll-mode"
    );
    // Drag up ~2.5 rows in two increments to advance 8T (index 3) -> 16 (index 4).
    mouse(&mut h, MouseEventKind::Drag(MouseButton::Left), rx, ry - 1.2, KeyModifiers::SHIFT);
    mouse(&mut h, MouseEventKind::Drag(MouseButton::Left), rx, ry - 2.4, KeyModifiers::SHIFT);
    assert_eq!(
        h.shared.state.transport.roll_rate.load(Ordering::Acquire),
        sequencer::sequencer::Timebase::Sixteenth as u32,
        "dragging during Shift+hold roll changes roll timing live"
    );
    assert!(h.shared.state.transport.sequence_rolling.load(Ordering::Acquire));
    mouse(&mut h, MouseEventKind::Up(MouseButton::Left), rx, ry - 2.4, KeyModifiers::NONE);
    assert!(
        !h.shared.state.transport.sequence_rolling.load(Ordering::Acquire),
        "mouse-up releases sequence roll even if Shift was released first"
    );
    assert_eq!(
        h.shared.state.transport.roll_rate.load(Ordering::Acquire),
        sequencer::sequencer::Timebase::EighthTriplet as u32,
        "releasing momentary roll restores the pre-click roll resolution"
    );

    // 5. Plain drag on the square changes roll rate, keeps it on release and
    // leaves roll-mode alone.
    let (tx, ty) = (rx, ry);
    mouse(&mut h, MouseEventKind::Down(MouseButton::Left), tx, ty, KeyModifiers::NONE);
    mouse(&mut h, MouseEventKind::Drag(MouseButton::Left), tx, ty - 1.2, KeyModifiers::NONE);
    mouse(&mut h, MouseEventKind::Drag(MouseButton::Left), tx, ty - 2.4, KeyModifiers::NONE);
    mouse(&mut h, MouseEventKind::Up(MouseButton::Left), tx, ty - 2.4, KeyModifiers::NONE);
    assert!(!h.shared.state.transport.sequence_rolling.load(Ordering::Acquire));
    assert_eq!(
        h.shared.state.transport.roll_rate.load(Ordering::Acquire),
        sequencer::sequencer::Timebase::Sixteenth as u32,
        "plain rate drag persists on release"
    );
    assert!(!h.shared.state.transport.roll_mode.load(Ordering::Acquire), "a drag is not a click");

    // 6. Plain click on Roll toggles roll-mode without starting sequence roll.
    mouse(&mut h, MouseEventKind::Down(MouseButton::Left), rx, ry, KeyModifiers::NONE);
    mouse(&mut h, MouseEventKind::Up(MouseButton::Left), rx, ry, KeyModifiers::NONE);
    assert!(h.shared.state.transport.roll_mode.load(Ordering::Acquire));
    assert!(!h.shared.state.transport.sequence_rolling.load(Ordering::Acquire));
    let layout = layout_titlebar(&mut h);
    assert!(find_node(&layout, "rail-roll-rate").is_some(), "on, the square shows the rate");

    // 7. The record buttons: the dot records into the arrangement, the ring
    // into the pattern; stopped, one takes over from the other, and the lit
    // one turns Record off.
    let click = |h: &mut Harness, name: &str| {
        let layout = layout_titlebar(h);
        let r = find_node(&layout, name).unwrap_or_else(|| panic!("{name}")).rect;
        let (x, y) = (r.col + r.width * 0.5, r.row + r.height * 0.5);
        mouse(h, MouseEventKind::Down(MouseButton::Left), x, y, KeyModifiers::NONE);
        mouse(h, MouseEventKind::Up(MouseButton::Left), x, y, KeyModifiers::NONE);
        h.sync();
    };
    let record = |h: &mut Harness| {
        (h.eval_all("transport.recording"), h.eval_all("transport.record-target"))
    };
    let target = |name: &str| Value::String(name.to_string());
    click(&mut h, "titlebar-record");
    assert_eq!(record(&mut h), (Value::Bool(true), target("take")));
    click(&mut h, "titlebar-session-record");
    assert_eq!(record(&mut h), (Value::Bool(true), target("pattern")));
    // Mid-pass the other button does nothing.
    h.shared.state.transport.playing.store(true, Ordering::Relaxed);
    h.sync();
    click(&mut h, "titlebar-record");
    assert_eq!(record(&mut h), (Value::Bool(true), target("pattern")));
    h.shared.state.transport.playing.store(false, Ordering::Relaxed);
    h.sync();
    click(&mut h, "titlebar-session-record");
    assert_eq!(record(&mut h), (Value::Bool(false), target("pattern")));

    // 8. Arrangement overdub.
    click(&mut h, "titlebar-overdub");
    assert!(h.shared.state.transport.take_overdub.load(Ordering::Relaxed));
    click(&mut h, "titlebar-overdub");
    assert!(!h.shared.state.transport.take_overdub.load(Ordering::Relaxed));
}
