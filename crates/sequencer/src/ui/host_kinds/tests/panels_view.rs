//! The factory device panels' shared plumbing (param controls, the custom-UI
//! runtime, the panel frame, widgets and bodies, the effect strip's view
//! state), ported to the kinds (kind-bindings spec §13 stage 8,
//! eseq-0l17.14).

use super::views::{
    assert_ported, bound, distro, instance_bindings, legacy_forms, tree_has_string_prop,
    widgets_with_prop,
};
use super::*;

/// The ported files that read host kinds.
const PORTED: [(&str, &str); 6] = [
    (
        "ui/effects/devices.lisp",
        include_str!("../../../../../../content/ui/effects/devices.lisp"),
    ),
    (
        "ui/effects/param-controls.lisp",
        include_str!("../../../../../../content/ui/effects/param-controls.lisp"),
    ),
    (
        "ui/effects/panel-frame.lisp",
        include_str!("../../../../../../content/ui/effects/panel-frame.lisp"),
    ),
    (
        "ui/effects/panel-widgets.lisp",
        include_str!("../../../../../../content/ui/effects/panel-widgets.lisp"),
    ),
    (
        "ui/effects/panel-bodies.lisp",
        include_str!("../../../../../../content/ui/effects/panel-bodies.lisp"),
    ),
    // The p-lock table reads selection.plock-rows (eseq-0l17.74).
    (
        "ui/effects/track-panels.lisp",
        include_str!("../../../../../../content/ui/effects/track-panels.lisp"),
    ),
];

/// The ported files that read no host kind of their own: they reach params
/// through eseq.effects.param-controls, or hold view state only.
const PORTED_WITHOUT_KINDS: [(&str, &str); 7] = [
    (
        "ui/effects/state.lisp",
        include_str!("../../../../../../content/ui/effects/state.lisp"),
    ),
    (
        "ui/effects/custom-ui-runtime.lisp",
        include_str!("../../../../../../content/ui/effects/custom-ui-runtime.lisp"),
    ),
    (
        "ui/effects/custom-ui-sections.lisp",
        include_str!("../../../../../../content/ui/effects/custom-ui-sections.lisp"),
    ),
    (
        "ui/effects/custom-ui-controls.lisp",
        include_str!("../../../../../../content/ui/effects/custom-ui-controls.lisp"),
    ),
    (
        "ui/effects/custom-ui-lego.lisp",
        include_str!("../../../../../../content/ui/effects/custom-ui-lego.lisp"),
    ),
    (
        "ui/effects/custom-effect-ui.lisp",
        include_str!("../../../../../../content/ui/effects/custom-effect-ui.lisp"),
    ),
    (
        "ui/effects/param-grid.lisp",
        include_str!("../../../../../../content/ui/effects/param-grid.lisp"),
    ),
];

#[test]
fn ported_panel_plumbing_uses_no_legacy_binding_forms() {
    assert_ported(&PORTED);
    for (file, source) in PORTED_WITHOUT_KINDS {
        assert_eq!(legacy_forms(source), Vec::<&str>::new(), "{file}");
    }
}

/// Groups B–D of the panels (eseq-0l17.61) that read host kinds.
const PORTED_61: [(&str, &str); 5] = [
    (
        "ui/effects/sampler-panel.lisp",
        include_str!("../../../../../../content/ui/effects/sampler-panel.lisp"),
    ),
    (
        "ui/effects/process-panel.lisp",
        include_str!("../../../../../../content/ui/effects/process-panel.lisp"),
    ),
    (
        "ui/effects/scale-editor.lisp",
        include_str!("../../../../../../content/ui/effects/scale-editor.lisp"),
    ),
    (
        "ui/effects/builtin/filter-table.lisp",
        include_str!("../../../../../../content/ui/effects/builtin/filter-table.lisp"),
    ),
    (
        "ui/effects/builtin/phaser-flanger.lisp",
        include_str!("../../../../../../content/ui/effects/builtin/phaser-flanger.lisp"),
    ),
];

/// Groups B–D that read no host kind of their own (values through
/// eseq.effects.devices / param-controls / the custom-UI runtime, view
/// state only).
const PORTED_61_WITHOUT_KINDS: [(&str, &str); 12] = [
    (
        "ui/effects/instrument-panel.lisp",
        include_str!("../../../../../../content/ui/effects/instrument-panel.lisp"),
    ),
    (
        "ui/effects/modulator-panel.lisp",
        include_str!("../../../../../../content/ui/effects/modulator-panel.lisp"),
    ),
    (
        "ui/effects/instrument-modulation.lisp",
        include_str!("../../../../../../content/ui/effects/instrument-modulation.lisp"),
    ),
    (
        "ui/effects/instrument-sources.lisp",
        include_str!("../../../../../../content/ui/effects/instrument-sources.lisp"),
    ),
    (
        "ui/effects/effect-panels.lisp",
        include_str!("../../../../../../content/ui/effects/effect-panels.lisp"),
    ),
    (
        "ui/effects/effect-modulation.lisp",
        include_str!("../../../../../../content/ui/effects/effect-modulation.lisp"),
    ),
    (
        "ui/effects/step-buffer.lisp",
        include_str!("../../../../../../content/ui/effects/step-buffer.lisp"),
    ),
    (
        "ui/effects/drum-surface.lisp",
        include_str!("../../../../../../content/ui/effects/drum-surface.lisp"),
    ),
    (
        "ui/effects/mnm-surface.lisp",
        include_str!("../../../../../../content/ui/effects/mnm-surface.lisp"),
    ),
    (
        "ui/effects/identified-drum.lisp",
        include_str!("../../../../../../content/ui/effects/identified-drum.lisp"),
    ),
    (
        "ui/effects/physical-model-surface.lisp",
        include_str!("../../../../../../content/ui/effects/physical-model-surface.lisp"),
    ),
    (
        "ui/materials.lisp",
        include_str!("../../../../../../content/ui/materials.lisp"),
    ),
];

#[test]
fn ported_panels_use_no_legacy_binding_forms() {
    assert_ported(&PORTED_61);
    for (file, source) in PORTED_61_WITHOUT_KINDS {
        assert_eq!(legacy_forms(source), Vec::<&str>::new(), "{file}");
    }
    // Every built-in effect panel (their view state is singletons now).
    let builtin =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../content/ui/effects/builtin");
    let mut count = 0;
    for entry in std::fs::read_dir(&builtin).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|ext| ext == "lisp") {
            let source = std::fs::read_to_string(&path).unwrap();
            assert_eq!(
                legacy_forms(&source),
                Vec::<&str>::new(),
                "{}",
                path.display()
            );
            count += 1;
        }
    }
    assert!(count > 20, "found only {count} built-in panels");
}

