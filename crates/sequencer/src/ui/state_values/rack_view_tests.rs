use super::*;
use sequencer::sequencer::{RackMacroCurve, RackMacroId, RackMacroMapping, RackMacroTarget};

fn show_track(editor: &mut Editor, app: &app::App, track: usize) {
    // The rack's devices and macros, as the host kinds push them.
    seed_app_panels(editor, app, track);
    editor.refresh_runtime_side_effects();
}

fn assert_view(editor: &mut Editor, slots: bool, macros: bool, device: bool) {
    editor.refresh_runtime_side_effects();
    let layout = editor.widget_layout().expect("rack layout");
    assert_finite_layout_tree(&layout);
    let rack = find_layout_node_by_debug_name(&layout, "rack-panel").unwrap();
    assert_finite_nonzero_rect(rack, "rack panel");
    for (name, visible) in [
        ("rack-chain-list", slots), ("rack-macro-bank", macros), ("sampler-panel", device),
    ] {
        let node = find_layout_node_by_debug_name(&layout, name);
        assert_eq!(node.is_some(), visible, "{name}");
        if let Some(node) = node {
            assert_finite_nonzero_rect(node, name);
        }
    }
    if macros {
        let bank = find_layout_node_by_debug_name(&layout, "rack-macro-bank").unwrap();
        assert_layout_inside(bank, rack, "macro bank");
        for index in 0..8 {
            let name = format!("rack-macro-knob-{index}");
            let knob = find_layout_node_by_debug_name(bank, &name).unwrap();
            assert_finite_nonzero_rect(knob, &name);
            assert_layout_inside(knob, bank, &name);
        }
    }
}

fn click_toggle(editor: &mut Editor, name: &str) {
    let layout = editor.widget_layout().unwrap();
    let toggle = find_layout_node_by_debug_name(&layout, name).unwrap();
    assert_finite_nonzero_rect(toggle, name);
    editor.runtime_mut().invoke(toggle.props["on-click"].clone(),
        vec![Value::Number(0.0), Value::Number(0.0), Value::Nil]).unwrap();
}

#[test]
fn rack_views_follow_stable_tracks_and_reset_on_project_replacement() {
    let (mut app, mut editor) = rack_slot_indicator_tests::rack_slot_indicator_editor();
    let first_id = app.track_registry.id_at(0).unwrap();
    app.track_registry.allocate().unwrap();
    app.tracks.push("Second rack".into());
    app.graph.track_instrument_types.push(sequencer::sequencer::InstrumentType::Rack);
    app.graph.instrument_descriptors.push(sequencer::effects::EffectDescriptor::empty_custom_slot());
    {
        let mut racks = app.state.pattern.rack_tracks.lock().unwrap();
        racks.resize(2, None);
        racks[1] = racks[0].clone();
    }
    show_track(&mut editor, &app, 0);
    assert_view(&mut editor, true, false, true);
    click_toggle(&mut editor, "rack-slot-list-view-toggle");
    click_toggle(&mut editor, "rack-chain-view-toggle");
    click_toggle(&mut editor, "rack-macro-view-toggle");
    assert_view(&mut editor, false, true, false);

    show_track(&mut editor, &app, 1);
    assert_view(&mut editor, true, false, true);
    click_toggle(&mut editor, "rack-macro-view-toggle");
    assert_view(&mut editor, true, true, true);
    show_track(&mut editor, &app, 0);
    assert_view(&mut editor, false, true, false);

    // Identical rack payloads let us isolate identity from dense index/name.
    app.track_registry.move_to(first_id, 1).unwrap();
    show_track(&mut editor, &app, 1);
    assert_view(&mut editor, false, true, false);
    show_track(&mut editor, &app, 0);
    assert_view(&mut editor, true, true, true);

    sync_project_replacement(editor.runtime_mut(), &app.state);
    editor.runtime_mut().run_reactive_cycle();
    assert_view(&mut editor, true, false, true);
    show_track(&mut editor, &app, 1);
    assert_view(&mut editor, true, false, true);
}

#[test]
fn loaded_rack_view_requires_a_name_and_mapping_on_the_same_macro() {
    let (app, mut editor) = rack_slot_indicator_tests::rack_slot_indicator_editor();
    for (name, mapped, macros_only) in [
        ("Cutoff", false, false), ("", true, false), (" \t\n", true, false),
        ("Cutoff", true, true), ("Cutoff", false, false),
    ] {
        {
            let mut racks = app.state.pattern.rack_tracks.lock().unwrap();
            let rack = racks[0].as_mut().unwrap();
            rack.macros[0].name = name.into();
            rack.macros[0].mappings = if mapped { vec![RackMacroMapping {
                target: RackMacroTarget::SlotParam { slot: 0, param: "gain".into() },
                range_min: 0.0, range_max: 1.0, curve: RackMacroCurve::Linear,
            }] } else { vec![] };
        }
        crate::host_commands::initialize_loaded_rack_view(&app, &mut editor, 0);
        show_track(&mut editor, &app, 0);
        assert_view(&mut editor, !macros_only, macros_only, !macros_only);
    }
}

