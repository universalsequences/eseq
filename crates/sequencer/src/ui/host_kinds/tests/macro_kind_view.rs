//! The Macro kind (`content/packages/alez.macros`): a `def-kind` module owning
//! scene-scoped project macros (`Macro::owner_instance_id` + `Macro::scene_slot`)
//! with inline mapping, cross-track/popped-out device tile + bus FX mapping,
//! destination parameter locking, and undoable instance lifecycle.

use super::views::{distro, widget_keyed};
use super::*;
use crate::values::map_value;
use eseqlisp::vm::format_lisp_value;

fn macro_kind(h: &mut Harness) -> String {
    let choice = h.eval(
        "(first (filter (lambda (k) (and (= (get k :name) \"macros\") (get k :view?)))
                        (seq-package-kind-choices)))",
    );
    let Value::Map(fields) = &choice else {
        panic!(
            "New Tab does not list the macros kind: {}",
            format_lisp_value(&choice)
        );
    };
    assert_eq!(
        *fields["module"].borrow(),
        Value::String("alez.macros.kind".into())
    );
    let id = fields["kind"].borrow().clone();
    match id {
        Value::String(id) => id,
        other => panic!("kind id: {other:?}"),
    }
}

fn render(h: &mut Harness) {
    h.drain();
    h.sync();
    h.show_all();
}

fn layout_of(h: &mut Harness, buffer: &str) -> Arc<eseqlisp::layout::LayoutNode> {
    h.eval(&format!(
        "(set-layout (list :buf \"{buffer}\" :hide-status true))"
    ));
    h.editor.set_layout_viewport(120, 40);
    let id = h
        .editor
        .buffers
        .iter()
        .find(|item| item.name == buffer)
        .unwrap_or_else(|| panic!("missing buffer {buffer}"))
        .id;
    h.editor.set_active_buffer(id);
    render(h);
    // The first render after a view change can put the browser back in the
    // tile; this helper wants the named buffer alone.
    if h.editor.active_buffer().name != buffer {
        h.editor.set_active_buffer(id);
    }
    h.editor.widget_layout().expect("layout")
}

fn create_macro_instance(h: &mut Harness, kind: &str, number: usize) -> (u64, String) {
    let before = crate::host_commands::instances::instance_ids(&h.app);
    h.command(
        "instance-create",
        map_value([("kind", Value::String(kind.to_string()))]),
    );
    let created = crate::host_commands::instances::instance_ids(&h.app);
    let id = *created.difference(&before).next().expect("a macro instance");
    // Drain :on-create macro-ensure commands and render twice so kinds sync.
    render(h);
    render(h);
    (
        id,
        sequencer::lisp_host::instance_view_buffer_name("macros", &format!("macros {number}")),
    )
}

#[test]
fn macro_kind_creates_four_scene_scoped_macros_and_adds_or_deletes_slots() {
    let mut h = distro();
    let kind = macro_kind(&mut h);
    assert_eq!(kind, "alez/macros:macros");
    h.eval("(import alez.macros.kind)");
    let (inst_id, buffer) = create_macro_instance(&mut h, &kind, 1);

    // :on-create seeded 4 owned, scene-slot-backed macros.
    let owned: Vec<_> = h
        .app
        .macro_engine
        .macros()
        .iter()
        .filter(|m| m.owner_instance_id == Some(inst_id))
        .cloned()
        .collect();
    assert_eq!(
        owned.len(),
        4,
        "inst_kind={:?}, schema_pkg={:?}, schema_mod={:?}, all_macros={:?}",
        h.editor.runtime().instance_kind(inst_id),
        h.editor
            .runtime()
            .instance_kind_schema("alez/macro:macro")
            .map(|s| s.on_create.is_some()),
        h.editor
            .runtime()
            .instance_kind_schema("alez.macros.kind:macro")
            .map(|s| s.on_create.is_some()),
        h.app.macro_engine.macros()
    );
    for (i, m) in owned.iter().enumerate() {
        assert_eq!(m.name, format!("Macro {}", i + 1));
        assert_eq!(
            m.scene_slot.as_deref(),
            Some(format!("%instance/{inst_id}/m-{}", i + 1)).as_deref()
        );
    }

    // Verify finite, nonzero layout rects for the rendered knob cards and controls.
    let (tree, _) = h.buffer_tree(&buffer);
    assert!(widget_keyed(&tree, &format!("macro-mod-card-{}", owned[0].id)).is_some());
    let layout = layout_of(&mut h, &buffer);
    for m in &owned {
        let card = find_debug(&layout, &format!("macro-module-card-{}", m.id))
            .unwrap_or_else(|| panic!("missing card for macro {}", m.id));
        assert_laid_out(card, "macro card");
        let knob = find_debug(&layout, &format!("macro-module-knob-{}", m.id))
            .expect("knob inside card");
        assert_laid_out(knob, "macro knob");
        let map_btn = find_debug(&layout, &format!("macro-module-map-{}", m.id))
            .expect("map button inside card");
        assert_laid_out(map_btn, "macro map button");
    }

    // Add a 5th macro slot via the module helper.
    h.eval(&format!(
        "(alez.macros.kind/macro-add-slot! (instance-ref {inst_id}))"
    ));
    render(&mut h);
    let owned_after_add: Vec<_> = h
        .app
        .macro_engine
        .macros()
        .iter()
        .filter(|m| m.owner_instance_id == Some(inst_id))
        .cloned()
        .collect();
    assert_eq!(owned_after_add.len(), 5);
    assert_eq!(owned_after_add[4].name, "Macro 5");
    assert_eq!(
        owned_after_add[4].scene_slot.as_deref(),
        Some(format!("%instance/{inst_id}/m-5")).as_deref()
    );

    // Delete that 5th slot cleanly.
    let fifth_mid = owned_after_add[4].id;
    h.eval(&format!(
        "(alez.macros.kind/macro-delete-slot! (instance-ref {inst_id}) (eseq.macros/macro-by-id {fifth_mid}))"
    ));
    render(&mut h);
    let owned_after_del: Vec<_> = h
        .app
        .macro_engine
        .macros()
        .iter()
        .filter(|m| m.owner_instance_id == Some(inst_id))
        .collect();
    assert_eq!(owned_after_del.len(), 4);
}

