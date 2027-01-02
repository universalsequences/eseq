//! The Synth Explorer kind (`content/packages/alez.explorer`): Lisp-orchestrated
//! Synplant-style SDF timbral garden, CMA-ES / param natives, live preview +
//! scheduler snapshot sync, transport-aware surfing, and macro-map role brushes.

use super::views::distro;
use super::*;
use crate::values::map_value;

fn render(h: &mut Harness) {
    h.drain();
    h.sync();
    h.show_all();
}

fn create_explorer(h: &mut Harness) -> (u64, String) {
    h.eval("(import alez.explorer.kind)");
    let before = crate::host_commands::instances::instance_ids(&h.app);
    h.command(
        "instance-create",
        map_value([("kind", Value::String("alez/explorer:synth-explorer".to_string()))]),
    );
    let created = crate::host_commands::instances::instance_ids(&h.app);
    let id = *created
        .difference(&before)
        .next()
        .expect("a synth-explorer instance");
    render(h);
    render(h);
    (
        id,
        sequencer::lisp_host::instance_view_buffer_name("synth-explorer", "synth-explorer 1"),
    )
}

#[test]
fn synth_explorer_renders_sdf_garden_and_controls_with_finite_nonzero_rects() {
    let mut h = distro();
    let (inst_id, buffer) = create_explorer(&mut h);

    h.eval(&format!("(set-layout (list :buf \"{buffer}\" :hide-status true))"));
    h.editor.set_layout_viewport(120, 42);
    let id = h
        .editor
        .buffers
        .iter()
        .find(|b| b.name == buffer)
        .expect("explorer buffer")
        .id;
    h.editor.set_active_buffer(id);
    render(&mut h);

    let layout = h.editor.widget_layout().expect("idle layout");
    assert_laid_out(find_debug(&layout, "explorer-panel").expect("panel"), "panel");
    assert_laid_out(find_debug(&layout, "explorer-garden").expect("garden"), "garden");
    for role in ["lock", "focus", "pitch", "decay"] {
        assert_laid_out(
            find_debug(&layout, &format!("explorer-role-{role}")).expect("role pill"),
            role,
        );
    }

    // Populate instance state through Lisp layout rules and verify every active
    // control (including drop: match/blend toggle) has finite nonzero geometry.
    h.eval(&format!(
        "(do
           (import alez.explorer.layout :refer (layout-branching-tree pack-garden-arrays))
           (let ((inst (instance-ref {inst_id}))
                 (raw (list
                        (dict :id 0 :parent-id nil :basin-idx 0 :label \"Seed\" :total-loss 0.45 :band-db 0.8 :mr-stft 0.24 :brightness 0.3 :decay-ms 500.0)
                        (dict :id 1 :parent-id 0 :basin-idx 0 :label \"Child A\" :total-loss 0.60 :band-db 1.1 :mr-stft 0.30 :brightness 0.4 :decay-ms 420.0)
                        (dict :id 2 :parent-id nil :basin-idx 1 :label \"Basin B\" :total-loss 0.72 :band-db 1.4 :mr-stft 0.35 :brightness 0.6 :decay-ms 300.0)))
                 (laid (layout-branching-tree raw 0.35 500.0))
                 (packed (pack-garden-arrays laid)))
             (set! inst.status \"ready\")
             (set! inst.status-message \"3 buds · best 0.80 dB / 0.240 MR\")
             (set! inst.instrument-name \"Digi Syn\")
             (set! inst.target-name \"TR-808 Kick 1\")
             (set! inst.pitch-hz 47.0)
             (set! inst.start-hz 291.0)
             (set! inst.decay-ms 640.0)
             (set! inst.selected-idx 0)
             (set! inst.selected-label \"Seed\")
             (set! inst.node-count (get packed :count))
             (set! inst.nodes-x (get packed :x))
             (set! inst.nodes-y (get packed :y))
             (set! inst.nodes-fit (get packed :fit))
             (set! inst.nodes-basin (get packed :basin))
             (set! inst.nodes-parent (get packed :parent))))"
    ));
    render(&mut h);

    let layout = h.editor.widget_layout().expect("populated layout");
    assert_laid_out(find_debug(&layout, "explorer-garden").expect("garden"), "garden");
    for name in [
        "explorer-search-mode",
        "explorer-drop-mode",
        "explorer-audition-target",
        "explorer-audition-synth",
        "explorer-stop",
        "explorer-recreate",
        "explorer-sprout",
        "explorer-apply",
        "explorer-save-sound",
    ] {
        assert_laid_out(find_debug(&layout, name).expect(name), name);
    }

    let garden_def = eseqlisp::widget_render::sdf_widget::sdf_widget_def("explorer-garden")
        .expect("explorer-garden SDF widget registered");
    assert_eq!(garden_def.arrays.len(), 5);
    assert!(
        garden_def.shader_source.contains("for ("),
        "expected sdf/fold loop in compiled garden shader"
    );
}

#[test]
fn explorer_lisp_builtins_roles_and_live_preview_work_end_to_end() {
    let mut h = distro();
    let (inst_id, _buffer) = create_explorer(&mut h);

    // Verify pure CMA-ES & transform natives directly from Lisp.
    assert_eq!(
        h.eval(
            "(let ((cid (explorer-cma-new (list 0.5 0.5) 0.15 6 42)))
               (let ((xs (explorer-cma-ask cid)))
                 (explorer-cma-tell cid xs (list 0.9 0.4 0.7 0.2 0.8 0.5))
                 (explorer-cma-free cid)
                 (len xs)))"
        ),
        Value::Number(6.0)
    );
    assert_eq!(
        h.eval("(explorer-display-instrument-name \"factory:Synths/Digi Syn@2\")"),
        Value::String("Digi Syn".to_string())
    );
    assert_eq!(
        h.eval("(len (explorer-sobol-samples 12 32 99))"),
        Value::Number(32.0)
    );
    assert_eq!(
        h.eval("(len (explorer-pick-diverse (list (list 0.1 0.1) (list 0.11 0.1) (list 0.9 0.8)) (list 0.1 0.12 0.2) 2 0.2))"),
        Value::Number(2.0)
    );

    // Role brushes toggle cleanly in host kind `eseq.kinds:explorer`.
    h.command(
        "explorer-set-map-mode",
        map_value([("mode", Value::String("pitch".to_string()))]),
    );
    render(&mut h);
    assert_eq!(
        h.eval("(do (import eseq.kinds :refer (explorer)) explorer.map-mode)"),
        Value::String("pitch".to_string())
    );

    h.command(
        "explorer-toggle-param-role",
        map_value([("param", Value::String("osc1_transpose".to_string()))]),
    );
    render(&mut h);
    assert_eq!(
        h.eval("(do (import eseq.kinds :refer (explorer)) (len explorer.pitch-params))"),
        Value::Number(1.0)
    );

    // Seed two buds on the Lisp instance and test pointer drag morphing.
    h.eval(&format!(
        "(let ((inst (instance-ref {inst_id})))
           (set! inst.status \"ready\")
           (set! inst.target-name \"Test Kick\")
           (set! inst.node-count 2)
           (set! inst.selected-idx 0)
           (set! inst.nodes-x (list 0.30 -0.40))
           (set! inst.nodes-y (list 0.0 0.25))
           (set! inst.nodes-fit (list 0.85 0.92))
           (set! inst.nodes-basin (list 0 1))
           (set! inst.nodes-parent (list -1 0))
           (set! inst.session (dict :track 0 :discrete (list)
                                    :target (dict :pitch-hz 55.0 :decay-ms 320.0 :path \"\")
                                    :nodes (list (dict :id 10 :label \"A\" :params (dict))
                                                 (dict :id 20 :label \"B\" :params (dict))))))"
    ));
    render(&mut h);

    h.eval(&format!(
        "(alez.explorer.kind/explorer-pointer (instance-ref {inst_id}) (dict :phase :down :x 0.30 :y 0.0))"
    ));
    render(&mut h);
    h.eval(&format!(
        "(alez.explorer.kind/explorer-pointer (instance-ref {inst_id}) (dict :phase :drag :x -0.05 :y 0.125))"
    ));
    render(&mut h);
    assert_eq!(
        h.eval(&format!("(let ((inst (instance-ref {inst_id}))) inst.morph-active)")),
        Value::Number(1.0)
    );
    h.eval(&format!(
        "(alez.explorer.kind/explorer-pointer (instance-ref {inst_id}) (dict :phase :up :x -0.05 :y 0.125))"
    ));
    render(&mut h);
    assert_eq!(
        h.eval(&format!("(let ((inst (instance-ref {inst_id}))) inst.morph-active)")),
        Value::Number(0.0)
    );

    // Live preview updates slot.defaults + scheduler_snapshot in stored units,
    // schedules NoteOff when stopped, and skips NoteOff when transport is playing.
    let first_param = h
        .app
        .graph
        .instrument_descriptors
        .get(0)
        .and_then(|d| d.params.first())
        .map(|p| (p.name.clone(), (p.min + p.max) * 0.5, p.min, p.max));
    if let Some((pname, mid, min, max)) = first_param {
        let target_val = if (max - min).abs() > 1e-3 { mid } else { min };
        let params_map = Value::Map(std::collections::HashMap::from([(
            pname.clone(),
            Rc::new(RefCell::new(Value::Number(target_val as f64))),
        )]));
        h.command(
            "explorer-preview-params",
            map_value([
                ("track", Value::Number(0.0)),
                ("params", params_map.clone()),
                ("force-snapshot", Value::Bool(true)),
                ("trigger", Value::Bool(true)),
                ("pitch-hz", Value::Number(55.0)),
                ("decay-ms", Value::Number(320.0)),
            ]),
        );
        let live_default = h.app.state.pattern.instrument_slots[0].defaults.get(0);
        assert!(
            (live_default - target_val).abs() < 1e-4,
            "expected slot.defaults[0] ({pname}) to update to {target_val}, got {live_default}"
        );
        let snap_default = h
            .app
            .state
            .latest_scheduler_snapshot()
            .tracks[0]
            .instrument_slot
            .defaults
            .first()
            .copied()
            .unwrap_or(f32::NAN);
        assert!(
            (snap_default - target_val).abs() < 1e-4,
            "expected scheduler_snapshot defaults[0] to match {target_val}, got {snap_default}"
        );
        assert!(
            h.sessions.explorer.pending_note_off.is_some(),
            "stopped preview trigger should schedule auto-release NoteOff"
        );
        h.command("explorer-stop-audio", Value::Nil);
        assert!(h.sessions.explorer.pending_note_off.is_none());

        // While transport is playing, live preview updates without stray solo note.
        h.shared
            .state
            .transport
            .playing
            .store(true, std::sync::atomic::Ordering::Relaxed);
        h.command(
            "explorer-preview-params",
            map_value([
                ("track", Value::Number(0.0)),
                ("params", params_map.clone()),
                ("force-snapshot", Value::Bool(true)),
                ("trigger", Value::Bool(true)),
            ]),
        );
        assert!(h.sessions.explorer.pending_note_off.is_none());
        h.shared
            .state
            .transport
            .playing
            .store(false, std::sync::atomic::Ordering::Relaxed);

        h.command(
            "explorer-apply",
            map_value([
                ("track", Value::Number(0.0)),
                ("params", params_map),
            ]),
        );
        let applied_default = h.app.state.pattern.instrument_slots[0].defaults.get(0);
        assert!((applied_default - target_val).abs() < 1e-4);
    }
}

#[test]
fn explorer_role_chips_clear_and_synth_knob_highlighting() {
    let mut h = distro();
    let (_inst_id, buffer) = create_explorer(&mut h);

    // Add a track with an instrument descriptor so *fx* renders instrument
    // parameter controls through `param-controls.lisp`.
    let track = h
        .app
        .graph_controller()
        .add_blank_sampler_track()
        .expect("sampler track");
    h.shared
        .current_track
        .store(track, std::sync::atomic::Ordering::Relaxed);
    h.shared
        .ui_epoch
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    h.shared
        .fx_epoch
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    render(&mut h);

    let first_param = h
        .app
        .graph
        .instrument_descriptors
        .get(track)
        .and_then(|d| d.params.first())
        .map(|p| p.name.clone())
        .expect("instrument track has at least one param");

    // Seed an auto-detected pitch param and verify toggling it off actually removes it.
    h.sessions
        .explorer
        .detected_pitch_params
        .push(first_param.clone());
    crate::explorer::sync_roles_to_view(&mut h.editor, &h.sessions.explorer);
    render(&mut h);
    assert_eq!(
        h.eval("(do (import eseq.kinds :refer (explorer)) (len explorer.pitch-params))"),
        Value::Number(1.0)
    );
    h.command(
        "explorer-toggle-param-role",
        map_value([
            ("param", Value::String(first_param.clone())),
            ("role", Value::String("pitch".to_string())),
        ]),
    );
    render(&mut h);
    assert_eq!(
        h.eval("(do (import eseq.kinds :refer (explorer)) (len explorer.pitch-params))"),
        Value::Number(0.0)
    );

    // Arm focus brush and tag `first_param`.
    h.command(
        "explorer-set-map-mode",
        map_value([("mode", Value::String("focus".to_string()))]),
    );
    h.command(
        "explorer-toggle-param-role",
        map_value([("param", Value::String(first_param.clone()))]),
    );
    render(&mut h);

    // `explorer-param-tagged?` must cleanly distinguish tagged vs untagged params.
    assert_eq!(
        h.eval(&format!(
            "(eseq.effects.param-controls/explorer-param-tagged? (dict :name \"{first_param}\"))"
        )),
        Value::Bool(true)
    );
    assert_eq!(
        h.eval("(eseq.effects.param-controls/explorer-param-tagged? (dict :name \"__untagged__\"))"),
        Value::Bool(false)
    );

    // Verify Explorer panel shows the armed role drawer, removable chip, and clear button.
    h.eval(&format!("(set-layout (list :buf \"{buffer}\" :hide-status true))"));
    h.editor.set_layout_viewport(120, 42);
    let buf_id = h
        .editor
        .buffers
        .iter()
        .find(|b| b.name == buffer)
        .expect("explorer buffer")
        .id;
    h.editor.set_active_buffer(buf_id);
    render(&mut h);

    let layout = h.editor.widget_layout().expect("armed explorer layout");
    assert_laid_out(
        find_debug(&layout, "explorer-role-drawer").expect("role drawer"),
        "role drawer",
    );
    assert_laid_out(
        find_debug(&layout, "explorer-role-clear").expect("role clear"),
        "role clear",
    );
    let chip_name = format!("explorer-role-chip-focus-{first_param}");
    assert_laid_out(
        find_debug(&layout, &chip_name).expect("focus param chip"),
        &chip_name,
    );

    // Verify *fx* buffer rebuilds under `fx-explorer-map-active-root` and renders
    // distinct tagged vs untagged wrappers on the track's synth knobs.
    h.eval("(set-layout (list :buf \"*fx*\" :hide-status true))");
    let fx_id = h
        .editor
        .buffers
        .iter()
        .find(|b| b.name == "*fx*")
        .expect("*fx* buffer")
        .id;
    h.editor.set_active_buffer(fx_id);
    render(&mut h);

    if h.editor.active_buffer().name != "*fx*" {
        h.editor.set_active_buffer(fx_id);
    }
    let fx_layout = h.editor.widget_layout().expect("armed fx layout");
    assert_laid_out(
        find_debug(&fx_layout, "fx-explorer-map-active-root").expect("explorer map root"),
        "explorer map root",
    );
    assert_laid_out(
        find_debug(&fx_layout, "explorer-param-tagged-wrapper").expect("tagged knob wrapper"),
        "tagged knob wrapper",
    );
    assert_laid_out(
        find_debug(&fx_layout, "explorer-param-map-wrapper").expect("untagged knob wrapper"),
        "untagged knob wrapper",
    );

    // Disarming keeps tagged chips visible in the compact summary drawer + clear all.
    h.command(
        "explorer-set-map-mode",
        map_value([("mode", Value::String("".to_string()))]),
    );
    h.eval(&format!("(set-layout (list :buf \"{buffer}\" :hide-status true))"));
    h.editor.set_active_buffer(buf_id);
    render(&mut h);

    let summary_layout = h.editor.widget_layout().expect("summary explorer layout");
    assert_laid_out(
        find_debug(&summary_layout, "explorer-role-summary-drawer").expect("summary drawer"),
        "summary drawer",
    );
    assert_laid_out(
        find_debug(&summary_layout, "explorer-role-clear-all").expect("clear all"),
        "clear all",
    );
    assert_laid_out(
        find_debug(&summary_layout, &chip_name).expect("summary focus chip"),
        &chip_name,
    );

    // Clearing the role empties the list and hides the summary drawer.
    h.command(
        "explorer-clear-param-role",
        map_value([("role", Value::String("focus".to_string()))]),
    );
    render(&mut h);
    assert_eq!(
        h.eval("(do (import eseq.kinds :refer (explorer)) (len explorer.focus-params))"),
        Value::Number(0.0)
    );
    let cleared_layout = h.editor.widget_layout().expect("cleared explorer layout");
    assert!(
        find_debug(&cleared_layout, "explorer-role-summary-drawer").is_none(),
        "summary drawer should disappear when no params are tagged"
    );
}