/// The device panels' layout (eseq-0l17.82): the *fx* buffer and
/// eseq.effects/device-panel lay out from the devices, params and racks
/// through eseq.effects.panel-data; no file reads a panel dict from SEQ.
const PORTED_82: [(&str, &str); 2] = [
    (
        "ui/effects/buffers.lisp",
        include_str!("../../../../../../content/ui/effects/buffers.lisp"),
    ),
    (
        "ui/effects/panel-data.lisp",
        include_str!("../../../../../../content/ui/effects/panel-data.lisp"),
    ),
];

#[test]
fn panel_layout_reads_the_kinds() {
    assert_ported(&PORTED_82);
    let index = include_str!("../../../../../../content/ui/effects/index.lisp");
    assert_eq!(legacy_forms(index), Vec::<&str>::new(), "ui/effects/index.lisp");
    // Not vacuous: the scanner flags the reads these files had.
    assert_eq!(legacy_forms("(each SEQ.instrument-panel |inst| inst)"), vec!["SEQ."]);
}

/// A distro harness showing track 2 (a sampler, with a Filter effect) in
/// the *fx* buffer.
fn sampler_with_filter() -> Harness {
    let mut h = distro();
    h.app
        .graph_controller()
        .add_blank_sampler_track()
        .expect("sampler track");
    h.app.add_builtin_effect_sync(2, "Filter").expect("filter");
    h.publish_panels(2);
    h
}

impl Harness {
    /// Make `track` current, its chain synced (the panels lay out from its
    /// devices), and show the buffers.
    fn publish_panels(&mut self, track: usize) {
        self.shared.current_track.store(track, Ordering::Relaxed);
        self.shared.fx_epoch.fetch_add(1, Ordering::Relaxed);
        self.sync();
        self.show_all();
        self.sync();
        self.show_all();
    }
}

#[test]
fn panel_controls_bind_their_params_through_kinds() {
    let mut h = sampler_with_filter();
    let (fx, _) = h.buffer_tree("*fx*");
    let mut bound = Vec::new();
    let mut legacy = Vec::new();
    instance_bindings(&fx, &mut bound, &mut legacy);
    let params = |h: &mut Harness, device: &str| {
        let list = h.eval_all(&format!("{device}.params"));
        h.instances(list)
    };
    h.eval_all("(def t2 (track 2)) (def flt-device (first (filter (lambda (d) (= d.name \"Filter\")) t2.devices)))");
    let filter = params(&mut h, "flt-device");
    assert!(!filter.is_empty(), "the Filter's params are published");
    let shown = |ids: &[InstanceId]| {
        ids.iter()
            .filter(|id| bound.contains(&(**id, "value".to_string())))
            .count()
    };
    assert!(
        shown(&filter) >= 3,
        "the Filter's knobs bind param.value: {bound:?}"
    );
    h.eval_all("(def smp-device (first (filter (lambda (d) (= d.slot -1)) t2.devices)))");
    let sampler = params(&mut h, "smp-device");
    assert!(
        shown(&sampler) >= 3,
        "the sampler's knobs bind param.value: {bound:?}"
    );
    assert!(
        !legacy.iter().any(|field| field.contains("-fx-")),
        "no effect knob binds a legacy value field: {legacy:?}"
    );
    // The p-lock accent is the view's own singleton.
    assert!(
        bound.iter().any(|(id, field)| field == "r"
            && h.rt()
                .instance_kind(*id)
                .is_some_and(|kind| kind.ends_with(":plock-color"))),
        "knobs bind the p-lock accent"
    );
}

#[test]
fn a_percent_param_shows_display_units_and_sets_stored_ones() {
    // Effect commands store a % param as 0-1; the panel shows the param in
    // display units (eseq.kinds, spec §14.2b), the dict included.
    let mut h = sampler_with_filter();
    let wet = h.eval_all(
        "(let ((fx (first (filter (lambda (fx) (= (get fx :name) \"Filter\")) (eseq.effects.panel-data/current-effect-panels))))) \
           (first (filter (lambda (p) (= (get p :name) \"wet\")) (get fx :params))))",
    );
    assert_eq!(get(&wet, "max"), Value::Number(100.0), "{wet:?}");
    let stored = h.eval_all(
        "(let ((fx (first (filter (lambda (fx) (= (get fx :name) \"Filter\")) (eseq.effects.panel-data/current-effect-panels))))) \
           (let ((p (first (filter (lambda (p) (= (get p :name) \"wet\")) (get fx :params))))) \
             (eseq.effects.devices/param-stored-value fx (eseq.effects.devices/param-of fx p) 40)))",
    );
    assert_eq!(stored, Value::Number(0.4));
}

/// The current track's effect named `name`, as `fx`, and its param `param`,
/// as `p` (its panel dict) and `prm` (its kinds param).
fn bind_effect_param(h: &mut Harness, name: &str, param: &str) {
    h.eval_all(&format!(
        "(def fx (first (filter (lambda (fx) (= (get fx :name) \"{name}\")) \
           (eseq.effects.panel-data/current-effect-panels)))) \
         (def p (first (filter (lambda (p) (= (get p :name) \"{param}\")) (get fx :params)))) \
         (def prm (eseq.effects.devices/param-of fx p)) \
         (def lane (first prm.mod-targets)) \
         (def depth lane.depth)"
    ));
}

/// Open fx's modulation view (slot 1), or close it.
fn set_effect_mods(h: &mut Harness, open: bool) {
    h.eval_all(&format!(
        "(let ((v eseq.effects.state/effect-mods)) \
           (do (set! v.open {open}) (set! v.chain \"audio\") (set! v.track 2) \
               (set! v.slot (get fx :slot-idx)) (set! v.rack-slot -1) (set! v.bus -1) \
               (set! v.mod-slot 1)))"
    ));
}