#[test]
fn macro_module_values_recall_per_scene_and_sync_from_defscene_document_writes() {
    let mut h = distro();
    let slot0 = h.add_effect(0, "Filter");
    let slot1 = h.add_effect(1, "Filter");
    let kind = macro_kind(&mut h);
    h.eval("(import alez.macros.kind)");
    let (inst_id, _buffer) = create_macro_instance(&mut h, &kind, 1);

    let mid = h
        .app
        .macro_engine
        .macros()
        .iter()
        .find(|m| m.owner_instance_id == Some(inst_id))
        .expect("macro 1")
        .id;

    // Map Macro 1 across two tracks' Filter cutoff params.
    for (track, slot) in [(0, slot0), (1, slot1)] {
        app::apply_command(
            &mut h.app,
            app::AppCommand::MacroMapParam {
                id: mid,
                scope: sequencer::macro_engine::ParamScope::Track(track),
                target: sequencer::process::ParamTarget::EffectParam {
                    slot,
                    effect: "Filter".to_string(),
                    param: "cutoff".to_string(),
                    param_id: None,
                },
            },
        );
    }

    // Scene 0: set Macro 1 to 0.25.
    let cutoff_idx = h.app.graph.effect_descriptors[0][slot0]
        .params
        .iter()
        .position(|p| p.has_tag_or_name("cutoff"))
        .expect("Filter cutoff param index");
    h.app.set_macro_value(mid, 0.25);
    let scene0_cutoff0 = h
        .app
        .effective_slot_param_value(0, slot0, cutoff_idx)
        .expect("track 0 cutoff");
    let scene0_cutoff1 = h
        .app
        .effective_slot_param_value(1, slot1, cutoff_idx)
        .expect("track 1 cutoff");
    assert!((h.app.macro_engine.macro_definition(mid).unwrap().value - 0.25).abs() < 1e-5);
    assert!((scene0_cutoff0 - scene0_cutoff1).abs() < 1e-4);

    // Clone Scene 0 into Scene 1 -> inherits Scene 0's 0.25, then diverges cleanly!
    h.command("clone-pattern", Value::Nil);
    assert_eq!(h.app.state.current_scene_index(), 1);
    assert!(
        (h.app.macro_engine.macro_definition(mid).unwrap().value - 0.25).abs() < 1e-5,
        "cloned scene must inherit scene 0's macro value"
    );

    // Scene 1: set Macro 1 to 0.85.
    h.app.set_macro_value(mid, 0.85);
    let scene1_cutoff0 = h
        .app
        .effective_slot_param_value(0, slot0, cutoff_idx)
        .expect("scene 1 track 0 cutoff");
    let scene1_cutoff1 = h
        .app
        .effective_slot_param_value(1, slot1, cutoff_idx)
        .expect("scene 1 track 1 cutoff");
    assert!((scene1_cutoff0 - scene1_cutoff1).abs() < 1e-4);
    assert!(
        (scene1_cutoff0 - scene0_cutoff0).abs() > 0.1,
        "scene 1 cutoff ({scene1_cutoff0}) should differ from scene 0 ({scene0_cutoff0})"
    );

    // Switch back to Scene 0 WITHOUT touching UI -> host immediately recalls 0.25 + DSP!
    h.app
        .apply_manual_pattern_launch(&sequencer::quantized_launch::PatternLaunchTarget::Scene { scene: 0 })
        .expect("launch scene 0");
    assert!(
        (h.app.macro_engine.macro_definition(mid).unwrap().value - 0.25).abs() < 1e-5,
        "switching back to scene 0 must recall 0.25 on the host"
    );
    assert!(
        (h.app.effective_slot_param_value(0, slot0, cutoff_idx).unwrap() - scene0_cutoff0).abs() < 1e-3
    );
    assert!(
        (h.app.effective_slot_param_value(1, slot1, cutoff_idx).unwrap() - scene0_cutoff1).abs() < 1e-3
    );

    // Direct :document / defscene write from Lisp (the custom shader controller path!)
    // immediately updates MacroEngine and DSP targets.
    h.eval(&format!("(__instance-doc-write {inst_id} \"m-1\" 0.6)"));
    h.drain();
    assert!(
        (h.app.macro_engine.macro_definition(mid).unwrap().value - 0.6).abs() < 1e-5,
        "writing the bound :document slot must sync MacroEngine immediately"
    );
    let doc_cutoff = h.app.effective_slot_param_value(0, slot0, cutoff_idx).unwrap();
    assert!(doc_cutoff > scene0_cutoff0 && doc_cutoff < scene1_cutoff0);

    // Undo reverts the scene-slot write AND restores MacroEngine + DSP.
    h.undo();
    assert!(
        (h.app.macro_engine.macro_definition(mid).unwrap().value - 0.25).abs() < 1e-5,
        "undoing scene slot write must restore macro value"
    );
}

