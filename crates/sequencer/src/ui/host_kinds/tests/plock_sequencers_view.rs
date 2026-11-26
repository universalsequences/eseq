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

    // 1. Cascade (graph-mode `:sequencer` + `:document`)
    h.eval("(import alez.neural.cascade)");
    let (_csc_id, csc_buf) = create_instance(&mut h, "alez/neural:cascade", "cascade");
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
        find_debug(&csc_layout, "csc-param-0").expect("csc-param-0"),
        "csc-param-0",
    );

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