#[test]
fn a_percent_lane_depth_reads_display_units_and_round_trips() {
    // Str8 Delay's wet lanes: a % depth param stored as -1..1 (param.percent)
    // reads its value and its lane's range x 100 (spec §14.2b).
    let mut h = sampler_with_filter();
    h.app
        .add_builtin_effect_sync(2, "Str8 Delay")
        .expect("str8 delay");
    h.publish_panels(2);
    bind_effect_param(&mut h, "Str8 Delay", "wet");
    assert_eq!(h.eval_all("depth.percent"), Value::Bool(true));
    assert_eq!(h.eval_all("lane.depth-min"), Value::Number(-100.0));
    assert_eq!(h.eval_all("lane.depth-max"), Value::Number(100.0));
    // A depth set in display units lands as its stored ratio and reads back.
    h.eval_all(
        "(eseq.effects.param-controls/fx-set-effect-value fx \
           (dict :idx depth.index :control \"param\") 50)",
    );
    h.drain();
    h.sync();
    assert_eq!(h.eval_all("depth.value"), Value::Number(50.0));
    // The knob shows the depth as it reads: no further x 100.
    set_effect_mods(&mut h, true);
    assert_eq!(
        h.eval_all("(eseq.effects.param-controls/percent-scale fx p)"),
        Value::Number(1.0)
    );
}

#[test]
fn a_percent_lane_with_a_plain_depth_shows_it_times_100() {
    // Chorus mix: a % param (display units) whose lane depth param has no
    // unit (a 0-1 fraction) under the lane's % unit.
    let mut h = sampler_with_filter();
    h.app.add_builtin_effect_sync(2, "Chorus").expect("chorus");
    h.publish_panels(2);
    bind_effect_param(&mut h, "Chorus", "mix");
    assert_eq!(h.eval_all("depth.percent"), Value::Bool(false));
    assert_eq!(h.eval_all("lane.unit"), Value::String("%".into()));
    let scale = |h: &mut Harness| h.eval_all("(eseq.effects.param-controls/percent-scale fx p)");
    set_effect_mods(&mut h, false);
    assert_eq!(
        scale(&mut h),
        Value::Number(1.0),
        "the mix itself: display units"
    );
    set_effect_mods(&mut h, true);
    assert_eq!(scale(&mut h), Value::Number(100.0), "its depth: a fraction");
}

/// A custom UI's ADSR readouts bind their editor's stage flags, one
/// view-local `adsr-gesture` per (scope, section) (eseq-0l17.73): two
/// custom UIs sharing a section number keep their own flags, and a drag
/// repaints its readouts without re-rendering any buffer (eseq-eeng).
#[test]
fn adsr_gesture_flags_are_per_scope_and_a_drag_only_repaints() {
    let mut h = distro();
    // As the generated custom-UI functions do: name the scope, then render
    // the readouts (section -1, the panel's own envelope).
    h.eval_all(
        r#"(def adsr-readouts (scope stages)
             (do (set! eseq.vanilla/custom-ui-current-kind "instrument")
                 (set! eseq.vanilla/synth-ui-current-name scope)
                 (h-stack
                   (map (lambda (stage)
                          (number-picker :value 0 :min 0 :max 1 :noui true
                            :active (eseq.effects.custom-ui-sections/custom-ui-adsr-stage-active-binding -1 stage)))
                        stages))))
           (effect-buffer "*adsr-core*" (adsr-readouts "core" (list :attack :decay)))
           (effect-buffer "*adsr-triton*" (adsr-readouts "triton" (list :attack)))"#,
    );
    h.show_all();
    let bound = |h: &Harness, buffer: &str| {
        let (tree, revision) = h.buffer_tree(buffer);
        let mut bound = Vec::new();
        let mut legacy = Vec::new();
        instance_bindings(&tree, &mut bound, &mut legacy);
        assert!(legacy.is_empty(), "{buffer}: {legacy:?}");
        (bound, revision)
    };
    let (core, core_revision) = bound(&h, "*adsr-core*");
    let (triton, triton_revision) = bound(&h, "*adsr-triton*");
    assert_eq!(core.len(), 2, "{core:?}");
    assert_eq!(core[0].0, core[1].0, "one gesture per editor");
    assert_eq!(
        [core[0].1.as_str(), core[1].1.as_str()],
        ["attack", "decay"]
    );
    assert_eq!(triton.len(), 1, "{triton:?}");
    assert_ne!(triton[0].0, core[0].0, "same section, another scope");
    assert!(h
        .rt()
        .instance_kind(core[0].0)
        .is_some_and(|kind| kind.ends_with(":adsr-gesture")));

    // The readouts' flags, read from their bound slots.
    let flags = |h: &Harness, buffer: &str| {
        let (tree, _) = h.buffer_tree(buffer);
        let mut widgets = Vec::new();
        widgets_with_prop(&tree, "active", &mut widgets);
        widgets
            .iter()
            .map(|widget| match &widget["active"] {
                Value::ReactiveRef { slot, .. } => read_float_slot(slot),
                other => panic!("not a binding: {other:?}"),
            })
            .collect::<Vec<_>>()
    };
    let drag = |h: &mut Harness, scope: &str, active: &str| {
        let before = h.rt().ui_work_counters();
        h.eval_all(&format!(
            "(eseq.effects.custom-ui-sections/custom-ui-set-active-adsr (dict :name \"{scope}\") -1 {active})"
        ));
        h.show_all();
        let after = h.rt().ui_work_counters();
        (
            after.full_buffer_reruns - before.full_buffer_reruns,
            after.subtree_reruns - before.subtree_reruns,
        )
    };
    assert_eq!(flags(&h, "*adsr-core*"), [0.0, 0.0]);
    assert_eq!(drag(&mut h, "core", ":attack"), (0, 0), "the first drag");
    assert_eq!(flags(&h, "*adsr-core*"), [1.0, 0.0]);
    assert_eq!(flags(&h, "*adsr-triton*"), [0.0], "triton's own flags");
    assert_eq!(drag(&mut h, "core", ":decay"), (0, 0));
    assert_eq!(flags(&h, "*adsr-core*"), [0.0, 1.0]);
    // A drag elsewhere clears the held editor's flags.
    assert_eq!(drag(&mut h, "triton", ":attack"), (0, 0));
    assert_eq!(flags(&h, "*adsr-core*"), [0.0, 0.0]);
    assert_eq!(flags(&h, "*adsr-triton*"), [1.0]);
    assert_eq!(drag(&mut h, "triton", "false"), (0, 0), "the drag ends");
    assert_eq!(flags(&h, "*adsr-triton*"), [0.0]);
    assert_eq!(h.buffer_tree("*adsr-core*").1, core_revision);
    assert_eq!(h.buffer_tree("*adsr-triton*").1, triton_revision);
}

