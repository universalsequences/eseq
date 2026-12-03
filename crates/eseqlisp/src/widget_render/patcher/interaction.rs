use std::collections::HashSet;
use std::time::{Duration, Instant};

use crossterm::event::{KeyModifiers, MouseEventKind};

use crate::layout::{LayoutNode, Rect};
use crate::ui::platform::has_primary_shortcut_modifier;
use crate::widget_render::trigger_alignment_haptic;

use super::comment::{comment_body, comment_cursor_at};
use super::alignment::{align_dragged_primary_position, clear_alignment};
use super::assets::autocomplete_asset_paths_for_node;
use super::connect::connection_exists;
use super::display::{
    editable_node_text, node_display_label, node_font_size, node_min_size_for_ports,
    node_size_for_ports,
};
use super::emit::debug_log_patch_lisp;
use super::geometry::{
    connection_endpoints_at, hit_patcher_cable, hit_patcher_cable_handle,
    hit_patcher_input_port_with_rects, hit_patcher_label_arg_with_rects, hit_patcher_node,
    hit_patcher_node_resize_handle_with_rects, hit_patcher_node_with_rects,
    hit_patcher_output_port_with_rects, hit_patcher_segmented_cable_horizontal_segment,
    nearest_patcher_input_port, nearest_patcher_output_port, patch_content_size,
    patch_input_indices, patch_input_slot_counts, patch_node_rects, patch_output_counts,
    patcher_back_button_rect, patcher_breadcrumb_rect, patcher_origin, patcher_zoom,
    port_center_at, rect_contains, rect_from_points, rects_intersect, screen_to_model,
};
use super::metrics::{
    CREATED_NODE_BELOW_GAP_CELLS, PATCH_ORIGIN_COL_OFFSET, PATCH_ORIGIN_ROW_OFFSET,
    SEGMENTED_CABLE_DRAG_EXTRA_RANGE_CELLS, SEGMENTED_CABLE_DRAG_PADDING_CELLS,
    WHEEL_PAN_STEP_CELLS,
};
use super::model::{
    CableEndpoint, CableSegmentInfo, InputPortRef, NodeKind, OutputPortRef, PARAM_OPTIONS_INPUT,
    Patch, is_tensor_options_source,
};
use super::state::{
    SegmentPart,
    AlignmentAxis, AlignmentSnapState, PatcherClipboard, PatcherClipboardConnection,
    PatcherClipboardNode, PatcherDragState, PatcherInteractionState, PatcherMacroEdit,
    PatcherPanState, WireSelection, active_patcher_patch, active_patcher_view_key, allocate_created_connection,
    breadcrumb_overlay_enabled,
    allocate_created_node_avoiding, bring_nodes_to_front, connection_id_from_ports,
    debug_log_edit_event, delete_connection_edit_or_mark_deleted, ensure_source_node_edit,
    get_patcher_interaction_state, get_patcher_pan_state, macro_signatures_with_visual_edits,
    next_patcher_clipboard_paste, node_edit_key, node_from_editor_text, note_touched_node,
    ordered_patch_nodes, patch_with_created_macros, patch_with_interaction_state,
    patcher_state_key, set_connection_segment_edit, set_node_edit_position, set_node_edit_size,
    set_patcher_clipboard, set_patcher_interaction_state, set_patcher_pan_state,
    source_connection_id, sync_patcher_z_order, update_patcher_hover_state,
};
use super::text::{
    begin_patcher_text_edit, patcher_text_cursor_at_col_with_zoom,
    update_patcher_text_edit_pointer,
};
use super::render::WireOverlayItem;
use super::{debug_patch_for_state, load_patch_from_props};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum PatcherChangeKind {
    None,
    Layout,
    Semantic,
}

pub(super) fn pan_patcher_by_wheel(node: &LayoutNode, mouse_kind: MouseEventKind) {
    let (delta_x, delta_y) = match mouse_kind {
        MouseEventKind::ScrollUp => (0.0, -WHEEL_PAN_STEP_CELLS),
        MouseEventKind::ScrollDown => (0.0, WHEEL_PAN_STEP_CELLS),
        MouseEventKind::ScrollLeft => (-WHEEL_PAN_STEP_CELLS, 0.0),
        MouseEventKind::ScrollRight => (WHEEL_PAN_STEP_CELLS, 0.0),
        _ => (0.0, 0.0),
    };
    pan_patcher_by_delta(node, delta_x, delta_y);
}

pub(super) fn pan_patcher_by_delta(node: &LayoutNode, delta_x: f32, delta_y: f32) {
    if delta_x == 0.0 && delta_y == 0.0 {
        return;
    }
    let key = patcher_state_key(node);
    let mut state = get_patcher_pan_state(key);
    state.viewport_width = node.rect.width;
    state.viewport_height = node.rect.height;
    state.content_width = state.content_width.max(node.rect.width);
    state.content_height = state.content_height.max(node.rect.height);
    state.offset_x += delta_x;
    state.offset_y += delta_y;
    set_patcher_pan_state(key, state);
}

pub(super) fn sync_patcher_pan_bounds_from_patch(
    node: &LayoutNode,
    state: &mut PatcherPanState,
    patch: &Patch,
) {
    state.viewport_width = node.rect.width;
    state.viewport_height = node.rect.height;
    let zoom = patcher_zoom(state);
    let content_size = patch_content_size(patch);
    state.content_width = (content_size.0 * zoom).max(node.rect.width);
    state.content_height = (content_size.1 * zoom).max(node.rect.height);
}

pub(super) fn zoom_patcher_by_magnify(
    node: &LayoutNode,
    local_col: f32,
    local_row: f32,
    delta: f64,
) -> bool {
    if delta.abs() < f64::EPSILON {
        return false;
    }
    let key = patcher_state_key(node);
    let mut state = get_patcher_pan_state(key);
    let old_zoom = patcher_zoom(&state);
    let anchor_model = screen_to_model(node.rect, &state, (local_col, local_row));
    let content_model_width = if state.content_width > 0.0 {
        state.content_width / old_zoom
    } else {
        node.rect.width / old_zoom
    };
    let content_model_height = if state.content_height > 0.0 {
        state.content_height / old_zoom
    } else {
        node.rect.height / old_zoom
    };
    state.zoom = (old_zoom * 2.0_f32.powf(delta.clamp(-1.0, 1.0) as f32))
        .clamp(super::metrics::MIN_ZOOM, super::metrics::MAX_ZOOM);
    let new_zoom = patcher_zoom(&state);
    if (new_zoom - old_zoom).abs() < f32::EPSILON {
        return false;
    }
    let origin_x = node.rect.col + PATCH_ORIGIN_COL_OFFSET;
    let origin_y = node.rect.row + PATCH_ORIGIN_ROW_OFFSET;
    state.offset_x = origin_x + anchor_model.0 * new_zoom - local_col;
    state.offset_y = origin_y + anchor_model.1 * new_zoom - local_row;
    state.viewport_width = node.rect.width;
    state.viewport_height = node.rect.height;
    state.content_width = (content_model_width * new_zoom).max(node.rect.width);
    state.content_height = (content_model_height * new_zoom).max(node.rect.height);
    set_patcher_pan_state(key, state);
    true
}

pub(super) fn load_interactive_patch_for_node(
    node: &LayoutNode,
) -> Option<(std::sync::Arc<Patch>, PatcherPanState, String)> {
    let key = patcher_state_key(node);
    let mut interaction_state = get_patcher_interaction_state(key);
    let (_, _, patch, view_key) =
        super::load_materialized_patch_for_props(key, &node.props, &interaction_state).ok()?;
    if sync_patcher_z_order(&mut interaction_state, &view_key, &patch) {
        set_patcher_interaction_state(key, interaction_state);
    }
    let mut pan_state = get_patcher_pan_state(key);
    sync_patcher_pan_bounds_from_patch(node, &mut pan_state, &patch);
    Some((patch, pan_state, view_key))
}

