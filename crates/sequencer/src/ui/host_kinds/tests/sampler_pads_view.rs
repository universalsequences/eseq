//! A drum-rack sampler member's `pads` tab (docs/rack-pad-variants-spec.md
//! §6.4): the shipped Sampler panel shows the tab, and with a variant pad
//! focused the waveform's range is that pad's cut, not the patch's.

use super::panel_extras::wav_fixture;
use super::views::{distro, tree_has_string_prop, widgets_with_prop};
use super::*;
use sequencer::instruments::sampler::{SLOT_PARAM_END, SLOT_PARAM_START};
use sequencer::sequencer::DRUM_RACK_FIRST_PAD_NOTE as KICK;

const SAMPLER: usize = 2;
const VARIANT_NOTE: i32 = KICK + 5;

/// Apply what Lisp queued, sync and render until it settles.
fn settle(h: &mut Harness) {
    for _ in 0..4 {
        h.editor.runtime_mut().run_reactive_cycle();
        h.editor.refresh_runtime_side_effects();
        for (name, payload) in h.custom_commands() {
            h.command(&name, payload);
        }
        h.share_buses_and_groups();
        h.sync();
        h.show_all();
    }
}

/// The sampler panel's waveform in *fx* (the one widget with `:on-action`
/// and a `:buffer`).
fn waveform(h: &Harness) -> HashMap<String, Value> {
    let mut found = Vec::new();
    widgets_with_prop(&h.buffer_tree("*fx*").0, "on-action", &mut found);
    found
        .into_iter()
        .find(|widget| widget.contains_key("buffer"))
        .expect("the sampler waveform")
}

/// Drag the waveform's range to `start`..`end` seconds.
fn select(h: &mut Harness, start: f64, end: f64) {
    let event = h.eval(&format!("(dict :type :set-selection :start {start} :end {end})"));
    let widget = waveform(h);
    h.fire_and_show(&widget, "on-action", event);
    settle(h);
}

fn focus_pad(h: &mut Harness, note: i32) {
    h.eval(&format!(
        "(import eseq.effects.pad-variants :refer (pad-variant-view))
         (set! pad-variant-view.note {note})"
    ));
    settle(h);
}

