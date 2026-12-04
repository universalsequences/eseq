//! Functional layout, reactive binding, and view-switching tests for the
//! Ableton-style bottom detail strip (`*detail-bar*`).

use super::*;
use eseqlisp::layout::LayoutNode;

fn find_by_debug_name<'a>(node: &'a LayoutNode, name: &str) -> Option<&'a LayoutNode> {
    if node
        .props
        .get("debug-name")
        .and_then(|v| match v {
            Value::String(s) => Some(s.as_str()),
            _ => None,
        })
        == Some(name)
    {
        return Some(node);
    }
    for child in &node.children {
        if let Some(found) = find_by_debug_name(child, name) {
            return Some(found);
        }
    }
    None
}

fn assert_finite_nonzero(rect: eseqlisp::layout::Rect, label: &str) {
    assert!(
        rect.col.is_finite()
            && rect.row.is_finite()
            && rect.width.is_finite()
            && rect.height.is_finite(),
        "{label} rect must be finite: {rect:?}"
    );
    assert!(
        rect.width > 0.5 && rect.height > 0.5,
        "{label} rect must be nonzero: {rect:?}"
    );
}

#[test]
fn metal_seq_detail_bar_mounts_lays_out_controls_and_switches_lower_panels() {
    let mut editor = full_grid_editor_for_scroll_tests();
    editor
        .runtime_mut()
        .eval_str("(eseq.seq-layout/apply-fx-layout)")
        .expect("apply startup fx layout");
    editor.refresh_runtime_side_effects();
    editor.update_tile_rects(200, 60);

    assert_eq!(
        editor.bottom_bar_buffer_name(),
        Some("*detail-bar*"),
        "detail bar should mount in the window bottom band"
    );
    let bar_id = editor
        .tile_root
        .bottom_bar_id()
        .expect("bottom bar tile id");

    let frame = eseqlisp::frame::build_tiled_render_frame_borderless(&mut editor, 200, 60);
    let bar_tile = frame
        .tiles
        .iter()
        .find(|t| t.tile_id == bar_id)
        .expect("detail bar tile present in frame");
    let layout = bar_tile
        .frame
        .widget_layout
        .as_ref()
        .expect("detail bar widget layout built");

    let hover_pill =
        find_by_debug_name(layout, "detail-bar-hover-pill").expect("hover pill node");
    assert_finite_nonzero(hover_pill.rect, "detail-bar-hover-pill");

    let clip_overview =
        find_by_debug_name(layout, "detail-bar-clip-overview").expect("clip-overview node");
    assert_eq!(clip_overview.widget_type, "clip-overview");
    assert_finite_nonzero(clip_overview.rect, "detail-bar-clip-overview");
    assert!(
        matches!(clip_overview.props.get("view-start"), Some(Value::ReactiveRef { .. })),
        "clip-overview :view-start must be a reactive #' ref"
    );
    assert!(
        matches!(clip_overview.props.get("view-duration"), Some(Value::ReactiveRef { .. })),
        "clip-overview :view-duration must be a reactive #' ref"
    );

    let fx_preview =
        find_by_debug_name(layout, "detail-bar-fx-preview").expect("fx preview node");
    assert_eq!(fx_preview.widget_type, "preview");
    assert_eq!(
        fx_preview.props.get("buffer"),
        Some(&Value::String("*fx*".to_string()))
    );
    assert_finite_nonzero(fx_preview.rect, "detail-bar-fx-preview");

    // Clicking the Clip chevron switches the lower panel to *piano-roll*.
    let clip_chevron =
        find_by_debug_name(layout, "detail-bar-clip-chevron").expect("clip chevron node");
    let clip_click = clip_chevron
        .props
        .get("on-click")
        .cloned()
        .expect("clip chevron on-click");
    editor
        .runtime_mut()
        .invoke(clip_click, vec![Value::Nil])
        .expect("invoke clip chevron");
    editor.refresh_runtime_side_effects();
    assert_eq!(
        editor
            .runtime_mut()
            .eval_str("eseq.seq-core-state/lower-panel-visible")
            .unwrap(),
        Some(Value::Bool(true))
    );
    assert_eq!(
        editor
            .runtime_mut()
            .eval_str("eseq.seq-step-tabs/lower-panel-buffer")
            .unwrap(),
        Some(Value::String("*piano-roll*".to_string()))
    );

    // Clicking the active Clip chevron again collapses the lower panel.
    let frame2 = eseqlisp::frame::build_tiled_render_frame_borderless(&mut editor, 200, 60);
    let layout2 = frame2
        .tiles
        .iter()
        .find(|t| t.tile_id == bar_id)
        .and_then(|t| t.frame.widget_layout.as_ref())
        .expect("detail bar layout after clip switch");
    let clip_click2 = find_by_debug_name(layout2, "detail-bar-clip-chevron")
        .and_then(|n| n.props.get("on-click").cloned())
        .expect("clip chevron on-click after switch");
    editor
        .runtime_mut()
        .invoke(clip_click2, vec![Value::Nil])
        .expect("collapse lower panel via active clip chevron");
    editor.refresh_runtime_side_effects();
    assert_eq!(
        editor
            .runtime_mut()
            .eval_str("eseq.seq-core-state/lower-panel-visible")
            .unwrap(),
        Some(Value::Bool(false))
    );

    // Clicking the FX chevron re-opens *fx*.
    let frame3 = eseqlisp::frame::build_tiled_render_frame_borderless(&mut editor, 200, 60);
    let layout3 = frame3
        .tiles
        .iter()
        .find(|t| t.tile_id == bar_id)
        .and_then(|t| t.frame.widget_layout.as_ref())
        .expect("detail bar layout while collapsed");
    let fx_click = find_by_debug_name(layout3, "detail-bar-fx-chevron")
        .and_then(|n| n.props.get("on-click").cloned())
        .expect("fx chevron on-click");
    editor
        .runtime_mut()
        .invoke(fx_click, vec![Value::Nil])
        .expect("reopen fx via fx chevron");
    editor.refresh_runtime_side_effects();
    assert_eq!(
        editor
            .runtime_mut()
            .eval_str("eseq.seq-core-state/lower-panel-visible")
            .unwrap(),
        Some(Value::Bool(true))
    );
    assert_eq!(
        editor
            .runtime_mut()
            .eval_str("eseq.seq-step-tabs/lower-panel-buffer")
            .unwrap(),
        Some(Value::String("*fx*".to_string()))
    );
}