pub(super) fn handle_patcher_pointer_down(
    node: &LayoutNode,
    local_col: f32,
    local_row: f32,
    modifiers: KeyModifiers,
    cell_w: f32,
    cell_h: f32,
) {
    super::ties::note_cell_size(cell_w, cell_h);
    let key = patcher_state_key(node);
    let mut state = get_patcher_interaction_state(key);
    if state.active_macro.is_some()
        && breadcrumb_overlay_enabled(node)
        && rect_contains(patcher_back_button_rect(node.rect), local_col, local_row)
    {
        navigate_patcher_to_root(key, &mut state);
        return;
    }
    let Some((patch, pan_state, view_key)) = load_interactive_patch_for_node(node) else {
        return;
    };
    sync_patcher_z_order(&mut state, &view_key, &patch);
    let ordered_nodes = ordered_patch_nodes(&patch, &state, &view_key);
    let node_rects = patch_node_rects(&patch, node.rect, &pan_state);
    let hit = hit_patcher_node_with_rects(&node_rects, &ordered_nodes, local_col, local_row);
    state.last_pointer_model_position = Some(screen_to_model(
        node.rect,
        &pan_state,
        (local_col, local_row),
    ));
    if let Some(edit_node_id) = state.text_edit.as_ref().map(|edit| edit.node_id.clone()) {
        if hit.as_deref() == Some(edit_node_id.as_str()) {
            if let Some(rect) = node_rects.get(&edit_node_id)
                && let Some(edit_node) = patch.nodes.iter().find(|node| node.id == edit_node_id)
                && let Some(edit) = &mut state.text_edit
            {
                update_patcher_text_edit_pointer(
                    edit,
                    *rect,
                    (local_col, local_row),
                    node_font_size(edit_node),
                    patcher_zoom(&pan_state),
                    false,
                    false,
                );
                edit.state.selection_anchor = Some(edit.state.cursor_pos);
                edit.state.selecting = true;
            }
            set_patcher_interaction_state(key, state);
            return;
        }
        let view_key = active_patcher_view_key(&state);
        let changed =
            super::text::commit_patcher_text_edit(&mut state, &view_key, |state, edit_key| {
                super::probe::taken_probe_ids(node, state, Some(edit_key))
            });
        if changed && let Some(patch) = debug_patch_for_state(node, &state, &view_key) {
            debug_log_patch_lisp(&view_key, &patch);
        }
    }
    state.hovered_node = hit.clone();
    // The overlay floats over everything; any click elsewhere drops the wire
    // selection or tie it belongs to.
    let origin = patcher_origin(node.rect, &pan_state);
    let zoom = patcher_zoom(&pan_state);
    let wire_overlay = (state.wire_selection.is_some() || state.selected_tie.is_some())
        .then(|| {
            let (_, tie_layout) = super::ties::patch_tie_layout(&patch, &node_rects, origin, zoom);
            let (anchor, items) =
                super::render::wire_overlay_content(&patch, &state, &tie_layout, origin, zoom)?;
            Some((tie_layout, anchor, items))
        })
        .flatten();
    if let Some((tie_layout, anchor, items)) = wire_overlay {
        let selection = state.wire_selection.take();
        let selected_tie = state.selected_tie.take();
        let (_, items) = super::render::wire_overlay_layout(anchor, items, zoom);
        let clicked = items
            .iter()
            .find(|(_, rect, _)| rect_contains(*rect, local_col, local_row))
            .map(|(item, _, _)| *item);
        match (clicked, selection, selected_tie) {
            (Some(WireOverlayItem::TieUp), Some(selection), _) => {
                let count = selection.points.len().max(1) as f32;
                let position = selection.points.iter().fold((0.0, 0.0), |sum, point| {
                    (sum.0 + point.0 / count, sum.1 + point.1 / count)
                });
                let cables = selection.cables;
                let tied = super::ties::add_tie(
                    &mut state,
                    &view_key,
                    &patch,
                    position,
                    cables.clone(),
                );
                // A segmented cable tied for the first time splits into two
                // runs; the one before the tie starts where the bundle would
                // put it, and the one after follows the bundle until dragged.
                let mut tied_patch = (*patch).clone();
                if let Some(ties) = state.edit_state.cable_ties.get(&view_key) {
                    tied_patch.cable_ties = ties.clone();
                }
                let (_, tied_layout) = super::ties::patch_tie_layout(
                    &tied_patch,
                    &patch_node_rects(&tied_patch, node.rect, &pan_state),
                    origin,
                    zoom,
                );
                for cable_id in &cables {
                    let Some(connection) = patch
                        .connections
                        .iter()
                        .find(|connection| source_connection_id(connection) == *cable_id)
                    else {
                        continue;
                    };
                    if let Some(segment) = connection.segment.filter(|segment| segment.is_segmented)
                        && !tie_layout.routes.contains_key(cable_id)
                        && let Some(&first) = tied_layout
                            .auto_segment_rows
                            .get(cable_id)
                            .and_then(|rows| rows.first())
                    {
                        set_connection_segment_edit(
                            &mut state,
                            &view_key,
                            connection,
                            Some(CableSegmentInfo {
                                segment_row: first,
                                after_row: None,
                                ..segment
                            }),
                        );
                    }
                }
                state.drag = tied.then_some(PatcherDragState::TieEdited);
            }
            (Some(WireOverlayItem::Remove), Some(selection), _) => {
                let mut changed = false;
                for cable_id in &selection.cables {
                    changed |=
                        delete_connection_edit_or_mark_deleted(&mut state, &view_key, cable_id);
                }
                state.drag = changed.then_some(PatcherDragState::WiresRemoved);
            }
            (Some(WireOverlayItem::Untie), _, Some(tie_id)) => {
                state.drag = super::ties::remove_tie(&mut state, &view_key, &patch, tie_id)
                    .then_some(PatcherDragState::TieEdited);
            }
            (
                Some(item @ (WireOverlayItem::Segment | WireOverlayItem::Unsegment)),
                selection,
                selected_tie,
            ) => {
                let cables = match (&selection, selected_tie) {
                    (Some(selection), _) => selection.cables.clone(),
                    (None, Some(tie_id)) => patch
                        .cable_ties
                        .iter()
                        .find(|tie| tie.id == tie_id)
                        .map(|tie| tie.cables.clone())
                        .unwrap_or_default(),
                    (None, None) => Vec::new(),
                };
                let changed = super::set_cables_segmented(
                    node.rect,
                    &pan_state,
                    &mut state,
                    &view_key,
                    &patch,
                    &cables,
                    item == WireOverlayItem::Segment,
                );
                // The overlay stays up, now offering the inverse.
                state.wire_selection = selection;
                state.selected_tie = selected_tie;
                state.drag = changed.then_some(PatcherDragState::TieEdited);
            }
            (Some(WireOverlayItem::Count), selection, selected_tie) => {
                state.wire_selection = selection;
                state.selected_tie = selected_tie;
            }
            _ => {}
        }
        if clicked.is_some() {
            set_patcher_interaction_state(key, state);
            return;
        }
    }
    let input_indices = patch_input_indices(&patch);
    let input_slot_counts = patch_input_slot_counts(&patch, &input_indices);
    let output_counts = patch_output_counts(&patch);
    if let Some((node_id, corner)) = hit_patcher_node_resize_handle_with_rects(
        &node_rects,
        &ordered_nodes,
        &state.selected_nodes,
        &pan_state,
        local_col,
        local_row,
        cell_w,
        cell_h,
    ) && let Some(node_rect) = node_rects.get(&node_id)
        && let Some(patch_node) = patch.nodes.iter().find(|node| node.id == node_id)
    {
        bring_nodes_to_front(&mut state, &view_key, std::slice::from_ref(&node_id));
        state.selected_cable = None;
        state.drag = Some(PatcherDragState::NodeResize {
            node_id: node_id.clone(),
            corner,
            start_col: local_col,
            start_row: local_row,
            start_width: node_rect.width / patcher_zoom(&pan_state),
            start_height: node_rect.height / patcher_zoom(&pan_state),
            start_position: patch_node.position,
        });
        set_patcher_interaction_state(key, state);
        return;
    }
    if let Some((cable_id, endpoint)) = hit_patcher_cable_handle(
        &patch,
        node.rect,
        &pan_state,
        &input_indices,
        &input_slot_counts,
        &output_counts,
        state.selected_cable.as_deref(),
        local_col,
        local_row,
    ) && let Some(connection) = patch
        .connections
        .iter()
        .find(|connection| source_connection_id(connection) == cable_id)
        && let Some((start, end)) = connection_endpoints_at(
            connection,
            &node_rects,
            &input_indices,
            &input_slot_counts,
            &output_counts,
            patcher_zoom(&pan_state),
        )
    {
        state.selected_nodes.clear();
        state.selected_cable = Some(cable_id.clone());
        state.drag = Some(PatcherDragState::CableEndpoint {
            cable_id,
            endpoint,
            original_from: OutputPortRef {
                node_id: connection.from_node.clone(),
                output_index: connection.from_output,
            },
            original_to: InputPortRef {
                node_id: connection.to_node.clone(),
                input_index: connection.to_input,
            },
            start_col: start.0,
            start_row: start.1,
            end_col: end.0,
            end_row: end.1,
            current_col: local_col,
            current_row: local_row,
            target_from: None,
            target_to: None,
        });
        set_patcher_interaction_state(key, state);
        return;
    }
    if let Some(output) = hit_patcher_output_port_with_rects(
        &node_rects,
        &ordered_nodes,
        &pan_state,
        &output_counts,
        local_col,
        local_row,
        cell_w,
        cell_h,
    ) {
        bring_nodes_to_front(&mut state, &view_key, std::slice::from_ref(&output.node_id));
        let Some(node_rect) = node_rects.get(&output.node_id).copied() else {
            return;
        };
        let output_count = output_counts.get(&output.node_id).copied().unwrap_or(1);
        let start = port_center_at(
            node_rect,
            output.output_index,
            output_count,
            false,
            patcher_zoom(&pan_state),
        );
        let target = nearest_patcher_input_port(
            &patch,
            node.rect,
            &pan_state,
            &input_indices,
            &input_slot_counts,
            &output,
            local_col,
            local_row,
        );
        state.selected_nodes.clear();
        state.selected_nodes.insert(output.node_id.clone());
        note_touched_node(&mut state, &output.node_id);
        state.selected_cable = None;
        state.drag = Some(PatcherDragState::Cable {
            from: output,
            start_col: start.0,
            start_row: start.1,
            current_col: local_col,
            current_row: local_row,
            target,
        });
        set_patcher_interaction_state(key, state);
        return;
    }
    if hit.is_none() && !patch.cable_ties.is_empty() {
        // Ties sit over the cables, so they claim the click ahead of cable
        // selection: drag one to move it, Option-click it to cut it.
        let zoom = patcher_zoom(&pan_state);
        let (_, tie_layout) = super::ties::patch_tie_layout(
            &patch,
            &node_rects,
            patcher_origin(node.rect, &pan_state),
            zoom,
        );
        if let Some(tie_id) = tie_layout.hit_bar((local_col, local_row), zoom) {
            state.selected_nodes.clear();
            state.selected_ties.clear();
            state.selected_cable = None;
            state.drag = if modifiers.contains(KeyModifiers::ALT) {
                super::ties::remove_tie(&mut state, &view_key, &patch, tie_id)
                    .then_some(PatcherDragState::TieEdited)
            } else {
                patch
                    .cable_ties
                    .iter()
                    .find(|tie| tie.id == tie_id)
                    .map(|tie| PatcherDragState::Tie {
                        tie_id,
                        start_col: local_col,
                        start_row: local_row,
                        start_position: tie.position,
                    })
            };
            set_patcher_interaction_state(key, state);
            return;
        }
    }
    if hit.is_none()
        && let Some(run) = hit_patcher_segmented_cable_horizontal_segment(
            &patch,
            node.rect,
            &pan_state,
            &input_indices,
            &input_slot_counts,
            &output_counts,
            local_col,
            local_row,
        )
    {
        let origin = patcher_origin(node.rect, &pan_state);
        let zoom = patcher_zoom(&pan_state);
        state.selected_nodes.clear();
        state.selected_cable = Some(run.cable_id.clone());
        state.drag = Some(PatcherDragState::CableSegment {
            cable_id: run.cable_id,
            part: run.part,
            start_col: run.start.0,
            start_row: (run.start.1 - origin.1) / zoom,
            end_col: run.end.0,
            end_row: (run.end.1 - origin.1) / zoom,
        });
        set_patcher_interaction_state(key, state);
        return;
    }
    let shift = modifiers.contains(KeyModifiers::SHIFT);
    match hit {
        Some(node_id) => {
            state.selected_cable = None;
            note_touched_node(&mut state, &node_id);
            if shift {
                if !state.selected_nodes.insert(node_id.clone()) {
                    state.selected_nodes.remove(&node_id);
                }
                bring_nodes_to_front(&mut state, &view_key, std::slice::from_ref(&node_id));
            } else if !state.selected_nodes.contains(&node_id) {
                state.selected_nodes.clear();
                state.selected_ties.clear();
                state.selected_nodes.insert(node_id.clone());
                bring_nodes_to_front(&mut state, &view_key, std::slice::from_ref(&node_id));
            } else {
                let selected = state.selected_nodes.iter().cloned().collect::<Vec<_>>();
                bring_nodes_to_front(&mut state, &view_key, &selected);
            }
            let start_positions = patch
                .nodes
                .iter()
                .filter(|node| state.selected_nodes.contains(&node.id))
                .map(|node| (node.id.clone(), node.position))
                .collect();
            let tie_start_positions = patch
                .cable_ties
                .iter()
                .filter(|tie| state.selected_ties.contains(&tie.id))
                .map(|tie| (tie.id, tie.position))
                .collect();
            state.drag = Some(PatcherDragState::Nodes {
                primary_node_id: node_id,
                start_col: local_col,
                start_row: local_row,
                start_positions,
                tie_start_positions,
                alignment: AlignmentSnapState::default(),
            });
        }
        None => {
            if let Some(cable_id) = hit_patcher_cable(
                &patch,
                node.rect,
                &pan_state,
                &input_indices,
                &input_slot_counts,
                &output_counts,
                local_col,
                local_row,
            ) {
                state.selected_nodes.clear();
                state.selected_ties.clear();
                state.selected_cable = Some(cable_id);
                state.drag = None;
                set_patcher_interaction_state(key, state);
                return;
            }
            let (base_selection, base_ties) = if shift {
                (state.selected_nodes.clone(), state.selected_ties.clone())
            } else {
                state.selected_nodes.clear();
                state.selected_ties.clear();
                state.selected_cable = None;
                (HashSet::new(), HashSet::new())
            };
            state.drag = Some(PatcherDragState::Marquee {
                start_col: local_col,
                start_row: local_row,
                current_col: local_col,
                current_row: local_row,
                base_selection,
                base_ties,
            });
        }
    }
    set_patcher_interaction_state(key, state);
}

