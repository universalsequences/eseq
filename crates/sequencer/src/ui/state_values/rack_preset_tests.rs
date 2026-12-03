use super::*;

#[test]
fn rack_slot_presets_follow_explicit_selection_and_route_to_the_slot() {
    let eng = engine::init_headless_engine(44_100, 2).unwrap();
    struct GraphGuard(sequencer::audiograph::LiveGraphPtr);
    impl Drop for GraphGuard {
        fn drop(&mut self) {
            unsafe {
                sequencer::audiograph::engine_stop_workers();
                sequencer::audiograph::destroy_live_graph(self.0.0);
            }
        }
    }
    let _guard = GraphGuard(eng.lg_ptr);
    let mut app = app::App::new(eng.state, eng.lg_ptr, eng.sample_rate,
        eng.buses, eng.master_recorder, eng.keyboard_tx);
    let name = "factory:Synths/Digi Drift";
    let track = app.add_saved_instrument_track_sync(name).unwrap();
    app.graph_controller().group_track_to_instrument_rack(track).unwrap();
    app.add_saved_instrument_slot_to_rack_sync(track, name).unwrap();
    app.add_builtin_rack_slot_effect_sync(track, 0, "filter").unwrap();
    let presets = sequencer::lisp_host::load_instrument_presets_shared(name).unwrap();
    let preset = presets.iter().find(|preset| !preset.key_locks.is_empty())
        .expect("factory instrument preset with key locks");
    let sibling_before = app.rack_slot_effect_snapshot(track, 1).unwrap().authoring_values();
    let before = app.rack_slot_effect_snapshot(track, 0).unwrap().authoring_values();

    let mut editor = browser_editor_on_instrument_tab();
    register_test_delete_target_natives(&mut editor, app.tracks.len());
    editor.runtime_mut().register_native("seq-preset-tree", |args, _ctx| {
        let instrument = match args.get(2) {
            Some(Value::String(instrument)) => instrument.clone(),
            _ => String::new(),
        };
        Ok(build_preset_tree_from_list(args.first(), "", &instrument, args.get(3)))
    });
    editor.set_layout_viewport(55, 38);
    seed_browser_tracks(&mut editor, &vec!["rack"; app.tracks.len()], track);
    sync_sidebar_browser(&app, track);
    let slot_devices = push_presented_sidebar(&mut editor);
    // The rack slot the delete target selects, as the host pushes
    // `device.delete-target`.
    let target_slot = |editor: &mut Editor, slot: Option<usize>| {
        for (index, &device) in slot_devices.iter().enumerate() {
            set_field(editor.runtime_mut(), device, "delete-target", Value::Bool(slot == Some(index)));
        }
        editor.runtime_mut().run_reactive_cycle();
    };
    let rack_presets = "(let ((b eseq.kinds/browser)) b.presets)";
    set_browser_view_field(&mut editor, "browser-view", "tab", r#""presets""#);
    let rt = editor.runtime_mut();
    // An ordinary edit cursor alone must keep the rack-level preset bank.
    assert_eq!(rt.eval_str("(eseq.browser/selected-rack-preset-context)").unwrap(), Some(Value::Nil));
    assert_eq!(rt.eval_str("(eseq.browser/browser-preset-items)").unwrap(),
        rt.eval_str(rack_presets).unwrap());
    rt.eval_str(&format!("(seq-set-delete-target :rack-slot (dict :track {track} :slot 0))")).unwrap();
    target_slot(&mut editor, Some(0));
    editor.refresh_runtime_side_effects();
    let layout = editor.widget_layout().expect("preset sidebar layout");
    let tree = find_layout_node_by_stable_key_suffix(&layout, "/presets-tab-tree")
        .expect("selected instrument preset tree");
    assert_finite_nonzero_rect(tree, "preset tree");
    let scroll = find_layout_node_by_stable_key_suffix(&layout, "/presets-tab-scroll").unwrap();
    assert_finite_nonzero_rect(scroll, "preset scroll viewport");
    assert_layout_inside(scroll, &layout, "preset scroll viewport");
    assert!(tree.rect.row < scroll.rect.row + scroll.rect.height);
    assert!(value_contains_string(tree.props.get("items").unwrap(), &preset.name));
    // Rows carry the slot's instrument so a dragged preset can load it.
    let Some(Value::List(rows)) = tree.props.get("items") else {
        panic!("preset tree items should be a list");
    };
    // Shipped presets come first under Factory (a Library section follows
    // only when the user has saved presets of their own for this instrument).
    let is_header = |row: &Rc<RefCell<Value>>| matches!(&*row.borrow(), Value::Map(row)
        if row.get("kind").is_some_and(|kind| *kind.borrow() == Value::String("header".to_string())));
    assert!(matches!(&*rows[0].borrow(), Value::Map(row)
        if row.get("label").is_some_and(|label| *label.borrow() == Value::String("Factory".to_string()))));
    assert!(rows.iter().filter(|row| !is_header(row)).all(|row| matches!(&*row.borrow(), Value::Map(row)
        if row.get("instrument").is_some_and(|value| *value.borrow() == Value::String(name.to_string()))
            && row.get("preset") == row.get("label"))));
    assert_eq!(tree.props.get("drag-type"), Some(&Value::String("instrument-preset".to_string())));
    // A click only selects (so the row can be dragged); double-click/Enter loads.
    assert!(tree.props.get("on-select").is_none());
    let callback = tree.props.get("on-activate").unwrap().clone();
    editor.drain_host_commands();
    editor.runtime_mut().invoke(callback, vec![map_value([
        ("label", Value::String(preset.name.clone())),
    ])]).unwrap();
    let commands = editor.drain_host_commands();
    let payload = commands.iter().find_map(|command| match command {
        eseqlisp::host::HostCommand::Custom { name, payload } if name == "load-instrument-preset" => Some(payload),
        _ => None,
    }).expect("preset load command");
    assert_eq!(extract_usize_from_payload(payload, "track"), Some(track));
    assert_eq!(extract_usize_from_payload(payload, "rack-slot"), Some(0));
    let instrument = extract_string_from_payload(payload, "instrument").unwrap();
    load_instrument_preset_into_rack_slot(&mut app, track, 0, &instrument, &preset.name).unwrap();
    let after = app.rack_slot_effect_snapshot(track, 0).unwrap().authoring_values();
    assert_eq!(after.sound_state.loaded_preset.as_deref(), Some(preset.name.as_str()));
    assert_eq!(after.base_note_offset_bits, preset.base_note_offset.to_bits());
    assert!(app.rack_slot_effect_snapshot(track, 1).unwrap().authoring_values().bit_exact_eq(&sibling_before));
    assert!(after.effect_slots.iter().zip(&before.effect_slots).all(|(a, b)| a.bit_exact_eq(b)));
    assert_eq!(after.gain_bits, before.gain_bits);
    assert_eq!(after.pan_bits, before.pan_bits);
    assert_eq!(after.instrument_slot.plocks, before.instrument_slot.plocks);
    let desc = app.rack_slot_instrument_descriptor(&app.rack_slot_effect_snapshot(track, 0).unwrap()).unwrap();
    for (idx, param) in desc.params.iter().enumerate() {
        assert_eq!(after.instrument_slot.defaults[idx],
            param.clamp(preset.params.get(&param.name).copied().unwrap_or(param.default)));
    }
    let loaded_slot = app.rack_slot_effect_snapshot(track, 0).unwrap();
    let live_slot = sequencer::effects::EffectSlotState::new(&desc, 0);
    loaded_slot.instrument_slot.restore(&live_slot);
    for (&note, locks) in &preset.key_locks {
        for (name, value) in locks {
            let idx = desc.params.iter().position(|param| &param.name == name).unwrap();
            assert_eq!(after.instrument_slot.key_locks[&note][idx], Some(desc.params[idx].clamp(*value)));
            assert_eq!(loaded_slot.instrument_slot.key_lock_param_ids[&note][idx],
                live_slot.param_node_id(idx));
            assert!(live_slot.param_node_id(idx).is_some());
        }
    }
    assert!(matches!(sequencer::app::edit::undo(&mut app), sequencer::app::history::HistoryReplay::Applied(_)));
    assert!(app.rack_slot_effect_snapshot(track, 0).unwrap().authoring_values().bit_exact_eq(&before));
    assert!(matches!(sequencer::app::edit::redo(&mut app), sequencer::app::history::HistoryReplay::Applied(_)));
    assert!(app.rack_slot_effect_snapshot(track, 0).unwrap().authoring_values().bit_exact_eq(&after));
    assert!(load_instrument_preset_into_rack_slot(&mut app, track, 0, "different-instrument", &preset.name).is_err());
    // A dropped preset of the layer's own instrument switches in place; any
    // other instrument, or the rack track itself, takes the replace path.
    assert!(rack_slot_runs_instrument(&app, track, 0, name));
    assert!(!rack_slot_runs_instrument(&app, track, 0, "different-instrument"));
    assert!(!rack_slot_runs_instrument(&app, track, 9, name));
    assert!(!track_runs_instrument(&app, track, name));

    sync_sidebar_browser(&app, track);
    push_presented_sidebar(&mut editor);
    let rt = editor.runtime_mut();
    assert_eq!(rt.eval_str("(eseq.browser/browser-loaded-preset)").unwrap(), Some(Value::String(preset.name.clone())));
    rt.eval_str(&format!("(seq-set-delete-target :rack-slot (dict :track {track} :slot 1))")).unwrap();
    target_slot(&mut editor, Some(1));
    let rt = editor.runtime_mut();
    assert_eq!(
        rt.eval_str("(let ((s (eseq.browser/selected-rack-preset-context))) s.index)").unwrap(),
        Some(Value::Number(1.0))
    );
    assert_eq!(rt.eval_str("(eseq.browser/browser-loaded-preset)").unwrap(),
        Some(Value::String(sibling_before.sound_state.loaded_preset.clone().unwrap_or_default())));
    rt.eval_str("(seq-clear-delete-target)").unwrap();
    target_slot(&mut editor, None);
    let rt = editor.runtime_mut();
    assert_eq!(rt.eval_str("(eseq.browser/selected-rack-preset-context)").unwrap(), Some(Value::Nil));
    assert_eq!(rt.eval_str("(eseq.browser/browser-preset-items)").unwrap(),
        rt.eval_str(rack_presets).unwrap());
}

#[test]
fn dropped_preset_of_the_running_instrument_loads_in_place() {
    let eng = engine::init_headless_engine(44_100, 2).unwrap();
    struct GraphGuard(sequencer::audiograph::LiveGraphPtr);
    impl Drop for GraphGuard {
        fn drop(&mut self) {
            unsafe {
                sequencer::audiograph::engine_stop_workers();
                sequencer::audiograph::destroy_live_graph(self.0.0);
            }
        }
    }
    let _guard = GraphGuard(eng.lg_ptr);
    let mut app = app::App::new(eng.state, eng.lg_ptr, eng.sample_rate,
        eng.buses, eng.master_recorder, eng.keyboard_tx);
    let name = "factory:Synths/Digi Drift";
    let track = app.add_saved_instrument_track_sync(name).unwrap();
    assert!(track_runs_instrument(&app, track, name));
    assert!(!track_runs_instrument(&app, track, "factory:Synths/Other"));
    assert!(!track_runs_instrument(&app, track + 1, name));

    // The browser stamps the track's instrument on its preset rows.
    let mut editor = browser_editor_on_instrument_tab();
    seed_browser_tracks(&mut editor, &vec!["custom"; app.tracks.len()], track);
    sync_sidebar_browser(&app, track);
    push_presented_sidebar(&mut editor);
    let rt = editor.runtime_mut();
    assert_eq!(rt.eval_str("(eseq.browser/browser-preset-instrument)").unwrap(),
        Some(Value::String(name.to_string())));

    let presets = sequencer::lisp_host::load_instrument_presets_shared(name).unwrap();
    let preset = presets.first().expect("factory instrument preset");
    load_instrument_preset_into_track(&mut app, track, &preset.name).unwrap();
    let loaded = app.state.pattern.track_sound_state.lock().unwrap()
        .get(track).and_then(|meta| meta.loaded_preset.clone());
    assert_eq!(loaded.as_deref(), Some(preset.name.as_str()));
}

/// Live preset browsing auditions presets without undo entries; abandoning
/// restores the exact pre-preview sound (tweaks included) and committing
/// leaves one undo step that returns to it.
#[test]
fn preset_preview_restores_tweaked_sound_and_commits_as_one_undo_step() {
    let eng = engine::init_headless_engine(44_100, 2).unwrap();
    struct GraphGuard(sequencer::audiograph::LiveGraphPtr);
    impl Drop for GraphGuard {
        fn drop(&mut self) {
            unsafe {
                sequencer::audiograph::engine_stop_workers();
                sequencer::audiograph::destroy_live_graph(self.0.0);
            }
        }
    }
    let _guard = GraphGuard(eng.lg_ptr);
    let mut app = app::App::new(eng.state, eng.lg_ptr, eng.sample_rate,
        eng.buses, eng.master_recorder, eng.keyboard_tx);
    let name = "factory:Synths/Digi Drift";
    let track = app.add_saved_instrument_track_sync(name).unwrap();
    let presets = sequencer::lisp_host::load_instrument_presets_shared(name).unwrap();
    assert!(presets.len() >= 2, "need two presets to browse");
    let values = |app: &app::App| -> Vec<u32> {
        let slot = &app.state.pattern.instrument_slots[track];
        (0..app.graph.instrument_descriptors[track].params.len())
            .map(|idx| slot.defaults.get(idx).to_bits())
            .collect()
    };
    let loaded = |app: &app::App| app.state.pattern.track_sound_state.lock().unwrap()
        .get(track).and_then(|meta| meta.loaded_preset.clone());

    // A tweaked sound with no preset loaded: nothing for a name to restore.
    let tweaked = 0.123_f32;
    app.state.pattern.instrument_slots[track].defaults.set(0, tweaked);
    let before = values(&app);
    let undo_before = app.history.undo_len();

    let checkpoint = sequencer::app::edit::capture_instrument_values_checkpoint(&mut app, track, None).unwrap();
    for preset in presets.iter().take(2) {
        load_instrument_preset_into_track_as(&mut app, track, &preset.name, false).unwrap();
        assert_eq!(loaded(&app).as_deref(), Some(preset.name.as_str()));
    }
    assert_ne!(values(&app), before, "the preview changed the sound");
    assert_eq!(app.history.undo_len(), undo_before, "previews leave no undo entries");

    // Abandon: the tweaked sound comes back, still with no preset.
    sequencer::app::edit::restore_instrument_values_checkpoint(&mut app, &checkpoint).unwrap();
    assert_eq!(values(&app), before);
    assert_eq!(loaded(&app), None);
    assert_eq!(app.history.undo_len(), undo_before);

    // Commit: restore, then one recorded load; its undo returns to the tweak.
    let checkpoint = sequencer::app::edit::capture_instrument_values_checkpoint(&mut app, track, None).unwrap();
    load_instrument_preset_into_track_as(&mut app, track, &presets[0].name, false).unwrap();
    load_instrument_preset_into_track_as(&mut app, track, &presets[1].name, false).unwrap();
    sequencer::app::edit::restore_instrument_values_checkpoint(&mut app, &checkpoint).unwrap();
    load_instrument_preset_into_track(&mut app, track, &presets[1].name).unwrap();
    assert_eq!(app.history.undo_len(), undo_before + 1);
    assert_eq!(loaded(&app).as_deref(), Some(presets[1].name.as_str()));
    assert!(matches!(sequencer::app::edit::undo(&mut app), sequencer::app::history::HistoryReplay::Applied(_)));
    assert_eq!(values(&app), before);
    assert_eq!(loaded(&app), None);
}

/// A preview that is still running when its target changes never writes its
/// snapshot onto what sits there now: a second track's preview first puts
/// the first track back, and a checkpoint whose track is gone is dropped.
#[test]
fn preset_preview_never_restores_onto_another_target() {
    let eng = engine::init_headless_engine(44_100, 2).unwrap();
    struct GraphGuard(sequencer::audiograph::LiveGraphPtr);
    impl Drop for GraphGuard {
        fn drop(&mut self) {
            unsafe {
                sequencer::audiograph::engine_stop_workers();
                sequencer::audiograph::destroy_live_graph(self.0.0);
            }
        }
    }
    let _guard = GraphGuard(eng.lg_ptr);
    let mut app = app::App::new(eng.state, eng.lg_ptr, eng.sample_rate,
        eng.buses, eng.master_recorder, eng.keyboard_tx);
    let name = "factory:Synths/Digi Drift";
    let first = app.add_saved_instrument_track_sync(name).unwrap();
    let second = app.add_saved_instrument_track_sync(name).unwrap();
    let presets = sequencer::lisp_host::load_instrument_presets_shared(name).unwrap();
    assert!(presets.len() >= 2, "need two presets to browse");
    let values = |app: &app::App, track: usize| -> Vec<u32> {
        let slot = &app.state.pattern.instrument_slots[track];
        (0..app.graph.instrument_descriptors[track].params.len())
            .map(|idx| slot.defaults.get(idx).to_bits())
            .collect()
    };
    let first_before = values(&app, first);
    let second_before = values(&app, second);

    // Previewing on the second track ends the first track's preview.
    sequencer::app::edit::begin_preset_preview(&mut app, first, None).unwrap();
    load_instrument_preset_into_track_as(&mut app, first, &presets[1].name, false).unwrap();
    assert_ne!(values(&app, first), first_before);
    sequencer::app::edit::begin_preset_preview(&mut app, second, None).unwrap();
    assert_eq!(values(&app, first), first_before, "the first target got its sound back");
    load_instrument_preset_into_track_as(&mut app, second, &presets[1].name, false).unwrap();
    let (track, restored) = sequencer::app::edit::end_preset_preview(&mut app).unwrap();
    restored.unwrap();
    assert_eq!(track, second);
    assert_eq!(values(&app, second), second_before);
    assert!(sequencer::app::edit::end_preset_preview(&mut app).is_none());

    // The previewed track is deleted: the second track now sits at its
    // index, and the stale checkpoint must not be written onto it.
    sequencer::app::edit::begin_preset_preview(&mut app, first, None).unwrap();
    load_instrument_preset_into_track_as(&mut app, first, &presets[1].name, false).unwrap();
    app.state.pattern.instrument_slots[second].defaults.set(0, 0.321);
    let second_tweaked = values(&app, second);
    app.delete_track_recorded(first).unwrap();
    let (_, restored) = sequencer::app::edit::end_preset_preview(&mut app).unwrap();
    restored.unwrap();
    assert_eq!(values(&app, first), second_tweaked, "the surviving track is untouched");

    // A new project drops a running preview outright.
    sequencer::app::edit::begin_preset_preview(&mut app, first, None).unwrap();
    app.start_new_project();
    assert!(app.preset_preview.is_none());
}

/// A rack slot's own header preset menu lists, previews and loads that
/// slot instrument's presets — never the rack's — whatever the browser's
/// delete-target selection; the rack header's menu lists rack presets and
/// does not preview.
#[test]
fn a_rack_slot_header_preset_menu_targets_its_own_instrument() {
    let eng = engine::init_headless_engine(44_100, 2).unwrap();
    struct GraphGuard(sequencer::audiograph::LiveGraphPtr);
    impl Drop for GraphGuard {
        fn drop(&mut self) {
            unsafe {
                sequencer::audiograph::engine_stop_workers();
                sequencer::audiograph::destroy_live_graph(self.0.0);
            }
        }
    }
    let _guard = GraphGuard(eng.lg_ptr);
    let mut app = app::App::new(eng.state, eng.lg_ptr, eng.sample_rate,
        eng.buses, eng.master_recorder, eng.keyboard_tx);
    let name = "factory:Synths/Digi Drift";
    let track = app.add_saved_instrument_track_sync(name).unwrap();
    app.graph_controller().group_track_to_instrument_rack(track).unwrap();
    let presets = sequencer::lisp_host::load_instrument_preset_names(name).unwrap();
    let preset = presets.first().expect("factory preset").clone();

    let mut editor = browser_editor_on_instrument_tab();
    register_test_delete_target_natives(&mut editor, app.tracks.len());
    seed_browser_tracks(&mut editor, &vec!["rack"; app.tracks.len()], track);
    sync_sidebar_browser(&app, track);
    push_presented_sidebar(&mut editor);
    let rt = editor.runtime_mut();
    rt.eval_str("(import eseq.effects.instrument-panel)").expect("load instrument panel");
    let prop = |rt: &mut Runtime, menu: &str, prop: &str| {
        rt.eval_str(&format!("(get {menu} :{prop})")).unwrap()
    };
    rt.eval_str(r#"(def slot-menu (eseq.effects.instrument-panel/preset-menu "k" 0 true))"#).unwrap();
    rt.eval_str(r#"(def rack-menu (eseq.effects.instrument-panel/preset-menu "r" nil false))"#).unwrap();
    let slot_options = prop(rt, "slot-menu", "options").expect("slot options");
    assert!(value_contains_string(&slot_options, &preset), "the slot lists its instrument's presets");
    let rack_presets = rt.eval_str("(let ((b eseq.kinds/browser)) b.presets)").unwrap();
    assert_ne!(Some(slot_options), rack_presets, "not the rack's presets");
    assert_eq!(prop(rt, "rack-menu", "options"), rack_presets);
    assert_eq!(prop(rt, "rack-menu", "on-highlight"), Some(Value::Nil), "rack presets do not preview");

    // Previewing and picking address the slot.
    editor.drain_host_commands();
    let rt = editor.runtime_mut();
    let highlight = prop(rt, "slot-menu", "on-highlight").unwrap();
    rt.invoke(highlight, vec![Value::String(preset.clone())]).unwrap();
    let change = prop(rt, "slot-menu", "on-change").unwrap();
    rt.invoke(change, vec![Value::String(preset.clone())]).unwrap();
    let commands = editor.drain_host_commands();
    let sent: Vec<_> = commands.iter().filter_map(|command| match command {
        eseqlisp::host::HostCommand::Custom { name, payload } => Some((name.clone(), payload.clone())),
        _ => None,
    }).collect();
    assert_eq!(sent.iter().map(|(name, _)| name.as_str()).collect::<Vec<_>>(),
        ["preview-instrument-preset", "load-instrument-preset"]);
    for (_, payload) in &sent {
        assert_eq!(extract_usize_from_payload(payload, "rack-slot"), Some(0));
        assert_eq!(extract_usize_from_payload(payload, "track"), Some(track));
        assert_eq!(extract_string_from_payload(payload, "instrument").as_deref(), Some(name));
    }

    // "Save Preset…" opens the save form aimed at the slot's instrument, so
    // the save does not become a rack preset.
    let rt = editor.runtime_mut();
    let change = prop(rt, "slot-menu", "on-change").unwrap();
    rt.invoke(change, vec![Value::String("Save Preset…".to_string())]).unwrap();
    let payload = rt.eval_str(r#"(eseq.browser/preset-save-payload "mine" false)"#).unwrap().unwrap();
    assert_eq!(extract_usize_from_payload(&payload, "rack-slot"), Some(0));
    let rack_change = prop(rt, "rack-menu", "on-change").unwrap();
    rt.invoke(rack_change, vec![Value::String("Save Preset…".to_string())]).unwrap();
    let payload = rt.eval_str(r#"(eseq.browser/preset-save-payload "mine" false)"#).unwrap().unwrap();
    assert_eq!(extract_usize_from_payload(&payload, "rack-slot"), None);
}

#[test]
fn pad_variant_preset_load_locks_preset_to_pad_without_touching_plain_pad() {
    let eng = engine::init_headless_engine(44_100, 2).unwrap();
    struct GraphGuard(sequencer::audiograph::LiveGraphPtr);
    impl Drop for GraphGuard {
        fn drop(&mut self) {
            unsafe {
                sequencer::audiograph::engine_stop_workers();
                sequencer::audiograph::destroy_live_graph(self.0.0);
            }
        }
    }
    let _guard = GraphGuard(eng.lg_ptr);
    let mut app = app::App::new(eng.state, eng.lg_ptr, eng.sample_rate,
        eng.buses, eng.master_recorder, eng.keyboard_tx);
    let name = "factory:Synths/Digi Drift";
    let track = app.add_saved_instrument_track_sync(name).unwrap();
    let other_track = app.add_saved_instrument_track_sync(name).unwrap();
    let presets = sequencer::lisp_host::load_instrument_presets_shared(name).unwrap();
    assert!(presets.len() >= 2, "need two presets");
    let (group_id, _) = app.create_drum_rack_recorded(Some("Kit".to_string())).unwrap();
    let plain_note = sequencer::sequencer::DRUM_RACK_FIRST_PAD_NOTE;
    let variant_note = plain_note + 1;
    let other_plain_note = plain_note + 2;
    let other_variant_note = plain_note + 3;
    app.assign_rack_pad_track_recorded(group_id, plain_note, track).unwrap();
    app.assign_rack_pad_track_recorded(group_id, other_plain_note, other_track).unwrap();
    let variant_id = app.add_rack_pad_variant(group_id, track, variant_note).unwrap();
    app.add_rack_pad_variant(group_id, other_track, other_variant_note).unwrap();

    // Load preset 0 on the track (the plain pad), and put an old tweak + stale
    // param name on the variant pad.
    load_instrument_preset_into_track(&mut app, track, &presets[0].name).unwrap();
    app.set_rack_pad_variant_value(group_id, variant_note, "stale_old_param", Some(42.0)).unwrap();
    sequencer::app::edit::finish_active_gesture(&mut app);

    let plain_defaults = |app: &app::App| -> Vec<u32> {
        let slot = &app.state.pattern.instrument_slots[track];
        (0..app.graph.instrument_descriptors[track].params.len())
            .map(|idx| slot.defaults.get(idx).to_bits())
            .collect()
    };
    let variant_values = |app: &app::App| {
        let group = app.groups.iter().find(|g| g.id == group_id).unwrap();
        let rack = group.rack.as_ref().unwrap();
        rack.pads[rack.pad_index_for_note(variant_note).unwrap()].values.clone()
    };
    let plain_before = plain_defaults(&app);
    let variant_before = variant_values(&app);
    let undo_before = app.history.undo_len();

    // Plain pad and another member's variant pad are refused.
    assert!(load_instrument_preset_into_pad_variant(
        &mut app, track, group_id, plain_note, &presets[1].name
    ).is_err());
    assert!(load_instrument_preset_into_pad_variant(
        &mut app, track, group_id, other_variant_note, &presets[1].name
    ).is_err());

    // Loading preset 1 onto the variant pad locks all sound params in display
    // units, clears stale keys, leaves the plain pad untouched, and publishes
    // the exact stored values into the scheduler snapshot overlay.
    load_instrument_preset_into_pad_variant(
        &mut app, track, group_id, variant_note, &presets[1].name
    ).unwrap();
    assert_eq!(app.history.undo_len(), undo_before + 1);
    assert_eq!(plain_defaults(&app), plain_before, "plain pad patch stays untouched");
    let loaded_meta = app.state.pattern.track_sound_state.lock().unwrap()
        .get(track).and_then(|meta| meta.loaded_preset.clone());
    assert_eq!(loaded_meta.as_deref(), Some(presets[0].name.as_str()));

    let pad_vals = variant_values(&app);
    assert!(!pad_vals.contains_key("stale_old_param"), "stale keys are replaced");
    let desc = &app.graph.instrument_descriptors[track];
    let enabled_idx = desc.enabled_param_idx();
    if let Some(idx) = enabled_idx {
        assert!(!pad_vals.contains_key(&desc.params[idx].name), "device bypass stays track-owned");
    }
    let snapshot = app.state.latest_scheduler_snapshot();
    let overlay = snapshot.pad_variants.get(track, variant_id).expect("published variant overlay");
    for (idx, param) in desc.params.iter().enumerate() {
        if Some(idx) == enabled_idx {
            continue;
        }
        let expected_stored = param.clamp(
            presets[1].params.get(&param.name).copied().unwrap_or(param.default)
        );
        let expected_user = param.stored_to_user(expected_stored);
        assert_eq!(pad_vals.get(&param.name).copied(), Some(expected_user),
            "pad value for {}", param.name);
        if let Some(entry) = overlay.instrument.iter().find(|entry| entry.param_idx == idx) {
            assert!((entry.value - expected_stored).abs() < 1e-4,
                "snapshot overlay for {}: {} vs {}", param.name, entry.value, expected_stored);
        }
    }

    // Undo restores the exact prior variant values; redo restores the preset.
    assert!(matches!(sequencer::app::edit::undo(&mut app), sequencer::app::history::HistoryReplay::Applied(_)));
    assert_eq!(variant_values(&app), variant_before);
    assert!(matches!(sequencer::app::edit::redo(&mut app), sequencer::app::history::HistoryReplay::Applied(_)));
    assert_eq!(variant_values(&app), pad_vals);
}

#[test]
fn pad_variant_preset_preview_restores_tweaks_and_commits_as_one_undo_step() {
    let eng = engine::init_headless_engine(44_100, 2).unwrap();
    struct GraphGuard(sequencer::audiograph::LiveGraphPtr);
    impl Drop for GraphGuard {
        fn drop(&mut self) {
            unsafe {
                sequencer::audiograph::engine_stop_workers();
                sequencer::audiograph::destroy_live_graph(self.0.0);
            }
        }
    }
    let _guard = GraphGuard(eng.lg_ptr);
    let mut app = app::App::new(eng.state, eng.lg_ptr, eng.sample_rate,
        eng.buses, eng.master_recorder, eng.keyboard_tx);
    let name = "factory:Synths/Digi Drift";
    let track = app.add_saved_instrument_track_sync(name).unwrap();
    let presets = sequencer::lisp_host::load_instrument_presets_shared(name).unwrap();
    assert!(presets.len() >= 2, "need two presets to browse");
    let (group_id, _) = app.create_drum_rack_recorded(Some("Kit".to_string())).unwrap();
    let plain_note = sequencer::sequencer::DRUM_RACK_FIRST_PAD_NOTE;
    let variant_note = plain_note + 1;
    app.assign_rack_pad_track_recorded(group_id, plain_note, track).unwrap();
    app.add_rack_pad_variant(group_id, track, variant_note).unwrap();

    let first_param = app.graph.instrument_descriptors[track].params[0].name.clone();
    app.set_rack_pad_variant_value(group_id, variant_note, &first_param, Some(0.321)).unwrap();
    sequencer::app::edit::finish_active_gesture(&mut app);

    let variant_values = |app: &app::App| {
        let group = app.groups.iter().find(|g| g.id == group_id).unwrap();
        let rack = group.rack.as_ref().unwrap();
        rack.pads[rack.pad_index_for_note(variant_note).unwrap()].values.clone()
    };
    let before = variant_values(&app);
    let undo_before = app.history.undo_len();

    // Previewing presets writes to the pad without adding undo entries.
    sequencer::app::edit::begin_pad_variant_preset_preview(&mut app, track, group_id, variant_note).unwrap();
    for preset in presets.iter().take(2) {
        load_instrument_preset_into_pad_variant_as(
            &mut app, track, group_id, variant_note, &preset.name, false
        ).unwrap();
    }
    assert_ne!(variant_values(&app), before);
    assert_eq!(app.history.undo_len(), undo_before);

    // Abandoning restores the pre-preview tweaks.
    let (restored_track, restored) = sequencer::app::edit::end_preset_preview(&mut app).unwrap();
    restored.unwrap();
    assert_eq!(restored_track, track);
    assert_eq!(variant_values(&app), before);
    assert_eq!(app.history.undo_len(), undo_before);

    // Committing after previewing produces one undo step back to `before`.
    sequencer::app::edit::begin_pad_variant_preset_preview(&mut app, track, group_id, variant_note).unwrap();
    load_instrument_preset_into_pad_variant_as(
        &mut app, track, group_id, variant_note, &presets[0].name, false
    ).unwrap();
    load_instrument_preset_into_pad_variant_as(
        &mut app, track, group_id, variant_note, &presets[1].name, false
    ).unwrap();
    sequencer::app::edit::end_preset_preview(&mut app).unwrap().1.unwrap();
    load_instrument_preset_into_pad_variant(
        &mut app, track, group_id, variant_note, &presets[1].name
    ).unwrap();
    assert_eq!(app.history.undo_len(), undo_before + 1);
    assert!(matches!(sequencer::app::edit::undo(&mut app), sequencer::app::history::HistoryReplay::Applied(_)));
    assert_eq!(variant_values(&app), before);

    // Starting a plain-instrument preview ends a running pad-variant preview first.
    sequencer::app::edit::begin_pad_variant_preset_preview(&mut app, track, group_id, variant_note).unwrap();
    load_instrument_preset_into_pad_variant_as(
        &mut app, track, group_id, variant_note, &presets[1].name, false
    ).unwrap();
    assert_ne!(variant_values(&app), before);
    sequencer::app::edit::begin_preset_preview(&mut app, track, None).unwrap();
    assert_eq!(variant_values(&app), before, "previous pad-variant preview restored");
    sequencer::app::edit::end_preset_preview(&mut app).unwrap().1.unwrap();

    // Deleting the variant pad mid-preview drops the stale checkpoint safely.
    sequencer::app::edit::begin_pad_variant_preset_preview(&mut app, track, group_id, variant_note).unwrap();
    app.remove_rack_pad_variant(group_id, variant_note).unwrap();
    sequencer::app::edit::end_preset_preview(&mut app).unwrap().1.unwrap();
}
