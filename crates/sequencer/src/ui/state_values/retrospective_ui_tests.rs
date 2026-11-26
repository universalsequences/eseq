use super::*;

fn paint_modal(layout: &eseqlisp::layout::LayoutNode) {
    eseqlisp::widget_render::clear_overlay();
    let _ = eseqlisp::widget_render::collect_gpu_primitives(layout,
        eseqlisp::widget_render::WidgetViewport {
            cell_w: 8.0, cell_h: 16.0, vp_w: 1280.0, vp_h: 960.0,
            time_seconds: 0.0, focused_widget_id: None, focused_branch: false,
            overlay_viewport_bottom: 60.0, scroll_top: 0.0, scroll_left: 0.0,
            inherited_hover: false,
        }, 0.0, 60);
}

/// Push the presented capture into the `retro` kind as the host-kinds tick
/// does (host_kinds/presentation.rs: positional lanes and notes), with the
/// audition's live `playing` and `playhead` (seconds, -1 idle).
fn sync_retro_kind(editor: &mut Editor, playing: bool, playhead: f64) {
    let view = crate::presented::presented(|p| p.retro.get().clone());
    let rt = editor.runtime_mut();
    let lanes: Vec<_> = view.lanes.iter().enumerate().map(|(index, label)| {
        let id = rt.register_keyed_instance("eseq.kinds:retro-lane", &[index as u64]).unwrap();
        set_field(rt, id, "index", Value::Number(index as f64));
        set_field(rt, id, "label", Value::String(label.clone()));
        id
    }).collect();
    let items: Vec<_> = view.items.iter().enumerate().map(|(index, item)| {
        let id = rt.register_keyed_instance("eseq.kinds:retro-item", &[index as u64]).unwrap();
        set_field(rt, id, "index", Value::Number(index as f64));
        set_field(rt, id, "lane", lanes.get(item.lane).map_or(Value::Nil, |lane| Value::Instance(*lane)));
        set_field(rt, id, "start", Value::Number(item.start));
        set_field(rt, id, "end", Value::Number(item.end));
        id
    }).collect();
    let retro = kind_singleton(editor, "retro");
    let rt = editor.runtime_mut();
    set_field(rt, retro, "lanes", instance_list(lanes));
    set_field(rt, retro, "items", instance_list(items));
    set_field(rt, retro, "duration", Value::Number(view.duration));
    set_field(rt, retro, "truncated", Value::Bool(view.truncated));
    set_field(rt, retro, "error", Value::String(view.error.clone()));
    set_field(rt, retro, "playing", Value::Bool(playing));
    set_field(rt, retro, "playhead", Value::Number(playhead));
    rt.run_reactive_cycle();
}

/// A field of the capture's crop (`eseq.retrospective/retro-crop`).
fn crop_field(field: &str) -> String {
    format!("(let ((c eseq.retrospective/retro-crop)) c.{field})")
}