pub(super) fn handle_patcher_pointer_drag(
    node: &LayoutNode,
    local_col: f32,
    local_row: f32,
    modifiers: KeyModifiers,
    cell_w: f32,
    cell_h: f32,
) {
    super::ties::note_cell_size(cell_w, cell_h);
    let key = patcher_state_key(node);
    let Some((patch, pan_state, view_key)) = load_interactive_patch_for_node(node) else {
        return;
    };
    let mut state = get_patcher_interaction_state(key);
    state.last_pointer_model_position = Some(screen_to_model(
        node.rect,
        &pan_state,
        (local_col, local_row),
    ));
    if let Some(edit_node_id) = state.text_edit.as_ref().map(|edit| edit.node_id.clone()) {
        if let Some(rect) = patch_node_rects(&patch, node.rect, &pan_state).get(&edit_node_id)
            && let Some(edit_node) = patch.nodes.iter().find(|node| node.id == edit_node_id)
            && let Some(edit) = &mut state.text_edit
        {
            update_patcher_text_edit_pointer(
                edit,
                *rect,
                (local_col, local_row),
                node_font_size(edit_node),
                patcher_zoom(&pan_state),
                true,
                false,
            );
        }
        set_patcher_interaction_state(key, state);
        return;
    }
    match state.drag.clone() {
        Some(PatcherDragState::Tie {
            tie_id,
            start_col,
            start_row,
            start_position,
        }) => {
            let zoom = patcher_zoom(&pan_state);
            let position = (
                start_position.0 + (local_col - start_col) / zoom,
                start_position.1 + (local_row - start_row) / zoom,
            );
            super::ties::move_tie(&mut state, &view_key, &patch, tie_id, position);
        }
        Some(PatcherDragState::Cable {
            from,
            start_col,
            start_row,
            ..
        }) => {
            let input_indices = patch_input_indices(&patch);
            let input_slot_counts = patch_input_slot_counts(&patch, &input_indices);
            let target = nearest_patcher_input_port(
                &patch,
                node.rect,
                &pan_state,
                &input_indices,
                &input_slot_counts,
                &from,
                local_col,
                local_row,
            );
            state.drag = Some(PatcherDragState::Cable {
                from,
                start_col,
                start_row,
                current_col: local_col,
                current_row: local_row,
                target,
            });
        }
        Some(PatcherDragState::CableEndpoint {
            cable_id,
            endpoint,
            original_from,
            original_to,
            start_col,
            start_row,
            end_col,
            end_row,
            ..
        }) => {
            let input_indices = patch_input_indices(&patch);
            let input_slot_counts = patch_input_slot_counts(&patch, &input_indices);
            let output_counts = patch_output_counts(&patch);
            let (target_from, target_to) = match endpoint {
                CableEndpoint::From => (
                    nearest_patcher_output_port(
                        &patch,
                        node.rect,
                        &pan_state,
                        &output_counts,
                        local_col,
                        local_row,
                    ),
                    None,
                ),
                CableEndpoint::To => (
                    None,
                    nearest_patcher_input_port(
                        &patch,
                        node.rect,
                        &pan_state,
                        &input_indices,
                        &input_slot_counts,
                        &original_from,
                        local_col,
                        local_row,
                    ),
                ),
            };
            state.drag = Some(PatcherDragState::CableEndpoint {
                cable_id,
                endpoint,
                original_from,
                original_to,
                start_col,
                start_row,
                end_col,
                end_row,
                current_col: local_col,
                current_row: local_row,
                target_from,
                target_to,
            });
        }
        Some(PatcherDragState::Nodes {
            primary_node_id,
            start_col,
            start_row,
            start_positions,
            tie_start_positions,
            mut alignment,
        }) => {
            let zoom = patcher_zoom(&pan_state);
            let delta = (
                (local_col - start_col) / zoom,
                (local_row - start_row) / zoom,
            );
            let position_adjustment = start_positions
                .get(&primary_node_id)
                .map(|primary_start| {
                    let raw_primary_position =
                        (primary_start.0 + delta.0, primary_start.1 + delta.1);
                    if has_primary_shortcut_modifier(modifiers) {
                        clear_alignment(&mut alignment);
                        (0.0, 0.0)
                    } else {
                        let was_snapped_x = alignment.snapped_x;
                        let was_snapped_y = alignment.snapped_y;
                        let aligned_primary_position = align_dragged_primary_position(
                            &patch,
                            &primary_node_id,
                            &state.selected_nodes,
                            raw_primary_position,
                            &mut alignment,
                            zoom,
                            cell_w,
                            cell_h,
                        );
                        maybe_emit_alignment_haptic(&mut alignment, was_snapped_x, was_snapped_y);
                        (
                            aligned_primary_position.0 - raw_primary_position.0,
                            aligned_primary_position.1 - raw_primary_position.1,
                        )
                    }
                })
                .unwrap_or((0.0, 0.0));
            for (node_id, start_position) in &start_positions {
                if let Some(patch_node) = patch.nodes.iter().find(|node| node.id == *node_id) {
                    set_node_edit_position(
                        &mut state,
                        &view_key,
                        patch_node,
                        (
                            start_position.0 + delta.0 + position_adjustment.0,
                            start_position.1 + delta.1 + position_adjustment.1,
                        ),
                        node_display_label(patch_node),
                    );
                }
            }
            // Ties taken in by the marquee move with the nodes, snap included.
            let tie_positions = tie_start_positions
                .iter()
                .map(|(tie_id, start_position)| {
                    (
                        *tie_id,
                        (
                            start_position.0 + delta.0 + position_adjustment.0,
                            start_position.1 + delta.1 + position_adjustment.1,
                        ),
                    )
                })
                .collect();
            super::ties::move_ties(&mut state, &view_key, &patch, &tie_positions);
            state.drag = Some(PatcherDragState::Nodes {
                primary_node_id,
                start_col,
                start_row,
                start_positions,
                tie_start_positions,
                alignment,
            });
        }
        Some(PatcherDragState::NodeResize {
            node_id,
            corner,
            start_col,
            start_row,
            start_width,
            start_height,
            start_position,
        }) => {
            let zoom = patcher_zoom(&pan_state);
            let dx = (local_col - start_col) / zoom;
            let dy = (local_row - start_row) / zoom;
            if let Some(patch_node) = patch.nodes.iter().find(|node| node.id == node_id) {
                let input_indices = patch_input_indices(&patch);
                let input_slot_counts = patch_input_slot_counts(&patch, &input_indices);
                let output_counts = patch_output_counts(&patch);
                let (min_width, min_height) = node_min_size_for_ports(
                    patch_node,
                    input_slot_counts.get(&node_id).copied().unwrap_or(0),
                    output_counts.get(&node_id).copied().unwrap_or(0),
                );
                let width = if corner.resizes_left_edge() {
                    (start_width - dx).max(min_width)
                } else {
                    (start_width + dx).max(min_width)
                };
                // Only a probe scope is resizable vertically.
                let height = super::probe::is_plot_probe(patch_node).then(|| {
                    if corner.resizes_top_edge() {
                        (start_height - dy).max(min_height)
                    } else {
                        (start_height + dy).max(min_height)
                    }
                });
                let position = (
                    if corner.resizes_left_edge() {
                        start_position.0 + start_width - width
                    } else {
                        start_position.0
                    },
                    match height {
                        Some(height) if corner.resizes_top_edge() => {
                            start_position.1 + start_height - height
                        }
                        _ => start_position.1,
                    },
                );
                set_node_edit_size(
                    &mut state,
                    &view_key,
                    patch_node,
                    position,
                    Some(width),
                    height.or(patch_node.height),
                    node_display_label(patch_node),
                );
            }
            state.drag = Some(PatcherDragState::NodeResize {
                node_id,
                corner,
                start_col,
                start_row,
                start_width,
                start_height,
                start_position,
            });
        }
        Some(PatcherDragState::CableSegment {
            cable_id,
            part,
            start_col,
            start_row,
            end_col,
            end_row,
        }) => {
            if let Some(connection) = patch
                .connections
                .iter()
                .find(|connection| source_connection_id(connection) == cable_id)
                .cloned()
            {
                let origin = patcher_origin(node.rect, &pan_state);
                let zoom = patcher_zoom(&pan_state);
                let segment_row = super::super::cable::segment_row_for_drag(
                    (start_col, start_row),
                    (end_col, end_row),
                    (local_row - origin.1) / zoom,
                    SEGMENTED_CABLE_DRAG_PADDING_CELLS,
                    SEGMENTED_CABLE_DRAG_EXTRA_RANGE_CELLS,
                );
                // Each run of a tied cable moves on its own.
                let current = connection.segment.unwrap_or(CableSegmentInfo {
                    is_segmented: true,
                    segment_row,
                    after_row: None,
                });
                let segment = match part {
                    SegmentPart::Before => Some(CableSegmentInfo {
                        is_segmented: true,
                        segment_row,
                        ..current
                    }),
                    SegmentPart::After => Some(CableSegmentInfo {
                        is_segmented: true,
                        after_row: Some(segment_row),
                        ..current
                    }),
                    SegmentPart::Between(tie_id) => {
                        super::ties::set_tie_leg_row(
                            &mut state,
                            &view_key,
                            &patch,
                            tie_id,
                            &cable_id,
                            segment_row,
                        );
                        None
                    }
                };
                if let Some(segment) = segment {
                    set_connection_segment_edit(&mut state, &view_key, &connection, Some(segment));
                }
            }
            state.drag = Some(PatcherDragState::CableSegment {
                cable_id,
                part,
                start_col,
                start_row,
                end_col,
                end_row,
            });
        }
        Some(PatcherDragState::Marquee {
            start_col,
            start_row,
            base_selection,
            base_ties,
            ..
        }) => {
            let marquee = rect_from_points(start_col, start_row, local_col, local_row);
            let node_rects = patch_node_rects(&patch, node.rect, &pan_state);
            let (_, tie_layout) = super::ties::patch_tie_layout(
                &patch,
                &node_rects,
                patcher_origin(node.rect, &pan_state),
                patcher_zoom(&pan_state),
            );
            state.selected_ties = base_ties.clone();
            state
                .selected_ties
                .extend(super::ties::ties_in_rect(&tie_layout, marquee));
            state.selected_nodes = base_selection.clone();
            for patch_node in &patch.nodes {
                if let Some(node_rect) = node_rects.get(&patch_node.id)
                    && rects_intersect(marquee, *node_rect)
                {
                    state.selected_nodes.insert(patch_node.id.clone());
                }
            }
            state.drag = Some(PatcherDragState::Marquee {
                start_col,
                start_row,
                current_col: local_col,
                current_row: local_row,
                base_selection,
                base_ties,
            });
        }
        Some(PatcherDragState::TieEdited | PatcherDragState::WiresRemoved) | None => {}
    }
    let ordered_nodes = ordered_patch_nodes(&patch, &state, &view_key);
    state.hovered_node = hit_patcher_node(
        &patch,
        &ordered_nodes,
        node.rect,
        &pan_state,
        local_col,
        local_row,
    );
    set_patcher_interaction_state(key, state);
}

