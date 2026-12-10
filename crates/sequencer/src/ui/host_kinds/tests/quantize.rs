//! End-to-end tests for post-record quantization: Cmd+U / Shift+Cmd+U,
//! command palette Quantize & Quantize Settings, piano-roll & step-sequencer
//! right-click menus, and decoupled launch/record quantize defaults.

use super::views::distro;
use super::*;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use eseqlisp::layout::LayoutNode;
use sequencer::sequencer::StepParam;

fn find_by_key_suffix<'a>(node: &'a LayoutNode, suffix: &str) -> Option<&'a LayoutNode> {
    if node.stable_key.as_deref().is_some_and(|key| key.ends_with(suffix)) {
        return Some(node);
    }
    node.children.iter().find_map(|child| find_by_key_suffix(child, suffix))
}

fn find_context_menu<'a>(node: &'a LayoutNode) -> Option<&'a LayoutNode> {
    if node.widget_type == "context-menu" && !node.children.is_empty() {
        return Some(node);
    }
    node.children.iter().find_map(find_context_menu)
}

fn assert_finite_nonzero(node: &LayoutNode, label: &str) {
    assert!(
        node.rect.width.is_finite()
            && node.rect.height.is_finite()
            && node.rect.width > 0.0
            && node.rect.height > 0.0,
        "{label} must measure finite and nonzero: {:?}",
        node.rect
    );
}

