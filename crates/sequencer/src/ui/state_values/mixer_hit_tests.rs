use super::*;
use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

#[test]
fn track_menu_ungroups_only_the_clicked_group_or_rack_member() {
    let mut editor = full_grid_editor_for_scroll_tests();
    set_full_grid_track_count(&mut editor, 3, 16);
    let mixer_id = editor.buffers.iter().find(|b| b.name == "*mixer*").unwrap().id;
    editor.set_active_buffer(mixer_id);
    editor.set_layout_viewport(140, 30);

    for rack in [false, true] {
        let mut group = rack_group_fixture(false);
        if !rack {
            group.rack = None;
        }
        apply_group_bindings(&mut editor, group);
        for collapsed in [false, true] {
            for track in 0..3 {
                let track = kind_track(editor.runtime(), track);
                set_field(editor.runtime_mut(), track, "collapsed", Value::Bool(collapsed));
            }
            for selected in [&[0][..], &[1, 2][..]] {
                select_kind_tracks(&mut editor, selected);
                editor.runtime_mut().run_reactive_cycle();
                editor.refresh_runtime_side_effects();
                for track in [0, 1] {
                    let layout = editor.widget_layout().expect("mixer layout");
                    let strip = find_layout_node_by_stable_key(
                        &layout, &format!("mixer-v2-track-{track}"),
                    ).expect("visible track strip");
                    assert_finite_nonzero_rect(strip, "right-click track strip");
                    editor.runtime_mut().invoke(
                        strip.props["on-right-click"].clone(),
                        vec![map_value([
                            ("col", Value::Number(30.0)),
                            ("row", Value::Number(8.0)),
                            ("at", map_value([("col", Value::Number(30.0)), ("row", Value::Number(8.0))])),
                        ])],
                    ).expect("open clicked track menu");
                    editor.refresh_runtime_side_effects();
                    let layout = editor.widget_layout().expect("track menu layout");
                    let ungroup = find_layout_node_by_stable_key_suffix(
                        &layout, "/track-menu-:ungroup-track",
                    );
                    if track == 0 {
                        assert!(ungroup.is_none(), "ungroup is absent for a loose track");
                        editor.runtime_mut().eval_str(
                            "(let ((m eseq.mixer/strip-menu)) (set! m.open false))",
                        ).unwrap();
                    } else {
                        let ungroup = ungroup.expect("member track offers ungroup");
                        assert_finite_nonzero_rect(ungroup, "ungroup track menu item");
                        assert!(ungroup.rect.col >= 0.0 && ungroup.rect.row >= 0.0);
                        assert!(ungroup.rect.col + ungroup.rect.width <= 140.0);
                        assert!(ungroup.rect.row + ungroup.rect.height <= 30.0);
                        editor.drain_host_commands();
                        editor.runtime_mut().invoke(
                            ungroup.props["on-select"].clone(), vec![Value::Nil],
                        ).expect("select ungroup track");
                        let commands = editor.drain_host_commands();
                        assert_eq!(commands.len(), 1);
                        let eseqlisp::host::HostCommand::Custom { name, payload } = &commands[0]
                        else { panic!("expected ungroup track host command: {commands:?}") };
                        assert_eq!(name, "remove-track-from-group");
                        assert_eq!(payload, &map_value([("track", Value::Number(1.0))]));
                        assert_eq!(
                            editor.runtime_mut().eval_str("(let ((m eseq.mixer/strip-menu)) m.open)").unwrap(),
                            Some(Value::Bool(false)),
                        );
                    }
                    editor.refresh_runtime_side_effects();
                }
            }
        }
    }
}

#[test]
fn rack_clip_scroll_owns_vertical_gestures_across_the_visible_list() {
    use eseqlisp::widget_render::scroll::{get_scroll_state, scroll_state_key, set_scroll_state};

    let mut editor = full_grid_editor_for_scroll_tests();
    // The clip run stands in for the clip grid (off by default).
    editor.runtime_mut().eval_str("(setopt eseq.seq-core-state/mixer-show-clip-grid true)").unwrap();
    set_full_grid_track_count(&mut editor, 12, 16);
    let mut group = rack_group_fixture(true);
    group.members = vec![9, 10];
    apply_group_bindings(&mut editor, group);
    let names: Vec<String> = (1..=20).map(|id| format!("Clip {id}")).collect();
    let bank: Vec<(u64, &str)> = names.iter().enumerate().map(|(i, n)| (i as u64 + 1, n.as_str())).collect();
    seed_kind_rack_clips(&mut editor, 0, &bank, Some(1));
    editor.runtime_mut().run_reactive_cycle();
    editor.refresh_runtime_side_effects();
    assert!(editor.switch_active_tile_to_buffer_named("*mixer*"));
    let frame = eseqlisp::frame::build_tiled_render_frame_borderless(&mut editor, 180, 70);
    let tile = frame.tiles.iter().find(|tile| tile.frame.buffer_name == "*mixer*").unwrap();
    let scroll = find_layout_node_by_stable_key_suffix(
        tile.frame.widget_layout.as_deref().unwrap(), "/rack-clip-scroll-7",
    ).unwrap();
    assert_finite_nonzero_rect(scroll, "rack clip viewport");
    let rect = scroll.rect;
    let key = scroll_state_key(scroll);
    let state = get_scroll_state(key);
    assert!(state.content_height > state.viewport_height);

    // Put this later rack inside the viewport using the same horizontal
    // panning as the app, then test the full painted list, including its rim.
    editor.apply_smooth_widget_scroll(-(rect.col - 10.0), 0.0);
    let frame = eseqlisp::frame::build_tiled_render_frame_borderless(&mut editor, 180, 70);
    let tile = frame.tiles.iter().find(|tile| tile.frame.buffer_name == "*mixer*").unwrap();
    let scroll_left = tile.frame.widget_layout_scroll_left;
    assert!(scroll_left > 0.0);
    let (cell_w, cell_h) = editor.runtime().layout_cell_dims();
    let border = eseqlisp::widget_render::ui_design_px(tile.border_width_px);
    let origin = (
        tile.rect.col + border / cell_w + rect.col - scroll_left,
        tile.rect.row + border / cell_h + rect.row - tile.frame.widget_scroll_top,
    );
    for x_fraction in [0.001, 0.2, 0.5, 0.8, 0.999] {
        for y_fraction in [0.001, 0.2, 0.5, 0.8, 0.999] {
            let at = (origin.0 + rect.width * x_fraction, origin.1 + rect.height * y_fraction);
            assert!(at.0 >= tile.rect.col && at.0 < tile.rect.col + tile.rect.width);
            assert!(at.1 >= tile.rect.row && at.1 < tile.rect.row + tile.rect.height);
            set_scroll_state(key, state.clone());
            let handled = editor.handle_tiled_touchpad_scroll(at.0, at.1, 0, -2.0, -20.0);
            if !handled {
                editor.apply_smooth_widget_scroll(-0.1, -1.0);
            }
            assert!(handled, "clip list missed vertical scroll at ({x_fraction}, {y_fraction})");
            assert!(get_scroll_state(key).offset_y > state.offset_y,
                "clip list did not move at ({x_fraction}, {y_fraction})");
            assert_eq!(editor.widget_scroll_left(), scroll_left, "vertical gesture moved mixer");
        }
    }

    // Gaps between clickable rows are still part of the clip viewport.
    let layout = tile.frame.widget_layout.as_deref().unwrap();
    let first = find_layout_node_by_stable_key_suffix(layout, "/mixer-rack-clip-7-1").unwrap();
    let second = find_layout_node_by_stable_key_suffix(layout, "/mixer-rack-clip-7-2").unwrap();
    let gap_row = (first.rect.row + first.rect.height + second.rect.row) * 0.5;
    let at = (origin.0 + rect.width * 0.5, origin.1 + gap_row - rect.row);
    set_scroll_state(key, state.clone());
    assert!(editor.handle_tiled_touchpad_scroll(at.0, at.1, 0, -2.0, -20.0),
        "the row gap must scroll the list");
    assert!(get_scroll_state(key).offset_y > state.offset_y);

    let at = (origin.0 + rect.width * 0.5, origin.1 + rect.height * 0.5);
    for offset in [0.0, (state.content_height - state.viewport_height) * 0.5,
        state.content_height - state.viewport_height]
    {
        let mut positioned = state.clone();
        positioned.offset_y = offset;
        set_scroll_state(key, positioned);
        for delta_y in [-20.0, 20.0] {
            assert!(editor.handle_tiled_touchpad_scroll(at.0, at.1, 0, -2.0, delta_y),
                "vertical gestures stay with the list at its limits too");
            assert_eq!(editor.widget_scroll_left(), scroll_left);
        }
    }

    let before = get_scroll_state(key).offset_y;
    assert!(!editor.handle_tiled_touchpad_scroll(at.0, at.1, 0, 20.0, -2.0),
        "intentional sideways gestures must still reach the mixer");
    editor.apply_smooth_widget_scroll(1.0, -0.1);
    assert!(editor.widget_scroll_left() < scroll_left);
    assert_eq!(get_scroll_state(key).offset_y, before);
}

fn pointer_at(editor: &mut Editor, kind: MouseEventKind, at: (f32, f32)) {
    editor.handle_tiled_mouse_precise(MouseEvent {
        kind,
        column: at.0 as u16,
        row: at.1.max(0.0) as u16,
        modifiers: KeyModifiers::NONE,
    }, at.0, at.1, 0);
    editor.runtime_mut().run_reactive_cycle();
    editor.refresh_runtime_side_effects();
}

fn click_at(editor: &mut Editor, at: (f32, f32)) {
    for kind in [MouseEventKind::Down(MouseButton::Left), MouseEventKind::Up(MouseButton::Left)] {
        pointer_at(editor, kind, at);
    }
}

