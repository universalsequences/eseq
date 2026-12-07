use std::collections::{HashMap, HashSet};
use std::time::Instant;

use super::super::text_input::selection_range as text_selection_range;
use super::super::{CellBuffer, styled_cell};
use super::super::{
    GpuCirclePrimitive, GpuCircleVisibleHalf, GpuPatchCablePrimitive, GpuPrimitive,
    GpuProportionalTextPrimitive, GpuQuadPrimitive, GpuRectPrimitive, WidgetInstance,
    WidgetViewport, ndc_bounds, ui_design_px, z_layer,
};
use crate::backend::{
    AUTOCOMPLETE_PANEL_BORDER_WIDTH_PX, AUTOCOMPLETE_PANEL_CORNER_RADIUS_PX,
    AUTOCOMPLETE_ROW_CORNER_RADIUS_PX,
};
use crate::layout::LayoutNode;
use crate::layout::{Rect, f64_to_f32};
use crate::theme;
use crate::vm::Value;

use super::comment::{
    COMMENT_FONT_SIZE, COMMENT_LINE_H, COMMENT_PAD_X, comment_caret_line_offset,
    comment_drawn_text, comment_line_origin, comment_lines_in_rect,
};
use super::display::{build_node_header_label, node_font_size, node_size_for_ports, preview};
use super::geometry::{
    connection_cable_edit_points, connection_endpoints_at, node_resize_handle_centers,
    patch_content_size, patch_input_indices, patch_input_slot_counts, patch_node_rects,
    patch_output_counts, patcher_back_button_rect, patcher_zoom, port_center_at, rect_from_points,
};
use super::load_patch_from_props;
use super::metrics::{
    AGENTIC_ANSWER_RESIZE_SECS, AGENTIC_ANSWER_TEXT_AT, AGENTIC_APPEAR_SECS,
    AGENTIC_APPEAR_START_RADIUS_PX, AGENTIC_APPEAR_START_SCALE, AGENTIC_APPEAR_TEXT_AT,
    AGENTIC_BOX_GAP, AGENTIC_CARD_BORDER_WIDTH_PX, AGENTIC_CARD_PAD_BOTTOM, AGENTIC_CARD_PAD_TOP,
    AGENTIC_CARD_PAD_X, AGENTIC_CARD_RADIUS_PX, AGENTIC_CLOSE_SECS, AGENTIC_INNER_BORDER_WIDTH_PX,
    AGENTIC_HEADER_ROW_H, AGENTIC_HEADER_TEXT_ROWS, AGENTIC_INNER_PAD_X, AGENTIC_INNER_PAD_Y,
    AGENTIC_INNER_RADIUS_PX, AGENTIC_INNER_TOP, AGENTIC_LINE_H, AGENTIC_MORPH_COLOR_SECS,
    AGENTIC_MORPH_SHAPE_SECS, AGENTIC_SEND_DIAMETER_PX,
    AGENTIC_SEND_ROW_H, AGENTIC_SPINNER_DIAMETER_PX, AGENTIC_SPINNER_GAP,
    CABLE_FEEDBACK_RADIUS_PX, CABLE_FORWARD_RADIUS_PX, CABLE_HANDLE_RADIUS_PX,
    NODE_BORDER_WIDTH_PX, NODE_CORNER_RADIUS_PX, NODE_RESIZE_HANDLE_SIZE_CELLS,
    NODE_HEIGHT, NODE_TEXT_COL_OFFSET, PATCH_ORIGIN_COL_OFFSET, PATCH_ORIGIN_ROW_OFFSET,
    PORT_INNER_DIAMETER_PX, PORT_OUTER_DIAMETER_PX,
    SEGMENTED_CABLE_CORNER_RADIUS_CELLS,
};
use super::model::{
    ArgValue, BindingTarget, ConnectionKind, InputPortRef, InputPresentation, NodeKind,
    OutputPortRef, Patch, PatchConnection, PatchNode, SourceOwner,
    connection_touches_hidden_inline_node, hidden_inline_node_ids,
};
use super::probe::{
    PROBE_NO_VALUE, ProbeAttrs, ProbeValueDisplay, format_probe_value, probe_attrs_by_node,
    probe_frame_in_instance, probe_value_display, scope_columns, scope_display_range,
};
use super::project::OperatorPortDocumentation;
use super::project::dgenlisp_operator_documentation;
use super::state::{
    AgenticBubblePose, AgenticBubbleState, AgenticBubbleTarget, AgenticMorph, AgenticBubbleButton,
    AgenticButtonKind, AlignmentGuide,
    AlignmentGuideKind, PATCHER_Z_SLOTS_PER_NODE, PatcherDragState, PatcherInteractionState,
    PatcherPanState, PatcherTextEdit, PatcherZSlot,
    get_patcher_interaction_state, get_patcher_pan_state, max_node_z_index, node_z_index,
    ordered_patch_nodes, patcher_breadcrumb, patcher_state_key,
    breadcrumb_overlay_enabled, record_rendered_patcher,
    set_patcher_pan_state, set_selected_asset_for_key, source_connection_id,
    sync_patcher_z_order, take_pending_param_focus_for_key,
};
use super::text::{
    autocomplete_symbols_for_patch, patcher_autocomplete_ghost_text,
    patcher_autocomplete_suggestions,
};
use super::text_metrics::{measured_cursor_offset, measured_text_width, wrap_measured_text};

/// The `@file`/`@default-file` reference of the selected tensor node, when
/// exactly one node is selected and it is file-backed. Feeds the sidebar's
/// asset inspector via `set_selected_asset_for_key`.
fn selected_file_asset_reference(
    patch: &Patch,
    state: &PatcherInteractionState,
) -> Option<String> {
    if state.selected_nodes.len() != 1 {
        return None;
    }
    let id = state.selected_nodes.iter().next()?;
    let node = patch.nodes.iter().find(|node| &node.id == id)?;
    if !super::model::is_tensor_options_source(node) {
        return None;
    }
    let reference = super::generate::label_attribute(&node.label, "@file")
        .or_else(|| super::generate::label_attribute(&node.label, "@default-file"))?;
    // Attribute values format as expressions, so a string reference keeps its
    // quotes; the inspector wants the bare spelling.
    let reference = reference
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
        .unwrap_or(&reference)
        .to_string();
    (!reference.is_empty()).then_some(reference)
}

/// Horizontal inset of the selected-row bar from the panel edge, in cells.
const AUTOCOMPLETE_ROW_INSET_CELLS: f32 = 0.22;
const PATCHER_TOOLTIP_CORNER_RADIUS_PX: f32 = 5.0;
const PATCHER_OVERLAY_Z: i32 = 1_000_000;

pub(super) fn render_tui(props: &HashMap<String, Value>, rect: Rect, buf: &mut CellBuffer) {
    for row_offset in 0..rect.height.round() as u16 {
        for col_offset in 0..rect.width.round() as u16 {
            let row = rect.row.round() as u16 + row_offset;
            let col = rect.col.round() as u16 + col_offset;
            buf.set(
                row,
                col,
                styled_cell(' ', theme::PATCHER_TEXT(), Some(theme::PATCHER_BG())),
            );
        }
    }
    let title = match load_patch_from_props(props) {
        Ok((path, patch)) => format!(
            "patcher {}  nodes:{}  cables:{}",
            path.display(),
            patch.nodes.len(),
            patch.connections.len()
        ),
        Err(error) => format!("patcher error: {error}"),
    };
    for (idx, ch) in title.chars().take(rect.width as usize).enumerate() {
        buf.set(
            rect.row.round() as u16,
            rect.col.round() as u16 + idx as u16,
            styled_cell(ch, theme::PATCHER_NODE_TEXT(), Some(theme::PATCHER_BG())),
        );
    }
}

pub(super) fn build_primitives_for_patcher(
    node: &LayoutNode,
    viewport: WidgetViewport,
) -> Vec<GpuPrimitive> {
    let mut prims = Vec::new();
    // A patcher may occupy only part of a tile (for example beside an
    // inspector pane). Its cables and panned nodes must not paint across
    // sibling widgets merely because the tile-level scissor is wider.
    prims.push(GpuPrimitive::PushClipRect(node.rect));
    prims.push(GpuPrimitive::Rect(GpuRectPrimitive {
        rect: node.rect,
        color: theme::PATCHER_BG(),
    }));
    let key = patcher_state_key(node);
    let mut pan_state = get_patcher_pan_state(key);
    let pan_uninitialized = pan_state.content_width == 0.0 && pan_state.content_height == 0.0;
    if pan_uninitialized {
        if let Some(initial_zoom) = patcher_initial_zoom(&node.props) {
            pan_state.zoom = initial_zoom;
        }
    }
    pan_state.viewport_width = node.rect.width;
    pan_state.viewport_height = node.rect.height;

    let mut interaction_state = get_patcher_interaction_state(key);
    let loaded =
        super::load_materialized_patch_for_props(key, &node.props, &interaction_state);
    match loaded {
        Ok((path, root_patch, materialized_patch, view_key)) => {
            record_rendered_patcher(&path, key);
            let mut patch = (*materialized_patch).clone();
            // Derived, never stored: the latest compile's failed form marks its
            // node (spec §5) until a newer result lands or the node is edited.
            super::shapes::apply_compile_failure_diagnostic(&path, &view_key, &mut patch);
            let autocomplete_macros =
                super::autocomplete_macros_for_patch(&node.props, Some(&patch));
            sync_patcher_z_order(&mut interaction_state, &view_key, &patch);
            // Jev ghost cables follow the selection, and the render pass is
            // the one place that sees every way the selection can change
            // (click, marquee, paste, keyboard) with the effective patch.
            {
                let snapshot = interaction_state.clone();
                let subject_for = |node_id: &str| -> Option<super::state::ConnectSubject> {
                    let patch_node = patch.nodes.iter().find(|node| node.id == node_id)?;
                    Some(if patch_node.kind == NodeKind::MacroInstance {
                        let macro_name = patch_node.op.clone();
                        let params =
                            super::resolve_macro_params(&root_patch, &snapshot, &macro_name);
                        let source = super::resolve_macro_source(&path, &snapshot, &macro_name)
                            .unwrap_or_default();
                        super::state::ConnectSubject::Macro {
                            name: macro_name,
                            params,
                            source,
                        }
                    } else {
                        super::state::ConnectSubject::Operator {
                            op: patch_node.op.clone(),
                        }
                    })
                };
                if super::jev::sync_for_render(
                    key,
                    &mut interaction_state,
                    &patch,
                    &view_key,
                    subject_for,
                ) {
                    super::state::set_patcher_interaction_state_without_history(
                        key,
                        interaction_state.clone(),
                    );
                }
            }
            let mut pending_focus_center: Option<(f32, f32)> = None;
            if let Some(param_name) = take_pending_param_focus_for_key(key) {
                if let Some(target_node) = patch.nodes.iter().find(|n| {
                    n.kind == NodeKind::Param
                        && n.param
                            .as_ref()
                            .map(|p| p.name.as_str() == param_name.as_str())
                            .unwrap_or(false)
                }) {
                    interaction_state.selected_nodes.clear();
                    interaction_state.selected_nodes.insert(target_node.id.clone());
                    interaction_state.selected_cable = None;
                    super::state::set_patcher_interaction_state_without_history(
                        key,
                        interaction_state.clone(),
                    );
                    let input_indices = patch_input_indices(&patch);
                    let input_slots = patch_input_slot_counts(&patch, &input_indices);
                    let output_counts = patch_output_counts(&patch);
                    let (w, h) = node_size_for_ports(
                        target_node,
                        input_slots.get(&target_node.id).copied().unwrap_or(0),
                        output_counts.get(&target_node.id).copied().unwrap_or(0),
                    );
                    pending_focus_center = Some((
                        target_node.position.0 + w * 0.5,
                        target_node.position.1 + h * 0.5,
                    ));
                }
            }
            // Mirror selection and file-backed tensor into the sidebar only
            // when no drag is in progress (matching `jev::sync_for_render`) so
            // grabbing/dragging a node never triggers a reactive sidebar
            // relayout mid-gesture.
            if interaction_state.drag.is_none() {
                set_selected_asset_for_key(
                    key,
                    selected_file_asset_reference(&patch, &interaction_state),
                );
                super::inspector::mirror_selection(key, node, &patch, &interaction_state);
            }
            let content_size = patch_content_size(&patch);
            if pan_uninitialized && patcher_fit_enabled(&node.props) {
                pan_state.zoom = fit_zoom(content_size, node.rect);
                pan_state.offset_x = 0.0;
                pan_state.offset_y = 0.0;
            }
            let zoom = patcher_zoom(&pan_state);
            pan_state.content_width = (content_size.0 * zoom).max(node.rect.width);
            pan_state.content_height = (content_size.1 * zoom).max(node.rect.height);
            if let Some((cx, cy)) = pending_focus_center {
                pan_state.offset_x = PATCH_ORIGIN_COL_OFFSET + cx * zoom - node.rect.width * 0.5;
                pan_state.offset_y = PATCH_ORIGIN_ROW_OFFSET + cy * zoom - node.rect.height * 0.5;
            }
            set_patcher_pan_state(key, pan_state.clone());
            pan_state = get_patcher_pan_state(key);
            draw_patch_with_view_key(
                &mut prims,
                &patch,
                node.rect,
                viewport,
                &pan_state,
                &interaction_state,
                &view_key,
                &autocomplete_macros,
                Some(path.to_string_lossy().as_ref()),
                &super::unforked_library_macro_names(&root_patch, &interaction_state),
            );
            let mut ghost_prims = Vec::new();
            let mut ghost_chip_prims = Vec::new();
            let ghost_hits = draw_jev_ghosts(
                &mut ghost_prims,
                &mut ghost_chip_prims,
                &patch,
                node.rect,
                viewport,
                &pan_state,
                &interaction_state,
            );
            push_z_layered(&mut prims, PATCHER_OVERLAY_Z + 30, ghost_prims);
            // The Connect / × chips float over everything, bubbles included:
            // they are the one thing the user is about to click.
            push_z_layered(&mut prims, PATCHER_OVERLAY_Z + 110, ghost_chip_prims);
            super::jev::set_overlay_hits(key, ghost_hits);
            let mut bubble_prims = Vec::new();
            draw_agentic_bubbles(
                &mut bubble_prims,
                &patch,
                node.rect,
                viewport,
                &pan_state,
                &interaction_state,
                super::patcher_agent_model_from_props(&node.props).as_deref(),
            );
            push_z_layered(&mut prims, PATCHER_OVERLAY_Z + 100, bubble_prims);
            let mut marquee_prims = Vec::new();
            push_marquee(&mut marquee_prims, node.rect, viewport, &interaction_state);
            push_z_layered(&mut prims, PATCHER_OVERLAY_Z + 40, marquee_prims);
            let mut chrome_overlay_prims = Vec::new();
            // A host that shows the breadcrumb itself (the patch toolbar)
            // suppresses the canvas copy and its back button.
            if breadcrumb_overlay_enabled(node) {
                push_back_button(
                    &mut chrome_overlay_prims,
                    node.rect,
                    viewport,
                    &interaction_state,
                );
                chrome_overlay_prims.push(GpuPrimitive::ProportionalText(
                    GpuProportionalTextPrimitive {
                        row: node.rect.row + 0.7,
                        col: if interaction_state.active_macro.is_some() {
                            node.rect.col + 3.2
                        } else {
                            node.rect.col + 1.0
                        },
                        align_width: if interaction_state.active_macro.is_some() {
                            node.rect.width - 4.2
                        } else {
                            node.rect.width - 2.0
                        },
                        h_align: 0.0,
                        text: format!("{}", patcher_breadcrumb(&path, &interaction_state)),
                        font_size: 12.0,
                        scale: 1.0,
                        fg: theme::PATCHER_TEXT_MUTED(),
                        bg: crate::backend::Color::rgba(0.0, 0.0, 0.0, 0.0),
                        face: crate::ui::glyph_atlas::TextFace::Regular,
                        fade_width: 0.0,
                    },
                ));
            }
            if !patch.diagnostics.is_empty() {
                chrome_overlay_prims.push(GpuPrimitive::ProportionalText(
                    GpuProportionalTextPrimitive {
                        row: node.rect.row + node.rect.height - 1.7,
                        col: node.rect.col + 1.0,
                        align_width: node.rect.width - 2.0,
                        h_align: 0.0,
                        text: format!(
                            "{} unsupported form(s) rendered as code islands",
                            patch.diagnostics.len()
                        ),
                        font_size: 11.0,
                        scale: 1.0,
                        fg: theme::PATCHER_ERROR(),
                        bg: crate::backend::Color::rgba(0.0, 0.0, 0.0, 0.0),
                        face: crate::ui::glyph_atlas::TextFace::Regular,
                        fade_width: 0.0,
                    },
                ));
            }
            push_z_layered(&mut prims, PATCHER_OVERLAY_Z + 50, chrome_overlay_prims);
        }
        Err(error) => {
            prims.push(GpuPrimitive::ProportionalText(
                GpuProportionalTextPrimitive {
                    row: node.rect.row + 2.0,
                    col: node.rect.col + 2.0,
                    align_width: node.rect.width - 4.0,
                    h_align: 0.0,
                    text: error,
                    font_size: 13.0,
                    scale: 1.0,
                    fg: theme::PATCHER_ERROR(),
                    bg: crate::backend::Color::rgba(0.0, 0.0, 0.0, 0.0),
                    face: crate::ui::glyph_atlas::TextFace::Regular,
                    fade_width: 0.0,
                },
            ));
        }
    }
    prims.push(GpuPrimitive::PopClipRect);
    prims
}

fn patcher_initial_zoom(props: &HashMap<String, Value>) -> Option<f32> {
    let Some(Value::Number(zoom)) = props.get("initial-zoom") else {
        return None;
    };
    let zoom = f64_to_f32(*zoom);
    (zoom.is_finite() && zoom > 0.0).then_some(zoom)
}

fn patcher_fit_enabled(props: &HashMap<String, Value>) -> bool {
    !matches!(props.get("fit"), Some(Value::Nil) | None)
}

fn fit_zoom(content_size: (f32, f32), rect: Rect) -> f32 {
    let width_zoom = rect.width / content_size.0.max(1.0);
    let height_zoom = rect.height / content_size.1.max(1.0);
    width_zoom.min(height_zoom).clamp(0.05, 2.5)
}

fn push_marquee(
    prims: &mut Vec<GpuPrimitive>,
    _rect: Rect,
    _viewport: WidgetViewport,
    interaction_state: &PatcherInteractionState,
) {
    let Some(PatcherDragState::Marquee {
        start_col,
        start_row,
        current_col,
        current_row,
        ..
    }) = &interaction_state.drag
    else {
        return;
    };
    let marquee = rect_from_points(*start_col, *start_row, *current_col, *current_row);
    if marquee.width < 0.05 || marquee.height < 0.05 {
        return;
    }
    let fill = theme::PATCHER_MARQUEE_FILL();
    let border = theme::PATCHER_MARQUEE_BORDER();
    prims.push(GpuPrimitive::Quad(GpuQuadPrimitive {
        x: marquee.col,
        y: marquee.row,
        width: marquee.width,
        height: marquee.height,
        color: fill,
    }));
    let thickness = 0.08;
    prims.push(GpuPrimitive::Quad(GpuQuadPrimitive {
        x: marquee.col,
        y: marquee.row,
        width: marquee.width,
        height: thickness,
        color: border,
    }));
    prims.push(GpuPrimitive::Quad(GpuQuadPrimitive {
        x: marquee.col,
        y: marquee.row + marquee.height - thickness,
        width: marquee.width,
        height: thickness,
        color: border,
    }));
    prims.push(GpuPrimitive::Quad(GpuQuadPrimitive {
        x: marquee.col,
        y: marquee.row,
        width: thickness,
        height: marquee.height,
        color: border,
    }));
    prims.push(GpuPrimitive::Quad(GpuQuadPrimitive {
        x: marquee.col + marquee.width - thickness,
        y: marquee.row,
        width: thickness,
        height: marquee.height,
        color: border,
    }));
}

