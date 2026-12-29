//! Discovery, instantiation, `:on-create`, and layout geometry tests for the
//! four parallel parameter-lock sequencer kinds:
//! - `alez/neural:cascade` (graph-mode cascading p-lock network)
//! - `alez/phasor:phasor`  (coupled-phase interference p-locker)
//! - `alez/cells:cells`    (1D excitable cellular ribbon)
//! - `alez/wake:wake`      (reactive echo/shadow p-locker)

use super::views::distro;
use super::*;
use crate::values::map_value;
use eseqlisp::vm::format_lisp_value;

fn require_kind_choice(h: &mut Harness, name: &str, expected_module: &str, expected_kind: &str) {
    let choice = h.eval(&format!(
        "(first (filter (lambda (k) (and (= (get k :name) \"{name}\") (get k :view?)))
                        (seq-package-kind-choices)))"
    ));
    let Value::Map(fields) = &choice else {
        panic!(
            "Package kind choices do not list {name}: {}",
            format_lisp_value(&choice)
        );
    };
    assert_eq!(
        *fields["module"].borrow(),
        Value::String(expected_module.into())
    );
    assert_eq!(
        *fields["kind"].borrow(),
        Value::String(expected_kind.into())
    );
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
    h.editor.set_layout_viewport(160, 48);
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

fn create_instance(h: &mut Harness, kind: &str, name: &str) -> (u64, String) {
    let before = crate::host_commands::instances::instance_ids(&h.app);
    h.command(
        "instance-create",
        map_value([("kind", Value::String(kind.to_string()))]),
    );
    let created = crate::host_commands::instances::instance_ids(&h.app);
    let id = *created
        .difference(&before)
        .next()
        .unwrap_or_else(|| panic!("expected new instance of {kind}"));
    render(h);
    render(h);
    (
        id,
        sequencer::lisp_host::instance_view_buffer_name(name, &format!("{name} 1")),
    )
}