/// The fader — volume handle plus the meter beside it — is one control: a
/// press anywhere on it focuses the whole region (corner marks, not the
/// container highlight), hides the pointer, and leaves the level alone; the
/// drag then nudges the level from where it was, one meter height for the
/// whole range.
#[test]
fn track_fader_press_focuses_and_drag_nudges_instead_of_jumping() {
    let mut editor = full_grid_editor_for_scroll_tests();
    assert!(editor.switch_active_tile_to_buffer_named("*mixer*"));
    let track = kind_track(editor.runtime(), 0);
    set_field(editor.runtime_mut(), track, "volume", Value::Number(0.75));
    // The level the fader last wrote to track 0, nil until it writes one.
    // (This harness does not apply volume writes back to the track.)
    let written = Rc::new(RefCell::new(None::<f64>));
    let sink = written.clone();
    editor.runtime_mut().register_native("seq-set-track-volume", move |args, _ctx| {
        if let [Value::Number(track), Value::Number(volume)] = args.as_slice() {
            if *track == 0.0 {
                *sink.borrow_mut() = Some(*volume);
            }
        }
        Ok(Value::Bool(true))
    });
    editor.runtime_mut().run_reactive_cycle();
    editor.refresh_runtime_side_effects();
    let volume = || written.borrow().expect("the drag writes a level");

    let frame = eseqlisp::frame::build_tiled_render_frame_borderless(&mut editor, 180, 70);
    let tile = frame.tiles.iter().find(|t| t.frame.buffer_name == "*mixer*").unwrap();
    let layout = tile.frame.widget_layout.as_deref().unwrap();
    let fader = find_layout_node_by_stable_key_suffix(layout, "track-fader-0").unwrap();
    assert_finite_nonzero_rect(fader, "fader region");
    assert!(fader.focusable);
    assert_eq!(
        fader.props.get("focus-decoration"),
        Some(&Value::Keyword("corners".to_string())),
    );
    let meter = find_layout_node_by_stable_key(layout, "mixer-v2-track-meter-0").unwrap();
    let height = fader.rect.height;
    // On the meter (not the handle), three quarters of the way down: an
    // absolute fader would drop the level to 0.25.
    let press = (
        tile.rect.col + meter.rect.col + meter.rect.width * 0.5
            - tile.frame.widget_layout_scroll_left,
        tile.rect.row + fader.rect.row + height * 0.75 - tile.frame.widget_scroll_top,
    );
    assert!(press.1 >= tile.rect.row && press.1 < tile.rect.row + tile.rect.height);
    let fader_key = fader.stable_key.clone();

    pointer_at(&mut editor, MouseEventKind::Down(MouseButton::Left), press);
    assert_eq!(*written.borrow(), None, "a press must not move the level");
    assert!(editor.hidden_drag_gesture_active(), "the press hides the pointer");
    let focused = editor.focused_widget_node().expect("the press focuses the fader");
    assert_eq!(focused.stable_key, fader_key, "the whole fader region takes focus");

    // A quarter of the meter height up, half down, then far past the tile,
    // where only the hidden pointer can go.
    let drag = MouseEventKind::Drag(MouseButton::Left);
    pointer_at(&mut editor, drag, (press.0, press.1 - height * 0.25));
    assert!((volume() - 1.0).abs() < 1e-4, "{}", volume());
    pointer_at(&mut editor, drag, (press.0, press.1 + height * 0.5));
    assert!((volume() - 0.25).abs() < 1e-4, "{}", volume());
    pointer_at(&mut editor, drag, (press.0 + 40.0, press.1 + height * 3.0));
    assert_eq!(volume(), 0.0, "the level clamps while the pointer keeps travelling");

    pointer_at(&mut editor, MouseEventKind::Up(MouseButton::Left), press);
    assert!(!editor.hidden_drag_gesture_active(), "the release restores the pointer");
}

fn first_badge_click(editor: &mut Editor, buffer: &str, key: &str) -> (f32, f32) {
    assert!(editor.switch_active_tile_to_buffer_named(buffer));
    let frame = eseqlisp::frame::build_tiled_render_frame_borderless(editor, 180, 70);
    let tile = frame.tiles.iter().find(|t| t.frame.buffer_name == buffer).unwrap();
    let layout = tile.frame.widget_layout.as_deref().unwrap();
    let badge = find_layout_node_by_stable_key_suffix(layout, key).unwrap();
    assert_finite_nonzero_rect(badge, "badge pointer target");
    // The badge's upper part: in a short mixer tile the bottom row of strip
    // labels sits partly below the tile edge.
    let at = (
        tile.rect.col + badge.rect.col + badge.rect.width * 0.7
            - tile.frame.widget_layout_scroll_left,
        tile.rect.row + tile.header_rows + badge.rect.row + badge.rect.height * 0.25
            - tile.frame.widget_scroll_top,
    );
    assert!(at.0 >= tile.rect.col && at.0 < tile.rect.col + tile.rect.width);
    assert!(
        at.1 >= tile.rect.row && at.1 < tile.rect.row + tile.rect.height,
        "{key} at {at:?} outside tile {:?}; badge {:?}, scroll top {}",
        tile.rect,
        badge.rect,
        tile.frame.widget_scroll_top
    );
    editor.active_leaf_mut().last_widget_click = None;
    click_at(editor, at);
    at
}

fn second_badge_click(editor: &mut Editor, at: (f32, f32)) {
    // Exclude debug-build layout/assertion time from the simulated user's
    // inter-click interval. Keep the real first click's widget and position.
    editor.active_leaf_mut().last_widget_click.as_mut().unwrap().at = std::time::Instant::now();
    click_at(editor, at);
}

fn assert_lower_panel(editor: &mut Editor, buffer: &str) {
    assert_eq!(
        editor.runtime_mut().eval_str("eseq.seq-step-tabs/lower-panel-buffer").unwrap(),
        Some(Value::String(buffer.into())),
    );
}

#[test]
fn track_badge_double_click_shows_fx_and_clears_delete_arm() {
    let mut editor = full_grid_editor_for_scroll_tests();
    for collapsed in [false, true] {
        let track = kind_track(editor.runtime(), 0);
        set_field(editor.runtime_mut(), track, "collapsed", Value::Bool(collapsed));
        editor.runtime_mut().run_reactive_cycle();
        editor.refresh_runtime_side_effects();
        let key = if collapsed { "/track-collapsed-label-0" } else { "mixer-v2-strip-label-0" };
        // Always FX, whatever the lower pane showed (no toggle).
        for (before, after) in [("*fx*", "*fx*"), ("*piano-roll*", "*fx*")] {
            if before == "*piano-roll*" {
                editor.runtime_mut().eval_str("(eseq.seq-panels/seq-open-piano-roll-bottom-for-track 0)").unwrap();
                editor.refresh_runtime_side_effects();
            }
            assert_lower_panel(&mut editor, before);
            let at = first_badge_click(&mut editor, "*mixer*", key);
            assert_lower_panel(&mut editor, before);
            assert_eq!(
                editor.runtime_mut().eval_str("(seq-active-delete-target-kind)").unwrap(),
                Some(Value::String("mixer-track".into())),
                "single click still arms deletion",
            );
            second_badge_click(&mut editor, at);
            assert_lower_panel(&mut editor, after);
            assert_eq!(
                editor.runtime_mut().eval_str("(seq-active-delete-target-kind)").unwrap(),
                Some(Value::Bool(false)),
                "double click must clear the first click's deletion arm, collapsed={collapsed}",
            );
        }
    }
}

#[test]
fn group_badge_double_click_opens_own_fx_and_clears_delete_arm() {
    let mut editor = full_grid_editor_for_scroll_tests();
    for rack in [false, true] {
        let mut group = rack_group_fixture(false);
        group.members = vec![0];
        if rack {
            let config = group.rack.as_mut().unwrap();
            config.pads.truncate(1);
            config.choke_groups.truncate(1);
        } else {
            group.rack = None;
        }
        apply_group_bindings(&mut editor, group);
        let sequencer_key = if rack { "/rack-select-7" } else { "/group-select-7" };
        for (buffer, key) in [("*mixer*", "/group-badge-7"), ("*sequencer*", sequencer_key)] {
            editor.runtime_mut().eval_str(
                "(do (eseq.seq-panels/seq-open-piano-roll-bottom-for-track 0)
                     (set! eseq.seq-core-state/selected-bus -1)
                     (seq-clear-delete-target))",
            ).unwrap();
            if buffer == "*sequencer*" {
                // A mixer deletion arm can still be present when navigating
                // through the sequencer's group header.
                editor.runtime_mut().eval_str(
                    "(seq-set-delete-target :mixer-group (dict :group-id 7))",
                ).unwrap();
            }
            editor.refresh_runtime_side_effects();
            let at = first_badge_click(&mut editor, buffer, key);
            assert_lower_panel(&mut editor, "*piano-roll*");
            assert_eq!(
                editor.runtime_mut().eval_str("(seq-active-delete-target-kind)").unwrap(),
                Some(Value::String("mixer-group".into())),
            );
            second_badge_click(&mut editor, at);
            assert_lower_panel(&mut editor, "*fx*");
            assert_eq!(
                editor.runtime_mut().eval_str("eseq.seq-core-state/selected-bus").unwrap(),
                Some(Value::Number(2.0)),
                "FX must belong to the group's backing bus",
            );
            assert_eq!(
                editor.runtime_mut().eval_str("(seq-active-delete-target-kind)").unwrap(),
                Some(Value::Bool(false)),
                "double click must clear deletion arming for {buffer}, rack={rack}",
            );
        }
    }
}