fn draw_agentic_bubbles(
    prims: &mut Vec<GpuPrimitive>,
    patch: &Patch,
    rect: Rect,
    viewport: WidgetViewport,
    pan_state: &PatcherPanState,
    interaction_state: &PatcherInteractionState,
    agent_model: Option<&str>,
) {
    if interaction_state.agentic_bubbles.is_empty() {
        return;
    }
    let origin = super::geometry::patcher_origin(rect, pan_state);
    let zoom = patcher_zoom(pan_state);
    let node_rects = patch_node_rects(patch, rect, pan_state);
    let mut poses = HashMap::new();
    let mut send_buttons: Vec<AgenticBubbleButton> = Vec::new();
    for bubble in interaction_state.agentic_bubbles.values() {
        let (mut x, y) = match &bubble.target {
            AgenticBubbleTarget::EditMacro {
                instance_node_id, ..
            }
            | AgenticBubbleTarget::ConnectNode {
                instance_node_id, ..
            } => node_rects
                .get(instance_node_id)
                .map(|node_rect| (node_rect.col, node_rect.row))
                .unwrap_or_else(|| {
                    (
                        origin.0 + bubble.position.0 * zoom,
                        origin.1 + bubble.position.1 * zoom,
                    )
                }),
            AgenticBubbleTarget::CreateMacro => (
                origin.0 + bubble.position.0 * zoom,
                origin.1 + bubble.position.1 * zoom,
            ),
        };
        if bubble.close_finished() {
            continue;
        }
        let max_visible_width = (rect.width - 1.0).max(8.0);
        let right_edge = rect.col + rect.width - 0.5;
        // A bubble bound to a macro carries that macro's name on its header row,
        // so it is sized to hold the name outright where it can; only names past
        // the answer-box width are truncated to what is left.
        // A chip only shows on an editable bubble, so only that state pays for
        // the width it needs.
        let chip_model = matches!(bubble.state, AgenticBubbleState::Editing)
            .then_some(agent_model)
            .flatten();
        let pending_width_cells = (AGENTIC_PENDING_WIDTH_CELLS
            + bubble
                .bound_macro_name()
                .map(header_macro_name_reservation_cells)
                .unwrap_or(0.0)
            + chip_model
                .map(header_model_chip_reservation_cells)
                .unwrap_or(0.0))
        .min(AGENTIC_ANSWER_WIDTH_CELLS);
        // The inset box is sized to exactly the lines it holds, so a bubble
        // opens one line tall and grows a line at a time as the prompt wraps.
        // There is deliberately no minimum height: a floor would make the first
        // few lines land in a box that does not move.
        let composer_box_rows =
            |line_count: usize, send: bool| -> f32 {
                AGENTIC_INNER_PAD_Y * 2.0
                    + line_count as f32 * AGENTIC_LINE_H
                    + if send { AGENTIC_SEND_ROW_H } else { 0.0 }
            };
        // Card size for a given layout, in cells. Returns `None` only when the
        // text has not been measured on this thread yet.
        // `footer` is the composer box drawn under a settled answer; it takes
        // part in the size so the card grows into it rather than clipping it.
        let sized = |width_cells: f32,
                     text: &str,
                     send: bool,
                     footer: Option<&str>|
         -> Option<(f32, f32, Vec<_>, Vec<_>)> {
            let width = (width_cells * zoom).min(max_visible_width);
            let text_width =
                (width - 2.0 * (AGENTIC_CARD_PAD_X + AGENTIC_INNER_PAD_X) * zoom).max(1.0);
            let lines = wrap_agentic_prompt_lines(text, text_width / zoom)?;
            // An unmeasured composer box is dropped rather than failing the
            // whole layout: the answer itself still has to render.
            let footer_lines = footer
                .and_then(|footer| wrap_agentic_prompt_lines(footer, text_width / zoom))
                .unwrap_or_default();
            let footer_rows = if footer_lines.is_empty() {
                0.0
            } else {
                AGENTIC_BOX_GAP + composer_box_rows(footer_lines.len(), true)
            };
            let height = (AGENTIC_INNER_TOP
                + composer_box_rows(lines.len(), send)
                + footer_rows
                + AGENTIC_CARD_PAD_BOTTOM)
                * zoom;
            Some((width, height, lines, footer_lines))
        };
        let pending_text = bubble.prompt_text();
        let follow_up_text = bubble.follow_up_text();
        // Only a box you can type into carries a send chevron, and it needs the
        // row reserved for it at sizing time.
        let body_has_send = matches!(bubble.state, AgenticBubbleState::Editing);
        // An arriving answer eases from the pending spinner's box into the
        // wider answer box rather than snapping between the two layouts.
        let answer_resize = match &bubble.state {
            AgenticBubbleState::Answer { text, answered_at } => {
                let progress = (answered_at.elapsed().as_secs_f32() / AGENTIC_ANSWER_RESIZE_SECS)
                    .clamp(0.0, 1.0);
                Some((text.clone(), progress))
            }
            _ => None,
        };
        let (width, height, prompt_lines, follow_up_lines) = match &answer_resize {
            Some((answer, progress)) => {
                // The answer text can reach us before the measure pass that
                // caches its glyph widths. Hold the pending box for that frame
                // rather than blinking the whole bubble out of existence.
                match (
                    sized(
                        AGENTIC_ANSWER_WIDTH_CELLS,
                        answer,
                        false,
                        Some(&follow_up_text),
                    ),
                    sized(pending_width_cells, &pending_text, false, None),
                ) {
                    (
                        Some((to_w, to_h, to_lines, to_footer)),
                        Some((from_w, from_h, from_lines, _)),
                    ) => {
                        let t = ease_out_cubic(*progress);
                        // The prompt stays up while the box grows; the answer
                        // and its follow-up box swap in once there is room.
                        let settled = *progress >= AGENTIC_ANSWER_TEXT_AT;
                        (
                            lerp(from_w, to_w, t),
                            lerp(from_h, to_h, t),
                            if settled { to_lines } else { from_lines },
                            if settled { to_footer } else { Vec::new() },
                        )
                    }
                    (Some(answer_layout), None) => answer_layout,
                    (None, Some(pending_layout)) => pending_layout,
                    (None, None) => continue,
                }
            }
            None => match sized(pending_width_cells, &pending_text, body_has_send, None) {
                Some(layout) => layout,
                None => continue,
            },
        };
        x = x.min(right_edge - width).max(rect.col + 0.5);
        let text_width = (width - 2.0 * (AGENTIC_CARD_PAD_X + AGENTIC_INNER_PAD_X) * zoom).max(1.0);
        let header_width = (width - 2.0 * AGENTIC_CARD_PAD_X * zoom).max(1.0);
        // The card surface is the same in every state: nothing about a bubble
        // working, or having answered, justifies restaining a box this large.
        // What the state changes is the spinner, the status word, and how much
        // the hairline is lifted out of the canvas.
        let (fill, border, status) = match &bubble.state {
            // An unbound cmd+k is a request for a new macro and says so; a bound
            // one is a question about the macro already named on the right of
            // the same row, where "prompt" is the honest label.
            AgenticBubbleState::Editing => (
                theme::PATCHER_AGENTIC_CARD_BG(),
                theme::PATCHER_AGENTIC_CARD_BORDER_ACTIVE(),
                match bubble.target {
                    AgenticBubbleTarget::CreateMacro => "macro builder",
                    _ => "prompt",
                },
            ),
            AgenticBubbleState::Pending { .. } => (
                theme::PATCHER_AGENTIC_CARD_BG(),
                theme::PATCHER_AGENTIC_CARD_BORDER_ACTIVE(),
                "working",
            ),
            AgenticBubbleState::Error { .. } => (
                theme::PATCHER_AGENTIC_CARD_ERROR_BG(),
                theme::PATCHER_ERROR(),
                "error",
            ),
            AgenticBubbleState::Answer { .. } => (
                theme::PATCHER_AGENTIC_CARD_BG(),
                theme::PATCHER_AGENTIC_CARD_BORDER(),
                "answer",
            ),
        };
        let bubble_rect = Rect {
            col: x,
            row: y,
            width,
            height,
        };
        // Drawn through the node shader at a square corner radius (rather than
        // as flat quads) so that a completing bubble and its node are the same
        // primitive, and the morph only has to interpolate uniforms.
        let scaled = match bubble.closing_at {
            Some(closing_at) => {
                match agentic_close_chrome(closing_at, bubble_rect, fill, border, viewport, zoom) {
                    Some(closing) => closing,
                    // Guarded by `close_finished` above; nothing left to draw.
                    None => continue,
                }
            }
            None => {
                agentic_appear_chrome(bubble.created_at, bubble_rect, fill, border, viewport, zoom)
                    .unwrap_or((
                        bubble_rect,
                        agentic_card_corner_radius(bubble_rect, viewport, zoom),
                        fill,
                        border,
                        true,
                    ))
            }
        };
        let (appear_rect, appear_corner, appear_fill, appear_border, text_visible) = scaled;
        push_node_chrome_with_corner(
            prims,
            appear_rect,
            appear_fill,
            appear_border,
            viewport,
            AGENTIC_CARD_BORDER_WIDTH_PX * zoom,
            appear_corner,
            AGENTIC_CARD_FLATNESS,
        );
        // Recorded at the settled rect, so a completion morph starting mid
        // grow-in would still hand off from the bubble's real geometry.
        poses.insert(
            bubble.id.clone(),
            AgenticBubblePose {
                model_rect: (
                    (x - origin.0) / zoom,
                    (y - origin.1) / zoom,
                    width / zoom,
                    height / zoom,
                ),
                fill: fill.to_rgba(),
                border: border.to_rgba(),
            },
        );
        let detail = match &bubble.state {
            AgenticBubbleState::Pending { .. } => bubble
                .elapsed()
                .map(|elapsed| format!("{}  {:.1}s", status, elapsed.as_secs_f32()))
                .unwrap_or_else(|| status.to_string()),
            AgenticBubbleState::Error { summary, .. } => format!("{status}: {summary}"),
            AgenticBubbleState::Answer { .. } => status.to_string(),
            AgenticBubbleState::Editing => status.to_string(),
        };
        if !text_visible {
            continue;
        }
        // The header sits on the card itself, above the inset box — the status
        // on the left behind its spinner slot, the bound macro name on the
        // right. Both are muted: the header labels the box, it does not compete
        // with it.
        let header_row = y + AGENTIC_CARD_PAD_TOP * zoom;
        // The row is sized to the spinner, so the text is centred in it rather
        // than hung off its top edge.
        let header_text_row =
            header_row + (AGENTIC_HEADER_ROW_H - AGENTIC_HEADER_TEXT_ROWS) * 0.5 * zoom;
        let header_middle = header_row + AGENTIC_HEADER_ROW_H * 0.5 * zoom;
        let header_left = x + AGENTIC_CARD_PAD_X * zoom;
        let pending = matches!(bubble.state, AgenticBubbleState::Pending { .. });
        // The spinner's own width, in cells, plus the gap after it.
        let spinner_slot = ui_design_px(AGENTIC_SPINNER_DIAMETER_PX) * zoom
            / viewport.cell_w.max(0.001)
            + AGENTIC_SPINNER_GAP * zoom;
        let (status_left, status_width) = if pending {
            push_agentic_spinner(
                prims,
                header_left,
                header_middle,
                viewport,
                zoom,
                viewport.time_seconds,
            );
            (
                header_left + spinner_slot,
                (header_width - spinner_slot).max(1.0),
            )
        } else {
            (header_left, header_width)
        };
        // The status and the bound macro name share one header row from opposite
        // edges, so the name has to yield whatever the status leaves — including
        // the elapsed counter, which widens as the run goes on, and the spinner
        // slot ahead of it.
        let detail_width = approx_text_width_cells(&detail, AGENTIC_HEADER_FONT_SIZE)
            + if pending { spinner_slot / zoom } else { 0.0 };
        prims.push(GpuPrimitive::ProportionalText(
            GpuProportionalTextPrimitive {
                row: header_text_row,
                col: status_left,
                align_width: status_width,
                h_align: 0.0,
                text: detail,
                font_size: AGENTIC_HEADER_FONT_SIZE,
                scale: zoom,
                fg: theme::PATCHER_AGENTIC_HEADER_TEXT(),
                bg: crate::backend::Color::rgba(0.0, 0.0, 0.0, 0.0),
                face: crate::ui::glyph_atlas::TextFace::Regular,
                fade_width: 0.0,
            },
        ));
        // The model chip sits immediately after the status, on the left: the
        // right of the row already belongs to the bound macro name, and the two
        // would collide on a bubble that has both. Only shown while the prompt
        // is editable, which is when changing the model still changes anything.
        if let Some(model) = chip_model {
            // `detail_width` is the status' unscaled width, already measured
            // for the macro-name budget below.
            let chip_left = status_left
                + (detail_width * AGENTIC_HEADER_WIDTH_SAFETY + AGENTIC_HEADER_GAP_CELLS) * zoom;
            let chip_room = (header_left + header_width - chip_left) / zoom;
            if let Some(chip) = push_agentic_model_chip(
                prims,
                model,
                chip_left,
                header_row,
                chip_room,
                viewport,
                zoom,
            ) {
                send_buttons.push(AgenticBubbleButton {
                    bubble_id: bubble.id.clone(),
                    kind: AgenticButtonKind::ChooseModel,
                    rect: rect_tuple(chip),
                });
            }
        }
        // A bubble opened on a selected macro is scoped to it. Name that macro
        // on the header line so it is obvious the prompt is about that node and
        // not the patch at large.
        if let Some(macro_name) = bubble.bound_macro_name() {
            // `header_width` is scaled; the width helpers work in unscaled cells.
            let available = (header_width / zoom
                - (detail_width
                    + approx_text_width_cells(
                        AGENTIC_HEADER_MACRO_PREFIX,
                        AGENTIC_HEADER_FONT_SIZE,
                    ))
                    * AGENTIC_HEADER_WIDTH_SAFETY
                - AGENTIC_HEADER_GAP_CELLS)
                / AGENTIC_HEADER_WIDTH_SAFETY;
            if let Some(fitted) =
                truncated_to_width_cells(macro_name, AGENTIC_HEADER_FONT_SIZE, available)
            {
                prims.push(GpuPrimitive::ProportionalText(
                    GpuProportionalTextPrimitive {
                        row: header_text_row,
                        col: header_left,
                        align_width: header_width,
                        h_align: 1.0,
                        text: format!("{AGENTIC_HEADER_MACRO_PREFIX}{fitted}"),
                        font_size: AGENTIC_HEADER_FONT_SIZE,
                        scale: zoom,
                        fg: theme::PATCHER_AGENTIC_HEADER_TEXT(),
                        bg: crate::backend::Color::rgba(0.0, 0.0, 0.0, 0.0),
                        face: crate::ui::glyph_atlas::TextFace::Regular,
                        fade_width: 0.0,
                    },
                ));
            }
        }
        let body_line_count = prompt_lines.len();
        let body_rect = Rect {
            col: header_left,
            row: y + AGENTIC_INNER_TOP * zoom,
            width: header_width,
            height: composer_box_rows(body_line_count, body_has_send) * zoom,
        };
        push_agentic_inner_box(prims, body_rect, viewport, zoom);
        // A placeholder is not content — it is an instruction, and reads as one
        // only if it is dimmer than what the user goes on to type.
        let body_fg = if bubble.prompt.trim().is_empty() && !matches!(
            bubble.state,
            AgenticBubbleState::Answer { .. } | AgenticBubbleState::Error { .. }
        ) {
            theme::PATCHER_AGENTIC_PLACEHOLDER_TEXT()
        } else {
            theme::PATCHER_AGENTIC_BODY_TEXT()
        };
        let text_left = header_left + AGENTIC_INNER_PAD_X * zoom;
        let body_top = body_rect.row + AGENTIC_INNER_PAD_Y * zoom;
        for (line_index, prompt_line) in prompt_lines.into_iter().enumerate() {
            prims.push(GpuPrimitive::ProportionalText(
                GpuProportionalTextPrimitive {
                    row: body_top + line_index as f32 * AGENTIC_LINE_H * zoom,
                    col: text_left,
                    align_width: text_width,
                    h_align: 0.0,
                    text: prompt_line.text,
                    font_size: 13.0,
                    scale: zoom,
                    fg: body_fg,
                    bg: crate::backend::Color::rgba(0.0, 0.0, 0.0, 0.0),
                    face: crate::ui::glyph_atlas::TextFace::Regular,
                    fade_width: 0.0,
                },
            ));
        }
        if matches!(bubble.state, AgenticBubbleState::Editing) {
            push_agentic_bubble_cursor(prims, bubble, text_left, body_top, text_width, zoom);
        }
        if body_has_send {
            send_buttons.push(AgenticBubbleButton {
                bubble_id: bubble.id.clone(),
                kind: AgenticButtonKind::SendPrompt,
                rect: rect_tuple(push_agentic_send_chevron(prims, body_rect, viewport, zoom)),
            });
        }
        if !follow_up_lines.is_empty() {
            push_agentic_follow_up(
                prims,
                bubble,
                &follow_up_lines,
                body_rect,
                text_width,
                viewport,
                zoom,
                &mut send_buttons,
            );
        }
    }
    // Rebuilt wholesale each frame, which also prunes bubbles that have gone.
    super::state::set_agentic_bubble_poses(poses);
    super::state::set_agentic_bubble_buttons(send_buttons);
}

fn rect_tuple(rect: Rect) -> (f32, f32, f32, f32) {
    (rect.col, rect.row, rect.width, rect.height)
}

fn push_agentic_bubble_cursor(
    prims: &mut Vec<GpuPrimitive>,
    bubble: &super::state::AgenticBubble,
    text_left: f32,
    body_top: f32,
    text_width: f32,
    zoom: f32,
) {
    let cursor_pos = bubble
        .text_state
        .cursor_pos
        .min(bubble.prompt.chars().count());
    let Some(lines) = wrap_agentic_prompt_lines(&bubble.prompt, text_width / zoom) else {
        return;
    };
    let cursor_line_index = lines
        .iter()
        .position(|line| cursor_pos >= line.start && cursor_pos <= line.end)
        .unwrap_or_else(|| lines.len().saturating_sub(1));
    let line_start = lines
        .get(cursor_line_index)
        .map(|line| line.start)
        .unwrap_or(0);
    let Some(cursor_before_line) = measured_cursor_offset(&bubble.prompt, 13.0, line_start) else {
        return;
    };
    let Some(cursor_before_prompt) = measured_cursor_offset(&bubble.prompt, 13.0, cursor_pos)
    else {
        return;
    };
    let cursor_x = text_left + (cursor_before_prompt - cursor_before_line).max(0.0) * zoom;
    prims.push(GpuPrimitive::ForegroundRect(GpuRectPrimitive {
        rect: Rect {
            row: body_top + (cursor_line_index as f32 * AGENTIC_LINE_H - 0.12) * zoom,
            col: cursor_x,
            width: 0.08 * zoom,
            height: 1.15 * zoom,
        },
        color: theme::PATCHER_EDIT_CURSOR(),
    }));
}

/// The follow-up composer under a settled answer: a second inset box carrying
/// the typed text (or its placeholder), a caret and a send chevron, so the
/// bubble reads as a conversation that is still open rather than a finished
/// card. `body_rect` is the answer box it sits under.
#[allow(clippy::too_many_arguments)]
fn push_agentic_follow_up(
    prims: &mut Vec<GpuPrimitive>,
    bubble: &super::state::AgenticBubble,
    lines: &[super::text_metrics::MeasuredLine],
    body_rect: Rect,
    text_width: f32,
    viewport: WidgetViewport,
    zoom: f32,
    send_buttons: &mut Vec<AgenticBubbleButton>,
) {
    let composer_rect = Rect {
        col: body_rect.col,
        row: body_rect.row + body_rect.height + AGENTIC_BOX_GAP * zoom,
        width: body_rect.width,
        height: (AGENTIC_INNER_PAD_Y * 2.0
            + lines.len() as f32 * AGENTIC_LINE_H
            + AGENTIC_SEND_ROW_H)
            * zoom,
    };
    push_agentic_inner_box(prims, composer_rect, viewport, zoom);
    let placeholder = bubble.follow_up_is_placeholder();
    let fg = if placeholder {
        theme::PATCHER_AGENTIC_PLACEHOLDER_TEXT()
    } else {
        theme::PATCHER_AGENTIC_BODY_TEXT()
    };
    let text_left = composer_rect.col + AGENTIC_INNER_PAD_X * zoom;
    let first_row = composer_rect.row + AGENTIC_INNER_PAD_Y * zoom;
    for (line_index, line) in lines.iter().enumerate() {
        prims.push(GpuPrimitive::ProportionalText(
            GpuProportionalTextPrimitive {
                row: first_row + line_index as f32 * AGENTIC_LINE_H * zoom,
                col: text_left,
                align_width: text_width,
                h_align: 0.0,
                text: line.text.clone(),
                font_size: 13.0,
                scale: zoom,
                fg,
                bg: crate::backend::Color::rgba(0.0, 0.0, 0.0, 0.0),
                face: crate::ui::glyph_atlas::TextFace::Regular,
                fade_width: 0.0,
            },
        ));
    }
    send_buttons.push(AgenticBubbleButton {
        bubble_id: bubble.id.clone(),
        kind: AgenticButtonKind::SendFollowUp,
        rect: rect_tuple(push_agentic_send_chevron(
            prims,
            composer_rect,
            viewport,
            zoom,
        )),
    });
    // The caret sits at the composer's cursor, or at its left edge while the
    // placeholder is showing, so the box is visibly ready for typing.
    let cursor_pos = bubble
        .follow_up_text_state
        .cursor_pos
        .min(bubble.follow_up.chars().count());
    let (cursor_line_index, cursor_offset) = if placeholder {
        (0, 0.0)
    } else {
        let line_index = lines
            .iter()
            .position(|line| cursor_pos >= line.start && cursor_pos <= line.end)
            .unwrap_or_else(|| lines.len().saturating_sub(1));
        let line_start = lines.get(line_index).map(|line| line.start).unwrap_or(0);
        let Some(before_line) = measured_cursor_offset(&bubble.follow_up, 13.0, line_start) else {
            return;
        };
        let Some(before_cursor) = measured_cursor_offset(&bubble.follow_up, 13.0, cursor_pos)
        else {
            return;
        };
        (line_index, (before_cursor - before_line).max(0.0))
    };
    prims.push(GpuPrimitive::ForegroundRect(GpuRectPrimitive {
        rect: Rect {
            row: first_row + (cursor_line_index as f32 * AGENTIC_LINE_H - 0.12) * zoom,
            col: text_left + cursor_offset * zoom,
            width: 0.08 * zoom,
            height: 1.15 * zoom,
        },
        color: theme::PATCHER_EDIT_CURSOR(),
    }));
}