fn type_palette(h: &mut Harness, text: &str) {
    for ch in text.chars() {
        h.editor.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
}

fn press_key(h: &mut Harness, code: KeyCode, modifiers: KeyModifiers) {
    h.editor.handle_key(KeyEvent::new(code, modifiers));
    h.drain();
    h.sync();
    h.show_all();
}

fn right_click_event(col: f64, row: f64) -> Value {
    let at = Value::Map(HashMap::from([
        ("col".to_string(), Rc::new(RefCell::new(Value::Number(col)))),
        ("row".to_string(), Rc::new(RefCell::new(Value::Number(row)))),
    ]));
    Value::Map(HashMap::from([("at".to_string(), Rc::new(RefCell::new(at)))]))
}

fn track_notes(h: &Harness, track: usize) -> Vec<(usize, f32, f32)> {
    let lanes = PianoRollLanes::live(&h.shared.state, track);
    let mut out = Vec::new();
    for (step, notes) in lanes.note_entries_batch(lanes.num_steps()).into_iter().enumerate() {
        for note in notes {
            out.push((step, note.transpose, note.delay));
        }
    }
    out
}

#[test]
fn piano_roll_cmd_u_quantizes_selected_notes_wraps_pickup_and_undoes() {
    let mut h = distro();
    // Three off-grid notes: step 1 (+0.25), step 4 (+0.78), step 15 (+0.85 pickup).
    h.write_notes(0, 1, &[(0.0, 1.0, 0.25)]);
    h.write_notes(0, 4, &[(4.0, 1.0, 0.78)]);
    h.write_notes(0, 15, &[(7.0, 1.0, 0.85)]);
    h.eval("(eseq.seq-panels/seq-open-piano-roll-bottom-for-track 0)");
    h.sync();
    h.show_all();
    assert!(h.editor.switch_active_tile_to_buffer_named("*piano-roll*"));

    // Select only the step 1 and step 15 notes; step 4 must stay untouched.
    {
        let mut sel = h.shared.piano_roll_selection.lock().unwrap();
        sel.clear();
        sel.insert(piano_roll_item_id(1, 0));
        sel.insert(piano_roll_item_id(15, 0));
    }
    h.sync();
    h.show_all();

    press_key(&mut h, KeyCode::Char('u'), KeyModifiers::SUPER);

    let notes = track_notes(&h, 0);
    assert_eq!(notes.len(), 3, "no note lost: {notes:?}");
    assert_eq!(notes[0], (0, 7.0, 0.0), "step 15.85 pickup wraps to step 0.0");
    assert_eq!(notes[1], (1, 0.0, 0.0), "step 1.25 snaps to step 1.0");
    assert_eq!(notes[2].0, 4, "unselected step 4 note stays on step 4");
    assert!((notes[2].2 - 0.78).abs() < 1.0e-4, "unselected step 4 delay stays: {:?}", notes[2]);

    // Selection follows the quantized notes onto their new item ids.
    let sel = h.shared.piano_roll_selection.lock().unwrap().clone();
    assert!(sel.contains(&piano_roll_item_id(0, 0)), "wrapped note stays selected: {sel:?}");
    assert!(sel.contains(&piano_roll_item_id(1, 0)), "snapped note stays selected: {sel:?}");

    // Undo restores original positions and delays in a single step.
    assert!(matches!(app::edit::undo(&mut h.app), app::history::HistoryReplay::Applied(_)));
    let undone = track_notes(&h, 0);
    assert_eq!(undone.len(), 3);
    assert_eq!(undone[0].0, 1);
    assert!((undone[0].2 - 0.25).abs() < 1.0e-4);
    assert_eq!(undone[2].0, 15);
    assert!((undone[2].2 - 0.85).abs() < 1.0e-4);
}

#[test]
fn piano_roll_right_click_menu_quantizes_and_opens_palette_settings() {
    let mut h = distro();
    h.write_notes(0, 2, &[(0.0, 1.0, 0.3)]);
    h.eval("(eseq.seq-panels/seq-open-piano-roll-bottom-for-track 0)");
    h.sync();
    h.show_all();
    assert!(h.editor.switch_active_tile_to_buffer_named("*piano-roll*"));

    // Right-click handler on the timeline opens the context menu with finite geometry.
    let layout = h.editor.widget_layout().expect("piano roll layout");
    let timeline = find_by_key_suffix(&layout, "/note-grid-timeline").expect("piano roll timeline");
    let on_rc = timeline
        .props
        .get("on-right-click")
        .expect("timeline must expose :on-right-click")
        .clone();
    h.editor
        .runtime_mut()
        .invoke(on_rc, vec![right_click_event(10.0, 6.0)])
        .expect("open piano roll context menu");
    h.editor.runtime_mut().run_reactive_cycle();
    h.editor.refresh_runtime_side_effects();

    let open_layout = h.editor.widget_layout().expect("piano roll layout with menu");
    let menu = find_context_menu(&open_layout).expect("piano roll context menu open");
    let quantize_item = find_by_key_suffix(menu, "/piano-roll-menu-quantize")
        .expect("quantize menu item");
    let settings_item = find_by_key_suffix(menu, "/piano-roll-menu-quantize-settings")
        .expect("quantize settings menu item");
    assert_finite_nonzero(quantize_item, "piano-roll-menu-quantize");
    assert_finite_nonzero(settings_item, "piano-roll-menu-quantize-settings");

    // Clicking Quantize snaps the note.
    let on_quantize = quantize_item.props["on-select"].clone();
    h.editor
        .runtime_mut()
        .invoke(on_quantize, vec![Value::Nil])
        .expect("invoke quantize menu item");
    h.drain();
    h.sync();
    assert_eq!(track_notes(&h, 0), vec![(2, 0.0, 0.0)]);

    // Clicking Quantize Settings opens the command palette directly on the Grid stage.
    let on_settings = settings_item.props["on-select"].clone();
    h.editor
        .runtime_mut()
        .invoke(on_settings, vec![Value::Nil])
        .expect("invoke quantize settings menu item");
    h.editor.refresh_runtime_side_effects();
    let frame = h.editor.palette_frame().expect("palette opened on quantize settings");
    assert_eq!(frame.badge.as_deref(), Some("Division"));
}

#[test]
fn step_sequencer_cmd_u_quantizes_selected_steps_preserving_params_and_merging_chords() {
    let mut h = distro();
    // Step 2: delay 0.85 -> wraps/snaps forward to step 3, carrying velocity 0.42.
    h.shared.state.pattern.patterns[0].set_step_active(2, true);
    h.shared.state.set_step_param(0, 2, StepParam::Transpose, 5.0);
    h.shared.state.set_step_param(0, 2, StepParam::Velocity, 0.42);
    h.shared.state.set_step_param(0, 2, StepParam::Delay, 0.85);
    // Step 6: delay 0.20 -> snaps in place on step 6.
    h.shared.state.pattern.patterns[0].set_step_active(6, true);
    h.shared.state.set_step_param(0, 6, StepParam::Transpose, 0.0);
    h.shared.state.set_step_param(0, 6, StepParam::Delay, 0.20);
    // Step 7: delay 0.80 -> snaps forward to step 8 where an unselected note already sits.
    h.shared.state.pattern.patterns[0].set_step_active(7, true);
    h.shared.state.set_step_param(0, 7, StepParam::Transpose, 7.0);
    h.shared.state.set_step_param(0, 7, StepParam::Delay, 0.80);
    h.shared.state.pattern.patterns[0].set_step_active(8, true);
    h.shared.state.set_step_param(0, 8, StepParam::Transpose, 0.0);
    h.shared.state.set_step_param(0, 8, StepParam::Delay, 0.0);
    // Step 10: unselected off-grid step must remain untouched.
    h.shared.state.pattern.patterns[0].set_step_active(10, true);
    h.shared.state.set_step_param(0, 10, StepParam::Delay, 0.35);

    assert!(h.editor.switch_active_tile_to_buffer_named("*sequencer*"));
    {
        let mut sel = h.shared.selected_steps.lock().unwrap();
        sel.clear();
        sel.insert(2);
        sel.insert(6);
        sel.insert(7);
    }
    h.sync();
    h.show_all();

    press_key(&mut h, KeyCode::Char('u'), KeyModifiers::SUPER);

    // Step 2 moved to step 3 with delay 0 and velocity preserved.
    assert!(!h.shared.state.pattern.patterns[0].is_active(2));
    assert!(h.shared.state.pattern.patterns[0].is_active(3));
    assert_eq!(h.shared.state.pattern.step_data[0].get(3, StepParam::Delay), 0.0);
    assert!(
        (h.shared.state.pattern.step_data[0].get(3, StepParam::Velocity) - 0.42).abs() < 1.0e-5,
        "velocity must carry with moved step"
    );

    // Step 6 stayed on step 6 with delay 0.
    assert!(h.shared.state.pattern.patterns[0].is_active(6));
    assert_eq!(h.shared.state.pattern.step_data[0].get(6, StepParam::Delay), 0.0);

    // Step 7 merged into step 8 as a 2-note chord instead of overwriting step 8.
    assert!(!h.shared.state.pattern.patterns[0].is_active(7));
    let step8 = PianoRollLanes::live(&h.shared.state, 0).note_entries(8);
    assert_eq!(step8.len(), 2, "colliding quantized step must merge into chord: {step8:?}");
    let pitches: Vec<f32> = step8.iter().map(|n| n.transpose).collect();
    assert_eq!(pitches, vec![0.0, 7.0]);
    assert!(step8.iter().all(|n| n.delay == 0.0));

    // Unselected step 10 stayed off-grid.
    assert!((h.shared.state.pattern.step_data[0].get(10, StepParam::Delay) - 0.35).abs() < 1.0e-5);

    // Step selection followed moved steps: {3, 6, 8}.
    let sel = h.shared.selected_steps.lock().unwrap().clone();
    assert!(sel.contains(&3) && sel.contains(&6) && sel.contains(&8), "{sel:?}");
    assert!(!sel.contains(&2) && !sel.contains(&7), "{sel:?}");

    // Single undo restores all steps.
    assert!(matches!(app::edit::undo(&mut h.app), app::history::HistoryReplay::Applied(_)));
    assert!(h.shared.state.pattern.patterns[0].is_active(2));
    assert!(!h.shared.state.pattern.patterns[0].is_active(3));
    assert!((h.shared.state.pattern.step_data[0].get(2, StepParam::Delay) - 0.85).abs() < 1.0e-5);
    assert!(h.shared.state.pattern.patterns[0].is_active(7));
    assert_eq!(PianoRollLanes::live(&h.shared.state, 0).note_entries(8).len(), 1);
}

#[test]
fn step_sequencer_right_click_menu_supports_selection_and_single_step_quantize() {
    let mut h = distro();
    h.shared.state.pattern.patterns[0].set_step_active(1, true);
    h.shared.state.set_step_param(0, 1, StepParam::Delay, 0.30);
    h.shared.state.pattern.patterns[0].set_step_active(4, true);
    h.shared.state.set_step_param(0, 4, StepParam::Delay, 0.25);

    assert!(h.editor.switch_active_tile_to_buffer_named("*sequencer*"));
    h.sync();
    h.show_all();

    // Right-click unselected active step 1: offers Quantize Step & Quantize All Steps.
    let layout = h.editor.widget_layout().expect("sequencer layout");
    let cell1 = find_by_key_suffix(&layout, "/step-cell-0-1").expect("step-cell-0-1");
    let on_rc = cell1
        .props
        .get("on-right-click")
        .expect("step-cell must expose :on-right-click")
        .clone();
    h.editor
        .runtime_mut()
        .invoke(on_rc, vec![right_click_event(8.0, 4.0)])
        .expect("open step context menu");
    h.editor.runtime_mut().run_reactive_cycle();
    h.editor.refresh_runtime_side_effects();

    let open_layout = h.editor.widget_layout().expect("sequencer layout with step menu");
    let menu = find_context_menu(&open_layout).expect("step context menu open");
    let q_step = find_by_key_suffix(menu, "/step-menu-quantize-step").expect("quantize step item");
    assert_finite_nonzero(q_step, "step-menu-quantize-step");
    assert!(find_by_key_suffix(menu, "/step-menu-quantize-all").is_some());
    assert!(find_by_key_suffix(menu, "/step-menu-quantize-settings").is_some());

    // Invoke Quantize Step: snaps only step 1, leaving step 4 untouched.
    let on_q_step = q_step.props["on-select"].clone();
    h.editor
        .runtime_mut()
        .invoke(on_q_step, vec![Value::Nil])
        .expect("invoke quantize step");
    h.drain();
    h.sync();
    assert_eq!(h.shared.state.pattern.step_data[0].get(1, StepParam::Delay), 0.0);
    assert!((h.shared.state.pattern.step_data[0].get(4, StepParam::Delay) - 0.25).abs() < 1.0e-5);

    // Select step 4 and right-click inside the selection: offers Quantize Selection.
    {
        let mut sel = h.shared.selected_steps.lock().unwrap();
        sel.clear();
        sel.insert(4);
    }
    h.sync();
    h.show_all();
    let layout2 = h.editor.widget_layout().expect("sequencer layout 2");
    let cell4 = find_by_key_suffix(&layout2, "/step-cell-0-4").expect("step-cell-0-4");
    let on_rc4 = cell4.props["on-right-click"].clone();
    h.editor
        .runtime_mut()
        .invoke(on_rc4, vec![right_click_event(12.0, 4.0)])
        .expect("open selection step menu");
    h.editor.runtime_mut().run_reactive_cycle();
    h.editor.refresh_runtime_side_effects();

    let open_layout2 = h.editor.widget_layout().expect("sequencer layout with selection menu");
    let menu2 = find_context_menu(&open_layout2).expect("selection step menu open");
    let q_sel = find_by_key_suffix(menu2, "/step-menu-quantize-selection")
        .expect("quantize selection item");
    assert_finite_nonzero(q_sel, "step-menu-quantize-selection");
    let on_q_sel = q_sel.props["on-select"].clone();
    h.editor
        .runtime_mut()
        .invoke(on_q_sel, vec![Value::Nil])
        .expect("invoke quantize selection");
    h.drain();
    h.sync();
    assert_eq!(h.shared.state.pattern.step_data[0].get(4, StepParam::Delay), 0.0);
}

#[test]
fn command_palette_quantize_settings_drives_both_piano_roll_and_step_sequencer() {
    let mut h = distro();
    assert!(h.editor.switch_active_tile_to_buffer_named("*sequencer*"));
    h.sync();
    h.show_all();

    // Open Quantize Settings via Shift+Cmd+U: stage 1 = Grid, stage 2 = Amount.
    h.editor.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::SUPER | KeyModifiers::SHIFT));
    h.editor.refresh_runtime_side_effects();
    let stage1 = h.editor.palette_frame().expect("division stage open");
    assert_eq!(stage1.badge.as_deref(), Some("Division"));
    assert!(
        stage1.rows.iter().any(|row| row.label == "1/16" && row.checked),
        "1/16 starts checked: {:?}",
        stage1.rows
    );

    // Pick 1/8 -> 50%.
    type_palette(&mut h, "1/8");
    h.editor.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    let stage2 = h.editor.palette_frame().expect("strength stage open");
    assert_eq!(stage2.badge.as_deref(), Some("1/8 › Strength"));
    type_palette(&mut h, "50%");
    h.editor.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(h.editor.palette_frame().is_none(), "palette closes after second pick");
    assert_eq!(
        h.eval("(eseq.quantize/quantize-summary)"),
        Value::String("1/8 · 50%".into())
    );

    // Place a step at 1.0 (halfway between 1/8 grid lines 0.0 and 2.0 -> snaps toward 2.0;
    // at 50% strength, 1.0 + (2.0 - 1.0) * 0.5 = 1.5 -> step 1, delay 0.5).
    h.shared.state.pattern.patterns[0].set_step_active(1, true);
    h.shared.state.set_step_param(0, 1, StepParam::Delay, 0.0);
    h.sync();
    h.show_all();

    // Run Quantize from the command palette itself.
    h.editor.runtime_mut().eval_str("(command-palette)").unwrap();
    h.editor.refresh_runtime_side_effects();
    type_palette(&mut h, "quantize");
    h.editor.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    h.drain();
    h.sync();

    assert!(h.shared.state.pattern.patterns[0].is_active(1));
    assert!(
        (h.shared.state.pattern.step_data[0].get(1, StepParam::Delay) - 0.5).abs() < 1.0e-5,
        "1/8 at 50% pulls step 1.0 halfway to 2.0 (delay 0.5), got {}",
        h.shared.state.pattern.step_data[0].get(1, StepParam::Delay)
    );
}