#[test]
fn macro_module_inline_arm_maps_other_track_device_and_locks_destination() {
    let mut h = distro();
    let _slot0 = h.add_effect(0, "Filter");
    let _slot1 = h.add_effect(1, "Filter");
    let kind = macro_kind(&mut h);
    h.eval("(import alez.macros.kind)");
    let (inst_id, buffer) = create_macro_instance(&mut h, &kind, 1);

    let mid = h
        .app
        .macro_engine
        .macros()
        .iter()
        .find(|m| m.owner_instance_id == Some(inst_id))
        .expect("macro 1")
        .id;

    // Keep track 0 selected while arming Macro 1 inline (sidebar must NOT be opened).
    h.eval("(set! selection.track (track 0))");
    h.eval(&format!(
        "(eseq.macros/macro-toggle-inline-arm (eseq.macros/macro-by-id {mid}))"
    ));
    render(&mut h);
    assert_eq!(
        h.eval("(import eseq.macro-state :refer (macro-arm)) macro-arm.open"),
        Value::Bool(true)
    );
    assert_eq!(
        h.eval("(import eseq.macro-state :refer (macro-arm)) macro-arm.sidebar"),
        Value::Bool(false),
        "inline arm must not hijack the global sidebar"
    );
    // Inline mapping drawer is open inside the macro module buffer.
    let layout = layout_of(&mut h, &buffer);
    let drawer = find_debug(&layout, "macro-module-mapping-drawer")
        .expect("inline mapping drawer opens when armed");
    assert_laid_out(drawer, "inline mapping drawer");

    // Click cutoff on Track 1's Filter (simulating a popped-out device tile)
    // while Track 0 is still selected -> must map Track 1, NOT Track 0!
    h.eval(
        "(let ((t1 (track 1)))
           (let ((d (first (filter (lambda (x) (= x.role \"effect\")) t1.devices))))
             (let ((fx (eseq.effects.panel-data/fx-panel-of d)))
               (let ((cutoff (first (filter (lambda (p) (= (get p :name) \"cutoff\")) (get fx :params)))))
                 (eseq.effects.param-controls/param-macro-map fx cutoff)))))",
    );
    render(&mut h);

    let mappings = &h.app.macro_engine.macro_definition(mid).unwrap().mappings;
    assert_eq!(mappings.len(), 1);
    assert_eq!(
        mappings[0].scope,
        sequencer::macro_engine::ParamScope::Track(1),
        "popped-out device tile click must map its own track, not selection.track"
    );

    // Disarm -> Track 1's Filter cutoff is now macro-owned (locked & visualized).
    h.eval("(eseq.macro-state/clear-mapping-arm)");
    render(&mut h);
    let owned_flag = h.eval(
        "(let ((t1 (track 1)))
           (let ((d (first (filter (lambda (x) (= x.role \"effect\")) t1.devices))))
             (let ((fx (eseq.effects.panel-data/fx-panel-of d)))
               (let ((cutoff (first (filter (lambda (p) (= (get p :name) \"cutoff\")) (get fx :params)))))
                 (eseq.effects.param-controls/param-macro-owned? fx cutoff)))))",
    );
    assert_eq!(owned_flag, Value::Bool(true));

    // Verify rendered wrapper on Track 1's Filter locks pointer input with :macro-owned 1.
    h.eval("(set! selection.track (track 1))");
    render(&mut h);
    let fx_layout = layout_of(&mut h, "*fx*");
    let owned_wrapper = find_debug(&fx_layout, "macro-param-owned-wrapper")
        .expect("mapped destination param must render inside macro-param-owned-wrapper");
    assert_laid_out(owned_wrapper, "macro-param-owned-wrapper");
    assert_eq!(
        owned_wrapper.props.get("macro-owned"),
        Some(&Value::Number(1.0))
    );
    assert_eq!(
        owned_wrapper.props.get("capture-pointer"),
        Some(&Value::Bool(true))
    );

    // Re-arm and click the same param again -> toggle-unmaps it cleanly.
    h.eval(&format!(
        "(eseq.macros/macro-toggle-inline-arm (eseq.macros/macro-by-id {mid}))"
    ));
    h.eval(
        "(let ((t1 (track 1)))
           (let ((d (first (filter (lambda (x) (= x.role \"effect\")) t1.devices))))
             (let ((fx (eseq.effects.panel-data/fx-panel-of d)))
               (let ((cutoff (first (filter (lambda (p) (= (get p :name) \"cutoff\")) (get fx :params)))))
                 (eseq.effects.param-controls/param-macro-map fx cutoff)))))",
    );
    render(&mut h);
    assert!(
        h.app
            .macro_engine
            .macro_definition(mid)
            .unwrap()
            .mappings
            .is_empty(),
        "second click on a mapped param while armed must unmap it"
    );
}

#[test]
fn deleting_macro_module_instance_removes_owned_macros_and_unlocks_params_with_undo() {
    let mut h = distro();
    let slot0 = h.add_effect(0, "Filter");
    let kind = macro_kind(&mut h);
    h.eval("(import alez.macros.kind)");
    let (inst_id, _buffer) = create_macro_instance(&mut h, &kind, 1);

    let mid = h
        .app
        .macro_engine
        .macros()
        .iter()
        .find(|m| m.owner_instance_id == Some(inst_id))
        .expect("macro 1")
        .id;

    let cutoff_idx = h.app.graph.effect_descriptors[0][slot0]
        .params
        .iter()
        .position(|p| p.has_tag_or_name("cutoff"))
        .expect("Filter cutoff param index");
    let base_cutoff = h.app.state.pattern.effect_chains[0][slot0]
        .defaults
        .get(cutoff_idx);
    app::apply_command(
        &mut h.app,
        app::AppCommand::MacroMapParam {
            id: mid,
            scope: sequencer::macro_engine::ParamScope::Track(0),
            target: sequencer::process::ParamTarget::EffectParam {
                slot: slot0,
                effect: "Filter".to_string(),
                param: "cutoff".to_string(),
                param_id: None,
            },
        },
    );
    h.app.set_macro_value(mid, 0.1);
    let driven_cutoff = h
        .app
        .effective_slot_param_value(0, slot0, cutoff_idx)
        .unwrap();
    assert!(
        (driven_cutoff - base_cutoff).abs() > 0.05,
        "macro at 0.1 ({driven_cutoff}) should differ from base ({base_cutoff})"
    );

    // Delete the Macro module instance -> owned macros removed & param unlocked back to base.
    h.app
        .delete_instance_recorded(inst_id)
        .expect("delete macro instance");
    assert!(h
        .app
        .macro_engine
        .macros()
        .iter()
        .all(|m| m.owner_instance_id != Some(inst_id)));
    assert!(
        (h.app.effective_slot_param_value(0, slot0, cutoff_idx).unwrap() - base_cutoff).abs()
            < 1e-3,
        "deleting macro module must release mapped param back to base"
    );

    // Undo restores the instance, its macros, mappings, and per-scene value.
    h.undo();
    let restored = h
        .app
        .macro_engine
        .macros()
        .iter()
        .find(|m| m.id == mid)
        .expect("macro restored on undo");
    assert_eq!(restored.owner_instance_id, Some(inst_id));
    assert!((restored.value - 0.1).abs() < 1e-5);
    assert!(
        (h.app.effective_slot_param_value(0, slot0, cutoff_idx).unwrap() - driven_cutoff).abs()
            < 1e-3
    );
}