#[test]
fn a_sampler_members_waveform_range_cuts_the_focused_pad_variant() {
    let mut h = distro();
    h.app
        .graph_controller()
        .add_blank_sampler_track()
        .expect("sampler track");
    // A one second sample.
    let path = wav_fixture("sampler-pads", 44_100);
    let buffer = h.app.graph.track_buffer_ids[SAMPLER];
    h.app.register_loaded_sample_path("sampler-pads", buffer, path.clone());
    let (group, _) = h.app.create_drum_rack_recorded(None).expect("rack");
    h.app
        .assign_rack_pad_track_recorded(group, KICK, SAMPLER)
        .expect("the sampler's pad");
    h.app
        .add_rack_pad_variant(group, SAMPLER, VARIANT_NOTE)
        .expect("a variant pad");
    h.shared.current_track.store(SAMPLER, Ordering::Relaxed);
    h.shared.ui_epoch.fetch_add(1, Ordering::Relaxed);
    h.share_buses_and_groups();
    h.eval("(set-layout (list :buf \"*fx*\" :hide-status true))");
    h.editor.set_layout_viewport(240, 60);
    settle(&mut h);

    // The Sampler header offers the pads tab on a rack member; opening it
    // puts the pad grid beside the waveform.
    let fx = h.buffer_tree("*fx*").0;
    assert!(tree_has_string_prop(&fx, "debug-name", "sampler-waveform-row"));
    assert!(!tree_has_string_prop(&fx, "debug-name", "pad-variant-control-panel"));
    h.eval(
        "(import eseq.effects.state :refer (instrument-view))
         (set! instrument-view.tab 2)",
    );
    settle(&mut h);
    let fx = h.buffer_tree("*fx*").0;
    assert!(tree_has_string_prop(&fx, "debug-name", "pad-variant-control-panel"));
    // Each pad's whole cell lights while it sounds: its box binds the pad's
    // `triggered`, so a hit repaints the cell and re-renders nothing.
    let mut cells = Vec::new();
    super::views::widgets_with_prop(&fx, "selected-background-color", &mut cells);
    let lit_by_trigger = cells
        .iter()
        .filter(|cell| {
            matches!(cell.get("selected"), Some(Value::ReactiveRef { field, .. }) if field == "triggered")
        })
        .count();
    assert_eq!(lit_by_trigger, 2, "the member's plain pad and its variant: {cells:?}");

    let state = h.shared.state.clone();
    let patch = |param: usize| state.pattern.instrument_slots[SAMPLER].defaults.get(param);
    let variant = |h: &Harness, name: &str| {
        let group = h.app.groups.iter().find(|g| g.id == group).unwrap();
        let rack = group.rack.as_ref().unwrap();
        let pad = &rack.pads[rack.pad_index_for_note(VARIANT_NOTE).unwrap()];
        pad.values.get(name).copied()
    };

    // The variant pad focused: the range is its cut; the patch keeps the
    // whole sample, and the waveform shows the variant's range.
    focus_pad(&mut h, VARIANT_NOTE);
    select(&mut h, 0.25, 0.5);
    assert_eq!(variant(&h, "start"), Some(25.0));
    assert_eq!(variant(&h, "end"), Some(50.0));
    assert_eq!((patch(SLOT_PARAM_START), patch(SLOT_PARAM_END)), (0.0, 1.0));
    let shown = waveform(&h);
    assert_eq!(shown["selection-start"], Value::Number(0.25));
    assert_eq!(shown["selection-end"], Value::Number(0.5));
    // The engine got it, in stored units, for hits on that pad.
    let snapshot = state.publish_scheduler_snapshot();
    let overlay = snapshot.pad_variants.get(SAMPLER, 1).expect("the variant resolved");
    let values: Vec<(usize, f32)> = (overlay.instrument.iter())
        .map(|entry| (entry.param_idx, entry.value))
        .collect();
    assert!(values.contains(&(SLOT_PARAM_START, 0.25)), "{values:?}");
    assert!(values.contains(&(SLOT_PARAM_END, 0.5)), "{values:?}");

    // The plain pad focused: the range edits the patch, the variant keeps
    // its cut, and the waveform is back on the sampler's own (bound) range.
    focus_pad(&mut h, KICK);
    assert!(
        matches!(waveform(&h)["selection-start"], Value::ReactiveRef { .. }),
        "the plain pad shows the patch's range"
    );
    select(&mut h, 0.5, 0.75);
    assert_eq!((patch(SLOT_PARAM_START), patch(SLOT_PARAM_END)), (0.5, 0.75));
    assert_eq!(variant(&h, "start"), Some(25.0));
    let _ = std::fs::remove_file(path);
}