#[test]
fn cascade_phasor_cells_and_wake_discover_instantiate_and_lay_out_cleanly() {
    let mut h = distro();

    // Verify all four kinds appear in the factory package catalog.
    require_kind_choice(&mut h, "cascade", "alez.neural.cascade", "alez/neural:cascade");
    require_kind_choice(&mut h, "phasor", "alez.phasor.kind", "alez/phasor:phasor");
    require_kind_choice(&mut h, "cells", "alez.cells.kind", "alez/cells:cells");
    require_kind_choice(&mut h, "wake", "alez.wake.kind", "alez/wake:wake");

    // Verify track-param-targets returns real host parameters for track 0.
    let targets = h.eval("(track-param-targets 0)");
    assert!(
        !items(&targets).is_empty(),
        "track-param-targets must expose lockable parameters on track 0"
    );

    // Add a Filter on Track 0 and select Track 0 so *fx* renders real instrument + FX knobs.
    let _slot0 = h.add_effect(0, "Filter");
    h.eval("(set! selection.track (track 0))");
    render(&mut h);

    // 1. Cascade (graph-mode `:sequencer` + `:document` + multi-target plock-map flow)
    h.eval("(import alez.neural.cascade)");
    let (csc_id, csc_buf) = create_instance(&mut h, "alez/neural:cascade", "cascade");
    let csc_layout = layout_of(&mut h, &csc_buf);
    assert_laid_out(
        find_debug(&csc_layout, "cascade-panel").expect("cascade-panel"),
        "cascade-panel",
    );
    assert_laid_out(
        find_debug(&csc_layout, "cascade-weight-matrix").expect("cascade-weight-matrix"),
        "cascade-weight-matrix",
    );
    assert_laid_out(
        find_debug(&csc_layout, "csc-map-0").expect("csc-map-0"),
        "csc-map-0",
    );
    let lock_readout =
        find_debug(&csc_layout, "csc-lock-values-0").expect("csc-lock-values-0");
    assert_eq!(lock_readout.widget_type, "number-list");
    assert_laid_out(lock_readout, "csc-lock-values-0");
    assert_laid_out(
        find_debug(&csc_layout, "cascade-mapping-drawer").expect("cascade-mapping-drawer"),
        "cascade-mapping-drawer",
    );

    // Live effective parameter-lock values: activating playback with a snapshot
    // containing active lock values on node 0 updates ONLY node 0's readout
    // subtree (0 full-buffer reruns, 1 subtree rerun) and populates the chips.
    let csc_gid = match h.eval(&format!(
        "(let ((g (eseq.kinds/graph-of (instance-ref {csc_id})))) g.gid)"
    )) {
        Value::Number(n) => n as u64,
        other => panic!("expected graph gid, got {}", format_lisp_value(&other)),
    };
    let mut node_lock_values = vec![Vec::new(); 8];
    node_lock_values[0] = vec![
        sequencer::graph::GraphActiveLockValue {
            value: 2.45,
            level: 0.9,
            start_sample: 500,
            end_sample: 2_000,
        },
        sequencer::graph::GraphActiveLockValue {
            value: 4280.0,
            level: 0.7,
            start_sample: 500,
            end_sample: 2_000,
        },
    ];
    h.shared.state.set_graph_visualizations(vec![
        sequencer::graph::GraphVisualizationSnapshot {
            id: csc_gid,
            name: "cascade".to_string(),
            active: true,
            num_nodes: 8,
            node_lock_values,
            ..Default::default()
        },
    ]);
    h.shared.state.set_audio_rendered_sample(1_000);
    render(&mut h);
    let before_play = h.rt().ui_work_counters();
    h.set_playing(true);
    render(&mut h);
    let after_play = h.rt().ui_work_counters();
    assert_eq!(
        after_play.full_buffer_reruns - before_play.full_buffer_reruns,
        0,
        "live lock-values update must not re-run the full cascade buffer"
    );
    assert_eq!(
        after_play.subtree_reruns - before_play.subtree_reruns,
        1,
        "only node 0's lock-values readout subtree should re-run"
    );
    let csc_live_layout = h.editor.widget_layout().expect("live cascade layout");
    let live_readout =
        find_debug(&csc_live_layout, "csc-lock-values-0").expect("live csc-lock-values-0");
    assert_eq!(
        live_readout.props.get("count"),
        Some(&Value::Number(2.0)),
        "node 0 readout should expose both active lock values"
    );
    // Advancing past the hold window clears the readout, again re-running only
    // node 0's readout subtree.
    let before_end = h.rt().ui_work_counters();
    h.shared.state.set_audio_rendered_sample(2_500);
    render(&mut h);
    let after_end = h.rt().ui_work_counters();
    assert_eq!(
        after_end.full_buffer_reruns - before_end.full_buffer_reruns,
        0,
        "lock-values expiry must not re-run the full cascade buffer"
    );
    assert_eq!(
        after_end.subtree_reruns - before_end.subtree_reruns,
        1,
        "only node 0's lock-values readout subtree should re-run on expiry"
    );
    let csc_expired_layout = h.editor.widget_layout().expect("expired cascade layout");
    let expired_readout =
        find_debug(&csc_expired_layout, "csc-lock-values-0").expect("expired csc-lock-values-0");
    assert_eq!(
        expired_readout.props.get("count"),
        Some(&Value::Number(0.0)),
        "expired hold window must clear active lock values"
    );
    h.set_playing(false);
    render(&mut h);

    // Arm non-owning p-lock map mode for node 0, verify *fx* highlights params
    // in teal, click Filter's real cutoff param via plock-map-target-spec,
    // verify the drawer lists both targets, then disarm and verify knobs are
    // NOT frozen/macro-owned.
    h.eval(&format!(
        "(alez.neural.cascade/csc-toggle-arm! (instance-ref {csc_id}) 0)"
    ));
    let fx_armed = layout_of(&mut h, "*fx*");
    assert!(
        find_debug(&fx_armed, "fx-plock-map-active-root").is_some(),
        "expected *fx* to enter plock-map root while cascade node 0 is armed"
    );
    assert!(
        find_debug(&fx_armed, "plock-param-map-wrapper").is_some()
            || find_debug(&fx_armed, "plock-param-mapped-wrapper").is_some(),
        "expected bindable controls in *fx* to wrap in plock-param-map-wrapper while armed"
    );
    h.eval(
        "(let ((t0 (track 0)))
           (let ((d (first (filter (lambda (x) (= x.role \"effect\")) t0.devices))))
             (let ((fx (eseq.effects.panel-data/fx-panel-of d)))
               (let ((res (first (filter (lambda (p) (= (get p :name) \"resonance\")) (get fx :params)))))
                 (eseq.effects.param-controls/plock-map-toggle!
                   (eseq.effects.param-controls/plock-map-target-spec fx res))))))",
    );
    let csc_mapped = layout_of(&mut h, &csc_buf);
    assert_laid_out(
        find_debug(&csc_mapped, "csc-mapping-row-0-1").expect("second mapped target row"),
        "csc-mapping-row-0-1",
    );
    let colored_readout =
        find_debug(&csc_mapped, "csc-lock-values-0").expect("colored csc-lock-values-0");
    let chip_colors = items(
        colored_readout
            .props
            .get("chip-colors")
            .expect("chip-colors prop on csc-lock-values-0"),
    );
    assert_eq!(chip_colors.len(), 2, "two mapped targets should provide two chip colors");
    assert_ne!(chip_colors[0], chip_colors[1], "distinct mapped params should have distinct colors");
    h.eval("(eseq.effects.param-controls/plock-map-clear!)");
    let fx_disarmed = layout_of(&mut h, "*fx*");
    assert!(
        find_debug(&fx_disarmed, "fx-plock-map-active-root").is_none(),
        "disarming plock-map must exit map mode in *fx*"
    );
    assert!(
        find_debug(&fx_disarmed, "macro-param-owned-wrapper").is_none(),
        "p-lock mapped parameters must stay un-owned (never frozen like macros)"
    );

    // Live knob animation for parallel trigless lock holds: while playing inside
    // an active hold window, instrument and audio FX params reflect their locked
    // values (`param.value` + `param.locked == true`), revert when the hold
    // expires or playback stops, and stay out of the way when a step is manually
    // selected for step-p-lock editing.
    let res_idx = match h.eval(
        "(let ((t0 (track 0)))
           (let ((d (first (filter (lambda (x) (= x.role \"effect\")) t0.devices))))
             (let ((p (first (filter (lambda (p) (= p.name \"resonance\")) d.params))))
               p.index)))",
    ) {
        Value::Number(n) => n as usize,
        other => panic!("expected resonance param index, got {}", format_lisp_value(&other)),
    };
    let cutoff_idx = match h.eval(
        "(let ((t0 (track 0)))
           (let ((d (first (filter (lambda (x) (= x.role \"effect\")) t0.devices))))
             (let ((p (first (filter (lambda (p) (= p.name \"cutoff\")) d.params))))
               p.index)))",
    ) {
        Value::Number(n) => n as usize,
        other => panic!("expected cutoff param index, got {}", format_lisp_value(&other)),
    };
    let read_cutoff = |h: &mut Harness| {
        h.eval(
            "(let ((t0 (track 0)))
               (let ((d (first (filter (lambda (x) (= x.role \"effect\")) t0.devices))))
                 (let ((p (first (filter (lambda (p) (= p.name \"cutoff\")) d.params))))
                   (list p.value p.locked))))",
        )
    };
    let read_res = |h: &mut Harness| {
        h.eval(
            "(let ((d (first (filter (lambda (x) (= x.role \"effect\")) (let ((t0 (track 0))) t0.devices)))))
               (let ((p (first (filter (lambda (x) (= x.name \"resonance\")) d.params))))
                 (list p.value p.locked)))",
        )
    };
    let cutoff_base = read_cutoff(&mut h);
    let res_base = read_res(&mut h);
    h.shared.state.push_live_lock_holds(&[
        sequencer::sequencer::LiveLockEntry {
            owner_id: 99,
            target: sequencer::sequencer::LiveLockTarget::Effect {
                track: 0,
                slot: 0,
                param_idx: cutoff_idx,
            },
            value: 4_200.0,
            engage_sample: 1_000,
            release_sample: 3_000,
        },
        sequencer::sequencer::LiveLockEntry {
            owner_id: 99,
            target: sequencer::sequencer::LiveLockTarget::Effect {
                track: 0,
                slot: 0,
                param_idx: res_idx,
            },
            value: 0.85,
            engage_sample: 1_000,
            release_sample: 3_000,
        },
    ]);
    h.shared.state.set_audio_rendered_sample(2_000);
    // Stopped: base values stay untouched.
    render(&mut h);
    assert_eq!(read_cutoff(&mut h), cutoff_base, "stopped must not apply live lock holds");
    assert_eq!(read_res(&mut h), res_base, "stopped must not apply live FX lock holds");
    // Playing inside [1000, 3000): knobs jump to locked values and light up locked.
    h.set_playing(true);
    render(&mut h);
    let cutoff_live = items(&read_cutoff(&mut h));
    assert_eq!(cutoff_live[1], Value::Bool(true), "FX cutoff must show locked during hold");
    assert!(
        matches!(cutoff_live[0], Value::Number(v) if (v - 4_200.0).abs() < 1.0),
        "expected FX cutoff ~4200 during hold, got {:?}",
        cutoff_live[0]
    );
    let res_live = items(&read_res(&mut h));
    assert_eq!(res_live[1], Value::Bool(true), "FX resonance must show locked during hold");
    assert!(
        matches!(res_live[0], Value::Number(v) if (v - 0.85).abs() < 1e-3),
        "expected FX resonance ~0.85 during hold, got {:?}",
        res_live[0]
    );
    // Manually selecting a step on track 0 lets step editing take precedence.
    h.shared.selected_steps.lock().unwrap().insert(0);
    render(&mut h);
    assert_eq!(
        read_res(&mut h),
        res_base,
        "manual step selection must take precedence over live parallel lock holds"
    );
    h.shared.selected_steps.lock().unwrap().clear();
    // Advancing past release_sample restores base values and clears locked.
    h.shared.state.set_audio_rendered_sample(3_500);
    render(&mut h);
    assert_eq!(read_cutoff(&mut h), cutoff_base, "expired hold must restore cutoff base value");
    assert_eq!(read_res(&mut h), res_base, "expired hold must restore resonance base value");
    h.set_playing(false);
    h.shared.state.clear_live_lock_holds();
    render(&mut h);

    // 2. Phasor (coupled phase `:generator`)
    h.eval("(import alez.phasor.kind)");
    let (_ph_id, ph_buf) = create_instance(&mut h, "alez/phasor:phasor", "phasor");
    let ph_layout = layout_of(&mut h, &ph_buf);
    assert_laid_out(
        find_debug(&ph_layout, "phasor-panel").expect("phasor-panel"),
        "phasor-panel",
    );
    assert_laid_out(
        find_debug(&ph_layout, "phasor-coupling-matrix").expect("phasor-coupling-matrix"),
        "phasor-coupling-matrix",
    );
    assert_laid_out(
        find_debug(&ph_layout, "phasor-live-meter").expect("phasor-live-meter"),
        "phasor-live-meter",
    );

    // 3. Cells (1D excitable ribbon `:generator`)
    h.eval("(import alez.cells.kind)");
    let (_cl_id, cl_buf) = create_instance(&mut h, "alez/cells:cells", "cells");
    let cl_layout = layout_of(&mut h, &cl_buf);
    assert_laid_out(
        find_debug(&cl_layout, "cells-panel").expect("cells-panel"),
        "cells-panel",
    );
    assert_laid_out(
        find_debug(&cl_layout, "cells-excitable-ribbon").expect("cells-excitable-ribbon"),
        "cells-excitable-ribbon",
    );
    assert_laid_out(
        find_debug(&cl_layout, "cl-seed-0").expect("cl-seed-0"),
        "cl-seed-0",
    );

    // 4. Wake (reactive shadow `:generator`)
    h.eval("(import alez.wake.kind)");
    let (_wk_id, wk_buf) = create_instance(&mut h, "alez/wake:wake", "wake");
    let wk_layout = layout_of(&mut h, &wk_buf);
    assert_laid_out(
        find_debug(&wk_layout, "wake-panel").expect("wake-panel"),
        "wake-panel",
    );
    assert_laid_out(
        find_debug(&wk_layout, "wake-live-meter").expect("wake-live-meter"),
        "wake-live-meter",
    );
}

#[test]
fn command_palette_cascade_lays_out_on_first_frame_with_views_rail() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let mut h = distro();
    h.eval("(setopt eseq.seq-layout/views-rail true) (eseq.seq-layout/refresh-current-layout)");
    for _ in 0..3 {
        h.drain();
        h.tick();
        h.editor.update_tile_rects(200, 60);
        let _ = eseqlisp::ui::frame::build_tiled_render_frame_borderless(&mut h.editor, 200, 60);
    }
    h.editor.warm_palette_search();

    // Command palette -> "cascade" -> Enter (attaches package, creates instance, opens tab).
    h.editor.runtime_mut().eval_str("(command-palette)").unwrap();
    h.editor.refresh_runtime_side_effects();
    for ch in "cascade".chars() {
        h.editor.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    h.editor.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));

    // Exact event-loop sequence: drain host commands -> single reactive tick -> first frame.
    h.drain();
    h.tick();
    h.editor.update_tile_rects(200, 60);
    let rendered = eseqlisp::ui::frame::build_tiled_render_frame_borderless(&mut h.editor, 200, 60);

    let cascade_tile = rendered
        .tiles
        .iter()
        .find(|tile| tile.frame.buffer_name.contains("cascade"))
        .expect("cascade tab tile should be presented on the first frame");
    let layout = cascade_tile
        .frame
        .widget_layout
        .as_ref()
        .expect("cascade tile should have a widget layout");
    let panel = find_debug(layout, "cascade-panel").expect("cascade-panel");
    assert_laid_out(panel, "cascade-panel");
    assert!(
        panel.children.iter().all(|child| child.widget_type != "scroll"),
        "cascade-panel should rely on viewport scrolling rather than a redundant scroll wrapper"
    );
    assert_laid_out(
        find_debug(layout, "cascade-weight-matrix").expect("cascade-weight-matrix"),
        "cascade-weight-matrix",
    );
    assert_laid_out(
        find_debug(layout, "csc-map-0").expect("csc-map-0"),
        "csc-map-0",
    );
    assert_laid_out(
        find_debug(layout, "cascade-mapping-drawer").expect("cascade-mapping-drawer"),
        "cascade-mapping-drawer",
    );
}

fn keyed<'a>(
    layout: &'a eseqlisp::layout::LayoutNode,
    suffix: &str,
) -> Option<&'a eseqlisp::layout::LayoutNode> {
    if layout
        .stable_key
        .as_deref()
        .is_some_and(|key| key.ends_with(suffix))
    {
        return Some(layout);
    }
    layout
        .children
        .iter()
        .find_map(|child| keyed(child, suffix))
}

fn measured<'a>(
    layout: &'a eseqlisp::layout::LayoutNode,
    suffix: &str,
) -> &'a eseqlisp::layout::LayoutNode {
    let node = keyed(layout, suffix).unwrap_or_else(|| panic!("{suffix} shows"));
    assert_laid_out(node, suffix);
    node
}

#[test]
fn cascade_compact_toggle_shrinks_table_to_key_columns_beside_matrices() {
    use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

    let mut h = distro();
    h.eval("(import alez.neural.cascade)");
    let (_csc_id, csc_buf) = create_instance(&mut h, "alez/neural:cascade", "cascade");

    let click_key = |h: &mut Harness, key: &str| {
        let layout = layout_of(h, &csc_buf);
        let node = measured(&layout, key).clone();
        let (col, row) = (
            node.rect.col + node.rect.width * 0.5,
            node.rect.row + node.rect.height * 0.5,
        );
        for kind in [
            MouseEventKind::Down(MouseButton::Left),
            MouseEventKind::Up(MouseButton::Left),
        ] {
            h.editor.handle_mouse_precise(
                MouseEvent {
                    kind,
                    column: col.floor() as u16,
                    row: row.floor() as u16,
                    modifiers: KeyModifiers::NONE,
                },
                0,
                0,
                160,
                48,
                col,
                row,
            );
        }
        for _ in 0..2 {
            h.editor.runtime_mut().run_reactive_cycle();
            h.editor.refresh_runtime_side_effects();
            render(h);
        }
    };

    let full = layout_of(&mut h, &csc_buf);
    let full_table = measured(&full, "csc-table").rect;
    let full_weights = measured(&full, "csc-weights").rect;
    let full_dampening = measured(&full, "csc-dampening").rect;
    let full_row0 = measured(&full, "csc-row-0").rect;
    measured(&full, "csc-toggle-compact");

    click_key(&mut h, "csc-toggle-compact");
    let compact = layout_of(&mut h, &csc_buf);
    let compact_table = measured(&compact, "csc-table").rect;
    let compact_weights = measured(&compact, "csc-weights").rect;
    let compact_dampening = measured(&compact, "csc-dampening").rect;
    let compact_row0 = measured(&compact, "csc-row-0").rect;

    assert!(
        compact_table.width < full_table.width,
        "compact cascade table should shrink: compact={} full={}",
        compact_table.width,
        full_table.width
    );
    assert!(
        compact_weights.col < full_weights.col,
        "cascade weight matrix should shift left: compact={} full={}",
        compact_weights.col,
        full_weights.col
    );
    assert!(
        compact_dampening.col < full_dampening.col,
        "cascade dampening matrix should shift left: compact={} full={}",
        compact_dampening.col,
        full_dampening.col
    );
    assert!(
        (compact_row0.row - full_row0.row).abs() < 0.01,
        "compact cascade mode must keep row alignment with matrices: compact={} full={}",
        compact_row0.row,
        full_row0.row
    );

    for kept in [
        "csc-route-color-0",
        "csc-idx-0",
        "csc-map-0",
        "csc-route-0",
        "csc-delay-0",
        "csc-acc-delta-0",
        "csc-triggers",
        "csc-energy",
        "csc-weights",
        "csc-dampening",
    ] {
        measured(&compact, kept);
    }

    for hidden in [
        "csc-seed-0",
        "csc-rst-seed-0",
        "csc-acc-mode-0",
        "csc-dec-decay-0",
        "csc-dec-reset-0",
        "csc-dampening-0",
        "csc-recovery-0",
        "csc-res-0",
        "csc-lock-values-0",
    ] {
        assert!(
            keyed(&compact, hidden).is_none(),
            "compact cascade mode should hide {hidden}"
        );
    }

    click_key(&mut h, "csc-toggle-compact");
    let restored = layout_of(&mut h, &csc_buf);
    let restored_table = measured(&restored, "csc-table").rect;
    assert!(
        (restored_table.width - full_table.width).abs() < 0.01,
        "expanding cascade should restore full width: restored={} full={}",
        restored_table.width,
        full_table.width
    );
    for restored_key in [
        "csc-seed-0",
        "csc-acc-mode-0",
        "csc-dec-decay-0",
        "csc-res-0",
        "csc-lock-values-0",
    ] {
        measured(&restored, restored_key);
    }
}