// Every bubble colour is a theme slot (`patcher_agentic_*` in ui/theme.rs), so
// the card can be tuned from themes.lisp like the node colours are. Two things
// to know when tuning the card's own border:
//
//   * The `patcher-node` shader lights what it is given, so the value that
//     lands is brighter than the one authored — though far less so now that the
//     card draws at `AGENTIC_CARD_FLATNESS`, which dials that lighting out.
//   * That shader takes the card's alpha as `max(border.a, fill.a)`, so
//     lowering only the border's alpha will not fade it. Dim it in RGB.

/// One of the inset text boxes on a bubble card.
fn push_agentic_inner_box(
    prims: &mut Vec<GpuPrimitive>,
    rect: Rect,
    viewport: WidgetViewport,
    zoom: f32,
) {
    push_flat_panel_chrome(
        prims,
        rect,
        theme::PATCHER_AGENTIC_BOX_BG(),
        theme::PATCHER_AGENTIC_BOX_BORDER(),
        viewport,
        zoom,
        ui_design_px(AGENTIC_INNER_RADIUS_PX),
        AGENTIC_INNER_BORDER_WIDTH_PX * zoom,
    );
}

/// A ring of dots whose brightness rotates, drawn in the header's spinner slot.
///
/// This replaces pulsing the whole card: a large surface strobing at a few Hz
/// competes with everything else on the canvas, where a small constant-area
/// spinner is legible when looked at and ignorable when not.
fn push_agentic_spinner(
    prims: &mut Vec<GpuPrimitive>,
    left: f32,
    center_y: f32,
    viewport: WidgetViewport,
    zoom: f32,
    time_seconds: f32,
) {
    const DOTS: usize = 8;
    let diameter_px = ui_design_px(AGENTIC_SPINNER_DIAMETER_PX);
    let diameter_w = diameter_px * zoom / viewport.cell_w.max(0.001);
    let diameter_h = diameter_px * zoom / viewport.cell_h.max(0.001);
    let center_x = left + diameter_w * 0.5;
    let dot_w = diameter_w * 0.24;
    let dot_h = diameter_h * 0.24;
    let phase = time_seconds * 1.6;
    for dot in 0..DOTS {
        let turn = dot as f32 / DOTS as f32;
        let angle = turn * std::f32::consts::TAU;
        // Trailing dots fade behind the leading one, which is what reads as
        // rotation — the dots themselves never move.
        let lead = (turn - phase).rem_euclid(1.0);
        let alpha = 0.16 + 0.74 * (1.0 - lead).powf(2.2);
        let color = with_alpha_scale(theme::PATCHER_AGENTIC_SPINNER(), alpha);
        let dot_rect = Rect {
            col: center_x + angle.cos() * diameter_w * 0.34 - dot_w * 0.5,
            row: center_y + angle.sin() * diameter_h * 0.34 - dot_h * 0.5,
            width: dot_w,
            height: dot_h,
        };
        push_disc(prims, dot_rect, color, viewport);
    }
}

/// The send affordance: a chevron in a soft disc, pinned to the bottom-right of
/// a composer box. It gets its own reserved row (`AGENTIC_SEND_ROW_H`) rather
/// than a horizontal inset, so the text wrap never has to dodge it.
fn push_agentic_send_chevron(
    prims: &mut Vec<GpuPrimitive>,
    box_rect: Rect,
    viewport: WidgetViewport,
    zoom: f32,
) -> Rect {
    let diameter_px = ui_design_px(AGENTIC_SEND_DIAMETER_PX);
    let width = diameter_px * zoom / viewport.cell_w.max(0.001);
    let height = diameter_px * zoom / viewport.cell_h.max(0.001);
    let disc = Rect {
        col: box_rect.col + box_rect.width - AGENTIC_INNER_PAD_X * zoom - width,
        row: box_rect.row + box_rect.height - AGENTIC_INNER_PAD_Y * zoom - height,
        width,
        height,
    };
    push_disc(
        prims,
        disc,
        theme::PATCHER_AGENTIC_SEND_BG(),
        viewport,
    );
    prims.push(GpuPrimitive::ProportionalText(
        GpuProportionalTextPrimitive {
            row: disc.row + (disc.height - AGENTIC_SEND_GLYPH_ROWS * zoom) * 0.5,
            col: disc.col,
            align_width: disc.width,
            h_align: 0.5,
            text: AGENTIC_SEND_GLYPH.to_string(),
            font_size: 12.0,
            scale: zoom,
            fg: theme::PATCHER_AGENTIC_SEND_GLYPH(),
            bg: crate::backend::Color::rgba(0.0, 0.0, 0.0, 0.0),
            face: crate::ui::glyph_atlas::TextFace::Regular,
            fade_width: 0.0,
        },
    ));
    disc
}

/// The header chip naming the model the bubble will run on, with a caret to say
/// it opens a picker. Returns the chip's rect, or `None` when the header has no
/// room left for it — a truncated model name is worse than none, since the
/// point of the chip is to tell you which model you are about to spend.
#[allow(clippy::too_many_arguments)]
fn push_agentic_model_chip(
    prims: &mut Vec<GpuPrimitive>,
    model: &str,
    left: f32,
    header_row: f32,
    room_cells: f32,
    viewport: WidgetViewport,
    zoom: f32,
) -> Option<Rect> {
    let label = model_chip_label(model);
    let chip_cells = model_chip_width_cells(model);
    if chip_cells > room_cells {
        return None;
    }
    let height = AGENTIC_MODEL_CHIP_HEIGHT * zoom;
    let chip = Rect {
        col: left,
        row: header_row + (AGENTIC_HEADER_ROW_H * zoom - height) * 0.5,
        width: chip_cells * zoom,
        height,
    };
    push_flat_panel_chrome(
        prims,
        chip,
        theme::PATCHER_AGENTIC_CHIP_BG(),
        theme::PATCHER_AGENTIC_CHIP_BORDER(),
        viewport,
        zoom,
        ui_design_px(AGENTIC_MODEL_CHIP_RADIUS_PX),
        AGENTIC_INNER_BORDER_WIDTH_PX * zoom,
    );
    prims.push(GpuPrimitive::ProportionalText(
        GpuProportionalTextPrimitive {
            row: chip.row + (chip.height - AGENTIC_MODEL_CHIP_TEXT_ROWS * zoom) * 0.5,
            col: chip.col,
            align_width: chip.width,
            h_align: 0.5,
            text: label,
            font_size: AGENTIC_MODEL_CHIP_FONT_SIZE,
            scale: zoom,
            fg: theme::PATCHER_AGENTIC_CHIP_TEXT(),
            bg: crate::backend::Color::rgba(0.0, 0.0, 0.0, 0.0),
            face: crate::ui::glyph_atlas::TextFace::Regular,
            fade_width: 0.0,
        },
    ));
    Some(chip)
}

fn model_chip_label(model: &str) -> String {
    model.to_string()
}

/// Width the model chip wants, in unscaled cells. The bubble reserves this at
/// sizing time — a header control that silently vanishes when the card happens
/// to be narrow is worse than a slightly wider card.
pub(super) fn model_chip_width_cells(model: &str) -> f32 {
    approx_text_width_cells(&model_chip_label(model), AGENTIC_MODEL_CHIP_FONT_SIZE)
        * AGENTIC_HEADER_WIDTH_SAFETY
        + AGENTIC_MODEL_CHIP_PAD_X * 2.0
}

/// Header width a model chip wants for itself, including the gap keeping it off
/// the status word.
pub(super) fn header_model_chip_reservation_cells(model: &str) -> f32 {
    model_chip_width_cells(model) + AGENTIC_HEADER_GAP_CELLS
}

const AGENTIC_MODEL_CHIP_FONT_SIZE: f32 = 10.0;
const AGENTIC_MODEL_CHIP_PAD_X: f32 = 0.45;
const AGENTIC_MODEL_CHIP_HEIGHT: f32 = 1.16;
const AGENTIC_MODEL_CHIP_RADIUS_PX: f32 = 7.0;
/// Rough line box of the chip label at its font size, in cells.
const AGENTIC_MODEL_CHIP_TEXT_ROWS: f32 = 0.86;

const AGENTIC_SEND_GLYPH: &str = "↑";
/// Rough line box of `AGENTIC_SEND_GLYPH` at its font size, in cells, used only
/// to centre it in its disc.
const AGENTIC_SEND_GLYPH_ROWS: f32 = 0.92;

fn push_z_layered(prims: &mut Vec<GpuPrimitive>, z_index: i32, layer: Vec<GpuPrimitive>) {
    prims.extend(
        layer
            .into_iter()
            .map(|primitive| z_layer(z_index, primitive)),
    );
}

fn wrap_agentic_prompt_lines(
    text: &str,
    max_width_cells: f32,
) -> Option<Vec<super::text_metrics::MeasuredLine>> {
    wrap_measured_text(text, max_width_cells, 13.0)
}

fn push_back_button(
    prims: &mut Vec<GpuPrimitive>,
    rect: Rect,
    viewport: WidgetViewport,
    interaction_state: &PatcherInteractionState,
) {
    if interaction_state.active_macro.is_none() {
        return;
    }
    let button_rect = patcher_back_button_rect(rect);
    let border = if interaction_state.hover_back_button {
        theme::PATCHER_BACK_BUTTON_HOVER_BORDER()
    } else {
        theme::PATCHER_BACK_BUTTON_BORDER()
    };
    let bg = if interaction_state.hover_back_button {
        theme::PATCHER_BACK_BUTTON_HOVER_BG()
    } else {
        theme::PATCHER_BACK_BUTTON_BG()
    };
    push_rounded_rect(prims, button_rect, border, viewport, 18.0, false);
    push_rounded_rect(
        prims,
        Rect {
            row: button_rect.row + 0.08,
            col: button_rect.col + 0.08,
            width: (button_rect.width - 0.16).max(0.0),
            height: (button_rect.height - 0.16).max(0.0),
        },
        bg,
        viewport,
        15.0,
        false,
    );
    push_back_chevron_icon(
        prims,
        button_rect,
        viewport,
        interaction_state.hover_back_button,
    );
}

fn push_back_chevron_icon(
    prims: &mut Vec<GpuPrimitive>,
    button_rect: Rect,
    viewport: WidgetViewport,
    hovered: bool,
) {
    let icon_rect = Rect {
        row: button_rect.row + 0.29,
        col: button_rect.col + 0.56,
        width: 0.92,
        height: button_rect.height - 0.58,
    };
    let (ndc_min, ndc_max) = ndc_bounds(icon_rect, viewport);
    let px_w = icon_rect.width * viewport.cell_w;
    let px_h = icon_rect.height * viewport.cell_h;
    let color = if hovered {
        theme::PATCHER_BACK_BUTTON_HOVER_TEXT()
    } else {
        theme::PATCHER_BACK_BUTTON_TEXT()
    };
    prims.push(GpuPrimitive::WidgetInstance {
        widget_type: "patcher-back-chevron".to_string(),
        instance: WidgetInstance {
            ndc_min,
            ndc_max,
            value_t: 0.0,
            orientation: 0.0,
            itime: viewport.time_seconds,
            uniform_a: [0.0; 4],
            uniform_b: [0.0; 4],
            uniform_c: [0.0; 4],
            uniform_d: [0.0; 4],
            color_a: color.to_rgba(),
            color_b: [0.0; 4],
            color_c: [0.0; 4],
            color_d: [0.0; 4],
            corner_radius: 0.0,
            pixel_aspect: if px_h > 0.0 { px_w / px_h } else { 1.0 },
        },
        is_background: false,
    });
}

pub(super) fn draw_patch(
    prims: &mut Vec<GpuPrimitive>,
    patch: &Patch,
    rect: Rect,
    viewport: WidgetViewport,
    pan_state: &PatcherPanState,
    interaction_state: &PatcherInteractionState,
) {
    let mut interaction_state = interaction_state.clone();
    sync_patcher_z_order(&mut interaction_state, "root", patch);
    draw_patch_with_view_key(
        prims,
        patch,
        rect,
        viewport,
        pan_state,
        &interaction_state,
        "root",
        &patch.macros,
        None,
        &HashSet::new(),
    );
}

fn draw_patch_with_view_key(
    prims: &mut Vec<GpuPrimitive>,
    patch: &Patch,
    rect: Rect,
    viewport: WidgetViewport,
    pan_state: &PatcherPanState,
    interaction_state: &PatcherInteractionState,
    view_key: &str,
    autocomplete_macros: &[super::model::MacroPatch],
    probe_path: Option<&str>,
    library_macros: &HashSet<String>,
) {
    super::ties::note_cell_size(viewport.cell_w, viewport.cell_h);
    super::text_metrics::note_render_cell_w(viewport.cell_w);
    // Each probe node's `@id`/`@view`, parsed once for this paint.
    let probe_attrs = probe_attrs_by_node(patch);
    let autocomplete_symbols = interaction_state
        .text_edit
        .as_ref()
        .map(|edit| autocomplete_symbols_for_patch(patch, &edit.node_id))
        .unwrap_or_default();
    let node_rects =
        super::geometry::patch_node_rects_with_probes(patch, rect, pan_state, &probe_attrs);
    let origin = super::geometry::patcher_origin(rect, pan_state);
    let zoom = patcher_zoom(pan_state);
    let input_indices = patch_input_indices(patch);
    let input_slot_counts = patch_input_slot_counts(patch, &input_indices);
    let output_counts = patch_output_counts(patch);
    let cable_z = max_node_z_index(patch) + PATCHER_Z_SLOTS_PER_NODE;
    let cable_handle_z = cable_z + 1;
    let dragged_cable = match &interaction_state.drag {
        Some(PatcherDragState::CableEndpoint { cable_id, .. }) => Some(cable_id.as_str()),
        _ => None,
    };
    let hidden_node_ids = hidden_inline_node_ids(patch);
    // Compile shapes are reported for the root view only (spec §7); inside a
    // macro view every cable's shape is unknown and draws plain.
    let shapes_path = probe_path.filter(|_| view_key == "root");
    let (tie_ends, tie_layout) =
        super::ties::patch_tie_layout(patch, &node_rects, origin, zoom);
    // Wires a marquee over cables alone is picking up (or has picked up),
    // marked by their control points, in screen cells. The cables keep their
    // colours; only a single selected cable turns red.
    let wire_points = match (&interaction_state.drag, &interaction_state.wire_selection) {
        (
            Some(PatcherDragState::Marquee {
                start_col,
                start_row,
                current_col,
                current_row,
                base_selection,
                ..
            }),
            _,
        ) if interaction_state.selected_nodes == *base_selection => super::ties::wires_in_rect(
            &tie_ends,
            &tie_layout,
            rect_from_points(*start_col, *start_row, *current_col, *current_row),
            zoom,
        ),
        (_, Some(selection)) => selection
            .cables
            .iter()
            .cloned()
            .zip(selection.points.iter().map(|point| {
                (origin.0 + point.0 * zoom, origin.1 + point.1 * zoom)
            }))
            .collect(),
        _ => Vec::new(),
    };

    for connection in &patch.connections {
        if connection.presentation != InputPresentation::Cable {
            continue;
        }
        if connection_touches_hidden_inline_node(connection, &hidden_node_ids) {
            continue;
        }
        let connection_id = source_connection_id(connection);
        if dragged_cable == Some(connection_id.as_str()) {
            continue;
        }
        let Some((start, end)) = connection_endpoints_at(
            connection,
            &node_rects,
            &input_indices,
            &input_slot_counts,
            &output_counts,
            zoom,
        ) else {
            continue;
        };
        let selected = interaction_state.selected_cable.as_deref() == Some(connection_id.as_str());
        let shape = shapes_path.and_then(|path| super::shapes::connection_shape(path, connection));
        let tensor = shape.as_ref().is_some_and(super::shapes::BindingShape::is_multichannel);
        let route = tie_layout.routes.get(&connection_id);
        let mut cable_prims = Vec::new();
        match route {
            Some(legs) => push_tied_cable(
                &mut cable_prims,
                legs,
                |index| tie_layout.leg_row(&connection_id, index),
                connection,
                zoom,
                selected,
                tensor,
            ),
            None => push_cable(
                &mut cable_prims,
                start,
                end,
                connection,
                origin.1,
                zoom,
                selected,
                tensor,
            ),
        }
        push_z_layered(prims, cable_z, cable_prims);
        if selected {
            let handles = tie_layout
                .edit_points(&connection_id, zoom)
                .unwrap_or_else(|| connection_cable_edit_points(connection, start, end, zoom));
            let mut handle_prims = Vec::new();
            push_cable_handles(&mut handle_prims, handles, zoom);
            push_z_layered(prims, cable_handle_z, handle_prims);
        }
    }
    let mut tie_prims = Vec::new();
    for bar in &tie_layout.bars {
        let dragged = matches!(
            &interaction_state.drag,
            Some(PatcherDragState::Tie { tie_id, .. }) if *tie_id == bar.id
        ) || interaction_state.selected_tie == Some(bar.id)
            || interaction_state.selected_ties.contains(&bar.id);
        push_tie_bar(&mut tie_prims, bar, zoom, dragged);
    }
    for (_, point) in &wire_points {
        push_wire_control_point(&mut tie_prims, *point, zoom);
    }
    if let Some((anchor, items)) =
        wire_overlay_content(patch, interaction_state, &tie_layout, origin, zoom)
    {
        push_wire_overlay(&mut tie_prims, anchor, items, viewport, zoom);
    }
    push_z_layered(prims, cable_handle_z, tie_prims);
    if let Some(PatcherDragState::Cable {
        start_col,
        start_row,
        current_col,
        current_row,
        ..
    }) = &interaction_state.drag
    {
        let mut cable_prims = Vec::new();
        push_preview_cable(
            &mut cable_prims,
            (*start_col, *start_row),
            (*current_col, *current_row),
            ConnectionKind::Forward,
            zoom,
            false,
        );
        push_z_layered(prims, cable_handle_z, cable_prims);
    }
    if let Some(PatcherDragState::CableEndpoint {
        endpoint,
        start_col,
        start_row,
        end_col,
        end_row,
        current_col,
        current_row,
        ..
    }) = &interaction_state.drag
    {
        let (start, end) = match endpoint {
            super::model::CableEndpoint::From => {
                ((*current_col, *current_row), (*end_col, *end_row))
            }
            super::model::CableEndpoint::To => {
                ((*start_col, *start_row), (*current_col, *current_row))
            }
        };
        let mut cable_prims = Vec::new();
        push_preview_cable(
            &mut cable_prims,
            start,
            end,
            ConnectionKind::Forward,
            zoom,
            true,
        );
        let preview_connection = PatchConnection {
            from_node: String::new(),
            from_output: 0,
            to_node: String::new(),
            to_input: 0,
            kind: ConnectionKind::Forward,
            segment: None,
            presentation: InputPresentation::Cable,
            presentation_override: None,
            source: None,
            authored_reference: None,
        };
        push_cable_handles(
            &mut cable_prims,
            connection_cable_edit_points(&preview_connection, start, end, zoom),
            zoom,
        );
        push_z_layered(prims, cable_handle_z, cable_prims);
    }
    let mut alignment_prims = Vec::new();
    push_alignment_guides(
        &mut alignment_prims,
        rect,
        viewport,
        origin,
        zoom,
        interaction_state,
    );
    push_z_layered(prims, PATCHER_OVERLAY_Z + 10, alignment_prims);

    // Live probe values. Reading a frame registers a paint dependency on it,
    // so a newly published frame repaints this widget without a layout pass.
    // The instance is resolved once per paint (it registers its own paint
    // dependency, so a rebinding repaints too).
    let probe_instance = probe_path.and_then(crate::live_audio::patch_probe_instance);
    let probe_frames = probe_attrs
        .iter()
        .filter(|(_, attrs)| attrs.shows_value())
        .map(|(node_id, attrs)| {
            let frame = probe_instance
                .as_deref()
                .zip(attrs.id.as_deref())
                .and_then(|(instance, id)| probe_frame_in_instance(instance, id));
            (*node_id, frame)
        })
        .collect::<HashMap<_, _>>();
    // A spectrogram's waterfall lives in the spectrogram store, keyed per
    // probe; the GPU pass reads it by that key.
    let probe_spectrograms = probe_attrs
        .iter()
        .filter(|(_, attrs)| attrs.is_spectrogram())
        .filter_map(|(node_id, attrs)| {
            let key = crate::live_audio::probe_spectrogram_key(
                probe_instance.as_deref()?,
                attrs.id.as_deref()?,
                0,
            );
            Some((*node_id, key))
        })
        .collect::<HashMap<_, _>>();
    let probe_values = probe_frames
        .iter()
        .map(|(node_id, frame)| (*node_id, probe_value_display(frame.as_deref())))
        .collect::<HashMap<_, _>>();
    let mut active_edit_panel = None;
    for node in ordered_patch_nodes(patch, interaction_state, view_key) {
        let Some(rect) = node_rects.get(&node.id).copied() else {
            continue;
        };
        let active_edit = interaction_state
            .text_edit
            .as_ref()
            .filter(|edit| edit.node_id == node.id);
        if let Some(edit) = active_edit {
            active_edit_panel = Some((rect, edit));
        }
        let autocomplete_ghost = active_edit.and_then(|edit| {
            patcher_autocomplete_ghost_text(edit, &autocomplete_macros, &autocomplete_symbols)
        });
        let highlighted_inputs = highlighted_inputs_for_node(&interaction_state.drag, &node.id);
        let highlighted_outputs = highlighted_outputs_for_node(&interaction_state.drag, &node.id);
        push_node(
            prims,
            node,
            rect,
            input_indices
                .get(&node.id)
                .map(Vec::as_slice)
                .unwrap_or(&[]),
            input_slot_counts.get(&node.id).copied().unwrap_or(0),
            output_counts.get(&node.id).copied().unwrap_or(0),
            viewport,
            interaction_state.selected_nodes.contains(&node.id),
            interaction_state.hovered_node.as_deref() == Some(node.id.as_str()),
            interaction_state.agentic_morph_nodes.get(&node.id),
            active_edit,
            autocomplete_ghost.as_deref(),
            hovered_label_arg_index(interaction_state, &node.id),
            &highlighted_inputs,
            &highlighted_outputs,
            origin,
            zoom,
            node_z_index(
                interaction_state,
                view_key,
                &node.id,
                PatcherZSlot::NodeChrome,
            ),
            probe_attrs.get(node.id.as_str()),
            probe_values.get(node.id.as_str()),
            probe_frames.get(node.id.as_str()).cloned().flatten(),
            probe_spectrograms.get(node.id.as_str()).map(String::as_str),
            node.kind == NodeKind::MacroInstance && library_macros.contains(&node.op),
        );
    }
    if let Some((node_rect, edit)) = active_edit_panel {
        let mut overlay_prims = Vec::new();
        push_autocomplete_panel(
            &mut overlay_prims,
            node_rect,
            edit,
            &autocomplete_macros,
            &interaction_state.autocomplete_asset_paths,
            &autocomplete_symbols,
            viewport,
            zoom,
        );
        push_z_layered(prims, PATCHER_OVERLAY_Z + 20, overlay_prims);
    }
    let mut tooltip_prims = Vec::new();
    push_hovered_port_tooltip(
        &mut tooltip_prims,
        patch,
        &node_rects,
        &input_slot_counts,
        &output_counts,
        interaction_state,
        &probe_values,
        viewport,
        zoom,
    );
    push_z_layered(prims, PATCHER_OVERLAY_Z + 30, tooltip_prims);
}