#[test]
fn instrument_pads_tab_preset_menu_and_browser_pad_lock_focused_variant() {
    let mut h = distro();
    let instrument = "factory:Synths/Digi Drift";
    let track = h
        .app
        .add_saved_instrument_track_sync(instrument)
        .expect("custom instrument track");
    let presets = sequencer::lisp_host::load_instrument_presets_shared(instrument)
        .expect("instrument presets");
    assert!(presets.len() >= 2, "need at least two presets");
    let (group, _) = h.app.create_drum_rack_recorded(None).expect("drum rack");
    h.app
        .assign_rack_pad_track_recorded(group, KICK, track)
        .expect("member plain pad");
    h.app
        .add_rack_pad_variant(group, track, VARIANT_NOTE)
        .expect("variant pad");
    h.shared.current_track.store(track, Ordering::Relaxed);
    h.shared.ui_epoch.fetch_add(1, Ordering::Relaxed);
    h.share_buses_and_groups();
    crate::state_values::sync_sidebar_browser(&h.app, track);
    h.eval("(set-layout (list :buf \"*fx*\" :hide-status true))");
    h.editor.set_layout_viewport(240, 60);
    settle(&mut h);

    let preset_menu = |h: &Harness| {
        let mut found = Vec::new();
        widgets_with_prop(&h.buffer_tree("*fx*").0, "debug-name", &mut found);
        found
            .into_iter()
            .find(|widget| {
                widget.get("debug-name") == Some(&Value::String("preset-menu".to_string()))
            })
            .expect("instrument header preset-menu")
    };
    let variant_values = |h: &Harness| {
        let g = h.app.groups.iter().find(|g| g.id == group).unwrap();
        let rack = g.rack.as_ref().unwrap();
        rack.pads[rack.pad_index_for_note(VARIANT_NOTE).unwrap()]
            .values
            .clone()
    };
    let loaded_track_preset = |h: &Harness| {
        h.app
            .state
            .pattern
            .track_sound_state
            .lock()
            .unwrap()
            .get(track)
            .and_then(|meta| meta.loaded_preset.clone())
    };

    // On the synth tab, picking a preset loads onto the track's patch and
    // leaves the variant pad empty.
    let menu = preset_menu(&h);
    h.fire_and_show(&menu, "on-change", Value::String(presets[0].name.clone()));
    settle(&mut h);
    assert_eq!(loaded_track_preset(&h).as_deref(), Some(presets[0].name.as_str()));
    assert!(variant_values(&h).is_empty());

    // Open the pads tab. With the PLAIN pad focused, loading a preset still
    // writes the patch and leaves the variant pad empty.
    h.eval(
        "(import eseq.effects.state :refer (instrument-view))
         (set! instrument-view.tab 2)",
    );
    focus_pad(&mut h, KICK);
    let menu = preset_menu(&h);
    h.fire_and_show(&menu, "on-change", Value::String(presets[1].name.clone()));
    settle(&mut h);
    assert_eq!(loaded_track_preset(&h).as_deref(), Some(presets[1].name.as_str()));
    assert!(variant_values(&h).is_empty());

    // Focus the VARIANT pad: previewing highlights updates the variant pad
    // without touching undo or the plain pad, and canceling puts it back.
    focus_pad(&mut h, VARIANT_NOTE);
    let undo_before = h.app.history.undo_len();
    let menu = preset_menu(&h);
    assert_eq!(
        menu.get("value"),
        Some(&Value::String(String::new())),
        "variant pad does not falsely check the plain pad's preset"
    );
    h.fire_and_show(&menu, "on-highlight", Value::String(presets[0].name.clone()));
    settle(&mut h);
    assert!(!variant_values(&h).is_empty(), "preview populated the variant pad");
    assert_eq!(loaded_track_preset(&h).as_deref(), Some(presets[1].name.as_str()));
    assert_eq!(h.app.history.undo_len(), undo_before);
    let menu = preset_menu(&h);
    let cancel = menu.get("on-cancel").expect("on-cancel").clone();
    h.editor
        .runtime_mut()
        .invoke(cancel, vec![])
        .expect("invoke on-cancel");
    settle(&mut h);
    assert!(variant_values(&h).is_empty(), "cancel restored the empty variant pad");
    assert_eq!(h.app.history.undo_len(), undo_before);

    // Picking preset 0 in the header preset menu pad-locks it onto the
    // focused variant pad while leaving the plain pad on preset 1.
    let menu = preset_menu(&h);
    h.fire_and_show(&menu, "on-change", Value::String(presets[0].name.clone()));
    settle(&mut h);
    assert_eq!(loaded_track_preset(&h).as_deref(), Some(presets[1].name.as_str()));
    let locked_p0 = variant_values(&h);
    assert!(!locked_p0.is_empty());
    assert_eq!(h.app.history.undo_len(), undo_before + 1);

    // Loading a preset from the browser / Command Palette (`eseq.browser/load-preset`)
    // also pad-locks onto the focused variant pad.
    h.eval(&format!(
        "(eseq.browser/load-preset {:?} true)",
        presets[1].name
    ));
    settle(&mut h);
    assert_eq!(loaded_track_preset(&h).as_deref(), Some(presets[1].name.as_str()));
    let locked_p1 = variant_values(&h);
    assert_ne!(locked_p1, locked_p0, "browser load-preset updated the variant pad to preset 1");
}