#[test]
fn group_badge_clicks_ignore_routes_from_unavailable_mod_outputs() {
    let mut editor = full_grid_editor_for_scroll_tests();
    let mut group = rack_group_fixture(false);
    group.members = vec![0];
    let rack = group.rack.as_mut().unwrap();
    rack.pads.truncate(1);
    rack.choke_groups.truncate(1);
    apply_group_bindings(&mut editor, group);
    // The mixer's view: track 0 (a sampler) has no mod output, yet a route
    // leaves it for the group bus's first input.
    {
        let rt = editor.runtime_mut();
        let track = kind_track(rt, 0);
        set_field(rt, track, "instrument-type", Value::String("sampler".into()));
        set_field(rt, track, "mod-output", Value::Bool(false));
        let group_bus = rt.keyed_instance("eseq.kinds:bus", &[2]).unwrap();
        let route = rt.register_keyed_instance("eseq.kinds:route", &[0]).unwrap();
        set_field(rt, route, "source", Value::Instance(track));
        set_field(rt, route, "dest-bus", Value::Instance(group_bus));
        set_field(rt, route, "input", Value::Number(1.0));
        let project = kind_singleton_rt(rt, "project");
        set_field(rt, project, "routes", instance_list([route]));
    }
    editor.runtime_mut().run_reactive_cycle();
    editor.refresh_runtime_side_effects();
    let mixer_id = editor.buffers.iter().find(|b| b.name == "*mixer*").unwrap().id;
    editor.set_active_buffer(mixer_id);

    // Use the real tiled pointer path, including the cable interception
    // before ordinary widget dispatch. Callback-only tests miss this bug.
    for x_fraction in [0.35, 0.5, 0.65, 0.8, 0.95] {
        for y_fraction in [0.2, 0.5, 0.8] {
            editor.runtime_mut().eval_str(
                "(do (seq-clear-delete-target) (set! eseq.seq-core-state/selected-bus -1))",
            ).unwrap();
            editor.refresh_runtime_side_effects();
            let frame = eseqlisp::frame::build_tiled_render_frame_borderless(&mut editor, 140, 50);
            let tile = frame.tiles.iter().find(|t| t.frame.buffer_name == "*mixer*").unwrap();
            let layout = tile.frame.widget_layout.as_deref().unwrap();
            let badge = find_layout_node_by_stable_key_suffix(layout, "/group-badge-7").unwrap();
            assert_finite_nonzero_rect(badge, "group badge");
            let source = find_layout_node_by_stable_key_suffix(layout, "/mod-out-0").unwrap();
            assert_eq!(source.props.get("active"), Some(&Value::Bool(false)));
            let at = (
                tile.rect.col + badge.rect.col + badge.rect.width * x_fraction
                    - tile.frame.widget_layout_scroll_left,
                tile.rect.row + badge.rect.row + badge.rect.height * y_fraction
                    - tile.frame.widget_scroll_top,
            );
            assert!(at.0 >= tile.rect.col && at.0 < tile.rect.col + tile.rect.width);
            assert!(at.1 >= tile.rect.row && at.1 < tile.rect.row + tile.rect.height);
            editor.active_leaf_mut().last_widget_click = None;
            for kind in [MouseEventKind::Down(MouseButton::Left), MouseEventKind::Up(MouseButton::Left)] {
                editor.handle_tiled_mouse_precise(MouseEvent {
                    kind,
                    column: at.0 as u16,
                    row: at.1 as u16,
                    modifiers: KeyModifiers::NONE,
                }, at.0, at.1, 0);
                editor.runtime_mut().run_reactive_cycle();
                editor.refresh_runtime_side_effects();
            }
            assert_eq!(
                editor.runtime_mut().eval_str("(seq-active-delete-target-kind)").unwrap(),
                Some(Value::String("mixer-group".into())),
                "badge click at ({x_fraction}, {y_fraction}) must select the group",
            );
            assert_eq!(
                editor.runtime_mut().eval_str("eseq.seq-core-state/selected-bus").unwrap(),
                Some(Value::Number(2.0)),
            );
        }
    }
}

#[test]
fn group_menu_color_row_opens_its_submenu_on_first_hover() {
    let mut editor = full_grid_editor_for_scroll_tests();
    set_full_grid_track_count(&mut editor, 3, 16);
    apply_group_bindings(&mut editor, rack_group_fixture(false));
    editor.runtime_mut().run_reactive_cycle();
    editor.refresh_runtime_side_effects();
    assert!(editor.switch_active_tile_to_buffer_named("*mixer*"));
    let frame = eseqlisp::frame::build_tiled_render_frame_borderless(&mut editor, 180, 70);
    let tile = frame.tiles.iter().find(|t| t.frame.buffer_name == "*mixer*").unwrap();
    let layout = tile.frame.widget_layout.as_deref().unwrap();
    let badge = find_layout_node_by_stable_key_suffix(layout, "group-badge-7").expect("group badge");
    let at = || map_value([("col", Value::Number(20.0)), ("row", Value::Number(10.0))]);
    editor.runtime_mut().invoke(
        badge.props["on-right-click"].clone(),
        vec![map_value([("col", Value::Number(20.0)), ("row", Value::Number(10.0)), ("at", at())])],
    ).expect("open group menu");
    editor.runtime_mut().run_reactive_cycle();
    editor.refresh_runtime_side_effects();

    let frame = eseqlisp::frame::build_tiled_render_frame_borderless(&mut editor, 180, 70);
    let tile = frame.tiles.iter().find(|t| t.frame.buffer_name == "*mixer*").unwrap();
    let layout = tile.frame.widget_layout.as_deref().unwrap();
    fn open_menu(node: &eseqlisp::layout::LayoutNode) -> Option<&eseqlisp::layout::LayoutNode> {
        if node.widget_type == "context-menu" && !node.children.is_empty() { return Some(node); }
        node.children.iter().find_map(open_menu)
    }
    let menu = open_menu(layout).expect("open group menu");
    let color = find_layout_node_by_stable_key_suffix(layout, "/track-menu-:color-menu").expect("color row");
    let (scroll_left, scroll_top) = (tile.frame.widget_layout_scroll_left, tile.frame.widget_scroll_top);
    let at = (
        tile.rect.col + color.rect.col + color.rect.width * 0.5 - scroll_left,
        tile.rect.row + color.rect.row + color.rect.height * 0.5 - scroll_top,
    );
    // The GPU pass registers the open menu's panel; mirror that, then make
    // a different tile active, as when the mixer was never clicked.
    let rows = &menu.children;
    let top = rows.iter().map(|r| r.rect.row).fold(f32::MAX, f32::min);
    let bottom = rows.iter().map(|r| r.rect.row + r.rect.height).fold(0.0, f32::max);
    let mixer_tile = tile.tile_id;
    let other = frame.tiles.iter().find(|t| t.tile_id != mixer_tile).expect("another tile").tile_id;
    editor.switch_active_tile(other);
    eseqlisp::widget_render::push_overlay(eseqlisp::widget_render::OverlayEntry {
        widget_id: menu.widget_id,
        rect: eseqlisp::layout::Rect {
            row: top - scroll_top - 0.5, col: color.rect.col - scroll_left,
            width: color.rect.width, height: bottom - top + 1.0,
        },
        kind: eseqlisp::widget_render::OverlayKind::Modal,
    });
    editor.handle_tiled_mouse_precise(MouseEvent {
        kind: MouseEventKind::Moved, column: at.0 as u16, row: at.1 as u16, modifiers: KeyModifiers::NONE,
    }, at.0, at.1, 0);
    editor.runtime_mut().run_reactive_cycle();
    editor.refresh_runtime_side_effects();
    let frame = eseqlisp::frame::build_tiled_render_frame_borderless(&mut editor, 180, 70);
    let tile = frame.tiles.iter().find(|t| t.frame.buffer_name == "*mixer*").unwrap();
    let layout = tile.frame.widget_layout.as_deref().unwrap();
    assert!(
        find_layout_node_by_stable_key_suffix(layout, "/track-menu-:set-color-0").is_some(),
        "hovering Color opens the palette submenu",
    );

    // Hovering another row closes it: the menu's identity changes across the
    // relayout that opened the submenu, which used to latch Color open.
    let ungroup = find_layout_node_by_stable_key_suffix(layout, "/track-menu-:ungroup").expect("ungroup row");
    let at = (
        tile.rect.col + ungroup.rect.col + ungroup.rect.width * 0.5 - scroll_left,
        tile.rect.row + ungroup.rect.row + ungroup.rect.height * 0.5 - scroll_top,
    );
    pointer_at(&mut editor, MouseEventKind::Moved, at);
    let frame = eseqlisp::frame::build_tiled_render_frame_borderless(&mut editor, 180, 70);
    let tile = frame.tiles.iter().find(|t| t.frame.buffer_name == "*mixer*").unwrap();
    let layout = tile.frame.widget_layout.as_deref().unwrap();
    assert!(
        find_layout_node_by_stable_key_suffix(layout, "/track-menu-:set-color-0").is_none(),
        "hovering another row closes the palette submenu",
    );
}