enum TooltipAnchor {
    InputPort(usize),
    OutputPort(usize),
    LabelArg(usize),
    /// Above the node's top edge: a probe's block min/max.
    NodeTop,
}

/// The argument index whose label token the pointer is on, for `node_id`.
fn hovered_label_arg_index(
    interaction_state: &PatcherInteractionState,
    node_id: &str,
) -> Option<usize> {
    interaction_state
        .hovered_label_arg
        .as_ref()
        .filter(|arg| arg.node_id == node_id)
        .map(|arg| arg.input_index)
}

/// Top-edge point of the label token for `arg_index`, so an inlined argument's
/// tooltip sits over the text the pointer is actually on.
fn label_arg_tooltip_anchor(
    patch: &Patch,
    node_id: &str,
    arg_index: usize,
    node_rect: Rect,
    zoom: f32,
) -> Option<(f32, f32)> {
    let node = patch.nodes.iter().find(|node| node.id == node_id)?;
    let header = build_node_header_label(node, ProbeAttrs::of(node).as_ref());
    let label = header.text;
    let font_size = node_font_size(node);
    let (_, span) = header
        .arg_spans
        .into_iter()
        .find(|(idx, _)| *idx == arg_index)?;
    let start = measured_cursor_offset(&label, font_size, span.start)?;
    let end = measured_cursor_offset(&label, font_size, span.end)?;
    let col = node_rect.col + NODE_TEXT_COL_OFFSET * zoom + (start + end) * 0.5 * zoom;
    Some((col, node_rect.row))
}

fn push_hovered_port_tooltip(
    prims: &mut Vec<GpuPrimitive>,
    patch: &Patch,
    node_rects: &HashMap<String, Rect>,
    input_slot_counts: &HashMap<String, usize>,
    output_counts: &HashMap<String, usize>,
    interaction_state: &PatcherInteractionState,
    probe_values: &HashMap<&str, ProbeValueDisplay>,
    viewport: WidgetViewport,
    zoom: f32,
) {
    let tooltip = interaction_state
        .hovered_input_port
        .as_ref()
        .and_then(|port| {
            input_port_tooltip(patch, port).map(|text| {
                (
                    port.node_id.as_str(),
                    TooltipAnchor::InputPort(port.input_index),
                    text,
                )
            })
        })
        .or_else(|| {
            interaction_state
                .hovered_output_port
                .as_ref()
                .and_then(|port| {
                    output_port_tooltip(patch, port).map(|text| {
                        (
                            port.node_id.as_str(),
                            TooltipAnchor::OutputPort(port.output_index),
                            text,
                        )
                    })
                })
        })
        .or_else(|| {
            // An inlined argument has no port, so the same inlet tooltip is
            // anchored to its token in the label instead.
            interaction_state
                .hovered_label_arg
                .as_ref()
                .and_then(|arg| {
                    input_port_tooltip(patch, arg).map(|text| {
                        (
                            arg.node_id.as_str(),
                            TooltipAnchor::LabelArg(arg.input_index),
                            text,
                        )
                    })
                })
        })
        .or_else(|| {
            // A probe's box shows the block's last value; hovering it anywhere
            // off a port shows that block's range.
            let node_id = interaction_state.hovered_node.as_deref()?;
            let range = probe_values.get(node_id)?.range_text()?;
            Some((node_id, TooltipAnchor::NodeTop, range))
        });
    let Some((node_id, anchor, text)) = tooltip else {
        return;
    };
    let Some(node_rect) = node_rects.get(node_id).copied() else {
        return;
    };
    let is_input = !matches!(anchor, TooltipAnchor::OutputPort(_));
    let center = match anchor {
        TooltipAnchor::InputPort(port_index) => port_center_at(
            node_rect,
            port_index,
            input_slot_counts.get(node_id).copied().unwrap_or(1),
            true,
            zoom,
        ),
        TooltipAnchor::OutputPort(port_index) => port_center_at(
            node_rect,
            port_index,
            output_counts.get(node_id).copied().unwrap_or(1),
            false,
            zoom,
        ),
        TooltipAnchor::LabelArg(arg_index) => {
            let Some(center) = label_arg_tooltip_anchor(patch, node_id, arg_index, node_rect, zoom)
            else {
                return;
            };
            center
        }
        TooltipAnchor::NodeTop => (node_rect.col + node_rect.width * 0.5, node_rect.row),
    };
    let font_size = 10.5;
    let text = preview(&text, 48);
    // A probe range changes every frame, so the measure pass never cached its
    // advances: size it from the estimate instead of hiding it.
    let measured_text_width = match measured_text_width(&text, font_size) {
        Some(width) => width,
        None if matches!(anchor, TooltipAnchor::NodeTop) => {
            super::display::estimated_label_width_cells(&text, font_size)
        }
        None => return,
    };
    let text_width_cells = (measured_text_width * zoom)
        .max(4.0 * zoom)
        .min(32.0 * zoom);
    let padding_x = 0.55 * zoom;
    let padding_y = 0.12 * zoom;
    let width = text_width_cells + padding_x * 2.0;
    let height = 1.0 * zoom + padding_y * 2.0;
    let row = if is_input {
        center.1 - height - 0.45 * zoom
    } else {
        center.1 + 0.45 * zoom
    };
    let col = center.0 - width * 0.5;
    let panel = Rect {
        col,
        row,
        width,
        height,
    };
    push_flat_panel_chrome(
        prims,
        panel,
        theme::PATCHER_TOOLTIP_BG(),
        theme::PATCHER_TOOLTIP_BORDER(),
        viewport,
        zoom,
        ui_design_px(PATCHER_TOOLTIP_CORNER_RADIUS_PX),
        AUTOCOMPLETE_PANEL_BORDER_WIDTH_PX,
    );
    prims.push(GpuPrimitive::ProportionalText(
        GpuProportionalTextPrimitive {
            row: panel.row + padding_y + 0.04 * zoom,
            col: panel.col + padding_x,
            align_width: panel.width - padding_x * 2.0,
            h_align: 0.0,
            text,
            font_size,
            scale: zoom,
            fg: theme::PATCHER_TOOLTIP_TEXT(),
            bg: crate::backend::Color::rgba(0.0, 0.0, 0.0, 0.0),
            face: crate::ui::glyph_atlas::TextFace::Regular,
            fade_width: 0.0,
        },
    ));
}

fn push_alignment_guides(
    prims: &mut Vec<GpuPrimitive>,
    panel: Rect,
    viewport: WidgetViewport,
    origin: (f32, f32),
    zoom: f32,
    interaction_state: &PatcherInteractionState,
) {
    let Some(PatcherDragState::Nodes { alignment, .. }) = &interaction_state.drag else {
        return;
    };
    for guide in &alignment.guides {
        if let Some(rect) = alignment_guide_rect(*guide, panel, viewport, origin, zoom) {
            prims.push(GpuPrimitive::ForegroundRect(GpuRectPrimitive {
                rect,
                color: theme::PATCHER_ALIGNMENT_GUIDE(),
            }));
        }
    }
}

fn alignment_guide_rect(
    guide: AlignmentGuide,
    panel: Rect,
    viewport: WidgetViewport,
    origin: (f32, f32),
    zoom: f32,
) -> Option<Rect> {
    let thickness_px = ui_design_px(2.0);
    match guide.kind {
        AlignmentGuideKind::Vertical => {
            let x = origin.0 + guide.position * zoom;
            let y1 = origin.1 + guide.extent_start.min(guide.extent_end) * zoom;
            let y2 = origin.1 + guide.extent_start.max(guide.extent_end) * zoom;
            let top = y1.max(panel.row);
            let bottom = y2.min(panel.row + panel.height);
            let width = thickness_px / viewport.cell_w.max(1.0);
            let min_height = thickness_px / viewport.cell_h.max(1.0);
            if x < panel.col || x > panel.col + panel.width || bottom <= top {
                return None;
            }
            Some(Rect {
                col: x - width * 0.5,
                row: top,
                width,
                height: (bottom - top).max(min_height),
            })
        }
        AlignmentGuideKind::Horizontal => {
            let y = origin.1 + guide.position * zoom;
            let x1 = origin.0 + guide.extent_start.min(guide.extent_end) * zoom;
            let x2 = origin.0 + guide.extent_start.max(guide.extent_end) * zoom;
            let left = x1.max(panel.col);
            let right = x2.min(panel.col + panel.width);
            let height = thickness_px / viewport.cell_h.max(1.0);
            let min_width = thickness_px / viewport.cell_w.max(1.0);
            if y < panel.row || y > panel.row + panel.height || right <= left {
                return None;
            }
            Some(Rect {
                col: left,
                row: y - height * 0.5,
                width: (right - left).max(min_width),
                height,
            })
        }
    }
}

pub(super) fn input_port_tooltip(patch: &Patch, port: &InputPortRef) -> Option<String> {
    let node = patch.nodes.iter().find(|node| node.id == port.node_id)?;
    let name = if node.kind == NodeKind::MacroInstance {
        patch
            .macros
            .iter()
            .find(|macro_patch| macro_patch.name == node.op)
            .and_then(|macro_patch| macro_patch.params.get(port.input_index))
            .cloned()
    } else {
        dgenlisp_operator_documentation()
            .get(&node.op)
            .and_then(|docs| docs.inputs.get(port.input_index))
            .and_then(|input| input.name.clone())
            .or_else(|| match node.args.get(port.input_index) {
                Some(ArgValue::SymbolRef(name)) => Some(name.clone()),
                Some(ArgValue::Literal(value)) => Some(value.clone()),
                _ => None,
            })
    }
    .unwrap_or_else(|| format!("in {}", port.input_index + 1));
    Some(format!("in {}: {name}", port.input_index + 1))
}

pub(super) fn output_port_tooltip(patch: &Patch, port: &OutputPortRef) -> Option<String> {
    let node = patch.nodes.iter().find(|node| node.id == port.node_id)?;
    let name = output_reference_name(node)
        .filter(|_| port.output_index == 0)
        .or_else(|| node.outputs.get(port.output_index).cloned())
        .or_else(|| {
            if node.kind != NodeKind::MacroInstance {
                return None;
            }
            patch
                .macros
                .iter()
                .find(|macro_patch| macro_patch.name == node.op)
                .and_then(|macro_patch| macro_patch.outputs.get(port.output_index))
                .cloned()
        })
        .or_else(|| {
            dgenlisp_operator_documentation()
                .get(&node.op)
                .and_then(|docs| docs.outputs.get(port.output_index))
                .and_then(|output| output.name.clone())
        })
        .unwrap_or_else(|| format!("out {}", port.output_index + 1));
    Some(format!("out {}: {name}", port.output_index + 1))
}

fn output_reference_name(node: &PatchNode) -> Option<String> {
    let source = node.source.as_ref()?;
    match &source.owner {
        SourceOwner::BindingValue {
            binding: BindingTarget::Symbol(name),
            ..
        } => Some(name.clone()),
        SourceOwner::MacroParameter { binding, .. } if node.kind == NodeKind::In => {
            Some(binding.name.clone())
        }
        _ => None,
    }
}

fn push_autocomplete_panel(
    prims: &mut Vec<GpuPrimitive>,
    node_rect: Rect,
    edit: &PatcherTextEdit,
    local_macros: &[super::model::MacroPatch],
    asset_paths: &[String],
    symbols: &[String],
    viewport: WidgetViewport,
    zoom: f32,
) {
    let suggestions = patcher_autocomplete_suggestions(edit, local_macros, asset_paths, symbols);
    if suggestions.is_empty() {
        return;
    }
    let row_height = 1.35 * zoom;
    let padding = 0.45 * zoom;
    let panel_width = (node_rect.width.max(36.0 * zoom)).min(56.0 * zoom);
    let panel = Rect {
        row: node_rect.row + node_rect.height + 0.35 * zoom,
        col: node_rect.col,
        width: panel_width,
        height: padding * 2.0 + row_height * suggestions.len() as f32,
    };
    push_flat_panel_chrome(
        prims,
        panel,
        theme::COMP_UNSELECTED_BG(),
        theme::COMP_BORDER(),
        viewport,
        zoom,
        ui_design_px(AUTOCOMPLETE_PANEL_CORNER_RADIUS_PX),
        AUTOCOMPLETE_PANEL_BORDER_WIDTH_PX,
    );
    let name_font_size = 11.5;
    let category_font_size = 9.5;
    let text_col = panel.col + 1.4 * zoom;
    let text_right = panel.col + panel.width - 1.4 * zoom;
    let selected_index = edit.autocomplete_selected.min(suggestions.len() - 1);
    for (index, suggestion) in suggestions.iter().enumerate() {
        let row = panel.row + padding + index as f32 * row_height;
        let selected = index == selected_index;
        if selected {
            push_rounded_rect(
                prims,
                Rect {
                    row: row + 0.05 * zoom,
                    col: panel.col + AUTOCOMPLETE_ROW_INSET_CELLS * zoom,
                    width: panel.width - AUTOCOMPLETE_ROW_INSET_CELLS * 2.0 * zoom,
                    height: (row_height - 0.1 * zoom).max(0.1),
                },
                theme::COMP_SELECTED_BG(),
                viewport,
                ui_design_px(AUTOCOMPLETE_ROW_CORNER_RADIUS_PX) * zoom,
                false,
            );
        }
        prims.push(GpuPrimitive::ProportionalText(
            GpuProportionalTextPrimitive {
                row: row + 0.18 * zoom,
                col: text_col,
                align_width: text_right - text_col,
                h_align: 0.0,
                text: suggestion.name.clone(),
                font_size: name_font_size,
                scale: zoom,
                fg: if selected {
                    theme::COMP_SELECTED_FG()
                } else {
                    theme::COMP_FG()
                },
                bg: crate::backend::Color::rgba(0.0, 0.0, 0.0, 0.0),
                face: crate::ui::glyph_atlas::TextFace::Regular,
                fade_width: 0.0,
            },
        ));
        let Some(category) = suggestion
            .documentation
            .as_ref()
            .and_then(|documentation| documentation.category.clone())
        else {
            continue;
        };
        let name_width = approx_text_width_cells(&suggestion.name, name_font_size);
        let category_width = approx_text_width_cells(&category, category_font_size);
        // Right-align the category at the panel edge (Zed-style); skip it when
        // the name could plausibly collide with it. Widths are estimates, so
        // leave a generous gap rather than trusting them to the pixel.
        if (name_width + category_width + 2.0) * zoom > text_right - text_col {
            continue;
        }
        prims.push(GpuPrimitive::ProportionalText(
            GpuProportionalTextPrimitive {
                row: row + 0.24 * zoom,
                col: text_col,
                align_width: text_right - text_col,
                h_align: 1.0,
                text: category,
                font_size: category_font_size,
                scale: zoom,
                fg: theme::COMP_CATEGORY_FG(),
                bg: crate::backend::Color::rgba(0.0, 0.0, 0.0, 0.0),
                face: crate::ui::glyph_atlas::TextFace::Regular,
                fade_width: 0.0,
            },
        ));
    }
    push_autocomplete_documentation_panel(
        prims,
        panel,
        &suggestions[selected_index],
        viewport,
        zoom,
    );
}

/// Width of `text` in layout cells. Falls back to an average-advance estimate
/// when the glyph-advance cache has no entry: suggestion names and category
/// labels are never measured during layout, so the cache is empty for them.
fn approx_text_width_cells(text: &str, font_size: f32) -> f32 {
    measured_text_width(text, font_size)
        .unwrap_or_else(|| super::display::estimated_label_width_cells(text, font_size))
}

/// Font size of the agentic bubble's header row (status plus bound macro name).
pub(super) const AGENTIC_HEADER_FONT_SIZE: f32 = 11.5;
/// Minimum blank space kept between the two header labels, in layout cells.
pub(super) const AGENTIC_HEADER_GAP_CELLS: f32 = 1.2;
/// Empty: the header names the macro on its own. A leading glyph here has to
/// exist in the UI font, and the arrows tried previously rendered as tofu.
pub(super) const AGENTIC_HEADER_MACRO_PREFIX: &str = "";
/// Width of the prompt/working box, in layout cells, before any bound macro
/// name widens it.
pub(super) const AGENTIC_PENDING_WIDTH_CELLS: f32 = 20.0;
/// Width of the settled answer box, and the ceiling every bubble grows to.
pub(super) const AGENTIC_ANSWER_WIDTH_CELLS: f32 = 34.0;
/// Header widths come from the average-advance estimate, which runs a little
/// under the truth for the header's heavier glyphs. Reserved space is padded by
/// this factor so a status and a name never touch on the strength of a
/// rounding error.
const AGENTIC_HEADER_WIDTH_SAFETY: f32 = 1.2;

/// Header width, in layout cells, that a bound macro name wants for itself —
/// its prefix, its own text, and the gap that keeps it off the status.
pub(super) fn header_macro_name_reservation_cells(macro_name: &str) -> f32 {
    (approx_text_width_cells(AGENTIC_HEADER_MACRO_PREFIX, AGENTIC_HEADER_FONT_SIZE)
        + approx_text_width_cells(macro_name, AGENTIC_HEADER_FONT_SIZE))
        * AGENTIC_HEADER_WIDTH_SAFETY
        + AGENTIC_HEADER_GAP_CELLS
}

/// `text` cut to the longest prefix that fits `max_width_cells`, with an
/// ellipsis when anything was dropped. `None` when not even one character plus
/// the ellipsis fits, in which case the label is better left out entirely.
pub(super) fn truncated_to_width_cells(
    text: &str,
    font_size: f32,
    max_width_cells: f32,
) -> Option<String> {
    if approx_text_width_cells(text, font_size) <= max_width_cells {
        return Some(text.to_string());
    }
    const ELLIPSIS: char = '…';
    let mut width = approx_text_width_cells(&ELLIPSIS.to_string(), font_size);
    let mut kept = String::new();
    for ch in text.chars() {
        let advance = approx_text_width_cells(&ch.to_string(), font_size);
        if width + advance > max_width_cells {
            break;
        }
        width += advance;
        kept.push(ch);
    }
    if kept.is_empty() {
        return None;
    }
    kept.push(ELLIPSIS);
    Some(kept)
}

fn push_autocomplete_documentation_panel(
    prims: &mut Vec<GpuPrimitive>,
    list_panel: Rect,
    suggestion: &super::text::PatcherAutocompleteSuggestion,
    viewport: WidgetViewport,
    zoom: f32,
) {
    let lines = autocomplete_doc_lines(suggestion);
    if lines.is_empty() {
        return;
    }
    let row_height = 1.08 * zoom;
    let padding = 0.8 * zoom;
    let panel_width = 46.0 * zoom;
    let align_width = panel_width - 1.8 * zoom;
    let visual_line_count =
        autocomplete_wrapped_doc_line_count(&lines, align_width, viewport, zoom);
    let panel = Rect {
        row: list_panel.row,
        col: list_panel.col + list_panel.width + 0.55 * zoom,
        width: panel_width,
        height: padding * 2.0 + row_height * visual_line_count as f32,
    };
    push_flat_panel_chrome(
        prims,
        panel,
        theme::COMP_DOC_BG(),
        theme::COMP_DOC_BORDER(),
        viewport,
        zoom,
        ui_design_px(AUTOCOMPLETE_PANEL_CORNER_RADIUS_PX),
        AUTOCOMPLETE_PANEL_BORDER_WIDTH_PX,
    );
    let max_chars = autocomplete_doc_wrap_chars(align_width, viewport, zoom);
    let mut visual_index = 0;
    for line in lines {
        for wrapped in wrap_autocomplete_doc_line(&line, max_chars) {
            prims.push(GpuPrimitive::ProportionalText(
                GpuProportionalTextPrimitive {
                    row: panel.row + padding + visual_index as f32 * row_height,
                    col: panel.col + 0.9 * zoom,
                    align_width,
                    h_align: 0.0,
                    text: wrapped,
                    font_size: 10.0,
                    scale: zoom,
                    fg: theme::COMP_DOC_FG(),
                    bg: crate::backend::Color::rgba(0.0, 0.0, 0.0, 0.0),
                    face: crate::ui::glyph_atlas::TextFace::Regular,
                    fade_width: 0.0,
                },
            ));
            visual_index += 1;
        }
    }
}