#[test]
fn double_clicking_another_members_pad_in_pads_tab_switches_track_in_pads_mode() {
    use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    use eseqlisp::layout::LayoutNode;

    let mut h = distro();
    let synth_track = h
        .app
        .add_saved_instrument_track_sync("factory:Synths/Digi Drift")
        .expect("custom instrument track");
    let sampler_track = h
        .app
        .graph_controller()
        .add_blank_sampler_track()
        .expect("sampler track");
    let (group, _) = h.app.create_drum_rack_recorded(None).expect("drum rack");
    let synth_plain = KICK;
    let sampler_plain = KICK + 1;
    let synth_variant = KICK + 2;
    let sampler_variant = KICK + 5;
    h.app
        .assign_rack_pad_track_recorded(group, synth_plain, synth_track)
        .expect("synth plain pad");
    h.app
        .assign_rack_pad_track_recorded(group, sampler_plain, sampler_track)
        .expect("sampler plain pad");
    h.app
        .add_rack_pad_variant(group, synth_track, synth_variant)
        .expect("synth variant pad");
    h.app
        .add_rack_pad_variant(group, sampler_track, sampler_variant)
        .expect("sampler variant pad");

    h.shared.current_track.store(synth_track, Ordering::Relaxed);
    h.shared.ui_epoch.fetch_add(1, Ordering::Relaxed);
    h.share_buses_and_groups();
    h.eval("(set-layout (list :buf \"*fx*\" :hide-status true))");
    h.editor.set_layout_viewport(240, 60);
    h.eval(
        "(import eseq.effects.state :refer (instrument-view))
         (set! instrument-view.tab 2)",
    );
    settle(&mut h);

    let pad_cell = |h: &Harness, note: i32| -> HashMap<String, Value> {
        let key = format!("pad-variant-cell-{note}");
        let mut found = Vec::new();
        widgets_with_prop(&h.buffer_tree("*fx*").0, "key", &mut found);
        found
            .into_iter()
            .find(|w| w.get("key") == Some(&Value::String(key.clone())))
            .unwrap_or_else(|| panic!("missing pad cell {key}"))
    };
    fn find_by_key<'a>(node: &'a LayoutNode, key: &str) -> Option<&'a LayoutNode> {
        if node.props.get("key") == Some(&Value::String(key.to_string())) {
            return Some(node);
        }
        node.children.iter().find_map(|child| find_by_key(child, key))
    }
    let double_click_pad_cell = |h: &mut Harness, note: i32| {
        h.editor.update_tile_rects(240, 60);
        let leaf_id = (h.editor.tile_root.content_leaf_ids().into_iter())
            .find(|id| {
                h.editor.buffers[h.editor.tile_root.find_leaf(*id).unwrap().buffer_idx].name
                    == "*fx*"
            })
            .expect("*fx* tile");
        let tile_rect = h.editor.tile_rect(leaf_id).expect("*fx* rect");
        let layout = h
            .editor
            .tile_root
            .find_leaf(leaf_id)
            .unwrap()
            .cached_layout
            .clone()
            .expect("*fx* laid out");
        let key = format!("pad-variant-cell-{note}");
        let node = find_by_key(&layout, &key).unwrap_or_else(|| panic!("laid out {key}"));
        assert!(
            node.rect.width > 0.0
                && node.rect.height > 0.0
                && node.rect.col.is_finite()
                && node.rect.row.is_finite(),
            "pad cell {key} must have a finite nonzero rect: {:?}",
            node.rect
        );
        let col = tile_rect.col + node.rect.col + node.rect.width * 0.5;
        let row = tile_rect.row + node.rect.row + node.rect.height * 0.5;
        for _ in 0..2 {
            for kind in [
                MouseEventKind::Down(MouseButton::Left),
                MouseEventKind::Up(MouseButton::Left),
            ] {
                let event = MouseEvent {
                    kind,
                    column: col as u16,
                    row: row as u16,
                    modifiers: KeyModifiers::NONE,
                };
                h.editor.handle_tiled_mouse_precise(event, col, row, 0);
            }
        }
        settle(h);
    };

    // On synth_track: own pads handle single-click, foreign pads handle double-click.
    assert!(pad_cell(&h, synth_plain).contains_key("on-click"));
    assert!(!pad_cell(&h, synth_plain).contains_key("on-double-click"));
    assert!(pad_cell(&h, synth_variant).contains_key("on-click"));
    assert!(!pad_cell(&h, synth_variant).contains_key("on-double-click"));
    assert!(pad_cell(&h, sampler_plain).contains_key("on-double-click"));
    assert!(!pad_cell(&h, sampler_plain).contains_key("on-click"));
    assert!(pad_cell(&h, sampler_variant).contains_key("on-double-click"));
    assert!(!pad_cell(&h, sampler_variant).contains_key("on-click"));

    // Double-clicking the sampler's PLAIN pad switches to sampler_track and
    // keeps pads mode open focused on that pad.
    double_click_pad_cell(&mut h, sampler_plain);
    assert_eq!(h.shared.current_track.load(Ordering::Relaxed), sampler_track);
    assert_eq!(
        h.eval(
            "(import eseq.effects.pad-variants :refer (pad-variant-view))
             (import eseq.effects.state :refer (instrument-view))
             (list pad-variant-view.note instrument-view.tab instrument-view.mods-open)"
        ),
        Value::List(vec![
            Rc::new(RefCell::new(Value::Number(sampler_plain as f64))),
            Rc::new(RefCell::new(Value::Number(2.0))),
            Rc::new(RefCell::new(Value::Bool(false))),
        ])
    );
    let fx = h.buffer_tree("*fx*").0;
    assert!(tree_has_string_prop(&fx, "debug-name", "sampler-pads-inline-body"));
    assert!(tree_has_string_prop(&fx, "debug-name", "pad-variant-control-panel"));
    assert!(!tree_has_string_prop(&fx, "key", "pad-variant-focus"));

    // Now on sampler_track: double-clicking synth_track's VARIANT pad jumps
    // back to synth_track in pads mode with that variant focused.
    double_click_pad_cell(&mut h, synth_variant);
    assert_eq!(h.shared.current_track.load(Ordering::Relaxed), synth_track);
    assert_eq!(
        h.eval(
            "(import eseq.effects.pad-variants :refer (pad-variant-view))
             (import eseq.effects.state :refer (instrument-view))
             (list pad-variant-view.note instrument-view.tab instrument-view.mods-open)"
        ),
        Value::List(vec![
            Rc::new(RefCell::new(Value::Number(synth_variant as f64))),
            Rc::new(RefCell::new(Value::Number(2.0))),
            Rc::new(RefCell::new(Value::Bool(false))),
        ])
    );
    let fx = h.buffer_tree("*fx*").0;
    assert!(tree_has_string_prop(&fx, "debug-name", "instrument-pads-inline-body"));
    assert!(tree_has_string_prop(&fx, "debug-name", "pad-variant-control-panel"));
    assert!(tree_has_string_prop(&fx, "key", "pad-variant-focus"));
}