#[test]
fn mixer_height_grows_clips_anchors_meters_and_collapses_or_restores_sequencer() {
    let mut editor = full_grid_editor_for_scroll_tests();
    set_full_grid_track_count(&mut editor, 3, 16);
    editor.runtime_mut().eval_str("(eseq.seq-layout/apply-fx-layout)").unwrap();
    editor.refresh_runtime_side_effects();

    // Compact startup: *mixer* starts at a comfortable compact height, with *sequencer* above it.
    let frame = eseqlisp::frame::build_tiled_render_frame_borderless(&mut editor, 180, 70);
    let seq_tile = frame.tiles.iter().find(|t| t.frame.buffer_name == "*sequencer*").expect("sequencer tile");
    let mix_tile = frame.tiles.iter().find(|t| t.frame.buffer_name == "*mixer*").expect("mixer tile");
    let compact_mix_h = mix_tile.rect.height;
    assert!(
        (10.0..=15.0).contains(&compact_mix_h),
        "starts at comfortable compact mixer height: {compact_mix_h}"
    );
    let compact_layout = mix_tile.frame.widget_layout.as_deref().expect("mixer layout");
    let compact_meter = find_layout_node_by_stable_key(compact_layout, "mixer-v2-track-meter-0")
        .expect("compact track meter")
        .rect;
    let compact_pan = find_layout_node_by_stable_key_suffix(compact_layout, "/track-pan-0")
        .expect("compact track pan knob")
        .rect;

    // Drag the sequencer/mixer divider upward to grow *mixer* significantly.
    let divider_x = mix_tile.rect.col + mix_tile.rect.width * 0.5;
    let divider_y = (seq_tile.rect.row + seq_tile.rect.height + mix_tile.rect.row) * 0.5;
    let target_y = seq_tile.rect.row + 12.0;
    pointer_at(&mut editor, MouseEventKind::Down(MouseButton::Left), (divider_x, divider_y));
    pointer_at(&mut editor, MouseEventKind::Drag(MouseButton::Left), (divider_x, target_y));
    pointer_at(&mut editor, MouseEventKind::Up(MouseButton::Left), (divider_x, target_y));
    editor.refresh_runtime_side_effects();

    let tall_frame = eseqlisp::frame::build_tiled_render_frame_borderless(&mut editor, 180, 70);
    let tall_mix = tall_frame.tiles.iter().find(|t| t.frame.buffer_name == "*mixer*").expect("tall mixer tile");
    assert!(
        tall_mix.rect.height > compact_mix_h + 15.0,
        "dragging divider up should grow mixer: compact={compact_mix_h}, tall={}",
        tall_mix.rect.height
    );
    let tall_layout = tall_mix.frame.widget_layout.as_deref().expect("tall mixer layout");
    let tall_meter = find_layout_node_by_stable_key(tall_layout, "mixer-v2-track-meter-0")
        .expect("tall track meter")
        .rect;
    let tall_pan = find_layout_node_by_stable_key_suffix(tall_layout, "/track-pan-0")
        .expect("tall track pan knob")
        .rect;
    let tall_buttons = find_layout_node_by_stable_key(tall_layout, "mixer-v2-strip-buttons-0")
        .expect("tall track buttons")
        .rect;
    assert!(
        (tall_meter.height - compact_meter.height).abs() < 0.1,
        "the meter section keeps its own height; the clips take the growth: compact={}, tall={}",
        compact_meter.height,
        tall_meter.height
    );
    assert!(
        (tall_buttons.row + tall_buttons.height - (tall_meter.row + tall_meter.height)).abs() < 0.5,
        "vertical mute/solo/arm buttons should stay anchored to the bottom of the meter section: buttons={tall_buttons:?}, meter={tall_meter:?}"
    );
    assert!(
        tall_pan.row > compact_pan.row + 10.0 && tall_pan.row + tall_pan.height <= tall_buttons.row + 0.3,
        "pan knob should stay anchored above the bottom buttons as the strip grows: compact_pan={compact_pan:?}, tall_pan={tall_pan:?}, buttons={tall_buttons:?}"
    );

    // Drag the divider all the way up past *sequencer*'s collapse threshold -> full mix mode.
    let tall_seq = tall_frame.tiles.iter().find(|t| t.frame.buffer_name == "*sequencer*").expect("tall seq");
    let divider_y = (tall_seq.rect.row + tall_seq.rect.height + tall_mix.rect.row) * 0.5;
    let collapse_y = tall_seq.rect.row + 1.5;
    pointer_at(&mut editor, MouseEventKind::Down(MouseButton::Left), (divider_x, divider_y));
    pointer_at(&mut editor, MouseEventKind::Drag(MouseButton::Left), (divider_x, collapse_y));
    pointer_at(&mut editor, MouseEventKind::Up(MouseButton::Left), (divider_x, collapse_y));
    editor.refresh_runtime_side_effects();

    assert_eq!(
        editor.runtime_mut().eval_str("eseq.seq-core-state/sequencer-panel-visible").unwrap(),
        Some(Value::Bool(false)),
        "dragging mixer up until sequencer is unseen should toggle sequencer off"
    );
    let full_frame = eseqlisp::frame::build_tiled_render_frame_borderless(&mut editor, 180, 70);
    assert!(
        full_frame.tiles.iter().all(|t| t.frame.buffer_name != "*sequencer*"),
        "sequencer tile should be hidden in full mix mode"
    );
    let full_mix = full_frame.tiles.iter().find(|t| t.frame.buffer_name == "*mixer*").expect("full mixer tile");

    // Dragging downward from *mixer*'s top edge should bring *sequencer* back.
    let top_edge_y = full_mix.rect.row + 0.1;
    pointer_at(&mut editor, MouseEventKind::Down(MouseButton::Left), (divider_x, top_edge_y));
    pointer_at(&mut editor, MouseEventKind::Drag(MouseButton::Left), (divider_x, top_edge_y + 2.5));
    pointer_at(&mut editor, MouseEventKind::Drag(MouseButton::Left), (divider_x, top_edge_y + 16.0));
    pointer_at(&mut editor, MouseEventKind::Up(MouseButton::Left), (divider_x, top_edge_y + 16.0));
    editor.refresh_runtime_side_effects();

    assert_eq!(
        editor.runtime_mut().eval_str("eseq.seq-core-state/sequencer-panel-visible").unwrap(),
        Some(Value::Bool(true)),
        "shrinking mixer from its top edge should bring the sequencer back"
    );
    let restored_frame = eseqlisp::frame::build_tiled_render_frame_borderless(&mut editor, 180, 70);
    assert!(
        restored_frame.tiles.iter().any(|t| t.frame.buffer_name == "*sequencer*"),
        "sequencer tile should be visible again after pulling mixer down"
    );
}