fn autocomplete_doc_lines(suggestion: &super::text::PatcherAutocompleteSuggestion) -> Vec<String> {
    let Some(documentation) = suggestion.documentation.as_ref() else {
        return Vec::new();
    };
    let mut lines = Vec::new();
    if let Some(summary) = &documentation.summary {
        lines.push(summary.clone());
    }
    lines.extend(documentation.signatures.iter().cloned());
    if !documentation.inputs.is_empty() {
        lines.push(format!(
            "inlets: {}",
            format_operator_ports(&documentation.inputs)
        ));
    }
    if !documentation.outputs.is_empty() {
        lines.push(format!(
            "outlets: {}",
            format_operator_ports(&documentation.outputs)
        ));
    }
    lines
}

fn format_operator_ports(ports: &[OperatorPortDocumentation]) -> String {
    ports
        .iter()
        .map(|port| {
            let mut parts = Vec::new();
            if let Some(index) = port.index {
                parts.push(index.to_string());
            }
            if let Some(name) = &port.name {
                let name = if port.required == Some(false) {
                    format!("{name}?")
                } else {
                    name.clone()
                };
                parts.push(name);
            }
            if let Some(kind) = &port.kind {
                parts.push(kind.clone());
            }
            if let Some(summary) = &port.summary {
                parts.push(summary.clone());
            }
            parts.join(" ")
        })
        .collect::<Vec<_>>()
        .join("; ")
}

fn autocomplete_wrapped_doc_line_count(
    lines: &[String],
    align_width: f32,
    viewport: WidgetViewport,
    zoom: f32,
) -> usize {
    let max_chars = autocomplete_doc_wrap_chars(align_width, viewport, zoom);
    lines
        .iter()
        .map(|line| wrap_autocomplete_doc_line(line, max_chars).len())
        .sum()
}

fn autocomplete_doc_wrap_chars(align_width: f32, viewport: WidgetViewport, _zoom: f32) -> usize {
    let width_px = align_width * viewport.cell_w;
    let char_px = (10.0_f32 * 0.74).max(1.0);
    ((width_px / char_px).floor() as usize).clamp(20, 56)
}

fn wrap_autocomplete_doc_line(line: &str, max_chars: usize) -> Vec<String> {
    if line.chars().count() <= max_chars {
        return vec![line.to_string()];
    }
    let mut lines = Vec::new();
    let mut current = String::new();
    for word in line.split_whitespace() {
        let current_len = current.chars().count();
        let word_len = word.chars().count();
        if current_len > 0 && current_len + 1 + word_len > max_chars {
            lines.push(current);
            current = String::new();
        }
        if word_len > max_chars {
            if !current.is_empty() {
                lines.push(current);
                current = String::new();
            }
            let chars: Vec<char> = word.chars().collect();
            for chunk in chars.chunks(max_chars) {
                lines.push(chunk.iter().collect());
            }
            continue;
        }
        if !current.is_empty() {
            current.push(' ');
        }
        current.push_str(word);
    }
    if !current.is_empty() {
        lines.push(current);
    }
    lines
}

/// Draw one cable. `tensor`: the cable carries a multichannel value, so it
/// draws Max-mc style — thicker, its stroke alternating `:patcher-tensor-cable`
/// and `:patcher-tensor-cable-alt` along its length (spec §5). A feedback
/// cable keeps its colour for the primary dashes; a selected one takes the
/// selection colour there. The alternate colour stays in both cases, so the
/// cable still reads as multichannel.
fn push_cable(
    prims: &mut Vec<GpuPrimitive>,
    start: (f32, f32),
    end: (f32, f32),
    connection: &PatchConnection,
    origin_row: f32,
    zoom: f32,
    selected: bool,
    tensor: bool,
) {
    let color = cable_color(connection, selected, tensor);
    push_cable_colored(prims, start, end, connection, origin_row, zoom, color, tensor);
}

fn cable_color(
    connection: &PatchConnection,
    selected: bool,
    tensor: bool,
) -> crate::backend::Color {
    if selected {
        theme::PATCHER_ERROR()
    } else {
        match connection.kind {
            ConnectionKind::Forward if tensor => theme::PATCHER_TENSOR_CABLE(),
            ConnectionKind::Forward => theme::PATCHER_CABLE(),
            ConnectionKind::Feedback => theme::PATCHER_FEEDBACK_CABLE(),
        }
    }
}

/// A cable's stroke: radius, `[primary, alternate]` dash lengths and the
/// alternate colour (see [`push_cable`]).
fn cable_stroke(
    connection: &PatchConnection,
    zoom: f32,
    color: crate::backend::Color,
    tensor: bool,
) -> (f32, [f32; 2], crate::backend::Color) {
    let base_radius_px = ui_design_px(if connection.kind == ConnectionKind::Feedback {
        CABLE_FEEDBACK_RADIUS_PX
    } else {
        CABLE_FORWARD_RADIUS_PX
    }) * zoom;
    if tensor {
        let (radius, dash) = tensor_cable_radius_and_dash(base_radius_px);
        (radius, dash, theme::PATCHER_TENSOR_CABLE_ALT())
    } else {
        (base_radius_px, [0.0, 0.0], color)
    }
}

/// Draw a tied cable leg by leg (`ties.rs`); the tie bars cover the joins.
/// `leg_row` gives the screen row a segmented leg runs at.
fn push_tied_cable(
    prims: &mut Vec<GpuPrimitive>,
    legs: &[super::super::cable::CableCurve],
    leg_row: impl Fn(usize) -> Option<f32>,
    connection: &PatchConnection,
    zoom: f32,
    selected: bool,
    tensor: bool,
) {
    let color = cable_color(connection, selected, tensor);
    let (radius_px, dash_px, alt_color) = cable_stroke(connection, zoom, color, tensor);
    for (index, leg) in legs.iter().enumerate() {
        let row = leg_row(index);
        prims.push(GpuPrimitive::PatchCable(GpuPatchCablePrimitive {
            start: [leg.p0.0, leg.p0.1],
            control1: [leg.p1.0, leg.p1.1],
            control2: [leg.p2.0, leg.p2.1],
            end: [leg.p3.0, leg.p3.1],
            radius_px,
            color,
            is_segmented: row.is_some(),
            segment_row: row.unwrap_or(0.0),
            corner_radius_cells: if row.is_some() {
                SEGMENTED_CABLE_CORNER_RADIUS_CELLS * zoom
            } else {
                0.0
            },
            dash_px,
            alt_color,
        }));
    }
}

fn push_cable_colored(
    prims: &mut Vec<GpuPrimitive>,
    start: (f32, f32),
    end: (f32, f32),
    connection: &PatchConnection,
    origin_row: f32,
    zoom: f32,
    color: crate::backend::Color,
    tensor: bool,
) {
    let curve = super::super::cable::cable_curve(start, end, zoom);
    let is_segmented = connection
        .segment
        .is_some_and(|segment| segment.is_segmented)
        && super::super::cable::should_render_segmented_cable(start, end);
    let (radius_px, dash_px, alt_color) = cable_stroke(connection, zoom, color, tensor);
    prims.push(GpuPrimitive::PatchCable(GpuPatchCablePrimitive {
        start: [curve.p0.0, curve.p0.1],
        control1: [curve.p1.0, curve.p1.1],
        control2: [curve.p2.0, curve.p2.1],
        end: [curve.p3.0, curve.p3.1],
        radius_px,
        color,
        is_segmented,
        segment_row: connection
            .segment
            .map(|segment| {
                super::geometry::segmented_cable_row_px(
                    start,
                    end,
                    origin_row,
                    segment.segment_row,
                    zoom,
                )
            })
            .unwrap_or(0.0),
        corner_radius_cells: SEGMENTED_CABLE_CORNER_RADIUS_CELLS * zoom,
        dash_px,
        alt_color,
    }));
}

/// A multichannel cable's radius and `[primary, alternate]` stroke lengths
/// along its arc, from the scalar cable's radius.
pub(super) fn tensor_cable_radius_and_dash(base_radius_px: f32) -> (f32, [f32; 2]) {
    let radius = base_radius_px * TENSOR_CABLE_WIDTH_SCALE;
    (radius, [radius * TENSOR_DASH_RADII, radius * TENSOR_DASH_RADII])
}

/// Multichannel cables are this much thicker than scalar ones (spec §5).
pub(super) const TENSOR_CABLE_WIDTH_SCALE: f32 = 1.6;
/// Length of each colour run along a multichannel cable, in cable radii.
const TENSOR_DASH_RADII: f32 = 2.6;

/// Jev ghost cables (`jev.rs`): translucent proposals from the selected node,
/// each with its probability at the midpoint; the focused one carries
/// Connect / × chips there. Returns the geometry the pointer handler hit-tests
/// against, in the same widget-local space the cables were drawn in.
fn draw_jev_ghosts(
    prims: &mut Vec<GpuPrimitive>,
    chip_prims: &mut Vec<GpuPrimitive>,
    patch: &Patch,
    rect: Rect,
    viewport: WidgetViewport,
    pan_state: &PatcherPanState,
    interaction_state: &PatcherInteractionState,
) -> super::jev::JevOverlayHits {
    use super::jev::{JevButtonKind, JevOverlayHits, JevStatus};
    let mut hits = JevOverlayHits::default();
    let Some(jev) = interaction_state.jev.as_ref() else {
        return hits;
    };
    let zoom = patcher_zoom(pan_state);
    hits.zoom = zoom;
    if jev.status != JevStatus::Ready {
        return hits;
    }
    let node_rects = patch_node_rects(patch, rect, pan_state);
    hits.node_rects = node_rects
        .values()
        .map(|node_rect| (node_rect.col, node_rect.row, node_rect.width, node_rect.height))
        .collect();
    let input_indices = patch_input_indices(patch);
    let input_slot_counts = patch_input_slot_counts(patch, &input_indices);
    let output_counts = patch_output_counts(patch);
    let hidden_node_ids = hidden_inline_node_ids(patch);
    hits.real_cables = patch
        .connections
        .iter()
        .filter(|connection| connection.presentation == InputPresentation::Cable)
        .filter(|connection| !connection_touches_hidden_inline_node(connection, &hidden_node_ids))
        .filter_map(|connection| {
            connection_endpoints_at(
                connection,
                &node_rects,
                &input_indices,
                &input_slot_counts,
                &output_counts,
                zoom,
            )
        })
        .collect();
    let base = theme::PATCHER_CABLE();
    for (index, ghost) in jev.cables.iter().enumerate() {
        let connection = PatchConnection {
            from_node: ghost.from.node_id.clone(),
            from_output: ghost.from.output_index,
            to_node: ghost.to.node_id.clone(),
            to_input: ghost.to.input_index,
            kind: ConnectionKind::Forward,
            segment: None,
            presentation: InputPresentation::Cable,
            presentation_override: None,
            source: None,
            authored_reference: None,
        };
        let Some((start, end)) = connection_endpoints_at(
            &connection,
            &node_rects,
            &input_indices,
            &input_slot_counts,
            &output_counts,
            zoom,
        ) else {
            continue;
        };
        let focused = jev.focused == Some(index);
        let alpha = if focused {
            JEV_GHOST_FOCUSED_ALPHA
        } else {
            JEV_GHOST_MIN_ALPHA
                + (JEV_GHOST_MAX_ALPHA - JEV_GHOST_MIN_ALPHA) * ghost.probability.clamp(0.0, 1.0)
        };
        let color = crate::backend::Color::rgba(base.r, base.g, base.b, alpha);
        push_dotted_cable(prims, start, end, viewport, zoom, color);
        hits.cables.push((index, start, end));

        let mid = super::super::cable::cubic_bezier_point(
            super::super::cable::cable_curve(start, end, zoom),
            0.5,
        );
        if !focused {
            let label = format!("{:.0}%", ghost.probability * 100.0);
            let width = approx_text_width_cells(&label, JEV_PERCENT_FONT_SIZE) * zoom;
            prims.push(GpuPrimitive::ProportionalText(GpuProportionalTextPrimitive {
                row: mid.1 - JEV_PERCENT_TEXT_ROWS * zoom * 0.5,
                col: mid.0 - width * 0.5,
                align_width: width,
                h_align: 0.5,
                text: label,
                font_size: JEV_PERCENT_FONT_SIZE,
                scale: zoom,
                fg: crate::backend::Color::rgba(base.r, base.g, base.b, JEV_GHOST_MAX_ALPHA),
                bg: theme::PATCHER_BG(),
                face: crate::ui::glyph_atlas::TextFace::Regular,
                fade_width: 0.0,
            }));
            continue;
        }

        // Focused: Connect and × chips side by side, centred on the midpoint.
        let connect_label = format!("Connect {:.0}%", ghost.probability * 100.0);
        let chips = [
            (JevButtonKind::Connect, connect_label),
            (JevButtonKind::Dismiss, "×".to_string()),
        ];
        let widths = chips
            .iter()
            .map(|(_, label)| {
                (approx_text_width_cells(label, AGENTIC_MODEL_CHIP_FONT_SIZE)
                    * AGENTIC_HEADER_WIDTH_SAFETY
                    + AGENTIC_MODEL_CHIP_PAD_X * 2.0)
                    * zoom
            })
            .collect::<Vec<_>>();
        let gap = JEV_CHIP_GAP_CELLS * zoom;
        let total = widths.iter().sum::<f32>() + gap;
        let height = AGENTIC_MODEL_CHIP_HEIGHT * zoom;
        let mut left = mid.0 - total * 0.5;
        for ((kind, label), width) in chips.into_iter().zip(widths) {
            let chip = Rect {
                col: left,
                row: mid.1 - height * 0.5,
                width,
                height,
            };
            let card = theme::PATCHER_AGENTIC_CARD_BG();
            push_flat_panel_chrome(
                chip_prims,
                chip,
                crate::backend::Color::rgba(card.r, card.g, card.b, 1.0),
                theme::PATCHER_AGENTIC_CHIP_BORDER(),
                viewport,
                zoom,
                ui_design_px(AGENTIC_MODEL_CHIP_RADIUS_PX),
                AGENTIC_INNER_BORDER_WIDTH_PX * zoom,
            );
            chip_prims.push(GpuPrimitive::ProportionalText(GpuProportionalTextPrimitive {
                row: chip.row + (chip.height - AGENTIC_MODEL_CHIP_TEXT_ROWS * zoom) * 0.5,
                col: chip.col,
                align_width: chip.width,
                h_align: 0.5,
                text: label,
                font_size: AGENTIC_MODEL_CHIP_FONT_SIZE,
                scale: zoom,
                fg: theme::PATCHER_AGENTIC_CHIP_TEXT(),
                bg: crate::backend::Color::rgba(0.0, 0.0, 0.0, 0.0),
                face: crate::ui::glyph_atlas::TextFace::Regular,
                fade_width: 0.0,
            }));
            hits.buttons
                .push((index, kind, (chip.col, chip.row, chip.width, chip.height)));
            left += width + gap;
        }
    }
    hits
}

/// A ghost cable as evenly spaced dots along the same bezier a real cable
/// would take. The cable shader has no dash mode, and dots read as "proposed,
/// not wired" at a glance.
fn push_dotted_cable(
    prims: &mut Vec<GpuPrimitive>,
    start: (f32, f32),
    end: (f32, f32),
    viewport: WidgetViewport,
    zoom: f32,
    color: crate::backend::Color,
) {
    let curve = super::super::cable::cable_curve(start, end, zoom);
    // Arc length in pixels, from a fine polyline, so spacing is uniform on
    // screen whatever the cable's shape.
    const SAMPLES: usize = 48;
    let mut points = Vec::with_capacity(SAMPLES + 1);
    let mut cumulative = Vec::with_capacity(SAMPLES + 1);
    let mut length_px = 0.0;
    let mut prev = curve.p0;
    points.push(prev);
    cumulative.push(0.0);
    for i in 1..=SAMPLES {
        let point = super::super::cable::cubic_bezier_point(curve, i as f32 / SAMPLES as f32);
        let dx = (point.0 - prev.0) * viewport.cell_w;
        let dy = (point.1 - prev.1) * viewport.cell_h;
        length_px += (dx * dx + dy * dy).sqrt();
        points.push(point);
        cumulative.push(length_px);
        prev = point;
    }
    let spacing_px = ui_design_px(JEV_DOT_SPACING_PX) * zoom;
    if length_px <= 0.0 || spacing_px <= 0.0 {
        return;
    }
    let count = ((length_px / spacing_px).floor() as usize).clamp(1, JEV_MAX_DOTS);
    let radius_px = ui_design_px(JEV_DOT_RADIUS_PX) * zoom;
    for dot in 0..=count {
        let target = length_px * dot as f32 / count as f32;
        let segment = cumulative
            .iter()
            .position(|&len| len >= target)
            .unwrap_or(SAMPLES)
            .max(1);
        let (a, b) = (points[segment - 1], points[segment]);
        let (la, lb) = (cumulative[segment - 1], cumulative[segment]);
        let t = if lb > la { (target - la) / (lb - la) } else { 0.0 };
        prims.push(GpuPrimitive::Circle(GpuCirclePrimitive {
            center: [a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t],
            radius_px,
            color,
            visible_half: GpuCircleVisibleHalf::Full,
        }));
    }
}

const JEV_DOT_SPACING_PX: f32 = 9.0;
const JEV_DOT_RADIUS_PX: f32 = 2.0;
const JEV_MAX_DOTS: usize = 400;
const JEV_GHOST_MIN_ALPHA: f32 = 0.22;
const JEV_GHOST_MAX_ALPHA: f32 = 0.55;
const JEV_GHOST_FOCUSED_ALPHA: f32 = 0.85;
const JEV_PERCENT_FONT_SIZE: f32 = 9.0;
/// Rough line box of the percent label at its font size, in cells.
const JEV_PERCENT_TEXT_ROWS: f32 = 0.8;
const JEV_CHIP_GAP_CELLS: f32 = 0.3;

fn push_preview_cable(
    prims: &mut Vec<GpuPrimitive>,
    start: (f32, f32),
    end: (f32, f32),
    kind: ConnectionKind,
    zoom: f32,
    selected: bool,
) {
    let connection = PatchConnection {
        from_node: String::new(),
        from_output: 0,
        to_node: String::new(),
        to_input: 0,
        kind,
        segment: None,
        presentation: InputPresentation::Cable,
        presentation_override: None,
        source: None,
        authored_reference: None,
    };
    push_cable(prims, start, end, &connection, 0.0, zoom, selected, false);
}

/// Bar half-thickness and outline, in design pixels at zoom 1.
const TIE_BAR_RADIUS_PX: f32 = 7.0;
const TIE_BAR_OUTLINE_PX: f32 = 2.0;
/// The knob at the bar's end, in design pixels at zoom 1.
const TIE_KNOB_RADIUS_PX: f32 = 8.5;
const TIE_KNOB_STEM_RADIUS_PX: f32 = 2.5;

/// A straight stroke from `start` to `end`, drawn as a cable whose control
/// points sit on the line.
fn push_straight_stroke(
    prims: &mut Vec<GpuPrimitive>,
    start: (f32, f32),
    end: (f32, f32),
    radius_px: f32,
    color: crate::backend::Color,
) {
    let third = ((end.0 - start.0) / 3.0, (end.1 - start.1) / 3.0);
    prims.push(GpuPrimitive::PatchCable(GpuPatchCablePrimitive {
        start: [start.0, start.1],
        control1: [start.0 + third.0, start.1 + third.1],
        control2: [end.0 - third.0, end.1 - third.1],
        end: [end.0, end.1],
        radius_px,
        color,
        is_segmented: false,
        segment_row: 0.0,
        corner_radius_cells: 0.0,
        dash_px: [0.0, 0.0],
        alt_color: color,
    }));
}

/// A tie: an outlined bar across its cables, angled with them, and a grab
/// knob on a short stem past one end.
fn push_tie_bar(
    prims: &mut Vec<GpuPrimitive>,
    bar: &super::ties::TieBar,
    zoom: f32,
    dragged: bool,
) {
    let fill = if dragged {
        theme::PATCHER_NODE_SELECTED_BORDER()
    } else {
        theme::PATCHER_TEXT_MUTED()
    };
    let outline = theme::PATCHER_BG();
    let px = |design: f32| ui_design_px(design) * zoom;
    push_straight_stroke(prims, bar.end, bar.knob, px(TIE_KNOB_STEM_RADIUS_PX), fill);
    push_straight_stroke(
        prims,
        bar.start,
        bar.end,
        px(TIE_BAR_RADIUS_PX + TIE_BAR_OUTLINE_PX),
        outline,
    );
    push_straight_stroke(prims, bar.start, bar.end, px(TIE_BAR_RADIUS_PX), fill);
    for (radius, color) in [
        (TIE_KNOB_RADIUS_PX + TIE_BAR_OUTLINE_PX, outline),
        (TIE_KNOB_RADIUS_PX, fill),
    ] {
        prims.push(GpuPrimitive::Circle(GpuCirclePrimitive {
            center: [bar.knob.0, bar.knob.1],
            radius_px: px(radius),
            color,
            visible_half: GpuCircleVisibleHalf::Full,
        }));
    }
}