#[test]
fn retrospective_command_opens_real_capture_and_cancel_keeps_patterns() {
    let mut editor = full_grid_editor_for_scroll_tests();
    let state = Arc::new(SequencerState::new(1, vec![]));
    state.replace_pattern_repository(vec![sequencer::sequencer::PatternSnapshot::new_default(1, &[])], 0);
    let mut app = test_app_for_track_visual_state(state.clone());
    let now = std::time::Instant::now();
    app.retrospective.note_on(1, app.track_registry.id_at(0).unwrap(), 0.0, None, 0.7, now);
    app.retrospective.note_off(1, now);
    editor.drain_host_commands();
    editor.runtime_mut().eval_str("(eseq.application-menus/capture-midi)").unwrap();
    let command = editor.drain_host_commands().into_iter().find(|command| matches!(command,
        HostCommand::Custom { name, .. } if name == "retrospective-open")).expect("M-x command");
    let HostCommand::Custom { name, payload } = command else { unreachable!() };
    crate::retrospective::handle(&name, payload, &mut app, &mut editor);
    assert_eq!(app.retrospective.draft.as_ref().unwrap().notes.len(), 1);
    // The roll zooms to the capture's duration as it opens, before any tick
    // has pushed `retro.duration`.
    let duration = app.retrospective.draft.as_ref().unwrap().duration.max(0.001).max(0.1);
    let view = eval_number(&mut editor, "(let ((v eseq.retrospective/retro-view)) v.duration)");
    assert!((view - duration).abs() < 1e-9, "retro-view.duration {view}, capture {duration}");
    sync_retro_kind(&mut editor, false, -1.0);
    assert_eq!(editor.runtime_mut().eval_str("(let ((r eseq.kinds/retro)) (len r.items))").unwrap(),
        Some(Value::Number(1.0)));
    assert_eq!(editor.runtime_mut().eval_str(&crop_field("open")).unwrap(), Some(Value::Bool(true)));
    let draft = app.retrospective.draft.as_mut().unwrap();
    draft.duration = 2.0;
    draft.notes[0].start = 0.0;
    draft.notes[0].end = 0.1;
    let crop = editor.runtime_mut().eval_str("(dict :start 0 :end 2 :bars 1)").unwrap().unwrap();
    crate::retrospective::handle("retrospective-audition", crop, &mut app, &mut editor);
    assert_ne!(app.state.note_audition.generation(), 0);
    crate::retrospective::handle("retrospective-close", Value::Nil, &mut app, &mut editor);
    assert!(app.retrospective.draft.is_none());
    assert_eq!(app.state.note_audition.generation(), 0);
    assert_eq!(editor.runtime_mut().eval_str(&crop_field("open")).unwrap(), Some(Value::Bool(false)));
    assert!(!state.pattern.patterns[0].is_active(0));
}

fn eval_number(editor: &mut Editor, source: &str) -> f64 {
    match editor.runtime_mut().eval_str(source).unwrap() {
        Some(Value::Number(value)) => value,
        other => panic!("{source} = {other:?}"),
    }
}