fn maybe_emit_alignment_haptic(
    alignment: &mut AlignmentSnapState,
    was_snapped_x: bool,
    was_snapped_y: bool,
) {
    let acquired_x = !was_snapped_x && alignment.snapped_x;
    let acquired_y = !was_snapped_y && alignment.snapped_y;
    if !acquired_x && !acquired_y {
        return;
    }
    let axis = if acquired_y {
        AlignmentAxis::Y
    } else {
        AlignmentAxis::X
    };
    let now = Instant::now();
    if alignment.last_haptic_axis == Some(axis)
        && alignment
            .last_haptic_at
            .is_some_and(|last| now.duration_since(last) < Duration::from_millis(60))
    {
        return;
    }
    alignment.last_haptic_axis = Some(axis);
    alignment.last_haptic_at = Some(now);
    trigger_alignment_haptic();
}

/// Param inlets are semantic `@options` links, not summing DSP inputs: they
/// accept exactly one tensor outlet. Ordinary endpoints retain the patcher's
/// normal permissive summing-inlet behavior.
fn connection_endpoints_are_valid(
    patch: &Patch,
    from: &OutputPortRef,
    to: &InputPortRef,
    replaced_cable_id: Option<&str>,
) -> bool {
    let Some(target) = patch.nodes.iter().find(|node| node.id == to.node_id) else {
        return false;
    };
    if target.kind != NodeKind::Param {
        return true;
    }
    let Some(source) = patch.nodes.iter().find(|node| node.id == from.node_id) else {
        return false;
    };
    to.input_index == PARAM_OPTIONS_INPUT
        && from.output_index == 0
        && is_tensor_options_source(source)
        && !patch.connections.iter().any(|connection| {
            connection.to_node == to.node_id
                && connection.to_input == PARAM_OPTIONS_INPUT
                && replaced_cable_id
                    .is_none_or(|cable_id| source_connection_id(connection) != cable_id)
        })
}