/// A selected wire's control point: a ring where it runs through the box.
fn push_wire_control_point(prims: &mut Vec<GpuPrimitive>, center: (f32, f32), zoom: f32) {
    for (radius, color) in [
        (CABLE_HANDLE_RADIUS_PX, theme::PATCHER_NODE_SELECTED_BORDER()),
        (CABLE_HANDLE_RADIUS_PX * 0.62, theme::PATCHER_BG()),
    ] {
        prims.push(GpuPrimitive::Circle(GpuCirclePrimitive {
            center: [center.0, center.1],
            radius_px: ui_design_px(radius) * zoom,
            color,
            visible_half: GpuCircleVisibleHalf::Full,
        }));
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum WireOverlayItem {
    Count,
    TieUp,
    Remove,
    Untie,
    Segment,
    Unsegment,
}

/// Font size of the tie-up overlay's text, and the rows its line box takes
/// (what centres it in an item).
const WIRE_OVERLAY_FONT_SIZE: f32 = 12.0;
const WIRE_OVERLAY_TEXT_ROWS: f32 = 1.05;
/// Overlay geometry, in unzoomed cells.
const WIRE_OVERLAY_PAD_CELLS: f32 = 0.35;
const WIRE_OVERLAY_ITEM_PAD_X_CELLS: f32 = 0.7;
const WIRE_OVERLAY_ITEM_HEIGHT_CELLS: f32 = 1.2;
const WIRE_OVERLAY_GAP_ROWS: f32 = 0.6;
/// Space between neighbouring items, so the chips never touch.
const WIRE_OVERLAY_ITEM_GAP_CELLS: f32 = 0.45;
/// The overlay keeps a readable size when the canvas is zoomed out.
const WIRE_OVERLAY_MIN_SCALE: f32 = 0.8;

/// What the overlay over the canvas offers, if anything: the screen point it
/// hangs above and its items. A wire selection offers to tie its cables up
/// or remove them; a clicked tie offers to untie.
pub(super) fn wire_overlay_content(
    patch: &Patch,
    state: &super::state::PatcherInteractionState,
    tie_layout: &super::ties::TieLayout,
    origin: (f32, f32),
    zoom: f32,
) -> Option<((f32, f32), Vec<(WireOverlayItem, String)>)> {
    let count_label = |count: usize| format!("{count} wire{}", if count == 1 { "" } else { "s" });
    // "segment" while any of the cables is plain, else "unsegment".
    let segment_item = |cables: &[String]| {
        let all_segmented = cables.iter().all(|id| {
            patch.connections.iter().any(|connection| {
                source_connection_id(connection) == *id
                    && connection.segment.is_some_and(|segment| segment.is_segmented)
            })
        });
        if all_segmented {
            (WireOverlayItem::Unsegment, "unsegment".to_string())
        } else {
            (WireOverlayItem::Segment, "segment".to_string())
        }
    };
    if let Some(selection) = &state.wire_selection {
        let anchor = (
            origin.0 + selection.anchor.0 * zoom,
            origin.1 + selection.anchor.1 * zoom,
        );
        return Some((
            anchor,
            vec![
                (WireOverlayItem::Count, count_label(selection.cables.len())),
                (WireOverlayItem::TieUp, "tie up".to_string()),
                segment_item(&selection.cables),
                (WireOverlayItem::Remove, "remove".to_string()),
            ],
        ));
    }
    let bar = tie_layout
        .bars
        .iter()
        .find(|bar| Some(bar.id) == state.selected_tie)?;
    let top = bar.start.1.min(bar.end.1).min(bar.knob.1);
    let anchor = ((bar.start.0 + bar.end.0) * 0.5, top);
    let tie_cables = patch
        .cable_ties
        .iter()
        .find(|tie| tie.id == bar.id)
        .map_or(&[][..], |tie| tie.cables.as_slice());
    Some((
        anchor,
        vec![
            (WireOverlayItem::Count, count_label(bar.cables)),
            (WireOverlayItem::Untie, "untie".to_string()),
            segment_item(tie_cables),
        ],
    ))
}

/// The overlay's card hanging above `anchor`, then each item's rect and
/// label, in screen cells. The pointer handler hit-tests the same rects.
pub(super) fn wire_overlay_layout(
    anchor: (f32, f32),
    items: Vec<(WireOverlayItem, String)>,
    zoom: f32,
) -> (Rect, Vec<(WireOverlayItem, Rect, String)>) {
    let scale = zoom.max(WIRE_OVERLAY_MIN_SCALE);
    let widths = items
        .iter()
        .map(|(_, label)| {
            (approx_text_width_cells(label, WIRE_OVERLAY_FONT_SIZE) * AGENTIC_HEADER_WIDTH_SAFETY
                + WIRE_OVERLAY_ITEM_PAD_X_CELLS * 2.0)
                * scale
        })
        .collect::<Vec<_>>();
    let pad = WIRE_OVERLAY_PAD_CELLS * scale;
    let item_height = WIRE_OVERLAY_ITEM_HEIGHT_CELLS * scale;
    let gap = WIRE_OVERLAY_ITEM_GAP_CELLS * scale;
    let card_width = widths.iter().sum::<f32>()
        + gap * widths.len().saturating_sub(1) as f32
        + pad * 2.0;
    let card_height = item_height + pad * 2.0;
    let card = Rect {
        col: anchor.0 - card_width * 0.5,
        row: anchor.1 - WIRE_OVERLAY_GAP_ROWS * scale - card_height,
        width: card_width,
        height: card_height,
    };
    let mut left = card.col + pad;
    let rects = items
        .into_iter()
        .zip(widths)
        .map(|((item, label), width)| {
            let rect = Rect {
                col: left,
                row: card.row + pad,
                width,
                height: item_height,
            };
            left += width + gap;
            (item, rect, label)
        })
        .collect();
    (card, rects)
}

fn push_wire_overlay(
    prims: &mut Vec<GpuPrimitive>,
    anchor: (f32, f32),
    items: Vec<(WireOverlayItem, String)>,
    viewport: WidgetViewport,
    zoom: f32,
) {
    let scale = zoom.max(WIRE_OVERLAY_MIN_SCALE);
    let (card, items) = wire_overlay_layout(anchor, items, zoom);
    push_flat_panel_chrome(
        prims,
        card,
        theme::PATCHER_AGENTIC_CARD_BG(),
        theme::PATCHER_AGENTIC_CARD_BORDER(),
        viewport,
        scale,
        ui_design_px(AGENTIC_MODEL_CHIP_RADIUS_PX + 3.0),
        AGENTIC_CARD_BORDER_WIDTH_PX * scale,
    );
    for (item, rect, label) in items {
        // Every action is a chip with full-strength text; only the count is
        // a muted label.
        let fg = if item == WireOverlayItem::Count {
            theme::PATCHER_TEXT_MUTED()
        } else {
            push_flat_panel_chrome(
                prims,
                rect,
                theme::PATCHER_AGENTIC_CHIP_BG(),
                theme::PATCHER_AGENTIC_CHIP_BORDER(),
                viewport,
                scale,
                ui_design_px(AGENTIC_MODEL_CHIP_RADIUS_PX),
                AGENTIC_INNER_BORDER_WIDTH_PX * scale,
            );
            theme::PATCHER_TEXT()
        };
        prims.push(GpuPrimitive::ProportionalText(GpuProportionalTextPrimitive {
            row: rect.row + (rect.height - WIRE_OVERLAY_TEXT_ROWS * scale) * 0.5,
            col: rect.col,
            align_width: rect.width,
            h_align: 0.5,
            text: label,
            font_size: WIRE_OVERLAY_FONT_SIZE,
            scale,
            fg,
            bg: theme::PATCHER_AGENTIC_CARD_BG(),
            face: crate::ui::glyph_atlas::TextFace::Regular,
            fade_width: 0.0,
        }));
    }
}

fn push_cable_handles(
    prims: &mut Vec<GpuPrimitive>,
    (from_handle, to_handle): ((f32, f32), (f32, f32)),
    zoom: f32,
) {
    for center in [from_handle, to_handle] {
        prims.push(GpuPrimitive::Circle(GpuCirclePrimitive {
            center: [center.0, center.1],
            radius_px: ui_design_px(CABLE_HANDLE_RADIUS_PX) * zoom,
            color: theme::PATCHER_ERROR(),
            visible_half: GpuCircleVisibleHalf::Full,
        }));
        prims.push(GpuPrimitive::Circle(GpuCirclePrimitive {
            center: [center.0, center.1],
            radius_px: ui_design_px(CABLE_HANDLE_RADIUS_PX) * 0.52 * zoom,
            color: theme::PATCHER_BG(),
            visible_half: GpuCircleVisibleHalf::Full,
        }));
    }
}

/// Diameter of the macro badge, in design pixels at zoom 1.
const MACRO_BADGE_DIAMETER_PX: f32 = 26.0;

/// The macro badge: a disc on the node's top-left corner, over the border,
/// showing books for a library macro (shared with every patch that uses it)
/// and a box inside a box for one the patch owns. It changes neither the
/// node's size nor where its text sits.
fn push_macro_badge(
    prims: &mut Vec<GpuPrimitive>,
    node_rect: Rect,
    fill: crate::backend::Color,
    ink: crate::backend::Color,
    library: bool,
    viewport: WidgetViewport,
    zoom: f32,
) {
    let diameter_px = ui_design_px(MACRO_BADGE_DIAMETER_PX) * zoom;
    let width = diameter_px / viewport.cell_w.max(0.001);
    let height = diameter_px / viewport.cell_h.max(0.001);
    // Centred a little inside the corner: the node's rounded corner leaves
    // the exact corner point empty.
    let inset_px = ui_design_px(6.0) * zoom;
    let badge = Rect {
        col: node_rect.col + inset_px / viewport.cell_w.max(0.001) - width * 0.5,
        row: node_rect.row + inset_px / viewport.cell_h.max(0.001) - height * 0.5,
        width,
        height,
    };
    let (ndc_min, ndc_max) = ndc_bounds(badge, viewport);
    prims.push(GpuPrimitive::WidgetInstance {
        widget_type: "patcher-macro-badge".to_string(),
        instance: WidgetInstance {
            ndc_min,
            ndc_max,
            value_t: 0.0,
            orientation: 0.0,
            itime: viewport.time_seconds,
            uniform_a: [
                ui_design_px(NODE_BORDER_WIDTH_PX) * zoom,
                if library { 0.0 } else { 1.0 },
                0.0,
                0.0,
            ],
            uniform_b: [0.0; 4],
            uniform_c: [0.0; 4],
            uniform_d: [0.0; 4],
            color_a: ink.to_rgba(),
            color_b: fill.to_rgba(),
            color_c: [0.0; 4],
            color_d: [0.0; 4],
            corner_radius: 0.0,
            pixel_aspect: 1.0,
        },
        is_background: false,
    });
}

fn push_node(
    prims: &mut Vec<GpuPrimitive>,
    node: &PatchNode,
    rect: Rect,
    input_indices: &[usize],
    input_slot_count: usize,
    output_count: usize,
    viewport: WidgetViewport,
    selected: bool,
    hovered: bool,
    morph: Option<&AgenticMorph>,
    edit: Option<&PatcherTextEdit>,
    autocomplete_ghost: Option<&str>,
    hovered_arg: Option<usize>,
    highlighted_inputs: &[usize],
    highlighted_outputs: &[usize],
    origin: (f32, f32),
    zoom: f32,
    node_chrome_z: i32,
    probe: Option<&ProbeAttrs>,
    probe_value: Option<&ProbeValueDisplay>,
    probe_frame: Option<std::sync::Arc<crate::live_audio::ProbeFrame>>,
    probe_spectrogram_key: Option<&str>,
    library_macro: bool,
) {
    if node.kind == NodeKind::Comment {
        push_comment_node(
            prims,
            node,
            rect,
            viewport,
            selected,
            hovered,
            edit,
            zoom,
            node_chrome_z,
        );
        return;
    }
    let is_scope = probe.is_some_and(ProbeAttrs::is_scope);
    let is_spectrogram = probe.is_some_and(ProbeAttrs::is_spectrogram);
    // A plot view's header (label, value, text edit) sits in a
    // standard-height row at its top; the rest of the box is the plot.
    let header_rect = if is_scope || is_spectrogram {
        Rect {
            height: (NODE_HEIGHT * zoom).min(rect.height),
            ..rect
        }
    } else {
        rect
    };
    let (bg, mut border, text) = match node.kind {
        NodeKind::In | NodeKind::Out => (
            theme::PATCHER_IO_NODE_BG(),
            theme::PATCHER_IO_NODE_BORDER(),
            theme::PATCHER_IO_NODE_TEXT(),
        ),
        NodeKind::Param => (
            theme::PATCHER_PARAM_NODE_BG(),
            theme::PATCHER_PARAM_NODE_BORDER(),
            theme::PATCHER_PARAM_NODE_TEXT(),
        ),
        NodeKind::CodeIsland => (
            theme::PATCHER_CODE_NODE_BG(),
            theme::PATCHER_CODE_NODE_BORDER(),
            theme::PATCHER_CODE_NODE_TEXT(),
        ),
        NodeKind::MacroInstance => (
            theme::PATCHER_NODE_BG(),
            theme::PATCHER_NODE_BORDER(),
            theme::PATCHER_MACRO_NODE_TEXT(),
        ),
        _ => (
            theme::PATCHER_NODE_BG(),
            theme::PATCHER_NODE_BORDER(),
            theme::PATCHER_NODE_TEXT(),
        ),
    };
    if hovered {
        border = theme::PATCHER_NODE_HOVER_BORDER();
    }
    if selected {
        border = theme::PATCHER_NODE_SELECTED_BORDER();
    }
    // A diagnostic (an authored error, or the compile failure located at
    // this node, spec §5) owns the border whatever the node's kind, and
    // outranks hover and selection: a selected errored node still reads as
    // errored, and shows its selection through the resize handles, which
    // keep the selection colour.
    if node.diagnostic.is_some() {
        border = theme::PATCHER_ERROR();
    }
    let node_base_z = node_chrome_z - PatcherZSlot::NodeChrome as i32;
    let mut chrome_prims = Vec::new();
    // The chrome — and only the chrome — eases out of the agentic bubble's
    // square box; ports, label and handles stay put at their final positions.
    match morph
        .and_then(|morph| agentic_morph_chrome(morph, rect, bg, border, viewport, origin, zoom))
    {
        Some((chrome_rect, corner_radius, chrome_bg, chrome_border, flatness)) => {
            push_node_chrome_with_corner(
                &mut chrome_prims,
                chrome_rect,
                chrome_bg,
                chrome_border,
                viewport,
                ui_design_px(NODE_BORDER_WIDTH_PX) * zoom,
                corner_radius,
                flatness,
            );
        }
        None => push_node_chrome(&mut chrome_prims, rect, bg, border, viewport, zoom),
    }
    push_z_layered(
        prims,
        node_base_z + PatcherZSlot::NodeChrome as i32,
        chrome_prims,
    );
    if node.kind == NodeKind::MacroInstance {
        let mut badge_prims = Vec::new();
        push_macro_badge(&mut badge_prims, rect, bg, text, library_macro, viewport, zoom);
        push_z_layered(prims, node_base_z + PatcherZSlot::Ports as i32, badge_prims);
    }
    let mut port_prims = Vec::new();
    for &index in input_indices {
        push_port(
            &mut port_prims,
            port_center_at(rect, index, input_slot_count, true, zoom),
            true,
            bg,
            highlighted_inputs.contains(&index),
            viewport,
            zoom,
        );
    }
    for index in 0..output_count {
        push_port(
            &mut port_prims,
            port_center_at(rect, index, output_count, false, zoom),
            false,
            bg,
            highlighted_outputs.contains(&index),
            viewport,
            zoom,
        );
    }
    push_z_layered(prims, node_base_z + PatcherZSlot::Ports as i32, port_prims);
    let font_size = node_font_size(node);
    let mut selection_prims = Vec::new();
    push_node_edit_selection(&mut selection_prims, header_rect, edit, font_size, zoom);
    push_z_layered(
        prims,
        node_base_z + PatcherZSlot::EditSelection as i32,
        selection_prims,
    );
    let mut text_prims = Vec::new();
    push_node_label(
        &mut text_prims,
        node,
        probe,
        header_rect,
        text,
        edit,
        autocomplete_ghost,
        hovered_arg,
        zoom,
    );
    if edit.is_none()
        && let Some(probe_value) = probe_value
    {
        push_probe_value(&mut text_prims, node, header_rect, probe_value, zoom);
    }
    if is_scope {
        push_probe_scope(
            &mut text_prims,
            rect,
            header_rect,
            probe_frame.as_deref(),
            viewport,
            zoom,
        );
    }
    if is_spectrogram {
        push_probe_spectrogram(&mut text_prims, rect, header_rect, bg, probe_spectrogram_key, zoom);
    }
    if let Some(diagnostic) = &node.diagnostic {
        push_node_diagnostic_chip(&mut text_prims, header_rect, diagnostic, viewport, zoom);
    }
    push_z_layered(prims, node_base_z + PatcherZSlot::Text as i32, text_prims);
    let mut cursor_prims = Vec::new();
    push_node_edit_cursor(&mut cursor_prims, header_rect, edit, font_size, zoom);
    push_z_layered(
        prims,
        node_base_z + PatcherZSlot::EditCursor as i32,
        cursor_prims,
    );
    let mut handle_prims = Vec::new();
    push_node_resize_handles(
        &mut handle_prims,
        rect,
        selected,
        edit.is_some(),
        viewport,
        zoom,
    );
    push_z_layered(
        prims,
        node_base_z + PatcherZSlot::ResizeHandles as i32,
        handle_prims,
    );
}

const COMMENT_FRAME_RADIUS_PX: f32 = 8.0;
const COMMENT_FRAME_BORDER_PX: f32 = 1.5;

/// A comment box: wrapped text and no ports. Like Max's, it has no chrome at
/// rest; a hairline frame shows where the box is while it is hovered,
/// selected or being edited, so it can still be grabbed and resized.
#[allow(clippy::too_many_arguments)]
fn push_comment_node(
    prims: &mut Vec<GpuPrimitive>,
    node: &PatchNode,
    rect: Rect,
    viewport: WidgetViewport,
    selected: bool,
    hovered: bool,
    edit: Option<&PatcherTextEdit>,
    zoom: f32,
    node_chrome_z: i32,
) {
    let node_base_z = node_chrome_z - PatcherZSlot::NodeChrome as i32;
    let frame = if selected || edit.is_some() {
        Some(theme::PATCHER_NODE_SELECTED_BORDER())
    } else if hovered {
        Some(theme::PATCHER_NODE_HOVER_BORDER())
    } else {
        None
    };
    if let Some(border) = frame {
        let mut chrome_prims = Vec::new();
        push_flat_panel_chrome(
            &mut chrome_prims,
            rect,
            crate::backend::Color::rgba(0.0, 0.0, 0.0, 0.0),
            with_alpha_scale(border, 0.6),
            viewport,
            zoom,
            ui_design_px(COMMENT_FRAME_RADIUS_PX),
            ui_design_px(COMMENT_FRAME_BORDER_PX) * zoom,
        );
        push_z_layered(
            prims,
            node_base_z + PatcherZSlot::NodeChrome as i32,
            chrome_prims,
        );
    }

    let text = comment_drawn_text(node, edit.map(|edit| edit.text.as_str()));
    let lines = comment_lines_in_rect(text, rect, zoom);
    if let Some(edit) = edit {
        let mut selection_prims = Vec::new();
        if let Some((start, end)) = text_selection_range(&edit.state) {
            for (index, line) in lines.iter().enumerate() {
                let (from, to) = (start.max(line.start), end.min(line.end));
                if from >= to {
                    continue;
                }
                let (_, from_x) = comment_caret_line_offset(text, &lines, from);
                let (_, to_x) = comment_caret_line_offset(text, &lines, to);
                let (col, row) = comment_line_origin(rect, index, zoom);
                selection_prims.push(GpuPrimitive::ForegroundRect(GpuRectPrimitive {
                    rect: Rect {
                        row,
                        col: col + from_x * zoom,
                        width: (to_x - from_x).max(0.0) * zoom,
                        height: COMMENT_LINE_H * zoom,
                    },
                    color: theme::PATCHER_EDIT_SELECTION(),
                }));
            }
        }
        push_z_layered(
            prims,
            node_base_z + PatcherZSlot::EditSelection as i32,
            selection_prims,
        );
    }

    let mut text_prims = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        if line.text.is_empty() {
            continue;
        }
        let (col, row) = comment_line_origin(rect, index, zoom);
        text_prims.push(GpuPrimitive::ProportionalText(
            GpuProportionalTextPrimitive {
                // Same inset as a node label within its line box.
                row: row + (COMMENT_LINE_H - 1.0) * 0.5 * zoom,
                col,
                align_width: (rect.width - COMMENT_PAD_X * 2.0 * zoom).max(0.0),
                h_align: 0.0,
                text: line.text.clone(),
                font_size: COMMENT_FONT_SIZE,
                scale: zoom,
                // Prose, not an operator: the argument color, so a comment
                // never reads as a node name.
                fg: theme::PATCHER_NODE_TAIL_TEXT(),
                bg: crate::backend::Color::rgba(0.0, 0.0, 0.0, 0.0),
                face: crate::ui::glyph_atlas::TextFace::Regular,
                fade_width: 0.0,
            },
        ));
    }
    push_z_layered(prims, node_base_z + PatcherZSlot::Text as i32, text_prims);

    if let Some(edit) = edit {
        let cursor = edit.state.cursor_pos.min(text.chars().count());
        let (line_index, offset) = comment_caret_line_offset(text, &lines, cursor);
        let (col, row) = comment_line_origin(rect, line_index, zoom);
        push_z_layered(
            prims,
            node_base_z + PatcherZSlot::EditCursor as i32,
            vec![GpuPrimitive::ForegroundRect(GpuRectPrimitive {
                rect: Rect {
                    row: row + 0.08 * zoom,
                    col: col + offset * zoom,
                    width: 0.08 * zoom,
                    height: (COMMENT_LINE_H - 0.16) * zoom,
                },
                color: theme::PATCHER_EDIT_CURSOR(),
            })],
        );
    }

    let mut handle_prims = Vec::new();
    push_node_resize_handles(
        &mut handle_prims,
        rect,
        selected,
        edit.is_some(),
        viewport,
        zoom,
    );
    push_z_layered(
        prims,
        node_base_z + PatcherZSlot::ResizeHandles as i32,
        handle_prims,
    );
}

const DIAGNOSTIC_FONT_SIZE: f32 = 9.5;
/// Line box of the diagnostic text at its font size, in rows.
const DIAGNOSTIC_TEXT_ROWS: f32 = 0.85;
const DIAGNOSTIC_CHIP_HEIGHT_ROWS: f32 = 1.15;
const DIAGNOSTIC_CHIP_PAD_X_CELLS: f32 = 0.6;
const DIAGNOSTIC_CHIP_GAP_CELLS: f32 = 0.6;
const DIAGNOSTIC_CHIP_RADIUS_PX: f32 = 6.0;
const DIAGNOSTIC_CHIP_BORDER_PX: f32 = 1.0;
/// Diagnostics are previewed to this many characters; the full message is
/// in the node's tooltip and the inspector.
const DIAGNOSTIC_PREVIEW_CHARS: usize = 40;

/// A node's diagnostic (authored parse error or the compile failure located
/// at it), as a chip attached to the node's right edge and centred on its
/// header row. Beside the node rather than below it: patches flow top to
/// bottom, so the space under a node holds its outgoing cable and the next
/// node, while the right side is usually free; the chip's own background
/// keeps it legible over any cable it does cross.
fn push_node_diagnostic_chip(
    prims: &mut Vec<GpuPrimitive>,
    header_rect: Rect,
    diagnostic: &str,
    viewport: WidgetViewport,
    zoom: f32,
) {
    let rect = node_diagnostic_chip_rect(header_rect, diagnostic, zoom);
    let bg = theme::PATCHER_BG();
    push_flat_panel_chrome(
        prims,
        rect,
        crate::backend::Color::rgba(bg.r, bg.g, bg.b, 1.0),
        theme::PATCHER_ERROR(),
        viewport,
        zoom,
        ui_design_px(DIAGNOSTIC_CHIP_RADIUS_PX),
        DIAGNOSTIC_CHIP_BORDER_PX * zoom,
    );
    prims.push(GpuPrimitive::ProportionalText(GpuProportionalTextPrimitive {
        row: rect.row + (rect.height - DIAGNOSTIC_TEXT_ROWS * zoom) * 0.5,
        col: rect.col,
        align_width: rect.width,
        h_align: 0.5,
        text: preview(diagnostic, DIAGNOSTIC_PREVIEW_CHARS),
        font_size: DIAGNOSTIC_FONT_SIZE,
        scale: zoom,
        fg: theme::PATCHER_ERROR(),
        bg: crate::backend::Color::rgba(0.0, 0.0, 0.0, 0.0),
        face: crate::ui::glyph_atlas::TextFace::Regular,
        fade_width: 0.0,
    }));
}

pub(super) fn node_diagnostic_chip_rect(header_rect: Rect, diagnostic: &str, zoom: f32) -> Rect {
    let text = preview(diagnostic, DIAGNOSTIC_PREVIEW_CHARS);
    let width = (approx_text_width_cells(&text, DIAGNOSTIC_FONT_SIZE)
        + DIAGNOSTIC_CHIP_PAD_X_CELLS * 2.0)
        * zoom;
    let height = (DIAGNOSTIC_CHIP_HEIGHT_ROWS * zoom).min(header_rect.height.max(0.0)).max(
        DIAGNOSTIC_TEXT_ROWS * zoom,
    );
    Rect {
        col: header_rect.col + header_rect.width + DIAGNOSTIC_CHIP_GAP_CELLS * zoom,
        row: header_rect.row + (header_rect.height - height) * 0.5,
        width,
        height,
    }
}

fn highlighted_inputs_for_node(drag: &Option<PatcherDragState>, node_id: &str) -> Vec<usize> {
    match drag {
        Some(PatcherDragState::Cable {
            target: Some(target),
            ..
        })
        | Some(PatcherDragState::CableEndpoint {
            target_to: Some(target),
            ..
        }) if target.node_id == node_id => vec![target.input_index],
        _ => Vec::new(),
    }
}

fn highlighted_outputs_for_node(drag: &Option<PatcherDragState>, node_id: &str) -> Vec<usize> {
    match drag {
        Some(PatcherDragState::CableEndpoint {
            target_from: Some(target),
            ..
        }) if target.node_id == node_id => vec![target.output_index],
        _ => Vec::new(),
    }
}

fn push_node_chrome(
    prims: &mut Vec<GpuPrimitive>,
    rect: Rect,
    bg: crate::backend::Color,
    border: crate::backend::Color,
    viewport: WidgetViewport,
    zoom: f32,
) {
    let corner_radius =
        normalized_corner_radius(rect, viewport, ui_design_px(NODE_CORNER_RADIUS_PX) * zoom);
    push_node_chrome_with_corner(
        prims,
        rect,
        bg,
        border,
        viewport,
        ui_design_px(NODE_BORDER_WIDTH_PX) * zoom,
        corner_radius,
        NODE_CHROME_FLATNESS,
    );
}

/// `push_node_chrome` with an explicit *normalized* corner radius. The agentic
/// completion morph interpolates the normalized value rather than the pixel
/// radius: a resting node's radius saturates `normalized_corner_radius`' 0.5
/// clamp, so ramping the pixel radius would finish the visible rounding in the
/// first third of the tween.
fn push_node_chrome_with_corner(
    prims: &mut Vec<GpuPrimitive>,
    rect: Rect,
    bg: crate::backend::Color,
    border: crate::backend::Color,
    viewport: WidgetViewport,
    border_px: f32,
    corner_radius: f32,
    flatness: f32,
) {
    let (ndc_min, ndc_max) = ndc_bounds(rect, viewport);
    let px_w = rect.width * viewport.cell_w;
    let px_h = rect.height * viewport.cell_h;
    prims.push(GpuPrimitive::WidgetInstance {
        widget_type: "patcher-node".to_string(),
        instance: WidgetInstance {
            ndc_min,
            ndc_max,
            value_t: 0.0,
            orientation: 0.0,
            itime: viewport.time_seconds,
            uniform_a: [border_px, flatness, 0.0, 0.0],
            uniform_b: [0.0; 4],
            uniform_c: [0.0; 4],
            uniform_d: [0.0; 4],
            color_a: border.to_rgba(),
            color_b: bg.to_rgba(),
            color_c: [0.0; 4],
            color_d: [0.0; 4],
            corner_radius,
            pixel_aspect: if px_h > 0.0 { px_w / px_h } else { 1.0 },
        },
        is_background: false,
    });
}

fn push_flat_panel_chrome(
    prims: &mut Vec<GpuPrimitive>,
    rect: Rect,
    bg: crate::backend::Color,
    border: crate::backend::Color,
    viewport: WidgetViewport,
    zoom: f32,
    radius_px: f32,
    border_px: f32,
) {
    let (ndc_min, ndc_max) = ndc_bounds(rect, viewport);
    let px_w = rect.width * viewport.cell_w;
    let px_h = rect.height * viewport.cell_h;
    prims.push(GpuPrimitive::WidgetInstance {
        widget_type: "patcher-panel".to_string(),
        instance: WidgetInstance {
            ndc_min,
            ndc_max,
            value_t: 0.0,
            orientation: 0.0,
            itime: viewport.time_seconds,
            uniform_a: [border_px, 0.0, 0.0, 0.0],
            uniform_b: [0.0; 4],
            uniform_c: [0.0; 4],
            uniform_d: [0.0; 4],
            color_a: border.to_rgba(),
            color_b: bg.to_rgba(),
            color_c: [0.0; 4],
            color_d: [0.0; 4],
            corner_radius: normalized_corner_radius(rect, viewport, radius_px * zoom),
            pixel_aspect: if px_h > 0.0 { px_w / px_h } else { 1.0 },
        },
        is_background: false,
    });
}

fn push_node_edit_selection(
    prims: &mut Vec<GpuPrimitive>,
    rect: Rect,
    edit: Option<&PatcherTextEdit>,
    font_size: f32,
    zoom: f32,
) {
    let Some(edit) = edit else {
        return;
    };
    let Some((start, end)) = text_selection_range(&edit.state) else {
        return;
    };
    let Some(start_x) = measured_cursor_offset(&edit.text, font_size, start) else {
        return;
    };
    let Some(selection_end_x) = measured_cursor_offset(&edit.text, font_size, end) else {
        return;
    };
    let x = rect.col + NODE_TEXT_COL_OFFSET * zoom + start_x * zoom;
    let end_x = rect.col + NODE_TEXT_COL_OFFSET * zoom + selection_end_x * zoom;
    let width = end_x - x;
    if width <= 0.0 {
        return;
    }
    prims.push(GpuPrimitive::ForegroundRect(GpuRectPrimitive {
        rect: Rect {
            row: rect.row + 0.18 * zoom,
            col: x,
            width,
            height: (rect.height - 0.36 * zoom).max(0.1),
        },
        color: theme::PATCHER_EDIT_SELECTION(),
    }));
}

fn push_node_edit_cursor(
    prims: &mut Vec<GpuPrimitive>,
    rect: Rect,
    edit: Option<&PatcherTextEdit>,
    font_size: f32,
    zoom: f32,
) {
    let Some(edit) = edit else {
        return;
    };
    let cursor_pos = edit.state.cursor_pos.min(edit.text.chars().count());
    let Some(cursor_x) = measured_cursor_offset(&edit.text, font_size, cursor_pos) else {
        return;
    };
    let x = rect.col + NODE_TEXT_COL_OFFSET * zoom + cursor_x * zoom;
    prims.push(GpuPrimitive::ForegroundRect(GpuRectPrimitive {
        rect: Rect {
            row: rect.row + 0.23 * zoom,
            col: x,
            width: 0.08 * zoom,
            height: (rect.height - 0.46 * zoom).max(0.1),
        },
        color: theme::PATCHER_EDIT_CURSOR(),
    }));
}

fn push_node_label(
    prims: &mut Vec<GpuPrimitive>,
    node: &PatchNode,
    probe: Option<&ProbeAttrs>,
    rect: Rect,
    head_color: crate::backend::Color,
    edit: Option<&PatcherTextEdit>,
    autocomplete_ghost: Option<&str>,
    hovered_arg: Option<usize>,
    zoom: f32,
) {
    let font_size = node_font_size(node);
    let text_row = if node.kind == NodeKind::CodeIsland {
        rect.row + 0.55 * zoom
    } else {
        rect.row + (rect.height - zoom) * 0.5
    };
    let text_col = rect.col + NODE_TEXT_COL_OFFSET * zoom;
    if let Some(edit) = edit {
        prims.push(GpuPrimitive::ProportionalText(
            GpuProportionalTextPrimitive {
                row: text_row,
                col: text_col,
                align_width: rect.width - 1.84 * zoom,
                h_align: 0.0,
                text: edit.text.clone(),
                font_size,
                scale: zoom,
                fg: head_color,
                bg: crate::backend::Color::rgba(0.0, 0.0, 0.0, 0.0),
                face: crate::ui::glyph_atlas::TextFace::Regular,
                fade_width: 0.0,
            },
        ));
        if let Some(ghost) = autocomplete_ghost
            && let Some(cursor_x) = measured_cursor_offset(
                &edit.text,
                font_size,
                edit.state.cursor_pos.min(edit.text.chars().count()),
            )
        {
            let ghost_col = text_col + cursor_x * zoom;
            prims.push(GpuPrimitive::ProportionalText(
                GpuProportionalTextPrimitive {
                    row: text_row,
                    col: ghost_col,
                    align_width: (rect.col + rect.width - ghost_col - 0.92 * zoom).max(0.0),
                    h_align: 0.0,
                    text: ghost.to_string(),
                    font_size,
                    scale: zoom,
                    fg: theme::PATCHER_TEXT_MUTED(),
                    bg: crate::backend::Color::rgba(0.0, 0.0, 0.0, 0.0),
                    face: crate::ui::glyph_atlas::TextFace::Regular,
                    fade_width: 0.0,
                },
            ));
        }
        return;
    }
    let header = build_node_header_label(node, probe);
    let label = header.text;
    let (head, tail, tail_start) = split_label_head_tail(&label);
    let bg = crate::backend::Color::rgba(0.0, 0.0, 0.0, 0.0);
    prims.push(GpuPrimitive::ProportionalText(
        GpuProportionalTextPrimitive {
            row: text_row,
            col: text_col,
            align_width: rect.width - 1.84 * zoom,
            h_align: 0.0,
            text: head.to_string(),
            font_size,
            scale: zoom,
            fg: head_color,
            bg,
            face: crate::ui::glyph_atlas::TextFace::Regular,
            fade_width: 0.0,
        },
    ));
    if tail.is_empty() {
        return;
    }
    let tail_end = tail_start + tail.chars().count();
    // The hovered inlet's token is tinted so the tooltip's subject is obvious;
    // everything around it keeps the ordinary tail color.
    let hovered_span = hovered_arg
        .and_then(|arg_index| {
            header
                .arg_spans
                .into_iter()
                .find(|(idx, _)| *idx == arg_index)
        })
        .map(|(_, span)| span.start.max(tail_start)..span.end.min(tail_end))
        .filter(|span| span.start < span.end);
    let runs = match hovered_span {
        Some(span) => vec![
            (tail_start..span.start, theme::PATCHER_NODE_TAIL_TEXT()),
            (
                span.start..span.end,
                theme::PATCHER_NODE_TAIL_TEXT_HOVER(),
            ),
            (span.end..tail_end, theme::PATCHER_NODE_TAIL_TEXT()),
        ],
        None => vec![(tail_start..tail_end, theme::PATCHER_NODE_TAIL_TEXT())],
    };
    for (range, color) in runs {
        if range.start >= range.end {
            continue;
        }
        let Some(run_offset) = measured_cursor_offset(&label, font_size, range.start) else {
            return;
        };
        let run_col = text_col + run_offset * zoom;
        let text: String = label
            .chars()
            .skip(range.start)
            .take(range.end - range.start)
            .collect();
        prims.push(GpuPrimitive::ProportionalText(
            GpuProportionalTextPrimitive {
                row: text_row,
                col: run_col,
                align_width: (rect.col + rect.width - run_col - 0.92 * zoom).max(0.0),
                h_align: 0.0,
                text,
                font_size,
                scale: zoom,
                fg: color,
                bg,
                face: crate::ui::glyph_atlas::TextFace::Regular,
                fade_width: 0.0,
            },
        ));
    }
}

/// A probe's live value, right-aligned in the room `node_width_label` reserved
/// for it, so changing digits never move the header or resize the box. Dimmed
/// while there is no frame (`—`) or the frame is held (stale).
fn push_probe_value(
    prims: &mut Vec<GpuPrimitive>,
    node: &PatchNode,
    rect: Rect,
    value: &ProbeValueDisplay,
    zoom: f32,
) {
    let text_row = rect.row + (rect.height - zoom) * 0.5;
    let text_col = rect.col + NODE_TEXT_COL_OFFSET * zoom;
    prims.push(GpuPrimitive::ProportionalText(
        GpuProportionalTextPrimitive {
            row: text_row,
            col: text_col,
            align_width: (rect.width - 1.84 * zoom).max(0.0),
            h_align: 1.0,
            text: value.text.clone(),
            font_size: node_font_size(node),
            scale: zoom,
            fg: if value.dimmed {
                theme::PATCHER_TEXT_MUTED()
            } else {
                theme::PATCHER_NODE_TEXT()
            },
            bg: crate::backend::Color::rgba(0.0, 0.0, 0.0, 0.0),
            face: crate::ui::glyph_atlas::TextFace::Regular,
            fade_width: 0.0,
        },
    ));
}

/// Small text for the scope's axis labels.
const SCOPE_LABEL_FONT_SIZE: f32 = 9.5;
/// Space between the range labels and the trace, in cells at zoom 1.
const SCOPE_GUTTER_GAP: f32 = 0.45;
/// Plot inset from the node edges, in cells at zoom 1.
const SCOPE_PLOT_INSET_X: f32 = 0.7;
const SCOPE_PLOT_INSET_BOTTOM: f32 = 0.55;
/// Trace outline and zero line widths, in design pixels.
const SCOPE_TRACE_HALF_WIDTH_PX: f32 = 0.75;
const SCOPE_GRID_HALF_WIDTH_PX: f32 = 0.5;
/// Opacity of the filled min/max band under the outline.
const SCOPE_BAND_ALPHA: f32 = 0.32;
/// A held (stale) frame draws at this fraction of its normal opacity.
const SCOPE_STALE_ALPHA: f32 = 0.45;

/// The plot area of a scope node drawn at `rect` with its header row at
/// `header_rect`.
pub(super) fn scope_plot_rect(rect: Rect, header_rect: Rect, zoom: f32) -> Rect {
    let top = header_rect.row + header_rect.height;
    Rect {
        col: rect.col + SCOPE_PLOT_INSET_X * zoom,
        row: top,
        width: (rect.width - 2.0 * SCOPE_PLOT_INSET_X * zoom).max(0.0),
        height: (rect.row + rect.height - SCOPE_PLOT_INSET_BOTTOM * zoom - top).max(0.0),
    }
}

/// The scope plot: the ring's per-column min/max envelope as a translucent
/// band with its top and bottom edges stroked, a faint zero line when 0 is
/// in range, the range's max/min labelled small in a left gutter at the
/// plot's top and bottom, and `—` centred when there is nothing to draw. Everything
/// dims when the frame is held (stale).
fn push_probe_scope(
    prims: &mut Vec<GpuPrimitive>,
    rect: Rect,
    header_rect: Rect,
    frame: Option<&crate::live_audio::ProbeFrame>,
    viewport: WidgetViewport,
    zoom: f32,
) {
    let plot = scope_plot_rect(rect, header_rect, zoom);
    if plot.width <= 0.0 || plot.height <= 0.0 {
        return;
    }
    let transparent = crate::backend::Color::rgba(0.0, 0.0, 0.0, 0.0);
    let muted = theme::PATCHER_TEXT_MUTED();
    let label = |text: String, row: f32, gutter: f32| {
        GpuPrimitive::ProportionalText(GpuProportionalTextPrimitive {
            row,
            col: plot.col,
            align_width: gutter,
            h_align: 1.0,
            text,
            font_size: SCOPE_LABEL_FONT_SIZE,
            scale: zoom,
            fg: muted,
            bg: transparent,
            face: crate::ui::glyph_atlas::TextFace::Regular,
            fade_width: 0.0,
        })
    };
    let pairs = frame.and_then(|frame| frame.scope.as_deref());
    let range = frame.and_then(scope_display_range);
    let (Some(frame), Some(pairs), Some(range)) = (frame, pairs, range) else {
        prims.push(GpuPrimitive::ProportionalText(
            GpuProportionalTextPrimitive {
                row: plot.row + (plot.height - zoom) * 0.5,
                col: plot.col,
                align_width: plot.width,
                h_align: 0.5,
                text: PROBE_NO_VALUE.to_string(),
                font_size: super::metrics::NODE_FONT_SIZE,
                scale: zoom,
                fg: muted,
                bg: transparent,
                face: crate::ui::glyph_atlas::TextFace::Regular,
                fade_width: 0.0,
            },
        ));
        return;
    };
    // The range labels sit in a left gutter, right-aligned against the
    // trace, so they never draw over it.
    let max_label = format_probe_value(range.1);
    let min_label = format_probe_value(range.0);
    let label_width = |text: &str| {
        measured_text_width(text, SCOPE_LABEL_FONT_SIZE).unwrap_or_else(|| {
            super::display::estimated_label_width_cells(text, SCOPE_LABEL_FONT_SIZE)
        })
    };
    let gutter = ((label_width(&max_label).max(label_width(&min_label)) + SCOPE_GUTTER_GAP)
        * zoom)
        .min(plot.width * 0.4);
    let labels = [
        label(max_label, plot.row, gutter - SCOPE_GUTTER_GAP * zoom),
        label(
            min_label,
            plot.row + plot.height - 0.8 * zoom,
            gutter - SCOPE_GUTTER_GAP * zoom,
        ),
    ];
    let plot = Rect {
        col: plot.col + gutter,
        width: plot.width - gutter,
        ..plot
    };
    let alpha = if frame.stale { SCOPE_STALE_ALPHA } else { 1.0 };
    let trace = theme::PATCHER_PORT_OUTPUT();
    let trace = with_alpha_scale(trace, alpha);
    let band = crate::backend::Color::rgba(trace.r, trace.g, trace.b, SCOPE_BAND_ALPHA * alpha);
    let grid = crate::backend::Color::rgba(muted.r, muted.g, muted.b, 0.35 * alpha);
    let mut mesh = super::super::stroke::ShadedMesh::new();
    if range.0 < 0.0 && range.1 > 0.0 {
        let zero_row = plot.row + plot.height * range.1 / (range.1 - range.0);
        mesh.push_polyline(
            &[[plot.col, zero_row], [plot.col + plot.width, zero_row]],
            grid,
            viewport,
            SCOPE_GRID_HALF_WIDTH_PX,
        );
    }
    // About one column per two design pixels of plot; more only adds vertices.
    let max_columns = super::super::scope::points_for_plot_width(plot.width, viewport, 0.5, 16, 512);
    let columns = scope_columns(pairs, plot, range, max_columns);
    for run in scope_column_runs(&columns) {
        let tops = run.iter().map(|c| [c.x, c.top]).collect::<Vec<_>>();
        let bottoms = run.iter().map(|c| [c.x, c.bottom]).collect::<Vec<_>>();
        mesh.push_band(&tops, &bottoms, band);
        mesh.push_polyline(&tops, trace, viewport, SCOPE_TRACE_HALF_WIDTH_PX);
        mesh.push_polyline(&bottoms, trace, viewport, SCOPE_TRACE_HALF_WIDTH_PX);
    }
    mesh.push_into(prims);
    prims.extend(labels);
}

/// Lowest frequency the spectrogram view shows; the top is Nyquist.
const SPECTROGRAM_MIN_HZ: f32 = 20.0;

/// The spectrogram plot: the probe's FFT waterfall (time left→right, log
/// frequency bottom→top) drawn by the GPU live-spectrogram pass from the
/// spectrogram store, or `—` centred while there is no frame yet. Reading
/// the frame registers a paint dependency, so each new slice repaints.
fn push_probe_spectrogram(
    prims: &mut Vec<GpuPrimitive>,
    rect: Rect,
    header_rect: Rect,
    bg: crate::backend::Color,
    data_key: Option<&str>,
    zoom: f32,
) {
    let plot = scope_plot_rect(rect, header_rect, zoom);
    if plot.width <= 0.0 || plot.height <= 0.0 {
        return;
    }
    let frame = data_key.and_then(|key| Some((key, crate::live_audio::spectrogram_frame(key)?)));
    let Some((data_key, frame)) = frame else {
        prims.push(GpuPrimitive::ProportionalText(GpuProportionalTextPrimitive {
            row: plot.row + (plot.height - zoom) * 0.5,
            col: plot.col,
            align_width: plot.width,
            h_align: 0.5,
            text: PROBE_NO_VALUE.to_string(),
            font_size: super::metrics::NODE_FONT_SIZE,
            scale: zoom,
            fg: theme::PATCHER_TEXT_MUTED(),
            bg: crate::backend::Color::rgba(0.0, 0.0, 0.0, 0.0),
            face: crate::ui::glyph_atlas::TextFace::Regular,
            fade_width: 0.0,
        }));
        return;
    };
    let hot = theme::PATCHER_PORT_OUTPUT();
    let mix = |a: crate::backend::Color, b: crate::backend::Color, t: f32| {
        crate::backend::Color::rgba(
            a.r + (b.r - a.r) * t,
            a.g + (b.g - a.g) * t,
            a.b + (b.b - a.b) * t,
            1.0,
        )
    };
    let white = crate::backend::Color::rgba(1.0, 1.0, 1.0, 1.0);
    prims.push(GpuPrimitive::LiveSpectrogram(super::super::GpuLiveSpectrogramPrimitive {
        rect: plot,
        data_key: data_key.to_string(),
        mode: 0,
        freq_scale: 0,
        min_hz: SPECTROGRAM_MIN_HZ,
        max_hz: frame.sample_rate * 0.5,
        min_color: mix(bg, hot, 0.15),
        mid_color: hot,
        max_color: mix(hot, white, 0.75),
        eq_line_color: hot,
        eq_fill_color: hot,
        background_color: crate::backend::Color::rgba(bg.r, bg.g, bg.b, 0.0),
    }));
}

/// Split plotted columns at gaps (a run of non-finite pairs leaves a hole in
/// the column x spacing) so the band and outline don't bridge them.
fn scope_column_runs(columns: &[super::probe::ScopeColumn]) -> Vec<&[super::probe::ScopeColumn]> {
    if columns.len() < 2 {
        return if columns.is_empty() { Vec::new() } else { vec![columns] };
    }
    let step = columns
        .windows(2)
        .map(|pair| pair[1].x - pair[0].x)
        .fold(f32::INFINITY, f32::min);
    let mut runs = Vec::new();
    let mut start = 0;
    for index in 1..columns.len() {
        if columns[index].x - columns[index - 1].x > step * 1.5 {
            runs.push(&columns[start..index]);
            start = index;
        }
    }
    runs.push(&columns[start..]);
    runs
}

fn split_label_head_tail(label: &str) -> (&str, &str, usize) {
    let trimmed_start = label
        .find(|ch: char| !ch.is_whitespace())
        .unwrap_or(label.len());
    let trimmed = label[trimmed_start..].trim_end();
    match trimmed.find(char::is_whitespace) {
        Some(idx) => {
            let tail_start = trimmed[idx..]
                .find(|ch: char| !ch.is_whitespace())
                .map(|tail_idx| idx + tail_idx)
                .unwrap_or(trimmed.len());
            let head = &trimmed[..idx];
            let tail = &trimmed[tail_start..];
            let tail_start = label[..trimmed_start + tail_start].chars().count();
            (head, tail, tail_start)
        }
        None => (trimmed, "", trimmed.chars().count()),
    }
}

fn push_port(
    prims: &mut Vec<GpuPrimitive>,
    center: (f32, f32),
    input: bool,
    node_bg: crate::backend::Color,
    highlighted: bool,
    viewport: WidgetViewport,
    zoom: f32,
) {
    let color = if highlighted {
        theme::PATCHER_NODE_SELECTED_BORDER()
    } else if input {
        theme::PATCHER_PORT_INPUT()
    } else {
        theme::PATCHER_PORT_OUTPUT()
    };
    let outer_radius_px = super::geometry::port_outer_radius_px(zoom);
    let rect = Rect {
        row: center.1 - outer_radius_px / viewport.cell_h.max(1.0),
        col: center.0 - outer_radius_px / viewport.cell_w.max(1.0),
        width: (outer_radius_px * 2.0) / viewport.cell_w.max(1.0),
        height: (outer_radius_px * 2.0) / viewport.cell_h.max(1.0),
    };
    let (ndc_min, ndc_max) = ndc_bounds(rect, viewport);
    let visible_half = if input { 1.0 } else { -1.0 };
    prims.push(GpuPrimitive::WidgetInstance {
        widget_type: "patcher-port".to_string(),
        instance: WidgetInstance {
            ndc_min,
            ndc_max,
            value_t: visible_half,
            orientation: 0.0,
            itime: viewport.time_seconds,
            uniform_a: [
                PORT_INNER_DIAMETER_PX / PORT_OUTER_DIAMETER_PX,
                0.0,
                0.0,
                0.0,
            ],
            uniform_b: [0.0; 4],
            uniform_c: [0.0; 4],
            uniform_d: [0.0; 4],
            color_a: color.to_rgba(),
            color_b: node_bg.to_rgba(),
            color_c: [0.0; 4],
            color_d: [0.0; 4],
            corner_radius: 0.0,
            pixel_aspect: 1.0,
        },
        is_background: false,
    });
}

fn push_node_resize_handles(
    prims: &mut Vec<GpuPrimitive>,
    rect: Rect,
    selected: bool,
    editing: bool,
    viewport: WidgetViewport,
    zoom: f32,
) {
    if !selected || editing {
        return;
    }
    let size_px = NODE_RESIZE_HANDLE_SIZE_CELLS * zoom * viewport.cell_h.max(1.0);
    let width = size_px / viewport.cell_w.max(1.0);
    let height = size_px / viewport.cell_h.max(1.0);
    for (_, center) in node_resize_handle_centers(rect) {
        prims.push(GpuPrimitive::ForegroundRect(GpuRectPrimitive {
            rect: Rect {
                col: center.0 - width * 0.5,
                row: center.1 - height * 0.5,
                width,
                height,
            },
            color: theme::PATCHER_NODE_SELECTED_BORDER(),
        }));
    }
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

fn ease_out_cubic(t: f32) -> f32 {
    let u = 1.0 - t.clamp(0.0, 1.0);
    1.0 - u * u * u
}

/// Overshoots slightly past 1.0 before settling, so a materializing node reads
/// as popping into place rather than merely arriving.
fn ease_out_back(t: f32) -> f32 {
    const C1: f32 = 1.70158;
    const C3: f32 = C1 + 1.0;
    let u = t.clamp(0.0, 1.0) - 1.0;
    1.0 + C3 * u * u * u + C1 * u * u
}

fn lerp_rgba(a: [f32; 4], b: [f32; 4], t: f32) -> [f32; 4] {
    [
        lerp(a[0], b[0], t),
        lerp(a[1], b[1], t),
        lerp(a[2], b[2], t),
        lerp(a[3], b[3], t),
    ]
}

fn rgba_color(rgba: [f32; 4]) -> crate::backend::Color {
    crate::backend::Color::rgba(rgba[0], rgba[1], rgba[2], rgba[3])
}

fn lerp_rect(a: Rect, b: Rect, t: f32) -> Rect {
    Rect {
        col: lerp(a.col, b.col, t),
        row: lerp(a.row, b.row, t),
        width: lerp(a.width, b.width, t),
        height: lerp(a.height, b.height, t),
    }
}

fn scale_rect_about_center(rect: Rect, scale: f32) -> Rect {
    let width = rect.width * scale;
    let height = rect.height * scale;
    Rect {
        col: rect.col + (rect.width - width) * 0.5,
        row: rect.row + (rect.height - height) * 0.5,
        width,
        height,
    }
}

fn with_alpha_scale(color: crate::backend::Color, scale: f32) -> crate::backend::Color {
    crate::backend::Color::rgba(color.r, color.g, color.b, color.a * scale)
}

/// Chrome rect, normalized corner radius, colours, and whether the prompt text
/// is yet visible, for a bubble partway through its grow-in. Returns `None`
/// once the bubble has settled.
pub(super) fn agentic_appear_chrome(
    created_at: Instant,
    rect: Rect,
    fill: crate::backend::Color,
    border: crate::backend::Color,
    viewport: WidgetViewport,
    zoom: f32,
) -> Option<(
    Rect,
    f32,
    crate::backend::Color,
    crate::backend::Color,
    bool,
)> {
    let elapsed = created_at.elapsed().as_secs_f32();
    if elapsed >= AGENTIC_APPEAR_SECS {
        return None;
    }
    let progress = (elapsed / AGENTIC_APPEAR_SECS).clamp(0.0, 1.0);
    // Fade completes early so the box is solid for most of the grow.
    let (grown, corner_radius, fill, border) = agentic_scaled_chrome(
        rect,
        ease_out_back(progress).min(1.0),
        ease_out_cubic((progress / 0.6).min(1.0)),
        fill,
        border,
        viewport,
        zoom,
    );
    Some((
        grown,
        corner_radius,
        fill,
        border,
        progress >= AGENTIC_APPEAR_TEXT_AT,
    ))
}

/// Chrome for a bubble that is partway in or out of existence. `expansion` runs
/// 0 (smallest, most rounded) to 1 (the settled card); `alpha` scales the
/// colours independently so a grow-in can fade faster than it scales.
fn agentic_scaled_chrome(
    rect: Rect,
    expansion: f32,
    alpha: f32,
    fill: crate::backend::Color,
    border: crate::backend::Color,
    viewport: WidgetViewport,
    zoom: f32,
) -> (Rect, f32, crate::backend::Color, crate::backend::Color) {
    let scaled = scale_rect_about_center(rect, lerp(AGENTIC_APPEAR_START_SCALE, 1.0, expansion));
    let start_radius = normalized_corner_radius(
        scaled,
        viewport,
        ui_design_px(AGENTIC_APPEAR_START_RADIUS_PX) / PATCHER_NODE_RADIUS_GAIN * zoom,
    );
    (
        scaled,
        lerp(
            start_radius,
            agentic_card_corner_radius(scaled, viewport, zoom),
            expansion.clamp(0.0, 1.0),
        ),
        with_alpha_scale(fill, alpha),
        with_alpha_scale(border, alpha),
    )
}

/// The grow-in played backwards, for a bubble dismissed with Escape. Returns
/// `None` once the shrink-out has played to the end — the caller stops drawing
/// the bubble at that point.
pub(super) fn agentic_close_chrome(
    closing_at: Instant,
    rect: Rect,
    fill: crate::backend::Color,
    border: crate::backend::Color,
    viewport: WidgetViewport,
    zoom: f32,
) -> Option<(
    Rect,
    f32,
    crate::backend::Color,
    crate::backend::Color,
    bool,
)> {
    let elapsed = closing_at.elapsed().as_secs_f32();
    if elapsed >= AGENTIC_CLOSE_SECS {
        return None;
    }
    let progress = (elapsed / AGENTIC_CLOSE_SECS).clamp(0.0, 1.0);
    // No overshoot on the way out — a dismissal that bulges first reads as a
    // glitch rather than a flourish.
    let (shrunk, corner_radius, fill, border) = agentic_scaled_chrome(
        rect,
        1.0 - ease_out_cubic(progress),
        1.0 - progress,
        fill,
        border,
        viewport,
        zoom,
    );
    // Text goes immediately, so it never renders wider than the shrinking box.
    Some((shrunk, corner_radius, fill, border, false))
}

/// Chrome rect, normalized corner radius and colours for a node partway through
/// its agentic completion morph. Returns `None` once the morph has finished, or
/// when no start pose was recorded.
#[allow(clippy::type_complexity)]
pub(super) fn agentic_morph_chrome(
    morph: &AgenticMorph,
    rect: Rect,
    resting_bg: crate::backend::Color,
    resting_border: crate::backend::Color,
    viewport: WidgetViewport,
    origin: (f32, f32),
    zoom: f32,
) -> Option<(
    Rect,
    f32,
    crate::backend::Color,
    crate::backend::Color,
    f32,
)> {
    let elapsed = morph.started_at.elapsed().as_secs_f32();
    if elapsed >= AGENTIC_MORPH_COLOR_SECS {
        return None;
    }
    let flash = theme::PATCHER_CABLE();
    // The border flashes to the cable colour as the shape lands, then settles
    // back to the node's resting border over the remainder of the window.
    let border = if elapsed <= AGENTIC_MORPH_SHAPE_SECS {
        flash
    } else {
        let settle = ease_out_cubic(
            (elapsed - AGENTIC_MORPH_SHAPE_SECS)
                / (AGENTIC_MORPH_COLOR_SECS - AGENTIC_MORPH_SHAPE_SECS),
        );
        rgba_color(lerp_rgba(flash.to_rgba(), resting_border.to_rgba(), settle))
    };
    let Some(from) = morph.from else {
        return Some((
            rect,
            normalized_corner_radius(
                rect,
                viewport,
                ui_design_px(NODE_CORNER_RADIUS_PX) * zoom,
            ),
            resting_bg,
            border,
            NODE_CHROME_FLATNESS,
        ));
    };
    let progress = (elapsed / AGENTIC_MORPH_SHAPE_SECS).clamp(0.0, 1.0);
    let (model_x, model_y, model_w, model_h) = from.model_rect;
    let from_rect = Rect {
        col: origin.0 + model_x * zoom,
        row: origin.1 + model_y * zoom,
        width: model_w * zoom,
        height: model_h * zoom,
    };
    let chrome_rect = lerp_rect(from_rect, rect, ease_out_back(progress));
    let shape_t = ease_out_cubic(progress);
    // Normalize against the rect actually being drawn so the radius tracks the
    // chrome as it resizes.
    let target_corner = normalized_corner_radius(
        chrome_rect,
        viewport,
        ui_design_px(NODE_CORNER_RADIUS_PX) * zoom,
    );
    // The card starts at its own resting radius and opens up into the node's,
    // so the morph still carries a shape beat now that the bubble is no longer
    // drawn square.
    let corner_radius = lerp(
        agentic_card_corner_radius(chrome_rect, viewport, zoom),
        target_corner,
        shape_t,
    );
    let bg = rgba_color(lerp_rgba(from.fill, resting_bg.to_rgba(), shape_t));
    let border = rgba_color(lerp_rgba(from.border, border.to_rgba(), shape_t));
    // The card is flat and the node is lit, so the morph gains its bevel over
    // the same window it gains its shape — the shading arrives with the form
    // rather than snapping on at the end.
    let flatness = lerp(AGENTIC_CARD_FLATNESS, NODE_CHROME_FLATNESS, shape_t);
    Some((chrome_rect, corner_radius, bg, border, flatness))
}

/// A resting node keeps the full fake-3d treatment: at pill size the bevel is
/// most of what gives it its physicality.
pub(super) const NODE_CHROME_FLATNESS: f32 = 0.0;
/// The agentic bubble card takes none of it. It is a large flat surface, and
/// the bevel's diffuse falloff reads as a smudge as it approaches the border.
pub(super) const AGENTIC_CARD_FLATNESS: f32 = 1.0;

/// `normalized_corner_radius`' floor — the squarest corner the node shader will
/// draw.
pub(super) const SQUARE_CORNER_RADIUS: f32 = 0.001;

/// The `patcher-node` shader multiplies `corner_radius` by 1.5 before using it
/// as an SDF radius; `patcher-panel` uses it as given. Both read the value
/// normalized against half the rect's pixel height, so a radius quoted in true
/// pixels has to have this divided back out for `patcher-node` — otherwise the
/// bubble card and the box inset into it round by visibly different amounts
/// despite being handed the same number.
const PATCHER_NODE_RADIUS_GAIN: f32 = 1.5;

/// The bubble card's resting corner radius, normalized for `rect`.
///
/// Recomputed against whatever rect is actually being drawn, so the radius
/// holds its pixel size as the card grows line by line; scaled by `zoom` so it
/// also holds it across the canvas zoom.
pub(super) fn agentic_card_corner_radius(
    rect: Rect,
    viewport: WidgetViewport,
    zoom: f32,
) -> f32 {
    normalized_corner_radius(
        rect,
        viewport,
        ui_design_px(AGENTIC_CARD_RADIUS_PX) / PATCHER_NODE_RADIUS_GAIN * zoom,
    )
}

fn normalized_corner_radius(rect: Rect, viewport: WidgetViewport, radius_px: f32) -> f32 {
    if radius_px <= 0.0 {
        return 0.001;
    }
    let px_h = (rect.height * viewport.cell_h).max(1.0);
    ((radius_px * 2.0) / px_h).clamp(0.001, 0.5)
}

/// A true circle, for the spinner dots and the send chevron's disc.
///
/// Not `push_rounded_rect` with a big radius: that goes through
/// `normalized_corner_radius`, which clamps at 0.5 — half of the 1.0 the `box`
/// shader needs to round a square all the way — so a "disc" asked for that way
/// comes out a squircle no matter how large a radius it is handed.
fn push_disc(
    prims: &mut Vec<GpuPrimitive>,
    rect: Rect,
    color: crate::backend::Color,
    viewport: WidgetViewport,
) {
    let (ndc_min, ndc_max) = ndc_bounds(rect, viewport);
    let px_w = rect.width * viewport.cell_w;
    let px_h = rect.height * viewport.cell_h;
    prims.push(GpuPrimitive::WidgetInstance {
        widget_type: "box".to_string(),
        instance: WidgetInstance {
            ndc_min,
            ndc_max,
            value_t: 0.0,
            orientation: 0.0,
            itime: viewport.time_seconds,
            uniform_a: [0.0; 4],
            uniform_b: [0.0; 4],
            uniform_c: [0.0; 4],
            uniform_d: [0.0; 4],
            color_a: color.to_rgba(),
            color_b: [0.0; 4],
            color_c: [0.0; 4],
            color_d: [0.0; 4],
            // The shader caps this at `min(aspect, 1.0)`, which is a full round
            // on a rect that is square in pixels.
            corner_radius: 1.0,
            pixel_aspect: if px_h > 0.0 { px_w / px_h } else { 1.0 },
        },
        is_background: false,
    });
}

fn push_rounded_rect(
    prims: &mut Vec<GpuPrimitive>,
    rect: Rect,
    color: crate::backend::Color,
    viewport: WidgetViewport,
    radius_px: f32,
    is_background: bool,
) {
    let (ndc_min, ndc_max) = ndc_bounds(rect, viewport);
    let px_w = rect.width * viewport.cell_w;
    let px_h = rect.height * viewport.cell_h;
    prims.push(GpuPrimitive::WidgetInstance {
        widget_type: "box".to_string(),
        instance: WidgetInstance {
            ndc_min,
            ndc_max,
            value_t: 0.0,
            orientation: 0.0,
            itime: viewport.time_seconds,
            uniform_a: [0.0; 4],
            uniform_b: [0.0; 4],
            uniform_c: [0.0; 4],
            uniform_d: [0.0; 4],
            color_a: color.to_rgba(),
            color_b: [0.0; 4],
            color_c: [0.0; 4],
            color_d: [0.0; 4],
            corner_radius: normalized_corner_radius(rect, viewport, radius_px),
            pixel_aspect: if px_h > 0.0 { px_w / px_h } else { 1.0 },
        },
        is_background,
    });
}