#[test]
fn retrospective_modal_derives_the_crop_end_from_bars_and_whole_bpm() {
    let mut editor = full_grid_editor_for_scroll_tests();
    editor.runtime_mut().eval_str(include_str!("../../../ui/capture-fixtures/retrospective-preview.lisp")).unwrap();
    sync_retro_kind(&mut editor, false, -1.0);
    editor.runtime_mut().eval_str(
        "(set-layout (list :buf \"*sequencer*\" :hide-status true)) (eseq.retrospective/open 0 30 30)").unwrap();
    let id = editor.buffers.iter().find(|b| b.name == "*sequencer*").unwrap().id;
    editor.set_active_buffer(id);
    // A 30 s free crop doubles to 16 bars and lands exactly on 128 BPM.
    assert_eq!(eval_number(&mut editor, &crop_field("bars")), 16.0);
    assert_eq!(eval_number(&mut editor, &crop_field("bpm")), 128.0);
    assert!((eval_number(&mut editor, &crop_field("end")) - 30.0).abs() < 1e-9);
    // Pickers move start, bars and tempo; the end always follows them.
    for (key, value, start, bars, bpm) in [
        ("/retrospective-bars", 2.0, 0.0, 2.0, 128.0),
        ("/retrospective-bpm", 120.0, 0.0, 2.0, 120.0),
        ("/retrospective-start", 3.0, 3.0, 2.0, 120.0),
        ("/retrospective-bpm", 40.0, 3.0, 2.0, 70.0),
        ("/retrospective-bars", 4.0, 3.0, 4.0, 70.0),
    ] {
        editor.runtime_mut().run_reactive_cycle();
        editor.refresh_runtime_side_effects();
        let _ = eseqlisp::frame::build_tiled_render_frame_borderless(&mut editor, 160, 60);
        let layout = editor.widget_layout().unwrap();
        let picker = find_layout_node_by_stable_key_suffix(&layout, key).unwrap();
        assert_finite_nonzero_rect(picker, key);
        editor.runtime_mut().invoke(picker.props["on-change"].clone(), vec![Value::Number(value)]).unwrap();
        assert_eq!(eval_number(&mut editor, &crop_field("start")), start, "{key} = {value}");
        assert_eq!(eval_number(&mut editor, &crop_field("bars")), bars, "{key} = {value}");
        assert_eq!(eval_number(&mut editor, &crop_field("bpm")), bpm, "{key} = {value}");
        let end = eval_number(&mut editor, &crop_field("end"));
        assert!((end - (start + 240.0 * bars / bpm)).abs() < 1e-9, "{key} = {value}: end {end}");
    }
    // A detected groove replaces all three; a later marquee keeps its bars.
    editor.runtime_mut().eval_str("(eseq.retrospective/apply-guess 9.263 113 2)").unwrap();
    assert!((eval_number(&mut editor, &crop_field("end")) - (9.263 + 480.0 / 113.0)).abs() < 1e-9);
    editor.runtime_mut().eval_str(
        "(eseq.retrospective/action (dict :type :finish-marquee-select :time-a 20 :time-b 24.1))").unwrap();
    assert_eq!(eval_number(&mut editor, &crop_field("bars")), 2.0);
    assert_eq!(eval_number(&mut editor, &crop_field("bpm")), 117.0);
    // A bar count left over from a longer crop does not turn a short marquee
    // into hundreds of BPM: 16 bars over 4.291 s halves down to 2 at 112.
    editor.runtime_mut().eval_str(
        "(eseq.retrospective/apply-guess 0 128 16)
         (eseq.retrospective/action (dict :type :finish-marquee-select :time-a 24.91 :time-b 29.201))").unwrap();
    assert_eq!(eval_number(&mut editor, &crop_field("bars")), 2.0);
    assert_eq!(eval_number(&mut editor, &crop_field("bpm")), 112.0);
    editor.runtime_mut().eval_str(
        "(eseq.retrospective/apply-guess 9.263 113 2)
         (eseq.retrospective/action (dict :type :finish-marquee-select :time-a 20 :time-b 24.1))").unwrap();
    // The note buttons slide the loop onto the neighbouring onset of any
    // lane, bars and tempo untouched; a click on a note does the same.
    for (key, start) in [
        ("/retrospective-next-note", 20.02),
        ("/retrospective-next-note", 20.05),
        ("/retrospective-prev-note", 20.02),
        ("/retrospective-prev-note", 18.49),
    ] {
        editor.runtime_mut().run_reactive_cycle();
        editor.refresh_runtime_side_effects();
        let _ = eseqlisp::frame::build_tiled_render_frame_borderless(&mut editor, 160, 60);
        let layout = editor.widget_layout().unwrap();
        let button = find_layout_node_by_stable_key_suffix(&layout, key).unwrap();
        assert_finite_nonzero_rect(button, key);
        editor.runtime_mut().invoke(button.props["on-click"].clone(), vec![Value::Nil]).unwrap();
        assert!((eval_number(&mut editor, &crop_field("start")) - start).abs() < 1e-9, "{key} -> {start}");
        assert_eq!(eval_number(&mut editor, &crop_field("bpm")), 117.0);
        let end = eval_number(&mut editor, &crop_field("end"));
        assert!((end - (start + 480.0 / 117.0)).abs() < 1e-9, "{key}: end {end}");
    }
    // The roll's grid follows the crop.
    let layout = editor.widget_layout().unwrap();
    let roll = find_layout_node_by_stable_key_suffix(&layout, "/retrospective-roll").unwrap();
    let ruler = format!("{:?}", roll.props["time-ruler"]);
    assert!(ruler.contains("tempo"), "{ruler}");
    editor.runtime_mut().eval_str(
        "(eseq.retrospective/action (dict :type :set-cursor :time 21.48))").unwrap();
    assert_eq!(eval_number(&mut editor, &crop_field("start")), 21.48);
    assert_eq!(eval_number(&mut editor, &crop_field("bars")), 2.0);
    eseqlisp::widget_render::clear_overlay();
}

#[test]
fn retrospective_detect_command_seeds_the_crop_from_the_groove() {
    let mut editor = full_grid_editor_for_scroll_tests();
    let state = Arc::new(SequencerState::new(1, vec![]));
    state.replace_pattern_repository(vec![sequencer::sequencer::PatternSnapshot::new_default(1, &[])], 0);
    let mut app = test_app_for_track_visual_state(state);
    let track = app.track_registry.id_at(0).unwrap();
    // A stray hit, silence, then two bars of eighth notes at 100 BPM.
    let mut starts = vec![0.5];
    starts.extend((0..16).map(|i| 6.0 + i as f64 * 0.3));
    app.retrospective.draft = Some(sequencer::app::retrospective::CaptureDraft {
        notes: starts.iter().map(|&start| sequencer::app::retrospective::CapturedNote {
            track, transpose: 0.0, variant: None, velocity: 1.0, start, end: start + 0.05 }).collect(),
        duration: 11.0, truncated: false, scene: app.state.current_scene_id().unwrap(),
    });
    crate::retrospective::handle("retrospective-detect", Value::Nil, &mut app, &mut editor);
    assert!((eval_number(&mut editor, &crop_field("start")) - 6.0).abs() < 0.005);
    assert_eq!(eval_number(&mut editor, &crop_field("bpm")), 100.0);
    sync_retro_kind(&mut editor, false, -1.0);
    assert_eq!(editor.runtime_mut().eval_str("(let ((r eseq.kinds/retro)) r.error)").unwrap(),
        Some(Value::String(String::new())));
    app.retrospective.draft.as_mut().unwrap().notes.truncate(2);
    crate::retrospective::handle("retrospective-detect", Value::Nil, &mut app, &mut editor);
    sync_retro_kind(&mut editor, false, -1.0);
    assert!(matches!(editor.runtime_mut().eval_str("(let ((r eseq.kinds/retro)) r.error)").unwrap(),
        Some(Value::String(error)) if error.contains("No repeating groove")));
}

#[test]
fn retrospective_modal_crops_unsnapped_time_and_sends_one_import_command() {
    let mut editor = full_grid_editor_for_scroll_tests();
    crate::natives::register_transport_toggle_play_native(editor.runtime_mut(),
        Arc::new(SequencerState::new(1, vec![])));
    editor.runtime_mut().eval_str(include_str!("../../../ui/capture-fixtures/retrospective-preview.lisp"))
        .expect("seed the capture view");
    sync_retro_kind(&mut editor, false, -1.0);
    for buffer in ["*sequencer*", "*arrangement*"] {
        editor.runtime_mut().eval_str(&format!(
            "(set-layout (list :buf \"{buffer}\" :hide-status true))")).unwrap();
        let id = editor.buffers.iter().find(|b| b.name == buffer).unwrap().id;
        editor.set_active_buffer(id);
        editor.runtime_mut().eval_str("(eseq.retrospective/open 20.0 24.0 30)").unwrap();
        editor.runtime_mut().run_reactive_cycle();
        editor.refresh_runtime_side_effects();
        let frame = eseqlisp::frame::build_tiled_render_frame_borderless(&mut editor, 160, 60);
        let tile = frame.tiles.iter().find(|tile| tile.frame.buffer_name == buffer).unwrap();
        let offset = (tile.rect.col, tile.rect.row + tile.header_rows);
        let layout = editor.widget_layout().unwrap();
        assert_finite_layout_tree(&layout);
        for key in ["/retrospective-roll", "/retrospective-start", "/retrospective-bpm",
            "/retrospective-bars", "/retrospective-detect", "/retrospective-send",
            "/retrospective-audition", "/retrospective-loop-stop"] {
            let node = find_layout_node_by_stable_key_suffix(&layout, key)
                .unwrap_or_else(|| panic!("missing {key} in {buffer}"));
            assert_finite_nonzero_rect(node, key);
            assert!(node.rect.col >= 0.0 && node.rect.row >= 0.0);
            assert!(node.rect.col + node.rect.width <= 160.0);
            assert!(node.rect.row + node.rect.height <= 60.0);
        }
        let roll = find_layout_node_by_stable_key_suffix(&layout, "/retrospective-roll").unwrap();
        editor.runtime_mut().take_status_message();
        paint_modal(&layout);
        assert_eq!(roll.props.get("snap"), Some(&Value::Number(0.0)));
        let col_at = |time: f32| offset.0 + roll.rect.col + 14.0 + (roll.rect.width - 14.0) * time / 30.0;
        let row = offset.1 + roll.rect.row + 2.2;
        for (kind, col) in [
            (crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left), col_at(20.1)),
            (crossterm::event::MouseEventKind::Drag(crossterm::event::MouseButton::Left), col_at(23.7)),
            (crossterm::event::MouseEventKind::Up(crossterm::event::MouseButton::Left), col_at(23.7)),
        ] {
            editor.handle_tiled_mouse_precise(crossterm::event::MouseEvent {
                kind, column: col as u16, row: row as u16,
                modifiers: crossterm::event::KeyModifiers::NONE,
            }, col, row, 0);
        }
        let Some(Value::Number(start)) = editor.runtime_mut().eval_str(&crop_field("start")).unwrap()
            else { panic!("crop start"); };
        assert!(start > 20.0 && start < 21.0 && (start - start.round()).abs() > 0.001,
            "pointer drag must produce an unsnapped crop in {buffer}: {start}");
        editor.runtime_mut().eval_str(
            "(eseq.retrospective/action (dict :type :finish-marquee-select :time-a 20.123 :time-b 23.789))").unwrap();
        assert_eq!(editor.runtime_mut().eval_str(&crop_field("start")).unwrap(), Some(Value::Number(20.123)));
        // The marquee's 3.666 s over 2 bars snaps to 131 BPM.
        let end = 20.123 + 480.0 / 131.0;
        assert!((eval_number(&mut editor, &crop_field("end")) - end).abs() < 1e-9);
        editor.runtime_mut().run_reactive_cycle();
        editor.refresh_runtime_side_effects();
        let _ = eseqlisp::frame::build_tiled_render_frame_borderless(&mut editor, 160, 60);
        let layout = editor.widget_layout().unwrap();
        paint_modal(&layout);
        let audition = find_layout_node_by_stable_key_suffix(&layout, "/retrospective-audition").unwrap();
        let col = offset.0 + audition.rect.col + audition.rect.width * 0.5;
        let row = offset.1 + audition.rect.row + audition.rect.height * 0.5;
        editor.drain_host_commands();
        for kind in [crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
            crossterm::event::MouseEventKind::Up(crossterm::event::MouseButton::Left)] {
            editor.handle_tiled_mouse_precise(crossterm::event::MouseEvent {
                kind, column: col as u16, row: row as u16,
                modifiers: crossterm::event::KeyModifiers::NONE,
            }, col, row, 0);
        }
        let auditions: Vec<_> = editor.drain_host_commands().into_iter().filter_map(|command| match command {
            HostCommand::Custom { name, payload: Value::Map(map) } if name == "retrospective-audition" => Some(map),
            _ => None,
        }).collect();
        assert_eq!(auditions.len(), 1);
        assert_eq!(*auditions[0]["bars"].borrow(), Value::Number(2.0));
        sync_retro_kind(&mut editor, true, 21.0);
        // A playing preview must not restart itself from redraws alone:
        // each restart cancels the notes it just scheduled.
        editor.drain_host_commands();
        for frame in 0..4 {
            set_kind_field(&mut editor, "retro", "playhead", Value::Number(21.0 + frame as f64 * 0.1));
            editor.runtime_mut().run_reactive_cycle();
            editor.refresh_runtime_side_effects();
            let layout_frame = eseqlisp::frame::build_tiled_render_frame_borderless(&mut editor, 160, 60);
            drop(layout_frame);
            paint_modal(&editor.widget_layout().unwrap());
        }
        let restarts: Vec<_> = editor.drain_host_commands().into_iter().filter_map(|command| match command {
            HostCommand::Custom { name, .. } if name.starts_with("retrospective-") => Some(name),
            _ => None,
        }).collect();
        assert!(restarts.is_empty(), "redraws restarted the preview: {restarts:?}");
        // The roll binds the host's playhead (seconds): it repaints only.
        set_kind_field(&mut editor, "retro", "playhead", Value::Number(21.5));
        editor.refresh_runtime_side_effects();
        let _ = eseqlisp::frame::build_tiled_render_frame_borderless(&mut editor, 160, 60);
        let layout = editor.widget_layout().unwrap();
        let roll = find_layout_node_by_stable_key_suffix(&layout, "/retrospective-roll").unwrap();
        let Some(Value::ReactiveRef { slot, .. }) = roll.props.get("playhead-time") else {
            panic!("preview playhead binding: {:?}", roll.props.get("playhead-time"));
        };
        let playhead = eseqlisp::reactive::read_float_slot(slot);
        assert!((playhead - 21.5).abs() < 1e-6, "preview playhead in {buffer}: {playhead}");
        editor.runtime_mut().eval_str(
            "(eseq.retrospective/action (dict :type :finish-marquee-select :time-a 20.123 :time-b 23.789))").unwrap();
        assert_eq!(editor.drain_host_commands().into_iter().filter(|command| matches!(command,
            HostCommand::Custom { name, .. } if name == "retrospective-stop")).count(), 1);
        // The host owns playback state and publishes the stopped state.
        set_kind_field(&mut editor, "retro", "playing", Value::Bool(false));
        // Scroll events may carry only one axis; zoom carries anchor + factor.
        editor.runtime_mut().eval_str(
            "(eseq.retrospective/action (dict :type :scroll-view :lane-scroll 1))").unwrap();
        editor.runtime_mut().eval_str(
            "(eseq.retrospective/action (dict :type :zoom-view :anchor-time 22 :factor 2))").unwrap();
        // Stop uses the normal transport state machine and keeps the crop.
        set_kind_field(&mut editor, "transport", "playing", Value::Bool(true));
        editor.refresh_runtime_side_effects();
        let _ = eseqlisp::frame::build_tiled_render_frame_borderless(&mut editor, 160, 60);
        let layout = editor.widget_layout().unwrap();
        paint_modal(&layout);
        let stop = find_layout_node_by_stable_key_suffix(&layout, "/retrospective-stop").unwrap();
        assert_finite_nonzero_rect(stop, "stop playback");
        let col = offset.0 + stop.rect.col + stop.rect.width * 0.5;
        let row = offset.1 + stop.rect.row + stop.rect.height * 0.5;
        editor.drain_host_commands();
        for kind in [crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
            crossterm::event::MouseEventKind::Up(crossterm::event::MouseButton::Left)] {
            editor.handle_tiled_mouse_precise(crossterm::event::MouseEvent {
                kind, column: col as u16, row: row as u16,
                modifiers: crossterm::event::KeyModifiers::NONE,
            }, col, row, 0);
        }
        let stops = editor.drain_host_commands().into_iter().filter(|command| matches!(command,
            HostCommand::Custom { name, payload } if name == "song-transport-set-playing"
                && *payload == Value::Bool(false))).count();
        assert_eq!(stops, 1, "Stop playback sets transport.playing false");
        set_kind_field(&mut editor, "transport", "playing", Value::Bool(false));
        editor.refresh_runtime_side_effects();
        let _ = eseqlisp::frame::build_tiled_render_frame_borderless(&mut editor, 160, 60);
        let layout = editor.widget_layout().unwrap();
        paint_modal(&layout);
        let send = find_layout_node_by_stable_key_suffix(&layout, "/retrospective-send").unwrap();
        let col = offset.0 + send.rect.col + send.rect.width * 0.5;
        let row = offset.1 + send.rect.row + send.rect.height * 0.5;
        editor.drain_host_commands();
        for kind in [crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
            crossterm::event::MouseEventKind::Up(crossterm::event::MouseButton::Left)] {
            editor.handle_tiled_mouse_precise(crossterm::event::MouseEvent {
                kind, column: col as u16, row: row as u16,
                modifiers: crossterm::event::KeyModifiers::NONE,
            }, col, row, 0);
        }
        let commands = editor.drain_host_commands();
        let imports: Vec<_> = commands.iter().filter_map(|command| match command {
            HostCommand::Custom { name, payload: Value::Map(map) } if name == "retrospective-import" => Some(map),
            _ => None,
        }).collect();
        assert_eq!(imports.len(), 1);
        assert_eq!(*imports[0]["start"].borrow(), Value::Number(20.123));
        assert_eq!(*imports[0]["end"].borrow(), Value::Number(end));
        assert_eq!(*imports[0]["bars"].borrow(), Value::Number(2.0));
        eseqlisp::widget_render::clear_overlay();
        editor.runtime_mut().eval_str("(eseq.retrospective/close)").unwrap();
    }
}