/// A custom UI selects its knob's section on every edit
/// (`custom-ui-param-change-callback-s`), and the sections are read by value
/// in the *fx* root. A scope never clicked shows section 0 without storing
/// it, so its first knob touch must not store it either: that write re-ran
/// the whole buffer on the first drag. A real switch still re-renders.
#[test]
fn a_custom_ui_knob_touch_in_the_shown_section_reruns_nothing() {
    let mut h = distro();
    h.eval_all(
        r#"(effect-buffer "*sections*"
             (label (str (eseq.effects.state/section-of "syn" 0))))"#,
    );
    h.show_all();
    let touch = |h: &mut Harness, section: i32| {
        let before = h.rt().ui_work_counters();
        h.eval_all(&format!(
            "(eseq.effects.custom-ui-sections/custom-ui-select-section-in-scope (dict :name \"syn\") {section})"
        ));
        h.show_all();
        h.rt().ui_work_counters().full_buffer_reruns - before.full_buffer_reruns
    };
    assert_eq!(touch(&mut h, 0), 0, "the first touch, in the shown section");
    assert_eq!(touch(&mut h, 0), 0);
    assert_eq!(touch(&mut h, 2), 1, "a switch re-renders");
    assert_eq!(touch(&mut h, 2), 0);
    assert_eq!(touch(&mut h, 0), 1, "and back");
}

/// Track 2's Filter and its cutoff param (`flt`, `cutoff`), and the
/// cutoff's instance.
fn filter_cutoff(h: &mut Harness) -> InstanceId {
    h.eval_all(
        "(def t2 (track 2)) \
         (def flt (first (filter (lambda (d) (= d.name \"Filter\")) t2.devices))) \
         (def cutoff (first (filter (lambda (p) (= p.name \"cutoff\")) flt.params)))",
    );
    match h.eval_all("cutoff") {
        Value::Instance(id) => id,
        other => panic!("no cutoff param: {other:?}"),
    }
}

/// eseq-0l17.82: the panels lay out from the kinds, and a param's value is
/// a binding: editing it repaints the knob and rebuilds no panel.
#[test]
fn editing_a_param_repaints_without_rebuilding_the_panels() {
    let mut h = sampler_with_filter();
    let cutoff = filter_cutoff(&mut h);
    let (fx, revision) = h.buffer_tree("*fx*");
    assert!(
        tree_has_string_prop(&fx, "debug-name", "audio-fx-panel-root-0-Filter"),
        "the Filter's panel shows"
    );
    let mut knobs = Vec::new();
    widgets_with_prop(&fx, "value", &mut knobs);
    let knob = knobs
        .iter()
        .find(|knob| bound(knob, "value") == Some((cutoff, "value".to_string())))
        .expect("a control binds cutoff.value");
    let Value::ReactiveRef { slot, .. } = &knob["value"] else {
        unreachable!("bound")
    };
    let slot = slot.clone();
    let before = read_float_slot(&slot);
    let target = if (before - 1234.0).abs() < 1.0 { 2345.0 } else { 1234.0 };
    h.eval_all(&format!("(set! cutoff.base {target})"));
    h.drain_and_sync();
    h.show_all();
    assert!(
        (read_float_slot(&slot) - target).abs() < 1e-3,
        "the knob repaints the new value"
    );
    assert_eq!(h.buffer_tree("*fx*").1, revision, "no panel rebuilt");
}

/// A param's first p-lock (a drag with a step selected) lights its knob's
/// presence dot through the wrapper box's bound `:plock-any`: the wrapper
/// evaluates outside the knob's subtree (an instrument's in the *fx* root
/// itself), so reading has-locks there by value re-ran the whole buffer and
/// relaid it out from the root on that first edit.
#[test]
fn a_first_p_lock_lights_the_dot_without_rerunning_the_fx_buffer() {
    let mut h = sampler_with_filter();
    let cutoff = filter_cutoff(&mut h);
    h.eval_all(
        "(def smp (first (filter (lambda (d) (= d.slot -1)) t2.devices))) \
         (def start (first (filter (lambda (p) (= p.name \"start\")) smp.params)))",
    );
    let start = h.panel_instance("start");
    h.shared.selected_steps.lock().unwrap().insert(0);
    h.sync();
    h.show_all();
    let dot = |h: &Harness, param: InstanceId| {
        read_float_slot(&h.bound_slot("plock-any", param, "has-locks").0)
    };
    // The first lock mints a step variant, so the variant views (the
    // *step* p-lock table, the accent's sync) follow it; the panels must not.
    h.eval_all("(rerender-log! true)");
    for (param, lock) in [
        (start, "(lock-param! start (list (nth t2.steps 0)) 40)"),
        (cutoff, "(lock-param! cutoff (list (nth t2.steps 0)) 1234)"),
    ] {
        assert_eq!(dot(&h, param), 0.0, "{lock}: no lock yet");
        h.rerender_reasons();
        h.eval_all(lock);
        h.drain_and_sync();
        h.show_all();
        assert_eq!(dot(&h, param), 1.0, "{lock}: the dot lights");
        let fx: Vec<String> = h
            .rerender_reasons()
            .into_iter()
            .filter(|line| line.contains("(*fx*)"))
            .collect();
        assert!(
            !fx.iter().any(|line| line.contains("effect (*fx*)")),
            "{lock}: the *fx* buffer re-ran: {fx:?}"
        );
        assert!(
            !fx.iter().any(|line| line.contains(".has-locks")),
            "{lock}: the dot re-rendered instead of repainting: {fx:?}"
        );
    }
}

/// eseq-0l17.82: adding or removing an effect rebuilds the panels, which
/// lay out from the track's devices.
#[test]
fn adding_or_removing_an_effect_rebuilds_the_panels() {
    let mut h = sampler_with_filter();
    let (fx, revision) = h.buffer_tree("*fx*");
    let chorus = |slot: usize| format!("audio-fx-panel-root-{slot}-Chorus");
    let slot = h.app.add_builtin_effect_sync(2, "Chorus").expect("chorus");
    assert!(!tree_has_string_prop(&fx, "debug-name", &chorus(slot)));
    h.publish_panels(2);
    let (fx, added) = h.buffer_tree("*fx*");
    assert_ne!(added, revision, "the panels rebuild");
    assert!(
        tree_has_string_prop(&fx, "debug-name", &chorus(slot)),
        "the Chorus panel shows"
    );
    h.app
        .graph_controller()
        .delete_custom_effect_slot(2, slot)
        .expect("delete");
    h.publish_panels(2);
    let (fx, removed) = h.buffer_tree("*fx*");
    assert_ne!(removed, added, "the panels rebuild");
    assert!(!tree_has_string_prop(&fx, "debug-name", &chorus(slot)));
    assert!(tree_has_string_prop(&fx, "debug-name", "audio-fx-panel-root-0-Filter"));
}