#[test]
fn mixer_progressive_hiding_internal_separator_and_three_pane_resize() {
    let mut editor = full_grid_editor_for_scroll_tests();
    set_full_grid_track_count(&mut editor, 3, 16);
    editor
        .runtime_mut()
        .eval_str("(setopt eseq.seq-core-state/mixer-show-clip-grid true)")
        .unwrap();
    editor
        .runtime_mut()
        .eval_str("(eseq.seq-layout/apply-piano-roll-layout)")
        .unwrap();
    editor.refresh_runtime_side_effects();

    // 1. Dragged from its three-clip-row start to a comfortable full height
    //    (~20 rows): sends, pan, full buttons, meter, mod ports, and track badge
    //    are all visible, and mod ports have vertical breathing room above the
    //    track badge.
    let frame = eseqlisp::frame::build_tiled_render_frame_borderless(&mut editor, 180, 70);
    let start = frame.tiles.iter().find(|t| t.frame.buffer_name == "*mixer*").expect("mixer tile").rect;
    let (x, y) = (start.col + start.width * 0.5, start.row - 0.3);
    pointer_at(&mut editor, MouseEventKind::Down(MouseButton::Left), (x, y));
    pointer_at(&mut editor, MouseEventKind::Drag(MouseButton::Left), (x, y - 6.0));
    pointer_at(&mut editor, MouseEventKind::Up(MouseButton::Left), (x, y - 6.0));
    let frame = eseqlisp::frame::build_tiled_render_frame_borderless(&mut editor, 180, 70);
    let mix_tile = frame.tiles.iter().find(|t| t.frame.buffer_name == "*mixer*").expect("mixer tile");
    let mix_h_before_sep = mix_tile.rect.height;
    assert!(mix_h_before_sep >= 14.0, "the dragged mixer should be roomy: {mix_h_before_sep}");
    let layout = mix_tile.frame.widget_layout.as_deref().expect("mixer layout");
    assert!(find_layout_node_by_stable_key_suffix(layout, "/track-0-send-1").is_some(), "sends visible when full");
    assert!(find_layout_node_by_stable_key_suffix(layout, "/track-pan-0").is_some(), "pan visible when full");
    assert!(find_layout_node_by_stable_key(layout, "mixer-v2-strip-buttons-0").is_some(), "full buttons visible when full");
    assert!(find_layout_node_by_stable_key(layout, "mixer-v2-track-meter-0").is_some(), "meter visible when full");
    let mod_ports = find_layout_node_by_stable_key_suffix(layout, "/mod-ports-0").expect("mod ports visible");
    let label = find_layout_node_by_stable_key(layout, "mixer-v2-strip-label-0").expect("track badge visible");
    let gap_above_badge = label.rect.row - (mod_ports.rect.row + mod_ports.rect.height);
    assert!(
        gap_above_badge >= 0.15,
        "mod ports should have vertical padding above the badge: mod={:?}, label={:?}, gap={gap_above_badge}",
        mod_ports.rect,
        label.rect
    );

    // 2. Dragging the internal clips+sends / meter separator DOWN shrinks the
    //    meter section (hiding pan and switching to compact M/S/R buttons) and
    //    grows the clips area WITHOUT resizing the outer *mixer* tile.
    let sep = find_layout_node_by_stable_key_suffix(layout, "/mixer-clip-split-0").expect("internal separator");
    let sep_x = mix_tile.rect.col + sep.rect.col + sep.rect.width * 0.5;
    let sep_y = mix_tile.rect.row + sep.rect.row + sep.rect.height * 0.5;
    let clips_before = find_layout_node_by_stable_key(layout, "mixer-v2-track-pattern-grid-0")
        .expect("clips grid")
        .rect
        .height;
    pointer_at(&mut editor, MouseEventKind::Down(MouseButton::Left), (sep_x, sep_y));
    pointer_at(&mut editor, MouseEventKind::Drag(MouseButton::Left), (sep_x, sep_y + 3.5));
    pointer_at(&mut editor, MouseEventKind::Up(MouseButton::Left), (sep_x, sep_y + 3.5));

    let after_sep_frame = eseqlisp::frame::build_tiled_render_frame_borderless(&mut editor, 180, 70);
    let after_sep_mix = after_sep_frame.tiles.iter().find(|t| t.frame.buffer_name == "*mixer*").expect("mixer tile");
    assert!(
        (after_sep_mix.rect.height - mix_h_before_sep).abs() < 0.05,
        "dragging internal separator must NEVER resize the outer mixer tile: before={mix_h_before_sep}, after={}",
        after_sep_mix.rect.height
    );
    let after_sep_layout = after_sep_mix.frame.widget_layout.as_deref().expect("mixer layout");
    let clips_after = find_layout_node_by_stable_key(after_sep_layout, "mixer-v2-track-pattern-grid-0")
        .expect("clips grid")
        .rect
        .height;
    assert!(clips_after > clips_before + 2.0, "clips should grow when separator moves down: {clips_before} -> {clips_after}");
    assert!(
        find_layout_node_by_stable_key_suffix(after_sep_layout, "/track-pan-0").is_none(),
        "pan knob must hide when meter section shrinks compact"
    );
    assert!(
        find_layout_node_by_stable_key(after_sep_layout, "mixer-v2-strip-buttons-compact-0").is_some(),
        "compact M/S/R buttons must show when meter section shrinks to Ableton compact floor"
    );
    assert!(
        find_layout_node_by_stable_key(after_sep_layout, "mixer-v2-track-meter-0").is_some(),
        "tiny meter must stay visible at internal separator floor"
    );

    // Reset meter preference so outer-pane progressive hiding starts from full default.
    editor
        .runtime_mut()
        .eval_str("(set! eseq.seq-core-state/mixer-project-meter-height nil)")
        .unwrap();
    editor.refresh_runtime_side_effects();

    // 3. Drag the Mixer / Clip Editor (*piano-roll*) divider UP:
    //    a) First it pushes *mixer* upward at its full height while shrinking
    //       ONLY *sequencer* above it (mixer keeps its sends/pan/meter intact).
    //    b) Continuing UP collapses *sequencer* and seamlessly hands off to
    //       shrink *mixer* down to a tiny clip sliver (meter hidden).
    //    c) Continuing UP collapses *mixer* too, letting *piano-roll* fill the
    //       entire workspace.
    let pre_grow = eseqlisp::frame::build_tiled_render_frame_borderless(&mut editor, 180, 70);
    let seq_t = pre_grow.tiles.iter().find(|t| t.frame.buffer_name == "*sequencer*").unwrap();
    let mix_t = pre_grow.tiles.iter().find(|t| t.frame.buffer_name == "*mixer*").unwrap();
    let clip_t = pre_grow.tiles.iter().find(|t| t.frame.buffer_name == "*piano-roll*").unwrap();
    let mix_h_initial = mix_t.rect.height;
    let seq_h_initial = seq_t.rect.height;
    let div_x = mix_t.rect.col + mix_t.rect.width * 0.5;
    let div_y = (mix_t.rect.row + mix_t.rect.height + clip_t.rect.row) * 0.5;

    // 3a. Drag UP by 6 rows: *sequencer* shrinks, *mixer* preserves its height.
    pointer_at(&mut editor, MouseEventKind::Down(MouseButton::Left), (div_x, div_y));
    pointer_at(&mut editor, MouseEventKind::Drag(MouseButton::Left), (div_x, div_y - 6.0));
    let mid_frame = eseqlisp::frame::build_tiled_render_frame_borderless(&mut editor, 180, 70);
    let mid_seq = mid_frame.tiles.iter().find(|t| t.frame.buffer_name == "*sequencer*").expect("seq still visible");
    let mid_mix = mid_frame.tiles.iter().find(|t| t.frame.buffer_name == "*mixer*").expect("mix still visible");
    assert!(
        (mid_mix.rect.height - mix_h_initial).abs() < 0.35,
        "mixer height must stay preserved while sequencer shrinks: before={mix_h_initial}, after={}",
        mid_mix.rect.height
    );
    assert!(
        mid_seq.rect.height < seq_h_initial - 4.0,
        "only sequencer should shrink first: before={seq_h_initial}, after={}",
        mid_seq.rect.height
    );
    let mid_layout = mid_mix.frame.widget_layout.as_deref().expect("mid mixer layout");
    assert!(
        find_layout_node_by_stable_key_suffix(mid_layout, "/track-0-send-1").is_some(),
        "mixer sends must stay visible while sequencer shrinks above it"
    );

    // 3b. Continue the same drag UP far enough to collapse *sequencer* and then
    //     shrink *mixer* down to its minimum pure-clips stage (~5.1 rows: 2 full
    //     clip rows + clip-stop bar + track badge; +0.5 accounts for half the
    //     1-row divider gap below *mixer*).
    let sliver_y = seq_t.rect.row + 5.7;
    pointer_at(&mut editor, MouseEventKind::Drag(MouseButton::Left), (div_x, sliver_y));
    let tiny_frame = eseqlisp::frame::build_tiled_render_frame_borderless(&mut editor, 180, 70);
    assert!(
        tiny_frame.tiles.iter().all(|t| t.frame.buffer_name != "*sequencer*"),
        "sequencer should collapse once pushed to nothing"
    );
    let tiny_mix = tiny_frame.tiles.iter().find(|t| t.frame.buffer_name == "*mixer*").expect("mix sliver");
    let tall_clip = tiny_frame.tiles.iter().find(|t| t.frame.buffer_name == "*piano-roll*").expect("clip");
    assert!(
        tall_clip.rect.height > 55.0,
        "clip editor should grow freely after sequencer collapses and mixer shrinks: {}",
        tall_clip.rect.height
    );
    assert!(
        tiny_mix.rect.height <= 6.0,
        "mixer should shrink to its 2-clip-row minimum once sequencer is gone: {}",
        tiny_mix.rect.height
    );
    let tiny_layout = tiny_mix.frame.widget_layout.as_deref().expect("tiny mixer layout");
    assert!(find_layout_node_by_stable_key_suffix(tiny_layout, "/track-0-send-1").is_none(), "sends hidden in pure-clips min");
    assert!(find_layout_node_by_stable_key_suffix(tiny_layout, "/track-pan-0").is_none(), "pan hidden in pure-clips min");
    assert!(find_layout_node_by_stable_key(tiny_layout, "mixer-v2-track-meter-0").is_none(), "meter hidden in pure-clips min");
    let sliver_clips = find_layout_node_by_stable_key(tiny_layout, "mixer-v2-track-pattern-grid-0")
        .expect("clips area remains visible");
    let sliver_stop = find_layout_node_by_stable_key(tiny_layout, "mixer-v2-track-clip-stop-0")
        .expect("clip-stop bar remains visible alongside 2 clip rows");
    let sliver_badge = find_layout_node_by_stable_key(tiny_layout, "mixer-v2-strip-label-0")
        .expect("track badge remains visible");
    assert!(
        sliver_clips.rect.height >= 2.25
            && sliver_stop.rect.height >= 0.8
            && sliver_badge.rect.height >= 0.8,
        "minimum pure-clips stage keeps 2 full clip rows + clip-stop + badge: clips={:?}, stop={:?}, badge={:?}",
        sliver_clips.rect,
        sliver_stop.rect,
        sliver_badge.rect
    );

    // 3c. Continue the same drag all the way to the top edge: *mixer* collapses
    //     too, leaving *piano-roll* occupying the entire workspace.
    pointer_at(&mut editor, MouseEventKind::Drag(MouseButton::Left), (div_x, seq_t.rect.row + 0.5));
    pointer_at(&mut editor, MouseEventKind::Up(MouseButton::Left), (div_x, seq_t.rect.row + 0.5));
    let full_clip_frame = eseqlisp::frame::build_tiled_render_frame_borderless(&mut editor, 180, 70);
    assert!(
        full_clip_frame.tiles.iter().all(|t| t.frame.buffer_name != "*sequencer*" && t.frame.buffer_name != "*mixer*"),
        "both sequencer and mixer should be hidden when clip editor is dragged all the way up"
    );
    let full_clip = full_clip_frame
        .tiles
        .iter()
        .find(|t| t.frame.buffer_name == "*piano-roll*")
        .expect("full-height clip editor");
    assert!(full_clip.rect.height > 60.0, "full clip editor should span workspace: {}", full_clip.rect.height);

    // 4. Pull down from the top edge of full-height *piano-roll* to restore
    //    *mixer*, then restore *sequencer* and verify 3-pane downward push
    //    into *piano-roll* still works.
    let top_y = full_clip.rect.row + 0.1;
    pointer_at(&mut editor, MouseEventKind::Down(MouseButton::Left), (div_x, top_y));
    pointer_at(&mut editor, MouseEventKind::Drag(MouseButton::Left), (div_x, top_y + 18.0));
    pointer_at(&mut editor, MouseEventKind::Up(MouseButton::Left), (div_x, top_y + 18.0));
    let restored_mix_frame = eseqlisp::frame::build_tiled_render_frame_borderless(&mut editor, 180, 70);
    assert!(
        restored_mix_frame.tiles.iter().any(|t| t.frame.buffer_name == "*mixer*"),
        "pulling down from full clip editor top edge should bring back *mixer*"
    );

    editor.runtime_mut().eval_str("(eseq.seq-panels/seq-show-sequencer-panel)").unwrap();
    editor.refresh_runtime_side_effects();
    let three_pane = eseqlisp::frame::build_tiled_render_frame_borderless(&mut editor, 180, 70);
    let three_seq = three_pane.tiles.iter().find(|t| t.frame.buffer_name == "*sequencer*").expect("seq");
    let three_mix = three_pane.tiles.iter().find(|t| t.frame.buffer_name == "*mixer*").expect("mix");
    let seq_mix_y = (three_seq.rect.row + three_seq.rect.height + three_mix.rect.row) * 0.5;
    pointer_at(&mut editor, MouseEventKind::Down(MouseButton::Left), (div_x, seq_mix_y));
    pointer_at(&mut editor, MouseEventKind::Drag(MouseButton::Left), (div_x, 46.0));
    pointer_at(&mut editor, MouseEventKind::Up(MouseButton::Left), (div_x, 46.0));

    let grown_seq_frame = eseqlisp::frame::build_tiled_render_frame_borderless(&mut editor, 180, 70);
    let grown_seq = grown_seq_frame.tiles.iter().find(|t| t.frame.buffer_name == "*sequencer*").expect("seq");
    let shrunk_clip = grown_seq_frame.tiles.iter().find(|t| t.frame.buffer_name == "*piano-roll*").expect("clip");
    assert!(
        grown_seq.rect.height > 35.0,
        "sequencer should grow by pushing into clip editor: {}",
        grown_seq.rect.height
    );
    assert!(
        shrunk_clip.rect.height >= 11.4,
        "clip editor should clamp at its min-height during downward seq push: {}",
        shrunk_clip.rect.height
    );
}