#[test]
fn rack_preset_and_sound_loads_initialize_only_the_loaded_tracks_view() {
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
    let sample = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../content/impulses/lexicon-300-rich-plate.wav");
    let track = app.graph_controller().add_track(&sample).unwrap();
    app.graph_controller().group_track_to_instrument_rack(track).unwrap();
    app.map_rack_macro(track, RackMacroId::from_index(0).unwrap(), RackMacroMapping {
        target: RackMacroTarget::SlotParam { slot: 0, param: "gain".into() },
        range_min: 0.0, range_max: 1.0, curve: RackMacroCurve::Linear,
    }).unwrap();
    let name = format!("rack-view-regression-{}", std::process::id());
    struct PresetGuard(PathBuf);
    impl Drop for PresetGuard {
        fn drop(&mut self) { let _ = std::fs::remove_file(&self.0); }
    }
    let preset_path = app.save_rack_preset(track, &name, false).unwrap();
    let _preset = PresetGuard(preset_path.clone());
    let (_, mut editor) = rack_slot_indicator_tests::rack_slot_indicator_editor();
    show_track(&mut editor, &app, track);
    assert_view(&mut editor, true, false, true);

    app.load_rack_preset_onto_track(track, &name).unwrap();
    crate::host_commands::initialize_loaded_rack_view(&app, &mut editor, track);
    show_track(&mut editor, &app, track);
    assert_view(&mut editor, false, true, false);
    click_toggle(&mut editor, "rack-slot-list-view-toggle");

    // Sounds and rack presets share the container format, but enter through
    // separate application paths. Loading onto an unselected track must not
    // change the visible track's settings.
    let second = app.add_track_from_sound(&preset_path).unwrap();
    crate::host_commands::initialize_loaded_rack_view(&app, &mut editor, second);
    assert_view(&mut editor, true, true, false);
    show_track(&mut editor, &app, second);
    assert_view(&mut editor, false, true, false);
    click_toggle(&mut editor, "rack-chain-view-toggle");
    app.load_sound_onto_track(second, &preset_path).unwrap();
    crate::host_commands::initialize_loaded_rack_view(&app, &mut editor, second);
    show_track(&mut editor, &app, second);
    assert_view(&mut editor, false, true, false);
    show_track(&mut editor, &app, track);
    assert_view(&mut editor, true, true, false);
}