#[test]
fn instrument_rack_sampler_matches_standalone_sampler_controls() {
    use eseqlisp::layout::LayoutNode;

    let mut h = distro();
    let sample_path = wav_fixture("rack-sampler-controls", 44_100);
    let standalone = h
        .app
        .graph_controller()
        .add_track(&sample_path)
        .expect("standalone sampler track");
    let rack = h
        .app
        .graph_controller()
        .add_empty_layer_rack_track()
        .expect("instrument rack track");
    let slot = h
        .app
        .graph_controller()
        .add_sampler_slot_to_rack(rack, &sample_path)
        .expect("sampler slot in rack");
    h.app.set_rack_selected_slot(rack, slot);

    h.eval("(set-layout (list :buf \"*fx*\" :hide-status true))");
    h.editor.set_layout_viewport(240, 60);

    fn find_debug<'a>(node: &'a LayoutNode, name: &str) -> Option<&'a LayoutNode> {
        if node.props.get("debug-name") == Some(&Value::String(name.to_string())) {
            return Some(node);
        }
        node.children.iter().find_map(|child| find_debug(child, name))
    }
    fn first_label_text(node: &LayoutNode) -> Option<String> {
        if node.widget_type == "label" {
            if let Some(Value::String(text)) = node.props.get("text") {
                return Some(text.clone());
            }
        }
        node.children.iter().find_map(first_label_text)
    }
    fn first_control<'a>(node: &'a LayoutNode) -> Option<&'a LayoutNode> {
        if matches!(
            node.widget_type.as_str(),
            "button" | "dropdown" | "knob-number" | "number-picker"
        ) {
            return Some(node);
        }
        node.children.iter().find_map(first_control)
    }
    fn collect_row_controls(row: &LayoutNode) -> Vec<(String, String, eseqlisp::layout::Rect)> {
        let mut out = Vec::new();
        fn walk(node: &LayoutNode, out: &mut Vec<(String, String, eseqlisp::layout::Rect)>) {
            match node.widget_type.as_str() {
                "knob-number" => {
                    let label = match node.props.get("label") {
                        Some(Value::String(s)) => s.clone(),
                        _ => String::new(),
                    };
                    out.push((label, "knob-number".to_string(), node.rect));
                }
                "v-stack" => {
                    if let (Some(label), Some(ctrl)) = (first_label_text(node), first_control(node)) {
                        if matches!(ctrl.widget_type.as_str(), "button" | "dropdown") {
                            out.push((label, ctrl.widget_type.clone(), ctrl.rect));
                            return;
                        }
                    }
                    for child in &node.children {
                        walk(child, out);
                    }
                }
                _ => {
                    for child in &node.children {
                        walk(child, out);
                    }
                }
            }
        }
        walk(row, &mut out);
        out
    }

    let layout_for_track = |h: &mut Harness, track: usize| -> std::sync::Arc<LayoutNode> {
        h.shared.current_track.store(track, Ordering::Relaxed);
        h.shared.ui_epoch.fetch_add(1, Ordering::Relaxed);
        h.share_buses_and_groups();
        settle(h);
        h.editor.update_tile_rects(240, 60);
        let leaf_id = (h.editor.tile_root.content_leaf_ids().into_iter())
            .find(|id| {
                h.editor.buffers[h.editor.tile_root.find_leaf(*id).unwrap().buffer_idx].name
                    == "*fx*"
            })
            .expect("*fx* tile");
        h.editor
            .tile_root
            .find_leaf(leaf_id)
            .unwrap()
            .cached_layout
            .clone()
            .expect("*fx* laid out")
    };

    let standalone_layout = layout_for_track(&mut h, standalone);
    let standalone_main =
        find_debug(&standalone_layout, "sampler-main-param-row").expect("standalone main row");
    let standalone_controls: Vec<(String, String)> = collect_row_controls(standalone_main)
        .into_iter()
        .map(|(label, kind, _)| (label, kind))
        .collect();

    let rack_layout = layout_for_track(&mut h, rack);
    let rack_main = find_debug(&rack_layout, "sampler-main-param-row").expect("rack main row");
    let rack_controls_with_rects = collect_row_controls(rack_main);
    let rack_controls: Vec<(String, String)> = rack_controls_with_rects
        .iter()
        .map(|(label, kind, _)| (label.clone(), kind.clone()))
        .collect();

    assert!(
        !standalone_controls.is_empty(),
        "expected sampler controls in sampler-main-param-row"
    );
    assert_eq!(
        rack_controls, standalone_controls,
        "sampler controls inside an instrument rack must match standalone sampler controls"
    );
    // Specifically: reverse and warp must be toggle buttons, not knobs, with valid geometry.
    for name in ["reverse", "warp"] {
        let (_, kind, rect) = rack_controls_with_rects
            .iter()
            .find(|(label, _, _)| label == name)
            .unwrap_or_else(|| panic!("missing {name} control in {rack_controls:?}"));
        assert_eq!(
            kind, "button",
            "{name} must render as a button in a rack sampler, got {kind}"
        );
        assert!(
            rect.width > 0.0
                && rect.height > 0.0
                && rect.col.is_finite()
                && rect.row.is_finite(),
            "{name} must have finite nonzero geometry: {rect:?}"
        );
    }

    // Clicking the rack sampler's warp button toggles warp on that rack slot.
    fn find_labeled_button<'a>(node: &'a LayoutNode, label: &str) -> Option<&'a LayoutNode> {
        if node.widget_type == "v-stack" && first_label_text(node).as_deref() == Some(label) {
            if let Some(ctrl) = first_control(node) {
                if ctrl.widget_type == "button" {
                    return Some(ctrl);
                }
            }
        }
        node.children
            .iter()
            .find_map(|child| find_labeled_button(child, label))
    }
    let warp_button = find_labeled_button(rack_main, "warp").expect("warp toggle button");
    let on_click = warp_button.props.get("on-click").expect("warp on-click").clone();
    h.editor
        .runtime_mut()
        .invoke(on_click, vec![Value::Number(0.0), Value::Number(0.0), Value::Nil])
        .expect("click rack sampler warp button");
    settle(&mut h);
    let warp_val = h
        .app
        .state
        .live_rack_track_snapshot(rack)
        .expect("rack snapshot")
        .slots[slot]
        .instrument_slot
        .defaults
        .get(9)
        .copied()
        .unwrap_or(0.0);
    assert!(
        warp_val > 0.5,
        "clicking warp toggle on rack sampler should enable warp, got {warp_val}"
    );

    let _ = std::fs::remove_file(sample_path);
}