#[test]
fn piano_roll_collapses_when_dragged_to_zero_and_fx_keeps_upper_panel() {
    let mut editor = full_grid_editor_for_scroll_tests();
    set_full_grid_track_count(&mut editor, 3, 16);
    editor
        .runtime_mut()
        .eval_str("(eseq.seq-layout/apply-piano-roll-layout)")
        .unwrap();
    editor.refresh_runtime_side_effects();

    // 1. Dragging *piano-roll* divider all the way down past min-height toward 0
    //    collapses *piano-roll* (just like *fx*).
    let frame = eseqlisp::frame::build_tiled_render_frame_borderless(&mut editor, 160, 50);
    let mix_t = frame.tiles.iter().find(|t| t.frame.buffer_name == "*mixer*").expect("mix");
    let clip_t = frame.tiles.iter().find(|t| t.frame.buffer_name == "*piano-roll*").expect("clip");
    let div_x = mix_t.rect.col + mix_t.rect.width * 0.5;
    let div_y = (mix_t.rect.row + mix_t.rect.height + clip_t.rect.row) * 0.5;
    pointer_at(&mut editor, MouseEventKind::Down(MouseButton::Left), (div_x, div_y));
    pointer_at(&mut editor, MouseEventKind::Drag(MouseButton::Left), (div_x, 49.5));
    pointer_at(&mut editor, MouseEventKind::Up(MouseButton::Left), (div_x, 49.5));

    let after_collapse = eseqlisp::frame::build_tiled_render_frame_borderless(&mut editor, 160, 50);
    assert!(
        after_collapse.tiles.iter().all(|t| t.frame.buffer_name != "*piano-roll*"),
        "dragging piano roll down to 0 height should collapse it"
    );

    // 2. Reopen *piano-roll*, hide both *sequencer* and *mixer* -> allowed.
    editor
        .runtime_mut()
        .eval_str(
            "(do (set! eseq.seq-core-state/lower-panel-visible true) \
                 (eseq.seq-layout/apply-piano-roll-layout) \
                 (eseq.seq-panels/seq-hide-sequencer-panel) \
                 (eseq.seq-panels/seq-hide-mixer-panel))",
        )
        .unwrap();
    editor.refresh_runtime_side_effects();
    let solo_clip = eseqlisp::frame::build_tiled_render_frame_borderless(&mut editor, 160, 50);
    assert!(solo_clip.tiles.iter().any(|t| t.frame.buffer_name == "*piano-roll*"));
    assert!(solo_clip.tiles.iter().all(|t| t.frame.buffer_name != "*sequencer*" && t.frame.buffer_name != "*mixer*"));

    // 3. Switching to fixed-height *fx* must restore an upper panel above it,
    //    and dragging the *fx* divider UP must NOT collapse that upper panel.
    editor
        .runtime_mut()
        .eval_str("(eseq.seq-layout/apply-fx-layout)")
        .unwrap();
    editor.refresh_runtime_side_effects();
    let fx_frame = eseqlisp::frame::build_tiled_render_frame_borderless(&mut editor, 160, 50);
    let fx_seq = fx_frame.tiles.iter().find(|t| t.frame.buffer_name == "*sequencer*").expect("sequencer restored above *fx*");
    let fx_tile = fx_frame.tiles.iter().find(|t| t.frame.buffer_name == "*fx*").expect("fx tile");
    let fx_div_y = (fx_seq.rect.row + fx_seq.rect.height + fx_tile.rect.row) * 0.5;
    pointer_at(&mut editor, MouseEventKind::Down(MouseButton::Left), (div_x, fx_div_y));
    pointer_at(&mut editor, MouseEventKind::Drag(MouseButton::Left), (div_x, fx_seq.rect.row + 0.5));
    pointer_at(&mut editor, MouseEventKind::Up(MouseButton::Left), (div_x, fx_seq.rect.row + 0.5));

    let after_fx_up = eseqlisp::frame::build_tiled_render_frame_borderless(&mut editor, 160, 50);
    assert!(
        after_fx_up.tiles.iter().any(|t| t.frame.buffer_name == "*sequencer*"),
        "dragging fixed-height *fx* divider UP must never collapse the panel above it"
    );
}

#[test]
fn default_startup_mixer_height_shows_every_strip_element_but_sends_with_clips() {
    for clips in [false, true] {
        for transport_row in [false, true] {
            let mut editor = full_grid_editor_for_scroll_tests();
            set_full_grid_track_count(&mut editor, 3, 16);
            editor
                .runtime_mut()
                .eval_str(&format!(
                    "(do (setopt eseq.seq-core-state/mixer-show-clip-grid {}) \
                         (setopt eseq.seq-layout/transport-row {}) \
                         (eseq.seq-layout/apply-fx-layout))",
                    if clips { "true" } else { "false" },
                    if transport_row { "true" } else { "false" },
                ))
                .unwrap();
            editor.refresh_runtime_side_effects();

            // Default window height (~850px at 13pt) is ~45 rows.
            let frame = eseqlisp::frame::build_tiled_render_frame_borderless(&mut editor, 140, 45);
            let mix_tile = frame
                .tiles
                .iter()
                .find(|t| t.frame.buffer_name == "*mixer*")
                .expect("mixer tile");
            let layout = mix_tile.frame.widget_layout.as_deref().expect("mixer layout");
            // With clips the mixer starts just tall enough for three clip
            // rows; sends come in once it is dragged taller.
            let send = find_layout_node_by_stable_key_suffix(layout, "/track-0-send-1");
            assert_eq!(
                send.is_some(),
                !clips,
                "sends at startup (clips={clips}, transport_row={transport_row}, mixer_h={})",
                mix_tile.rect.height
            );
            if clips {
                let grid = find_layout_node_by_stable_key(layout, "mixer-v2-track-pattern-grid-0")
                    .expect("clip grid visible at startup");
                let Value::Number(rows) = editor
                    .runtime_mut()
                    .eval_str("(* 3 (+ 1.3125 0.07) (eseq.mixer/clip-cell-scale))")
                    .unwrap()
                    .unwrap()
                else {
                    panic!("three rows' height");
                };
                let spare = grid.rect.height - rows as f32;
                // Borders and padding are fixed in pixels, so they weigh more
                // in this test's small cells than in the app's.
                assert!((-0.4..0.4).contains(&spare), "three clip rows fit: {spare} spare");
            }
            let pan = find_layout_node_by_stable_key_suffix(layout, "/track-pan-0")
                .expect("pan knob visible at startup");
            assert_finite_nonzero_rect(pan, "startup pan knob");
            let buttons = find_layout_node_by_stable_key(layout, "mixer-v2-strip-buttons-0")
                .expect("full M/S/R buttons visible at startup");
            assert_finite_nonzero_rect(buttons, "startup M/S/R buttons");
            let meter = find_layout_node_by_stable_key(layout, "mixer-v2-track-meter-0")
                .expect("meter visible at startup");
            assert_finite_nonzero_rect(meter, "startup meter");
            let mod_ports = find_layout_node_by_stable_key_suffix(layout, "/mod-ports-0")
                .expect("mod ports visible at startup");
            assert_finite_nonzero_rect(mod_ports, "startup mod ports");
            let label = find_layout_node_by_stable_key(layout, "mixer-v2-strip-label-0")
                .expect("track label visible at startup");
            assert_finite_nonzero_rect(label, "startup track label");
        }
    }
}

