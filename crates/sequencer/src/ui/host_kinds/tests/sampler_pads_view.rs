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