/// Move one endpoint of `cable_id` onto `from`/`to`. Returns whether the patch
/// actually changed: dropping the endpoint back where it started, or onto an
/// edge the patch already carries, must not mint a second identical cable.
fn retarget_cable(
    state: &mut PatcherInteractionState,
    patch: &Patch,
    view_key: &str,
    cable_id: &str,
    from: OutputPortRef,
    to: InputPortRef,
) -> bool {
    if !connection_endpoints_are_valid(patch, &from, &to, Some(cable_id)) {
        return false;
    }
    let new_id = connection_id_from_ports(&from, &to);
    if new_id == cable_id {
        return false;
    }
    delete_connection_edit_or_mark_deleted(state, view_key, cable_id);
    state.selected_cable = Some(new_id);
    if connection_exists(
        patch,
        &from.node_id,
        from.output_index,
        &to.node_id,
        to.input_index,
    ) {
        return true;
    }
    allocate_created_connection(state, view_key, from, to);
    true
}

/// Release of a marquee that picked up no nodes: the tieable cables running
/// through it become the wire selection the tie-up overlay acts on.
fn select_wires_in_marquee(
    node: &LayoutNode,
    patch: &Patch,
    pan_state: &PatcherPanState,
    marquee: Rect,
) -> Option<WireSelection> {
    let zoom = patcher_zoom(pan_state);
    let (ends, tie_layout) = super::ties::patch_tie_layout(
        patch,
        &patch_node_rects(patch, node.rect, pan_state),
        patcher_origin(node.rect, pan_state),
        zoom,
    );
    let wires = super::ties::wires_in_rect(&ends, &tie_layout, marquee, zoom);
    if wires.is_empty() {
        return None;
    }
    let (cables, points) = wires
        .into_iter()
        .map(|(id, point)| (id, screen_to_model(node.rect, pan_state, point)))
        .unzip();
    Some(WireSelection {
        cables,
        points,
        anchor: screen_to_model(
            node.rect,
            pan_state,
            (marquee.col + marquee.width * 0.5, marquee.row),
        ),
    })
}

pub(super) fn handle_patcher_pointer_up(
    node: &LayoutNode,
    local_col: f32,
    local_row: f32,
) -> PatcherChangeKind {
    let key = patcher_state_key(node);
    let mut state = get_patcher_interaction_state(key);
    let layout_changed = matches!(
        state.drag,
        Some(
            PatcherDragState::Nodes { .. }
                | PatcherDragState::NodeResize { .. }
                | PatcherDragState::CableSegment { .. }
                | PatcherDragState::TieEdited
        )
    );
    let mut layout_changed = layout_changed;
    let mut semantic_changed = matches!(state.drag, Some(PatcherDragState::WiresRemoved));
    if let Some((patch, pan_state, view_key)) = load_interactive_patch_for_node(node) {
        state.last_pointer_model_position = Some(screen_to_model(
            node.rect,
            &pan_state,
            (local_col, local_row),
        ));
        if let Some(edit_node_id) = state.text_edit.as_ref().map(|edit| edit.node_id.clone())
            && let Some(rect) = patch_node_rects(&patch, node.rect, &pan_state).get(&edit_node_id)
            && let Some(edit_node) = patch.nodes.iter().find(|node| node.id == edit_node_id)
            && let Some(edit) = &mut state.text_edit
        {
            update_patcher_text_edit_pointer(
                edit,
                *rect,
                (local_col, local_row),
                node_font_size(edit_node),
                patcher_zoom(&pan_state),
                true,
                true,
            );
            set_patcher_interaction_state(key, state);
            return PatcherChangeKind::None;
        }
        if let Some(PatcherDragState::Cable {
            from,
            target: Some(target),
            ..
        }) = state.drag.clone()
        {
            // Re-dragging an edge that already exists must not mint a second
            // one: an inlet sums its cables, so the duplicate would double the
            // signal.
            if connection_endpoints_are_valid(&patch, &from, &target, None)
                && !connection_exists(
                    &patch,
                    &from.node_id,
                    from.output_index,
                    &target.node_id,
                    target.input_index,
                )
            {
                allocate_created_connection(&mut state, &view_key, from, target);
                semantic_changed = true;
            }
        }
        // A tie released where it was grabbed was clicked, not dragged: select
        // it so the overlay offers to untie it.
        if let Some(PatcherDragState::Tie {
            tie_id,
            start_position,
            ..
        }) = &state.drag
        {
            let moved = patch
                .cable_ties
                .iter()
                .find(|tie| tie.id == *tie_id)
                .is_some_and(|tie| tie.position != *start_position);
            layout_changed |= moved;
            state.selected_tie = (!moved).then_some(*tie_id);
        }
        if let Some(PatcherDragState::Marquee {
            start_col,
            start_row,
            base_selection,
            ..
        }) = &state.drag
            && state.selected_nodes == *base_selection
        {
            let marquee = rect_from_points(*start_col, *start_row, local_col, local_row);
            state.wire_selection = select_wires_in_marquee(node, &patch, &pan_state, marquee);
        }
        if let Some(PatcherDragState::CableEndpoint {
            cable_id,
            endpoint,
            original_from,
            original_to,
            target_from,
            target_to,
            ..
        }) = state.drag.clone()
        {
            match endpoint {
                CableEndpoint::From => {
                    if let Some(new_from) = target_from {
                        semantic_changed |= retarget_cable(
                            &mut state,
                            &patch,
                            &view_key,
                            &cable_id,
                            new_from,
                            original_to,
                        );
                    }
                }
                CableEndpoint::To => {
                    if let Some(new_to) = target_to {
                        semantic_changed |= retarget_cable(
                            &mut state,
                            &patch,
                            &view_key,
                            &cable_id,
                            original_from,
                            new_to,
                        );
                    }
                }
            }
        }
        let ordered_nodes = ordered_patch_nodes(&patch, &state, &view_key);
        state.hovered_node = hit_patcher_node(
            &patch,
            &ordered_nodes,
            node.rect,
            &pan_state,
            local_col,
            local_row,
        );
        if semantic_changed && let Some(patch) = debug_patch_for_state(node, &state, &view_key) {
            debug_log_patch_lisp(&view_key, &patch);
        }
    }
    state.drag = None;
    set_patcher_interaction_state(key, state);
    if semantic_changed {
        PatcherChangeKind::Semantic
    } else if layout_changed {
        PatcherChangeKind::Layout
    } else {
        PatcherChangeKind::None
    }
}