#[test]
fn grouped_mixer_strips_never_overflow_headers_when_shrunk() {
    let mut editor = full_grid_editor_for_scroll_tests();
    editor.set_layout_aspect(2.0);
    set_full_grid_track_count(&mut editor, 4, 16);
    let mut group = rack_group_fixture(false);
    group.rack = None;
    group.members = vec![0, 1];
    apply_group_bindings(&mut editor, group);

    let set_mixer_height = |editor: &mut Editor, h: f32| {
        editor
            .runtime_mut()
            .eval_str(&format!(
                "(set-layout (list :rows :gap 0 \
                   0.5 (list :buf \"*mixer*\" :hide-status true :borderless true :min-height {h:.2} :max-height {h:.2}) \
                   0.5 (list :buf \"*fx*\" :hide-status true :borderless true)))"
            ))
            .unwrap();
        editor.refresh_runtime_side_effects();
    };

    for clips in [true, false] {
        for min_meter in [false, true] {
            editor
                .runtime_mut()
                .eval_str(&format!(
                    "(do (setopt eseq.seq-core-state/mixer-show-clip-grid {}) \
                         (set! eseq.seq-core-state/mixer-project-meter-height {}))",
                    if clips { "true" } else { "false" },
                    if min_meter { "eseq.mixer/meter-section-min" } else { "nil" },
                ))
                .unwrap();
            editor.refresh_runtime_side_effects();

            let mut step = 0;
            while step <= 35 {
                let h = 12.0 - step as f32 * 0.25;
                step += 1;
                set_mixer_height(&mut editor, h);
                let frame = eseqlisp::frame::build_tiled_render_frame_borderless(&mut editor, 160, 40);
                let mix_tile = frame
                    .tiles
                    .iter()
                    .find(|t| t.frame.buffer_name == "*mixer*")
                    .expect("mixer tile");
                let layout = mix_tile.frame.widget_layout.as_deref().expect("mixer layout");

                let group_badge = find_layout_node_by_stable_key_suffix(layout, "/group-badge-7")
                    .expect("group badge visible");
                assert_finite_nonzero_rect(group_badge, "group badge");
                assert!(
                    group_badge.rect.row + group_badge.rect.height <= mix_tile.rect.height + 0.05,
                    "group badge overflowed mixer tile at h={h:.2}, clips={clips}, min_meter={min_meter}: badge={:?}, tile_h={}",
                    group_badge.rect,
                    mix_tile.rect.height
                );

                for track_idx in [0usize, 1, 2] {
                    let strip = find_layout_node_by_stable_key(
                        layout,
                        &format!("mixer-v2-track-{track_idx}"),
                    )
                    .unwrap_or_else(|| panic!("strip {track_idx} missing at h={h:.2}"));
                    let label = find_layout_node_by_stable_key(
                        layout,
                        &format!("mixer-v2-strip-label-{track_idx}"),
                    )
                    .unwrap_or_else(|| panic!("label {track_idx} missing at h={h:.2}"));
                    assert_finite_nonzero_rect(strip, "track strip frame");
                    assert_finite_nonzero_rect(label, "track label");

                    let strip_bottom = strip.rect.row + strip.rect.height;
                    let label_bottom = label.rect.row + label.rect.height;
                    assert!(
                        label_bottom <= strip_bottom + 0.05,
                        "track {track_idx} label overflowed its strip at h={h:.2}, clips={clips}, min_meter={min_meter}: label={:?}, strip={:?}",
                        label.rect,
                        strip.rect
                    );
                    assert!(
                        label.rect.row >= strip.rect.row - 0.02,
                        "track {track_idx} label above strip top at h={h:.2}: label={:?}, strip={:?}",
                        label.rect,
                        strip.rect
                    );

                    if let Some(meter) = find_layout_node_by_stable_key(
                        layout,
                        &format!("mixer-v2-track-meter-{track_idx}"),
                    ) {
                        assert!(
                            meter.rect.row + meter.rect.height <= label.rect.row + 0.05,
                            "track {track_idx} meter overlapped label at h={h:.2}, clips={clips}, min_meter={min_meter}: meter={:?}, label={:?}",
                            meter.rect,
                            label.rect
                        );
                    }
                    if let Some(stop) = find_layout_node_by_stable_key(
                        layout,
                        &format!("mixer-v2-track-clip-stop-{track_idx}"),
                    ) {
                        assert!(
                            stop.rect.row + stop.rect.height <= label.rect.row + 0.05,
                            "track {track_idx} clip-stop overlapped label at h={h:.2}, clips={clips}, min_meter={min_meter}: stop={:?}, label={:?}",
                            stop.rect,
                            label.rect
                        );
                    }
                }
            }
        }
    }

    // Verify lockstep transition from the smallest meter stage (2 full clip rows
    // + clip-stop + compact meter + mod ports + output + badge) to pure clips
    // when groups exist: at h=9.6 both grouped and loose strips show meters; at
    // h=8.8 both have switched cleanly in lockstep to no-meters (pure clips).
    editor
        .runtime_mut()
        .eval_str(
            "(do (setopt eseq.seq-core-state/mixer-show-clip-grid true) \
                 (set! eseq.seq-core-state/mixer-project-meter-height nil))",
        )
        .unwrap();
    editor.refresh_runtime_side_effects();

    set_mixer_height(&mut editor, 9.6);
    let tall_frame = eseqlisp::frame::build_tiled_render_frame_borderless(&mut editor, 160, 40);
    let tall_layout = tall_frame
        .tiles
        .iter()
        .find(|t| t.frame.buffer_name == "*mixer*")
        .unwrap()
        .frame
        .widget_layout
        .as_deref()
        .unwrap();
    assert!(
        find_layout_node_by_stable_key(tall_layout, "mixer-v2-track-meter-0").is_some(),
        "grouped track meter visible at h=9.6"
    );
    assert!(
        find_layout_node_by_stable_key(tall_layout, "mixer-v2-track-meter-2").is_some(),
        "loose track meter visible at h=9.6"
    );

    set_mixer_height(&mut editor, 8.8);
    let short_frame = eseqlisp::frame::build_tiled_render_frame_borderless(&mut editor, 160, 40);
    let short_layout = short_frame
        .tiles
        .iter()
        .find(|t| t.frame.buffer_name == "*mixer*")
        .unwrap()
        .frame
        .widget_layout
        .as_deref()
        .unwrap();
    assert!(
        find_layout_node_by_stable_key(short_layout, "mixer-v2-track-meter-0").is_none(),
        "grouped track meter hides cleanly into pure clips at h=8.8"
    );
    assert!(
        find_layout_node_by_stable_key(short_layout, "mixer-v2-track-meter-2").is_none(),
        "loose track meter hides in lockstep with grouped tracks at h=8.8"
    );
}

#[test]
fn mixer_shrinking_stages_keep_two_clip_rows_shrink_meter_then_pure_clips() {
    let mut editor = full_grid_editor_for_scroll_tests();
    editor.set_layout_aspect(2.0);
    set_full_grid_track_count(&mut editor, 3, 16);
    editor
        .runtime_mut()
        .eval_str(
            "(do (setopt eseq.seq-core-state/mixer-show-clip-grid true) \
                 (set! eseq.seq-core-state/mixer-project-meter-height nil))",
        )
        .unwrap();
    editor.refresh_runtime_side_effects();

    let two_clips_min: f32 = match editor
        .runtime_mut()
        .eval_str("(eseq.mixer/two-clip-rows-height)")
        .unwrap()
        .unwrap()
    {
        Value::Number(n) => n as f32,
        other => panic!("expected number, got {other:?}"),
    };

    let layout_at = |editor: &mut Editor, h: f32| -> eseqlisp::layout::LayoutNode {
        editor
            .runtime_mut()
            .eval_str(&format!(
                "(set-layout (list :rows :gap 0 \
                   0.5 (list :buf \"*mixer*\" :hide-status true :borderless true :min-height {h:.2} :max-height {h:.2}) \
                   0.5 (list :buf \"*fx*\" :hide-status true :borderless true)))"
            ))
            .unwrap();
        editor.refresh_runtime_side_effects();
        let frame = eseqlisp::frame::build_tiled_render_frame_borderless(editor, 160, 40);
        frame
            .tiles
            .iter()
            .find(|t| t.frame.buffer_name == "*mixer*")
            .expect("mixer tile")
            .frame
            .widget_layout
            .as_deref()
            .cloned()
            .expect("mixer layout")
    };

    // 1. Tall (16.0): sends, pan, full buttons, meter, mod ports, output, >= 2 clip rows.
    let tall = layout_at(&mut editor, 16.0);
    assert!(find_layout_node_by_stable_key_suffix(&tall, "/track-0-send-1").is_some());
    assert!(find_layout_node_by_stable_key_suffix(&tall, "/track-pan-0").is_some());
    assert!(find_layout_node_by_stable_key(&tall, "mixer-v2-strip-buttons-0").is_some());
    let tall_clips = find_layout_node_by_stable_key(&tall, "mixer-v2-track-pattern-grid-0").unwrap();
    assert!(tall_clips.rect.height >= two_clips_min - 0.02);

    // 2. Medium (11.2): sends and pan are hidden while meter shrinks, yet 2 full
    //    clip rows + clip-stop + output + mod ports remain visible.
    let med = layout_at(&mut editor, 11.2);
    assert!(find_layout_node_by_stable_key_suffix(&med, "/track-0-send-1").is_none(), "sends hidden at 11.2");
    assert!(find_layout_node_by_stable_key_suffix(&med, "/track-pan-0").is_none(), "pan hidden early at 11.2");
    assert!(find_layout_node_by_stable_key(&med, "mixer-v2-strip-buttons-0").is_some(), "full M/S/R still fits at 11.2");
    assert!(find_layout_node_by_stable_key(&med, "mixer-v2-track-meter-0").is_some(), "meter visible at 11.2");
    assert!(find_layout_node_by_stable_key_suffix(&med, "/track-output-0").is_some(), "output stays visible at 11.2");
    assert!(find_layout_node_by_stable_key_suffix(&med, "/mod-ports-0").is_some(), "mod ports stay visible at 11.2");
    let med_clips = find_layout_node_by_stable_key(&med, "mixer-v2-track-pattern-grid-0").unwrap();
    assert!(
        med_clips.rect.height >= two_clips_min - 0.02,
        "2 full clip rows kept while meter shrinks: {} < {}",
        med_clips.rect.height,
        two_clips_min
    );

    // 3. Smallest meter configuration (9.3): compact M/S/R + tiny meter + output +
    //    mod ports + 2 full clip rows + clip-stop + badge.
    let compact_meter = layout_at(&mut editor, 9.3);
    assert!(find_layout_node_by_stable_key_suffix(&compact_meter, "/track-pan-0").is_none());
    assert!(find_layout_node_by_stable_key(&compact_meter, "mixer-v2-strip-buttons-compact-0").is_some(), "compact M/S/R at 9.3");
    assert!(find_layout_node_by_stable_key(&compact_meter, "mixer-v2-track-meter-0").is_some(), "tiny meter visible at 9.3");
    assert!(find_layout_node_by_stable_key_suffix(&compact_meter, "/track-output-0").is_some(), "output visible at smallest meter stage");
    assert!(find_layout_node_by_stable_key_suffix(&compact_meter, "/mod-ports-0").is_some(), "mod ports visible at smallest meter stage");
    let compact_clips = find_layout_node_by_stable_key(&compact_meter, "mixer-v2-track-pattern-grid-0").unwrap();
    assert!(
        compact_clips.rect.height >= two_clips_min - 0.02,
        "2 full clip rows kept at smallest meter stage: {} < {}",
        compact_clips.rect.height,
        two_clips_min
    );
    assert!(find_layout_node_by_stable_key(&compact_meter, "mixer-v2-track-clip-stop-0").is_some());

    // 4. Just below smallest meter stage (8.9): meters, mod ports, and output
    //    disappear -> pure clips mode showing significantly MORE clips!
    let pure_clips_tall = layout_at(&mut editor, 8.9);
    assert!(find_layout_node_by_stable_key(&pure_clips_tall, "mixer-v2-track-meter-0").is_none(), "meter hides below smallest meter stage");
    assert!(find_layout_node_by_stable_key_suffix(&pure_clips_tall, "/mod-ports-0").is_none(), "mod ports hide in pure-clips mode");
    assert!(find_layout_node_by_stable_key_suffix(&pure_clips_tall, "/track-output-0").is_none(), "output hides in pure-clips mode");
    let expanded_clips = find_layout_node_by_stable_key(&pure_clips_tall, "mixer-v2-track-pattern-grid-0").unwrap();
    assert!(
        expanded_clips.rect.height > compact_clips.rect.height + 3.0,
        "hiding meters expands clips area: compact={}, pure_clips={}",
        compact_clips.rect.height,
        expanded_clips.rect.height
    );
    assert!(find_layout_node_by_stable_key(&pure_clips_tall, "mixer-v2-track-clip-stop-0").is_some());

    // 5. Minimum pure-clips stage (4.8): 2 full clip rows + clip-stop + track badge.
    let pure_clips_min = layout_at(&mut editor, 4.8);
    assert!(find_layout_node_by_stable_key(&pure_clips_min, "mixer-v2-track-meter-0").is_none());
    let min_clips = find_layout_node_by_stable_key(&pure_clips_min, "mixer-v2-track-pattern-grid-0").unwrap();
    let min_stop = find_layout_node_by_stable_key(&pure_clips_min, "mixer-v2-track-clip-stop-0").unwrap();
    let min_label = find_layout_node_by_stable_key(&pure_clips_min, "mixer-v2-strip-label-0").unwrap();
    assert!(
        min_clips.rect.height >= two_clips_min - 0.02,
        "2 full clip rows remain visible at mixer-min-height: {} < {}",
        min_clips.rect.height,
        two_clips_min
    );
    assert_finite_nonzero_rect(min_stop, "min pure-clips stop row");
    assert_finite_nonzero_rect(min_label, "min pure-clips label");
    assert!(min_stop.rect.row + min_stop.rect.height <= min_label.rect.row + 0.05);
}