impl Harness {
    /// Play with track `track`'s playhead at `step`, synced and shown.
    fn play_panels_at(&mut self, track: usize, step: usize) {
        let transport = &self.shared.state.transport;
        transport.playing.store(true, Ordering::Relaxed);
        transport.track_playheads[track].store(step as u32, Ordering::Relaxed);
        self.sync();
        self.show_all();
        self.sync();
        self.show_all();
    }

    /// The `:value-index` slot of the dropdown in the *fx* buffer bound to
    /// `param`'s value, and the buffer's revision.
    fn option_slot(&self, param: InstanceId) -> (Arc<std::sync::atomic::AtomicU64>, u64) {
        self.bound_slot("value-index", param, "value")
    }

    /// The slot of the *fx* buffer widget whose `prop` binds `param`'s
    /// `field`, and the buffer's revision.
    fn bound_slot(
        &self,
        prop: &str,
        param: InstanceId,
        field: &str,
    ) -> (Arc<std::sync::atomic::AtomicU64>, u64) {
        let (fx, revision) = self.buffer_tree("*fx*");
        let mut widgets = Vec::new();
        widgets_with_prop(&fx, prop, &mut widgets);
        let widget = widgets
            .iter()
            .find(|props| bound(props, prop) == Some((param, field.to_string())))
            .unwrap_or_else(|| panic!("a widget's {prop} binds the param's {field}"));
        let Value::ReactiveRef { slot, .. } = &widget[prop] else {
            unreachable!("bound")
        };
        (slot.clone(), revision)
    }

    /// The re-render reasons logged since the last call (turn the log on
    /// with `(rerender-log! true)`).
    fn rerender_reasons(&mut self) -> Vec<String> {
        let Value::List(reasons) = self.eval_all("(rerender-reasons)") else {
            panic!("rerender-reasons is a list")
        };
        reasons
            .iter()
            .filter_map(|reason| match &*reason.borrow() {
                Value::String(line) => Some(line.to_string()),
                _ => None,
            })
            .collect()
    }

    fn panel_instance(&mut self, code: &str) -> InstanceId {
        match self.eval_all(code) {
            Value::Instance(id) => id,
            other => panic!("{code}: not an instance: {other:?}"),
        }
    }
}

/// eseq-0l17.82: an option param p-locked on two steps shows each step's
/// option as the playhead steps onto it, through its dropdown's bound index:
/// the *fx* buffer's tree is not rebuilt (no panel reads the option by
/// value).
#[test]
fn a_p_locked_instrument_option_steps_under_the_playhead_without_rebuilding() {
    let mut h = sampler_with_filter();
    h.eval_all(
        "(def t2 (track 2)) (def inst (first t2.devices)) \
         (def lp (first (filter (lambda (p) (= p.name \"loop\")) inst.params))) \
         (lock-param! lp (list (nth t2.steps 0)) 0) \
         (lock-param! lp (list (nth t2.steps 1)) 1)",
    );
    h.drain_and_sync();
    let lp = h.panel_instance("lp");
    assert_eq!(h.eval_all("lp.type"), s("enum"));
    h.play_panels_at(2, 0);
    let (slot, revision) = h.option_slot(lp);
    assert_eq!(read_float_slot(&slot), 0.0);
    h.play_panels_at(2, 1);
    assert_eq!(read_float_slot(&slot), 1.0, "the dropdown shows step 1's option");
    assert_eq!(h.buffer_tree("*fx*").1, revision, "no panel rebuilt");
    h.play_panels_at(2, 0);
    assert_eq!(read_float_slot(&slot), 0.0);
    assert_eq!(h.buffer_tree("*fx*").1, revision, "no panel rebuilt");
}