pub(super) fn handle_patcher_pointer_moved(
    node: &LayoutNode,
    local_col: f32,
    local_row: f32,
    cell_w: f32,
    cell_h: f32,
) {
    super::ties::note_cell_size(cell_w, cell_h);
    let key = patcher_state_key(node);
    let Some((patch, pan_state, view_key)) = load_interactive_patch_for_node(node) else {
        return;
    };
    let input_indices = patch_input_indices(&patch);
    let input_slot_counts = patch_input_slot_counts(&patch, &input_indices);
    let output_counts = patch_output_counts(&patch);
    let node_rects = patch_node_rects(&patch, node.rect, &pan_state);
    let state = get_patcher_interaction_state(key);
    let pointer_pos = screen_to_model(node.rect, &pan_state, (local_col, local_row));
    let hover_back_button = state.active_macro.is_some()
        && breadcrumb_overlay_enabled(node)
        && rect_contains(patcher_back_button_rect(node.rect), local_col, local_row);
    let ordered_nodes = ordered_patch_nodes(&patch, &state, &view_key);
    let hovered_node =
        hit_patcher_node_with_rects(&node_rects, &ordered_nodes, local_col, local_row);
    let hovered_input_port = hit_patcher_input_port_with_rects(
        &node_rects,
        &ordered_nodes,
        &pan_state,
        &input_indices,
        &input_slot_counts,
        local_col,
        local_row,
        cell_w,
        cell_h,
    );
    let hovered_output_port = if hovered_input_port.is_none() {
        hit_patcher_output_port_with_rects(
            &node_rects,
            &ordered_nodes,
            &pan_state,
            &output_counts,
            local_col,
            local_row,
            cell_w,
            cell_h,
        )
    } else {
        None
    };
    // A port is the more specific target, so it wins whenever both would hit.
    let hovered_label_arg = if hovered_input_port.is_none() && hovered_output_port.is_none() {
        hit_patcher_label_arg_with_rects(
            &node_rects,
            &ordered_nodes,
            &pan_state,
            local_col,
            local_row,
        )
    } else {
        None
    };
    update_patcher_hover_state(
        key,
        pointer_pos,
        hover_back_button,
        hovered_node,
        hovered_input_port,
        hovered_output_port,
        hovered_label_arg,
    );
}

pub(super) fn open_selected_macro_node(
    node: &LayoutNode,
    state: &mut PatcherInteractionState,
) -> bool {
    let Ok((_, root_patch)) = load_patch_from_props(&node.props) else {
        return false;
    };
    let view_key = active_patcher_view_key(state);
    let patch = active_patcher_patch(&root_patch, state);
    let patch = patch_with_interaction_state(patch, state, &view_key);
    let Some(macro_name) = state.selected_nodes.iter().find_map(|selected| {
        patch
            .nodes
            .iter()
            .find(|patch_node| {
                patch_node.id == *selected && patch_node.kind == NodeKind::MacroInstance
            })
            .map(|patch_node| patch_node.op.clone())
    }) else {
        return false;
    };
    let root_patch = patch_with_created_macros(root_patch, state);
    if !root_patch
        .macros
        .iter()
        .any(|macro_patch| macro_patch.name == macro_name)
    {
        return false;
    }
    state.active_macro = Some(macro_name.clone());
    state.selected_nodes.clear();
    state.touched_nodes.clear();
    state.selected_cable = None;
    state.hovered_node = None;
    state.hover_back_button = false;
    state.drag = None;
    state.text_edit = None;
    debug_log_edit_event(&format!("open-macro name={macro_name}"), state);
    true
}

pub(super) fn promote_created_macro_definition(
    root_patch: &Patch,
    state: &mut PatcherInteractionState,
    view_key: &str,
    node_id: &str,
) -> bool {
    let key = node_edit_key(view_key, node_id);
    let Some(edit) = state.edit_state.nodes.get_mut(&key) else {
        return false;
    };
    if !matches!(edit.origin, super::state::PatcherNodeOrigin::Created { .. }) {
        return false;
    }
    let Some(name) = parse_created_macro_definition_text(&edit.text) else {
        return false;
    };
    // Created macros are always top-level defmacros, so promotion works from
    // any view — except a macro must not gain an instance of itself.
    if view_key == format!("macro:{name}") {
        return false;
    }
    if root_patch
        .macros
        .iter()
        .any(|macro_patch| macro_patch.name == name)
        || state.edit_state.created_macros.contains_key(&name)
    {
        return false;
    }

    edit.text = name.clone();
    state.edit_state.created_macros.insert(
        name.clone(),
        PatcherMacroEdit {
            name,
            instance_node_id: node_id.to_string(),
            source: None,
        },
    );
    debug_log_edit_event(
        &format!("promote-created-macro view={view_key} node={node_id}"),
        state,
    );
    true
}

pub(super) fn parse_created_macro_definition_text(text: &str) -> Option<String> {
    let mut parts = text.split_whitespace();
    (parts.next()? == "defmacro").then_some(())?;
    let raw_name = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    let name = raw_name
        .strip_prefix('*')
        .and_then(|stripped| stripped.strip_suffix('*'))
        .unwrap_or(raw_name);
    is_valid_created_macro_name(name).then(|| name.to_string())
}

pub(super) fn is_valid_created_macro_name(name: &str) -> bool {
    !name.is_empty()
        && !name.chars().any(char::is_whitespace)
        && !name
            .chars()
            .any(|ch| matches!(ch, '(' | ')' | '"' | '\'' | '`' | ';'))
}

pub(super) fn handle_patcher_double_click(
    node: &LayoutNode,
    local_col: f32,
    local_row: f32,
) -> bool {
    let key = patcher_state_key(node);
    let Ok((_, root_patch)) = load_patch_from_props(&node.props) else {
        return false;
    };
    let mut state = get_patcher_interaction_state(key);
    if state.active_macro.is_some()
        && breadcrumb_overlay_enabled(node)
        && rect_contains(patcher_breadcrumb_rect(node.rect), local_col, local_row)
    {
        navigate_patcher_to_root(key, &mut state);
        return true;
    }

    let view_key = active_patcher_view_key(&state);
    let patch = active_patcher_patch(&root_patch, &state);
    let patch = patch_with_interaction_state(patch, &state, &view_key);
    let mut pan_state = get_patcher_pan_state(key);
    sync_patcher_pan_bounds_from_patch(node, &mut pan_state, &patch);
    sync_patcher_z_order(&mut state, &view_key, &patch);
    let ordered_nodes = ordered_patch_nodes(&patch, &state, &view_key);
    if let Some(node_id) = hit_patcher_node(
        &patch,
        &ordered_nodes,
        node.rect,
        &pan_state,
        local_col,
        local_row,
    ) {
        let rect = patch_node_rects(&patch, node.rect, &pan_state)
            .get(&node_id)
            .copied();
        let caret = rect.map(|rect| NodeTextCaret::AtCol {
            rect,
            local_col,
            local_row,
            zoom: patcher_zoom(&pan_state),
        });
        if !begin_patcher_node_text_edit(
            node,
            &mut state,
            &view_key,
            &patch,
            &node_id,
            caret.unwrap_or(NodeTextCaret::SelectOp),
        ) {
            return false;
        }
        set_patcher_interaction_state(key, state);
        return true;
    }

    let position = screen_to_model(node.rect, &pan_state, (local_col, local_row));
    // Older generated sources can contain `created-N` bindings; the new
    // node's interaction id must not collide with any model node id, or the
    // existing node's cables visually splice into the new node and the next
    // regeneration corrupts the patch.
    let taken_node_ids = patch
        .nodes
        .iter()
        .map(|patch_node| patch_node.id.clone())
        .collect::<HashSet<_>>();
    let created_id =
        allocate_created_node_avoiding(&mut state, &view_key, position, &taken_node_ids);
    begin_patcher_text_edit(
        &mut state,
        created_id,
        String::new(),
        0,
        autocomplete_asset_paths_for_node(node),
    );
    set_patcher_interaction_state(key, state);
    true
}