/// The *mixer*'s Clips / Devices flags survive a save and reopen. The views
/// state is printed into the project and read back quoted, where `true`
/// would come back a symbol: the flags are kept as 1 / 0, and the symbol
/// form the first files saved still reads.
#[test]
fn mixer_show_flags_survive_a_project_round_trip() {
    let mut editor = full_grid_editor_for_scroll_tests();
    let rt = editor.runtime_mut();
    let read = |rt: &mut eseqlisp::runtime::Runtime, src: &str| {
        rt.eval_str(src).unwrap().map(|v| eseqlisp::vm::format_lisp_value(&v)).unwrap_or_default()
    };
    rt.eval_str(
        "(do (set! eseq.seq-core-state/mixer-project-show-devices true) \
             (set! eseq.seq-core-state/mixer-project-show-clips false))",
    )
    .unwrap();
    let state = rt.eval_str("(eseq.views/saved-state)").unwrap().unwrap();
    let printed = eseqlisp::vm::format_lisp_value(&state);
    rt.eval_str(
        "(do (set! eseq.seq-core-state/mixer-project-show-devices false) \
             (set! eseq.seq-core-state/mixer-project-show-clips nil))",
    )
    .unwrap();
    rt.eval_str(&format!("(eseq.views/restore-state '{printed})")).unwrap();
    assert_eq!(read(rt, "eseq.seq-core-state/mixer-project-show-devices"), "true");
    assert_eq!(read(rt, "eseq.seq-core-state/mixer-project-show-clips"), "false");

    let legacy = printed.replace("\"eseq.mixer.show-devices\" 1", "\"eseq.mixer.show-devices\" true");
    assert_ne!(legacy, printed, "the state carries the devices flag");
    rt.eval_str("(set! eseq.seq-core-state/mixer-project-show-devices false)").unwrap();
    rt.eval_str(&format!("(eseq.views/restore-state '{legacy})")).unwrap();
    assert_eq!(read(rt, "eseq.seq-core-state/mixer-project-show-devices"), "true");
}

/// At no *mixer* height do a track strip's mute/solo/arm buttons run off
/// its meter section onto its badge: with pan shown the column needs
/// pan-min-meter-h, with devices shown or not, at any committed meter height.
#[test]
fn strip_buttons_never_overlap_the_badge_at_any_mixer_height() {
    let mut editor = full_grid_editor_for_scroll_tests();
    editor.set_layout_aspect(2.0);
    set_full_grid_track_count(&mut editor, 4, 16);
    let mut group = rack_group_fixture(false);
    group.rack = None;
    group.members = vec![0, 1];
    apply_group_bindings(&mut editor, group);
    for devices in [false, true] {
        for meter in ["nil", "6.2", "eseq.mixer/meter-section-min"] {
            editor
                .runtime_mut()
                .eval_str(&format!(
                    "(do (setopt eseq.seq-core-state/mixer-show-clip-grid true) \
                         (set! eseq.seq-core-state/mixer-project-show-devices {devices}) \
                         (set! eseq.seq-core-state/mixer-project-meter-height {meter}))"
                ))
                .unwrap();
            editor.refresh_runtime_side_effects();
            for step in 0..100 {
                let h = 20.0 - step as f32 * 0.125;
                editor
                    .runtime_mut()
                    .eval_str(&format!(
                        "(set-layout (list :rows :gap 0 \
                           0.5 (list :buf \"*mixer*\" :hide-status true :borderless true :min-height {h:.3} :max-height {h:.3}) \
                           0.5 (list :buf \"*fx*\" :hide-status true :borderless true)))"
                    ))
                    .unwrap();
                editor.refresh_runtime_side_effects();
                let frame = eseqlisp::frame::build_tiled_render_frame_borderless(&mut editor, 160, 40);
                let mix = frame.tiles.iter().find(|t| t.frame.buffer_name == "*mixer*").expect("mixer tile");
                let layout = mix.frame.widget_layout.as_deref().expect("mixer layout");
                for i in [0usize, 3] {
                    let buttons = find_layout_node_by_stable_key(layout, &format!("mixer-v2-strip-buttons-{i}"));
                    let label = find_layout_node_by_stable_key(layout, &format!("mixer-v2-strip-label-{i}"));
                    if let (Some(b), Some(l)) = (buttons, label) {
                        assert!(
                            b.rect.row + b.rect.height <= l.rect.row + 0.01,
                            "track {i} buttons {:?} overlap its badge at row {} (h={h}, devices={devices}, meter={meter})",
                            b.rect,
                            l.rect.row
                        );
                    }
                }
            }
        }
    }
}

/// A group header, its member tracks, loose tracks and buses put their meters
/// and separators on the same rows, whether clips and devices show or not,
/// at more than one cell aspect (the frames' paddings scale with it).
#[test]
fn group_member_loose_and_bus_meters_share_their_rows() {
    for aspect in [2.0f32, 2.4] {
        let mut editor = full_grid_editor_for_scroll_tests();
        editor.set_layout_aspect(aspect);
        set_full_grid_track_count(&mut editor, 4, 16);
        let mut group = rack_group_fixture(false);
        group.rack = None;
        group.members = vec![0, 1];
        apply_group_bindings(&mut editor, group);
        for (clips, devices) in [(true, false), (true, true), (false, true), (false, false)] {
            editor
                .runtime_mut()
                .eval_str(&format!(
                    "(do (setopt eseq.seq-core-state/mixer-show-clip-grid true) \
                         (set! eseq.seq-core-state/mixer-project-show-clips {clips}) \
                         (set! eseq.seq-core-state/mixer-project-show-devices {devices}) \
                         (set! eseq.seq-core-state/mixer-project-meter-height 6.2) \
                         (set-layout (list :rows :gap 0 \
                           0.6 (list :buf \"*mixer*\" :hide-status true :borderless true) \
                           0.4 (list :buf \"*fx*\" :hide-status true :borderless true))))"
                ))
                .unwrap();
            editor.refresh_runtime_side_effects();
            let frame = eseqlisp::frame::build_tiled_render_frame_borderless(&mut editor, 160, 60);
            let mix = frame.tiles.iter().find(|t| t.frame.buffer_name == "*mixer*").expect("mixer tile");
            let layout = mix.frame.widget_layout.as_deref().expect("mixer layout");
            fn find_suffix<'a>(n: &'a eseqlisp::layout::LayoutNode, prefix: &str) -> Option<&'a eseqlisp::layout::LayoutNode> {
                if n.stable_key.as_deref().is_some_and(|k| k.starts_with(prefix)) {
                    return Some(n);
                }
                n.children.iter().find_map(|c| find_suffix(c, prefix))
            }
            let mut meters: Vec<(String, f32, f32)> = Vec::new();
            for key in [
                "mixer-v2-group-meter-section-",
                "mixer-v2-meter-section-0",
                "mixer-v2-meter-section-1",
                "mixer-v2-meter-section-2",
                "mixer-v2-meter-section-3",
                "mixer-v2-bus-meter-section-0",
                "mixer-v2-bus-meter-section-1",
            ] {
                let n = find_suffix(layout, key).unwrap_or_else(|| panic!("{key} drawn"));
                meters.push((key.to_string(), n.rect.row, n.rect.row + n.rect.height));
            }
            let (_, top, bottom) = meters[0].clone();
            for (key, t, b) in &meters {
                assert!(
                    (t - top).abs() < 0.005 && (b - bottom).abs() < 0.005,
                    "{key} spans {t}..{b}, the group header's meter {top}..{bottom} \
                     (aspect {aspect}, clips {clips}, devices {devices})"
                );
            }
        }
    }
}