/// The same for an option param of a drum rack slot's effect (the rack's
/// selected chain, each effect's panel in its own subtree).
#[test]
fn a_p_locked_rack_slot_effect_option_steps_under_the_playhead_without_rebuilding() {
    let mut h = distro();
    h.rack_track();
    h.sync();
    let add = h.eval(r#"(dict :track 2 :rack-slot 0 :name "Filter" :builtin true)"#);
    h.command("add-rack-slot-effect", add);
    let select = h.eval("(dict :track 2 :slot 0)");
    h.command("select-rack-slot", select);
    h.publish_panels(2);
    h.eval_all(
        "(def t2 (track 2)) (def rk (first t2.devices)) (def rs (first rk.devices)) \
         (def flt (first rs.devices)) \
         (def opt (first (filter (lambda (p) (= p.name \"lfo wave\")) flt.params))) \
         (eseq.effects.state/rack-panel-set-view (str t2.tid) false false true) \
         (lock-param! opt (list (nth t2.steps 0)) 0) \
         (lock-param! opt (list (nth t2.steps 1)) 1)",
    );
    h.drain_and_sync();
    let opt = h.panel_instance("opt");
    assert_eq!(h.eval_all("opt.type"), s("enum"));
    assert!(num(h.eval_all("flt.node-id")) > 0.0, "the slot's Filter runs");
    h.play_panels_at(2, 0);
    let (slot, revision) = h.option_slot(opt);
    assert_eq!(read_float_slot(&slot), 0.0);
    h.play_panels_at(2, 1);
    assert_eq!(read_float_slot(&slot), 1.0, "the dropdown shows step 1's option");
    assert_eq!(h.buffer_tree("*fx*").1, revision, "no panel rebuilt");
}

/// A synced Delay's time picks a division: editing it moves the dropdown's
/// bound index and rebuilds no panel (the dict reads no value).
#[test]
fn a_synced_delay_time_edit_rebuilds_no_panel() {
    let mut h = sampler_with_filter();
    h.app.add_builtin_effect_sync(2, "Delay").expect("delay");
    h.publish_panels(2);
    h.eval_all(
        "(def t2 (track 2)) \
         (def dly (first (filter (lambda (d) (= d.name \"Delay\")) t2.devices))) \
         (def sync (nth dly.params 1)) (def time (nth dly.params 2)) \
         (set! sync.base 1)",
    );
    h.drain_and_sync();
    h.publish_panels(2);
    assert_eq!(h.eval_all("sync.name"), s("synced"));
    let time = h.panel_instance("time");
    let (slot, revision) = h.option_slot(time);
    let target = if read_float_slot(&slot) == 3.0 { 5.0 } else { 3.0 };
    h.eval_all(&format!("(set! time.base {target})"));
    h.drain_and_sync();
    h.show_all();
    assert_eq!(read_float_slot(&slot), target, "the division follows the edit");
    assert_eq!(h.buffer_tree("*fx*").1, revision, "no panel rebuilt");
}

/// A knob drag while playing and recording latches a live print and prints
/// its value onto the steps the playhead passes, minting and relabeling
/// variants as it goes. The latch shows through the wrapper box's bound
/// `:selected` (the print overlay) and the dot through `:plock-any`, so
/// starting or ending it re-renders nothing; a printed step re-renders the
/// knob's own subtree and, in *step*, the variant strip and the changed
/// chip, never the *fx* root or the whole p-lock panel.
#[test]
fn a_live_print_drag_rerenders_neither_the_fx_root_nor_the_plock_panel() {
    use crate::step_print::{tick_step_print, try_latch_param_print, PrintTarget};
    let mut h = sampler_with_filter();
    let _ = filter_cutoff(&mut h);
    h.eval_all(
        "(def smp (first (filter (lambda (d) (= d.slot -1)) t2.devices))) \
         (def start (first (filter (lambda (p) (= p.name \"start\")) smp.params)))",
    );
    let start = num(h.eval_all("start.index")) as usize;
    let slot_idx = num(h.eval_all("flt.slot")) as usize;
    let cutoff = num(h.eval_all("cutoff.index")) as usize;
    h.set_playing(true);
    h.shared.recording.store(true, Ordering::Relaxed);
    h.shared.state.transport.track_playheads[2].store(0, Ordering::Relaxed);
    h.sync();
    h.show_all();
    h.eval_all("(rerender-log! true)");
    for (name, target) in [
        ("start", PrintTarget::Instrument { param_idx: start }),
        ("cutoff", PrintTarget::Effect { slot_idx, param_idx: cutoff }),
    ] {
        h.rerender_reasons();
        assert!(try_latch_param_print(&h.shared, 2, &[(target, 0.4)]));
        h.drain_and_sync();
        h.show_all();
        assert_eq!(h.rerender_reasons(), Vec::<String>::new(), "{name}: the latch only repaints");
        for step in 1..4u32 {
            h.shared.state.transport.track_playheads[2].store(step, Ordering::Relaxed);
            h.shared.state.print_boundary_log.record(2, step as usize);
            tick_step_print(&mut h.app, &h.shared);
            h.drain_and_sync();
            h.show_all();
            let lines = h.rerender_reasons();
            assert!(
                !lines.iter().any(|line| line.contains("effect (*fx*)")
                    || line.contains("step-track-plocks-panel")),
                "{name} step {step}: {lines:?}"
            );
        }
        h.shared.step_print.lock().unwrap().disarm();
        h.drain_and_sync();
        h.show_all();
        assert_eq!(h.rerender_reasons(), Vec::<String>::new(), "{name}: the disarm only repaints");
    }
}

/// Playing over p-locked steps (eseq-rpuh): a knob binds its lock
/// state (`:plock-active` to param.locked, `:plock-default` to param.base)
/// and colors its own value text while locked, so the playhead crossing into
/// and out of a locked step repaints the knob instead of re-rendering it.
/// By value, every locked knob of an open panel re-rendered each time. One
/// instrument knob (the sampler's decay) and one builtin effect knob (the
/// Filter's cutoff).
#[test]
fn playing_over_locked_steps_repaints_the_knobs() {
    let mut h = sampler_with_filter();
    let cutoff = filter_cutoff(&mut h);
    h.eval_all(
        "(def smp (first (filter (lambda (d) (= d.slot -1)) t2.devices))) \
         (def decay (first (filter (lambda (p) (= p.name \"decay\")) smp.params))) \
         (lock-param! decay (list (nth t2.steps 0)) (* 0.5 (+ decay.min decay.max))) \
         (lock-param! cutoff (list (nth t2.steps 0)) 1234)",
    );
    h.drain_and_sync();
    let decay = h.panel_instance("decay");
    let lock_slot = |h: &Harness, param: InstanceId| h.bound_slot("plock-active", param, "locked").0;
    // Steps 0 (locked) and 2 (not) trigger: an off step holds the lock
    // before it, so the playhead reaching step 2 drops the lock.
    let pattern = &h.shared.state.pattern.patterns[2];
    pattern.set_step_active(0, true);
    pattern.set_step_active(2, true);
    h.play_panels_at(2, 0);
    let (decay_lock, cutoff_lock) = (lock_slot(&h, decay), lock_slot(&h, cutoff));
    h.eval_all("(rerender-log! true)");
    h.rerender_reasons();
    for (step, locked) in [(2, 0.0), (0, 1.0), (2, 0.0)] {
        h.play_panels_at(2, step);
        assert_eq!(read_float_slot(&decay_lock), locked, "step {step}: decay");
        assert_eq!(read_float_slot(&cutoff_lock), locked, "step {step}: cutoff");
        let fx: Vec<String> = h
            .rerender_reasons()
            .into_iter()
            .filter(|line| line.contains("(*fx*)"))
            .collect();
        assert!(
            !fx.iter().any(|line| line.contains(".locked") || line.contains(".has-locks")),
            "step {step}: a knob re-rendered on its lock state: {fx:?}"
        );
    }
}

#[test]
fn audio_track_and_bus_effects_never_step_plock_or_freeze_knobs() {
    use crate::step_print::{try_latch_param_print, PrintTarget};
    let mut h = distro();
    // 1. Add an audio track and put a Filter effect on it.
    let audio_track = h.app.add_audio_track().expect("add audio track");
    let fx_slot = h
        .app
        .add_builtin_effect_sync(audio_track, "Filter")
        .expect("add filter on audio track");
    let fx_param = h.app.graph.effect_descriptors[audio_track][fx_slot].params[0].clone();
    let fx_target = if (fx_param.default - fx_param.min).abs() > (fx_param.max - fx_param.default).abs() {
        fx_param.min + (fx_param.max - fx_param.min) * 0.25
    } else {
        fx_param.min + (fx_param.max - fx_param.min) * 0.75
    };
    let stray_plock_value = fx_param.min + (fx_param.max - fx_param.min) * 0.5;
    h.shared.current_track.store(audio_track, Ordering::Relaxed);
    h.shared.selected_steps.lock().unwrap().insert(0);
    h.set_playing(true);
    h.shared.recording.store(true, Ordering::Relaxed);
    h.drain_and_sync();

    // Live print latch must reject audio track effects and bus effects.
    assert!(!try_latch_param_print(
        &h.shared,
        audio_track,
        &[(PrintTarget::Effect { slot_idx: fx_slot, param_idx: 0 }, fx_target)],
    ));
    assert!(!try_latch_param_print(
        &h.shared,
        audio_track,
        &[(PrintTarget::BusEffect { bus_idx: 1, slot_idx: 0, param_idx: 0 }, 0.4)],
    ));

    // Sending a batch p-lock command on an audio track updates the base param
    // instead of writing a step p-lock, and never freezes the knob.
    h.eval_all(&format!(
        "(host-command \"set-effect-plock-batch\" \
           (dict :track {audio_track} :slot-idx {fx_slot} \
                 :updates (list (dict :param-idx 0 :value {fx_target}))))"
    ));
    h.drain_and_sync();
    assert!(
        h.app.state.pattern.effect_chains[audio_track][fx_slot]
            .plocks
            .get(0, 0)
            .is_none(),
        "audio track effect must never record step p-locks"
    );
    let actual_base = h.app.state.pattern.effect_chains[audio_track][fx_slot].defaults.get(0);
    assert!(
        (actual_base - fx_target).abs() < 1e-2,
        "audio track effect base param should update directly (expected {fx_target}, got {actual_base})"
    );

    // Even if a stray legacy step p-lock is present on an audio track effect,
    // the param kind must ignore it (not locked, not frozen, moving knob works),
    // and clear-param-plocks scrubs the stray step p-lock cleanly.
    h.app.state.pattern.effect_chains[audio_track][fx_slot]
        .plocks
        .set(0, 0, stray_plock_value);
    h.drain_and_sync();
    h.eval_all(&format!(
        "(def at-t (nth (eseq.kinds/tracks) {audio_track})) \
         (def at-fx (first (filter (lambda (d) (and (= d.role \"effect\") (= d.slot {fx_slot}))) at-t.devices))) \
         (def at-p (first at-fx.params))"
    ));
    assert_eq!(h.eval_all("at-p.locked"), Value::Bool(false));
    assert_eq!(h.eval_all("at-p.has-locks"), Value::Bool(false));
    assert!((num(h.eval_all("at-p.value")) - fx_target as f64).abs() < 1e-2);
    h.eval_all(&format!(
        "(host-command \"clear-param-plocks\" \
           (dict :track {audio_track} :slot-idx {fx_slot} :param-idx 0 :target \"effect\"))"
    ));
    h.drain_and_sync();
    assert!(
        h.app.state.pattern.effect_chains[audio_track][fx_slot]
            .plocks
            .get(0, 0)
            .is_none(),
        "clear-param-plocks should remove stray legacy step p-locks on audio tracks"
    );

    // 2. Bus effect (Bus A, index 1): sending set-bus-effect-plock
    //    updates base param directly and never records bus plocks or lights has-locks.
    let bus_slot_idx = if h.app.buses[1].effect_slots.first().is_some_and(|s| s.node_id != 0) {
        0
    } else {
        h.app
            .add_builtin_bus_effect_sync(1, "Filter")
            .expect("add filter on bus A")
    };
    let bus_param = h.app.buses[1].effect_descriptors[bus_slot_idx].params[0].clone();
    let bus_target = if (bus_param.default - bus_param.min).abs() > (bus_param.max - bus_param.default).abs() {
        bus_param.min + (bus_param.max - bus_param.min) * 0.25
    } else {
        bus_param.min + (bus_param.max - bus_param.min) * 0.75
    };
    h.eval_all(&format!(
        "(host-command \"set-bus-effect-plock\" \
           (dict :bus 1 :slot-idx {bus_slot_idx} :param-idx 0 :value {bus_target}))"
    ));
    h.drain_and_sync();
    let bus_slot = &h.app.buses[1].effect_slots[bus_slot_idx];
    assert!(
        bus_slot.plocks.iter().all(|step| step.get(0).copied().flatten().is_none()),
        "bus effect must never record step p-locks"
    );
    assert!(
        (bus_slot.defaults[0] - bus_target).abs() < 1e-2,
        "bus effect base param should update directly (expected {bus_target}, got {})",
        bus_slot.defaults[0]
    );
    h.eval_all(&format!(
        "(def bus-a (nth (eseq.kinds/buses) 1)) \
         (def bus-fx (first (filter (lambda (d) (= d.slot {bus_slot_idx})) bus-a.devices))) \
         (def bus-p (first bus-fx.params))"
    ));
    assert_eq!(h.eval_all("bus-p.locked"), Value::Bool(false));
    assert_eq!(h.eval_all("bus-p.has-locks"), Value::Bool(false));
}

/// P-locking a knob while modulation mode is open writes onto the active lane's
/// depth param (not the base param). The knob must bind `:plock-active`,
/// `:plock-default`, and the wrapper box's `:plock-any` to that depth param so
/// both the corner dot and active-step p-lock highlight work in mods mode, and
/// right-clicking must open and run the "Clear p-locks" menu against that depth
/// param without disturbing base-param p-locks.
#[test]
fn mod_mode_knob_shows_depth_plock_indicators_and_clears_via_right_click() {
    let mut h = sampler_with_filter();
    bind_effect_param(&mut h, "Filter", "cutoff");
    // Lock the base cutoff on step 1 to prove base locks do not leak into mods
    // mode and clearing a mod-depth lock does not disturb base locks. Activate
    // step 0 so step 1's lock does not wrap around to step 0 via off-step hold.
    h.shared.state.pattern.patterns[2].set_step_active(0, true);
    h.eval_all(
        "(def t2 (nth (eseq.kinds/tracks) 2)) \
         (lock-param! prm (list (nth t2.steps 1)) 900)",
    );
    h.drain_and_sync();

    set_effect_mods(&mut h, true);
    // Select step 0 and drag cutoff in mods mode (slot 1) -> p-locks slot 1 depth.
    h.shared.selected_steps.lock().unwrap().insert(0);
    h.drain_and_sync();
    h.eval_all("(eseq.effects.param-controls/param-set-control-value fx p 2.0)");
    h.drain_and_sync();

    assert_eq!(h.eval_all("depth.locked"), Value::Bool(true));
    assert_eq!(h.eval_all("depth.has-locks"), Value::Bool(true));
    assert_eq!(h.eval_all("prm.locked"), Value::Bool(false));
    assert_eq!(h.eval_all("prm.has-locks"), Value::Bool(true));

    // Render *fx* and verify the bound props target slot 1's depth param.
    h.show_all();
    let depth_id = h.panel_instance("depth");
    let (active_slot, _) = h.bound_slot("plock-active", depth_id, "locked");
    let (any_slot, _) = h.bound_slot("plock-any", depth_id, "has-locks");
    let _ = h.bound_slot("plock-default", depth_id, "base");
    assert_eq!(read_float_slot(&active_slot), 1.0, "slot 1 depth is locked on step 0");
    assert_eq!(read_float_slot(&any_slot), 1.0, "slot 1 depth carries a pattern lock");

    // Moving selection off step 0 drops :plock-active while keeping :plock-any,
    // without re-rendering on lock state.
    h.eval_all("(rerender-log! true)");
    h.rerender_reasons();
    h.shared.selected_steps.lock().unwrap().clear();
    h.drain_and_sync();
    assert_eq!(read_float_slot(&active_slot), 0.0, "base view is not locked");
    assert_eq!(read_float_slot(&any_slot), 1.0, "corner dot stays on");
    let fx_reasons: Vec<String> = h
        .rerender_reasons()
        .into_iter()
        .filter(|line| line.contains("(*fx*)"))
        .collect();
    assert!(
        !fx_reasons
            .iter()
            .any(|line| line.contains(".locked") || line.contains(".has-locks")),
        "mod-depth lock updates should repaint rather than re-render: {fx_reasons:?}"
    );

    // Switching to mod slot 2 (unlocked) shows no indicator and opens no menu,
    // even though the base param has a lock on step 1.
    h.eval_all("(let ((v eseq.effects.state/effect-mods)) (set! v.mod-slot 2))");
    h.drain_and_sync();
    h.show_all();
    assert_eq!(
        h.eval_all("(eseq.effects.param-controls/param-plock-active? fx p)"),
        Value::Bool(false)
    );
    assert_eq!(
        h.eval_all(
            "(eseq.effects.param-controls/open-param-plock-menu \
               (dict :col 10 :row 4 :at (dict :col 10 :row 4)) fx p)"
        ),
        Value::Bool(false),
        "an unlocked mod slot must not open the clear menu (base lock must not leak)"
    );

    // Back on mod slot 1 with step 0 selected: right-click opens the clear menu
    // and clearing selected removes only slot 1's depth lock, preserving the
    // base cutoff lock on step 1.
    h.eval_all("(let ((v eseq.effects.state/effect-mods)) (set! v.mod-slot 1))");
    h.shared.selected_steps.lock().unwrap().insert(0);
    h.drain_and_sync();
    h.show_all();
    assert_eq!(
        h.eval_all(
            "(eseq.effects.param-controls/open-param-plock-menu \
               (dict :col 10 :row 4 :at (dict :col 10 :row 4)) fx p)"
        ),
        Value::Bool(true),
        "right-clicking a p-locked mod knob must open the clear menu"
    );
    assert_eq!(
        h.eval_all("(len (eseq.effects.param-controls/param-plock-menu-actions))"),
        Value::Number(2.0)
    );
    h.eval_all("(eseq.effects.param-controls/clear-param-plocks \"selected\")");
    h.drain_and_sync();
    assert_eq!(h.eval_all("depth.locked"), Value::Bool(false));
    assert_eq!(h.eval_all("depth.has-locks"), Value::Bool(false));
    assert_eq!(
        h.eval_all("prm.has-locks"),
        Value::Bool(true),
        "clearing a mod-depth lock must not clear the base param's p-locks"
    );
}

/// Sampler uses dynamic modulation lanes (`mt.source != nil`): p-locking a
/// modulated knob on an unassigned lane p-locks both its `source` and `depth`
/// params. Right-click "Clear p-locks" must clear both atomically so no ghost
/// source lock remains and a single undo restores both.
#[test]
fn sampler_mod_mode_right_click_clears_dynamic_lane_depth_and_source_atomically() {
    let mut h = sampler_with_filter();
    h.eval_all(
        "(def inst (eseq.effects.panel-data/current-instrument-panel)) \
         (def sp (first (filter (lambda (p) (= (get p :name) \"speed\")) (get inst :synth)))) \
         (def sprm (eseq.effects.devices/param-of false sp)) \
         (def slane (first sprm.mod-targets)) \
         (def ssrc slane.source) \
         (def sdepth slane.depth)",
    );
    h.eval_all(
        "(let ((v eseq.effects.state/instrument-view)) \
           (do (set! v.tab 0) (set! v.mods-open true) (set! v.mod-slot 2)))",
    );
    h.shared.selected_steps.lock().unwrap().insert(3);
    h.drain_and_sync();

    // Drag speed in mods mode on step 3 -> locks both lane 1 source (= 2) and depth (= 1.5).
    h.eval_all("(eseq.effects.param-controls/param-set-control-value false sp 1.5)");
    h.drain_and_sync();
    assert_eq!(h.eval_all("sdepth.locked"), Value::Bool(true));
    assert_eq!(h.eval_all("sdepth.has-locks"), Value::Bool(true));
    assert_eq!(h.eval_all("ssrc.locked"), Value::Bool(true));
    assert_eq!(h.eval_all("ssrc.has-locks"), Value::Bool(true));
    assert_eq!(h.eval_all("sprm.has-locks"), Value::Bool(false));
    assert_eq!(
        h.eval_all("(eseq.effects.param-controls/param-plock-active? false sp)"),
        Value::Bool(true)
    );

    // Right-click opens menu and clears both depth and source p-locks together.
    assert_eq!(
        h.eval_all(
            "(eseq.effects.param-controls/open-param-plock-menu \
               (dict :col 8 :row 4 :at (dict :col 8 :row 4)) false sp)"
        ),
        Value::Bool(true)
    );
    h.eval_all("(eseq.effects.param-controls/clear-param-plocks \"all\")");
    h.drain_and_sync();
    assert_eq!(h.eval_all("sdepth.has-locks"), Value::Bool(false));
    assert_eq!(
        h.eval_all("ssrc.has-locks"),
        Value::Bool(false),
        "dynamic lane source p-lock must be cleared alongside depth"
    );

    // One undo restores both p-locks atomically.
    assert!(
        matches!(
            sequencer::app::edit::undo(&mut h.app),
            sequencer::app::history::HistoryReplay::Applied(_)
        ),
        "atomic modulation p-lock clear should be undoable"
    );
    h.drain_and_sync();
    assert_eq!(h.eval_all("sdepth.has-locks"), Value::Bool(true));
    assert_eq!(h.eval_all("ssrc.has-locks"), Value::Bool(true));
}