/// Where the caret goes when a node's text edit opens.
#[derive(Clone, Copy)]
pub(super) enum NodeTextCaret {
    /// Under the pointer (double-click). The hit test only has glyph advances
    /// for text the measure pass has already seen; when it has none for this
    /// text the caret goes to the end rather than refusing the edit.
    AtCol {
        rect: Rect,
        local_col: f32,
        /// Only a comment reads it: its text wraps onto several lines.
        local_row: f32,
        zoom: f32,
    },
    /// The op token selected, so typing replaces the name (context-menu
    /// Rename / Edit).
    SelectOp,
}

/// Open the text edit on `node_id` in `patch` — the one path double-click and
/// the `edit-node` command share. Returns false when the node is not in
/// `patch`.
pub(super) fn begin_patcher_node_text_edit(
    node: &LayoutNode,
    state: &mut PatcherInteractionState,
    view_key: &str,
    patch: &Patch,
    node_id: &str,
    caret: NodeTextCaret,
) -> bool {
    let Some(patch_node) = patch
        .nodes
        .iter()
        .find(|patch_node| patch_node.id == node_id)
    else {
        return false;
    };
    // Editable text, not the drawn label: a slot that is cabled past the
    // last written one has to be spelled out or retyping drops its cable.
    let text = editable_node_text(patch_node, &inbound_slots_for_node(patch, node_id));
    let text_len = text.chars().count();
    let op_len = text
        .chars()
        .position(char::is_whitespace)
        .unwrap_or(text_len);
    let (cursor_pos, selection_anchor) = match caret {
        // A comment edits its body, which is what the box draws.
        NodeTextCaret::AtCol {
            rect,
            local_col,
            local_row,
            zoom,
        } if patch_node.kind == NodeKind::Comment => (
            comment_cursor_at(comment_body(&text), rect, local_col, local_row, zoom),
            None,
        ),
        NodeTextCaret::AtCol {
            rect,
            local_col,
            zoom,
            ..
        } => (
            patcher_text_cursor_at_col_with_zoom(
                rect,
                &text,
                local_col,
                node_font_size(patch_node),
                zoom,
            )
            .unwrap_or(text_len),
            None,
        ),
        // A comment has no op: Edit selects its whole body instead.
        NodeTextCaret::SelectOp if patch_node.kind == NodeKind::Comment => {
            let body_len = comment_body(&text).chars().count();
            (body_len, (body_len > 0).then_some(0))
        }
        NodeTextCaret::SelectOp => (op_len, (op_len > 0).then_some(0)),
    };
    ensure_source_node_edit(state, view_key, patch_node, text.clone());
    let comment = patch_node.kind == NodeKind::Comment;
    let edit_text = if comment {
        comment_body(&text).to_string()
    } else {
        text
    };
    begin_patcher_text_edit(
        state,
        node_id.to_string(),
        edit_text,
        cursor_pos,
        autocomplete_asset_paths_for_node(node),
    );
    if let Some(edit) = state.text_edit.as_mut() {
        edit.state.selection_anchor = selection_anchor;
        edit.comment = comment;
    }
    true
}

/// Argument indices `node_id` has cables landing on, which is what
/// `editable_node_text` needs to know a trailing slot is in use.
pub(super) fn inbound_slots_for_node(patch: &Patch, node_id: &str) -> HashSet<usize> {
    patch
        .connections
        .iter()
        .filter(|connection| connection.to_node == node_id)
        .map(|connection| connection.to_input)
        .collect()
}

/// Cmd+Enter: allocate an empty created node directly below the anchor (the
/// single selected node, else the most recently touched node) and open its
/// text edit. Falls back to the last pointer position on an empty canvas.
pub(super) fn create_patcher_node_below_anchor(
    node: &LayoutNode,
    state: &mut PatcherInteractionState,
    view_key: &str,
) -> bool {
    let Ok((_, root_patch)) = load_patch_from_props(&node.props) else {
        return false;
    };
    let patch = active_patcher_patch(&root_patch, state);
    let patch = patch_with_interaction_state(patch, state, view_key);
    let anchor_id = if state.selected_nodes.len() == 1 {
        state.selected_nodes.iter().next().cloned()
    } else {
        state
            .touched_nodes
            .iter()
            .rev()
            .find(|id| patch.nodes.iter().any(|patch_node| patch_node.id == **id))
            .cloned()
    };
    let position = match anchor_id
        .as_deref()
        .and_then(|id| patch.nodes.iter().find(|patch_node| patch_node.id == id))
    {
        Some(anchor) => {
            let input_indices = patch_input_indices(&patch);
            let input_slot_counts = patch_input_slot_counts(&patch, &input_indices);
            let output_counts = patch_output_counts(&patch);
            let (_, height) = node_size_for_ports(
                anchor,
                input_slot_counts.get(&anchor.id).copied().unwrap_or(0),
                output_counts.get(&anchor.id).copied().unwrap_or(0),
            );
            (
                anchor.position.0,
                anchor.position.1 + height + CREATED_NODE_BELOW_GAP_CELLS,
            )
        }
        None => state.last_pointer_model_position.unwrap_or((1.0, 1.0)),
    };
    let taken_node_ids = patch
        .nodes
        .iter()
        .map(|patch_node| patch_node.id.clone())
        .collect::<HashSet<_>>();
    let created_id = allocate_created_node_avoiding(state, view_key, position, &taken_node_ids);
    begin_patcher_text_edit(
        state,
        created_id,
        String::new(),
        0,
        autocomplete_asset_paths_for_node(node),
    );
    true
}

/// Add Comment: a new comment box at the pointer (where the context menu was
/// opened), already in its text edit.
pub(super) fn create_patcher_comment_at_pointer(
    node: &LayoutNode,
    state: &mut PatcherInteractionState,
    view_key: &str,
) -> bool {
    let Ok((_, root_patch)) = load_patch_from_props(&node.props) else {
        return false;
    };
    let patch = active_patcher_patch(&root_patch, state);
    let patch = patch_with_interaction_state(patch, state, view_key);
    let position = state.last_pointer_model_position.unwrap_or((1.0, 1.0));
    let taken_node_ids = patch
        .nodes
        .iter()
        .map(|patch_node| patch_node.id.clone())
        .collect::<HashSet<_>>();
    let created_id = allocate_created_node_avoiding(state, view_key, position, &taken_node_ids);
    begin_patcher_text_edit(state, created_id, String::new(), 0, Vec::new());
    if let Some(edit) = state.text_edit.as_mut() {
        edit.comment = true;
    }
    true
}

/// Cmd+Up: connect the last two touched nodes, upper node's first outlet into
/// the lower node's first inlet (signal flows down the canvas).
pub(super) fn connect_last_touched_nodes(
    node: &LayoutNode,
    state: &mut PatcherInteractionState,
    view_key: &str,
) -> bool {
    let Ok((_, root_patch)) = load_patch_from_props(&node.props) else {
        return false;
    };
    let patch = active_patcher_patch(&root_patch, state);
    let patch = patch_with_interaction_state(patch, state, view_key);
    let recent = state
        .touched_nodes
        .iter()
        .rev()
        .filter(|id| patch.nodes.iter().any(|patch_node| patch_node.id == **id))
        .take(2)
        .cloned()
        .collect::<Vec<_>>();
    let [last, previous] = recent.as_slice() else {
        return false;
    };
    let node_position = |id: &str| {
        patch
            .nodes
            .iter()
            .find(|patch_node| patch_node.id == id)
            .map(|patch_node| patch_node.position)
    };
    let (Some(last_position), Some(previous_position)) =
        (node_position(last), node_position(previous))
    else {
        return false;
    };
    let (source, dest) = if previous_position.1 <= last_position.1 {
        (previous.clone(), last.clone())
    } else {
        (last.clone(), previous.clone())
    };
    let input_indices = patch_input_indices(&patch);
    let to_input = input_indices
        .get(&dest)
        .and_then(|indices| indices.first().copied())
        .unwrap_or(0);
    if connection_exists(&patch, &source, 0, &dest, to_input) {
        return false;
    }
    allocate_created_connection(
        state,
        view_key,
        OutputPortRef {
            node_id: source,
            output_index: 0,
        },
        InputPortRef {
            node_id: dest,
            input_index: to_input,
        },
    );
    true
}