#[test]
fn rack_sequencer_strip_renders_to_left_of_rack_with_params_and_routes() {
    use sequencer::lisp_host::parse_manifest;
    use sequencer::sequencer::SequencerSlotSnapshot;

    let (app, mut editor) = rack_slot_indicator_tests::rack_slot_indicator_editor();
    show_track(&mut editor, &app, 0);

    // Initially no sequencers and seq tab closed -> empty card absent.
    let initial = editor.widget_layout().expect("initial layout");
    assert_finite_layout_tree(&initial);
    assert!(find_layout_node_by_debug_name(&initial, "sequencer-device-empty-card").is_none());
    assert!(find_layout_node_by_debug_name(&initial, "sequencer-devices-strip").is_none());

    // Clicking the Rack rail's Seq tab reveals the empty add/drop card flush left of rack-panel.
    click_toggle(&mut editor, "rack-seq-view-toggle");
    editor.refresh_runtime_side_effects();
    let empty_layout = editor.widget_layout().expect("empty seq layout");
    assert_finite_layout_tree(&empty_layout);
    let empty_card = find_layout_node_by_debug_name(&empty_layout, "sequencer-device-empty-card")
        .expect("empty sequencer card");
    let create_btn = find_layout_node_by_debug_name(empty_card, "sequencer-empty-create-button")
        .expect("create sequencer button");
    let rack = find_layout_node_by_debug_name(&empty_layout, "rack-panel").expect("rack panel");
    assert_finite_nonzero_rect(empty_card, "sequencer empty card");
    assert_finite_nonzero_rect(create_btn, "create sequencer button");
    assert_layout_inside(create_btn, empty_card, "create sequencer button");
    assert!(
        empty_card.rect.col + empty_card.rect.width <= rack.rect.col + 1.0,
        "empty sequencer card ({:?}) should sit to the left of rack-panel ({:?})",
        empty_card.rect,
        rack.rect
    );

    // Attach a SequencerSlotSnapshot parsed from a realistic @role manifest.
    let manifest_json = r#"{
      "version": 1,
      "processAbi": "dgen-host-abi-v1",
      "totalMemorySlots": 8,
      "nInputs": 4,
      "nOutputs": 4,
      "params": [
        {"name": "rate", "cellId": 0, "default": 8.0, "min": 0.25, "max": 64.0, "unit": "Hz"},
        {"name": "burst", "cellId": 1, "default": 4.0, "min": 1.0, "max": 16.0},
        {"name": "step_semi", "cellId": 2, "default": 0.0, "min": -12.0, "max": 12.0, "unit": "st"},
        {"name": "vel_decay", "cellId": 3, "default": 0.15, "min": 0.0, "max": 1.0}
      ],
      "modOutputs": [
        {"slot": 1, "outputChannel": 0, "name": "trig", "role": "trigger"},
        {"slot": 2, "outputChannel": 1, "name": "note", "role": "note"},
        {"slot": 3, "outputChannel": 2, "name": "vel", "role": "velocity"},
        {"slot": 4, "outputChannel": 3, "name": "env", "role": "mod"}
      ]
    }"#;
    let manifest = parse_manifest(manifest_json).expect("parse sequencer manifest");
    let desc = sequencer::lisp_host::instrument_descriptor_from_manifest(
        "Sequencers/Ratchet",
        &manifest,
    );
    let slot = SequencerSlotSnapshot::new_dgen("Sequencers/Ratchet".to_string(), &manifest, desc);
    {
        let mut seqs = app.state.pattern.sequencer_slots.lock().unwrap();
        if seqs.is_empty() {
            seqs.resize_with(1, Vec::new);
        }
        seqs[0].push(slot);
    }

    show_track(&mut editor, &app, 0);
    let populated = editor.widget_layout().expect("populated seq layout");
    assert_finite_layout_tree(&populated);
    let strip = find_layout_node_by_debug_name(&populated, "sequencer-devices-strip")
        .expect("sequencer strip");
    let card = find_layout_node_by_debug_name(&populated, "sequencer-device-card-0")
        .expect("sequencer card 0");
    let rack = find_layout_node_by_debug_name(&populated, "rack-panel").expect("rack panel");
    assert_finite_nonzero_rect(strip, "sequencer strip");
    assert_finite_nonzero_rect(card, "sequencer card 0");
    assert!(
        card.rect.col + card.rect.width <= rack.rect.col + 1.0,
        "sequencer card ({:?}) should sit to the left of rack-panel ({:?})",
        card.rect,
        rack.rect
    );
    let title = find_layout_node_by_debug_name(card, "sequencer-device-title-0")
        .expect("sequencer title label");
    assert_finite_nonzero_rect(title, "sequencer title label");
    assert_layout_inside(title, card, "sequencer title label");
    let settings_toggle = find_layout_node_by_debug_name(card, "sequencer-device-settings-toggle-0")
        .expect("settings toggle");
    assert_finite_nonzero_rect(settings_toggle, "settings toggle");
    assert_layout_inside(settings_toggle, card, "settings toggle");
    for idx in 0..4 {
        let name = format!("seq-param-knob-0-{idx}");
        let knob = find_layout_node_by_debug_name(card, &name).unwrap_or_else(|| panic!("missing {name}"));
        assert_finite_nonzero_rect(knob, &name);
        assert_layout_inside(knob, card, &name);
    }

    // Toggle Settings view -> Mode buttons + IO route target dropdowns render inside card.
    click_toggle(&mut editor, "sequencer-device-settings-toggle-0");
    editor.refresh_runtime_side_effects();
    let settings_layout = editor.widget_layout().expect("settings layout");
    assert_finite_layout_tree(&settings_layout);
    let card = find_layout_node_by_debug_name(&settings_layout, "sequencer-device-card-0")
        .expect("sequencer card 0 in settings view");
    let mode_bar = find_layout_node_by_debug_name(card, "sequencer-device-mode-0")
        .expect("mode bar inside settings");
    assert_finite_nonzero_rect(mode_bar, "mode bar");
    assert_layout_inside(mode_bar, card, "mode bar");
    for bar_name in ["sequencer-device-quantize-0", "sequencer-device-reset-0", "seq-routes-scroll-0"] {
        let node = find_layout_node_by_debug_name(card, bar_name)
            .unwrap_or_else(|| panic!("missing {bar_name} inside settings"));
        assert_finite_nonzero_rect(node, bar_name);
        assert_layout_inside(node, card, bar_name);
    }
    for mod_slot in 1..=4 {
        let name = format!("seq-route-target-0-{mod_slot}");
        let dropdown = find_layout_node_by_debug_name(card, &name)
            .unwrap_or_else(|| panic!("missing {name}"));
        assert_finite_nonzero_rect(dropdown, &name);
        if mod_slot <= 2 {
            assert_layout_inside(dropdown, card, &name);
        }
    }

    // Toggling the Rack rail's Seq button OFF actually hides the populated sequencer strip.
    click_toggle(&mut editor, "rack-seq-view-toggle");
    editor.refresh_runtime_side_effects();
    let hidden = editor.widget_layout().expect("hidden seq layout");
    assert_finite_layout_tree(&hidden);
    assert!(
        find_layout_node_by_debug_name(&hidden, "sequencer-devices-strip").is_none(),
        "rack-seq-view-toggle off must hide the populated sequencer strip"
    );
}