/// Cmd+C: capture the selected nodes (header text + geometry) and the wires
/// internal to the selection into the process-local patcher clipboard.
pub(super) fn copy_selected_patcher_nodes(
    node: &LayoutNode,
    state: &PatcherInteractionState,
    view_key: &str,
) -> bool {
    if state.selected_nodes.is_empty() {
        return false;
    }
    let Ok((_, root_patch)) = load_patch_from_props(&node.props) else {
        return false;
    };
    let patch = active_patcher_patch(&root_patch, state);
    let patch = patch_with_interaction_state(patch, state, view_key);
    let mut index_by_id = std::collections::HashMap::new();
    let mut nodes = Vec::new();
    for patch_node in &patch.nodes {
        if !state.selected_nodes.contains(&patch_node.id) {
            continue;
        }
        let text = editable_node_text(patch_node, &inbound_slots_for_node(&patch, &patch_node.id));
        if text.trim().is_empty() {
            continue;
        }
        index_by_id.insert(patch_node.id.clone(), nodes.len());
        nodes.push(PatcherClipboardNode {
            text,
            position: patch_node.position,
            width: patch_node.width,
            height: patch_node.height,
        });
    }
    if nodes.is_empty() {
        return false;
    }
    let mut connections = Vec::new();
    for connection in &patch.connections {
        let (Some(&from_index), Some(&to_index)) = (
            index_by_id.get(&connection.from_node),
            index_by_id.get(&connection.to_node),
        ) else {
            continue;
        };
        let entry = PatcherClipboardConnection {
            from_index,
            from_output: connection.from_output,
            to_index,
            to_input: connection.to_input,
        };
        if !connections.contains(&entry) {
            connections.push(entry);
        }
    }
    set_patcher_clipboard(PatcherClipboard {
        nodes,
        connections,
        paste_serial: 0,
    });
    debug_log_edit_event(&format!("copy-selection view={view_key}"), state);
    true
}

const PASTE_OFFSET_CELLS: f32 = 2.0;

/// Cmd+V: re-create the clipboard's nodes as created nodes offset from their
/// copied positions (staggered per repeated paste), remap the internal wires
/// onto the new ids, and select the pasted nodes.
pub(super) fn paste_patcher_clipboard(
    node: &LayoutNode,
    state: &mut PatcherInteractionState,
    view_key: &str,
) -> bool {
    let Some(clipboard) = next_patcher_clipboard_paste() else {
        return false;
    };
    if clipboard.nodes.is_empty() {
        return false;
    }
    // A macro view must not gain a node calling the macro it defines (same
    // guard as the sidebar drop path).
    if let Some(active_macro) = state.active_macro.as_deref()
        && clipboard
            .nodes
            .iter()
            .any(|clip_node| clip_node.text.split_whitespace().next() == Some(active_macro))
    {
        return false;
    }
    let Ok((_, root_patch)) = load_patch_from_props(&node.props) else {
        return false;
    };
    let patch = active_patcher_patch(&root_patch, state);
    let patch = patch_with_interaction_state(patch, state, view_key);
    let taken_node_ids = patch
        .nodes
        .iter()
        .map(|patch_node| patch_node.id.clone())
        .collect::<HashSet<_>>();
    let offset = PASTE_OFFSET_CELLS * clipboard.paste_serial as f32;
    // How many argument slots each pasted node actually gets, so a wire copied
    // onto a slot the rebuilt node no longer has is dropped instead of becoming
    // a dangling edge.
    let signatures = macro_signatures_with_visual_edits(&patch, state);
    let arg_counts = clipboard
        .nodes
        .iter()
        .map(|clip_node| {
            node_from_editor_text(
                "paste-probe",
                &clip_node.text,
                (0.0, 0.0),
                &signatures,
                false,
            )
            .args
            .len()
        })
        .collect::<Vec<_>>();
    // A pasted probe is a new tap, not a second view of the copied one: it
    // gets a fresh id, unique against the source and everything pasted so far.
    let mut taken_probe_ids = super::probe::taken_probe_ids_in(Some(&root_patch), state, None);
    let mut new_ids = Vec::with_capacity(clipboard.nodes.len());
    for clip_node in &clipboard.nodes {
        let position = (clip_node.position.0 + offset, clip_node.position.1 + offset);
        let created_id = allocate_created_node_avoiding(state, view_key, position, &taken_node_ids);
        let text = super::probe::reminted_probe_text(&clip_node.text, &mut taken_probe_ids)
            .unwrap_or_else(|| clip_node.text.clone());
        if let Some(edit) = state
            .edit_state
            .nodes
            .get_mut(&node_edit_key(view_key, &created_id))
        {
            edit.text = text;
            edit.width = clip_node.width;
            edit.height = clip_node.height;
        }
        note_touched_node(state, &created_id);
        new_ids.push(created_id);
    }
    for connection in &clipboard.connections {
        if arg_counts
            .get(connection.to_index)
            .is_some_and(|count| connection.to_input >= *count)
        {
            continue;
        }
        allocate_created_connection(
            state,
            view_key,
            OutputPortRef {
                node_id: new_ids[connection.from_index].clone(),
                output_index: connection.from_output,
            },
            InputPortRef {
                node_id: new_ids[connection.to_index].clone(),
                input_index: connection.to_input,
            },
        );
    }
    state.selected_nodes = new_ids.iter().cloned().collect();
    state.selected_cable = None;
    debug_log_edit_event(
        &format!("paste-clipboard view={view_key} nodes={}", new_ids.len()),
        state,
    );
    true
}

pub(super) fn navigate_patcher_to_root(key: u64, state: &mut PatcherInteractionState) {
    state.active_macro = None;
    state.selected_nodes.clear();
    state.touched_nodes.clear();
    state.selected_cable = None;
    state.hovered_node = None;
    state.hover_back_button = false;
    state.drag = None;
    debug_log_edit_event("navigate-root", state);
    // Writing the state puts the root back where it was left.
    set_patcher_interaction_state(key, state.clone());
}

/// Cmd+Left / Cmd+Right: the view visited before or after this one. A macro
/// view with nothing behind it goes back to the root, like the back button.
pub(super) fn step_patcher_view(
    node: &LayoutNode,
    key: u64,
    state: &mut PatcherInteractionState,
    step: isize,
) -> bool {
    let known = |name: &str| {
        load_patch_from_props(&node.props).is_ok_and(|(_, root)| {
            patch_with_created_macros(root, state).macros.iter().any(|macro_patch| macro_patch.name == name)
        })
    };
    // A step that opens nothing leaves the trail where it stood.
    let stood = super::state::patcher_view_trail_position(key);
    let target = loop {
        match super::state::step_patcher_view_trail(key, step) {
            Some(view) => match view.strip_prefix("macro:") {
                Some(name) if !known(name) => continue,
                Some(name) => break Some(name.to_string()),
                None => break None,
            },
            None if step < 0 && state.active_macro.is_some() => break None,
            None => {
                super::state::restore_patcher_view_trail_position(key, stood);
                return false;
            }
        }
    };
    if target == state.active_macro {
        super::state::restore_patcher_view_trail_position(key, stood);
        return false;
    }
    state.active_macro = target;
    state.selected_nodes.clear();
    state.touched_nodes.clear();
    state.selected_cable = None;
    state.hovered_node = None;
    state.hover_back_button = false;
    state.drag = None;
    state.text_edit = None;
    debug_log_edit_event("step-view", state);
    set_patcher_interaction_state(key, state.clone());
    true
}
