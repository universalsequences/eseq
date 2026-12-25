use std::time::Duration;

use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

use crate::layout::{LayoutNode, hit_test_layout, hit_test_scroll_layout};
use crate::tile::{WidgetClick, WidgetGesture};
use crate::ui::hit::{self, HitGrid};
use crate::vm::Value;
use crate::widget_render::{
    self, MouseEventOutcome, WidgetCursor, begin_widget_gesture as begin_widget_gesture_data,
    captures_scroll_gesture, handle_event, map_double_click_event, map_magnify_event,
    map_mouse_event, map_scroll_gesture_event,
};

use super::Editor;
use super::widget_focus::find_node_by_id;

const PATCH_PORT_CANCEL_RADIUS_CELLS: f32 = 1.5;
const PATCH_PORT_DROP_RADIUS_CELLS: f32 = 1.75;
/// How far (in row heights) the pointer travels before a press on a
/// draggable widget becomes a drag. Generous on purpose: a click that wobbles
/// must stay a click, not flash the drag cursor.
const WIDGET_DRAG_START_THRESHOLD_ROWS: f32 = 0.75;

fn is_slider_widget(node: &LayoutNode) -> bool {
    matches!(node.widget_type.as_str(), "hslider" | "vslider" | "slider")
}

fn node_contains_point(node: &LayoutNode, row: f32, col: f32) -> bool {
    row >= node.rect.row
        && row < node.rect.row + node.rect.height
        && col >= node.rect.col
        && col < node.rect.col + node.rect.width
}

fn list_contains_string(value: &Value, needle: &str) -> bool {
    match value {
        Value::String(value) | Value::Keyword(value) => value == needle,
        Value::List(items) => items.iter().any(|item| {
            let item = item.borrow();
            matches!(&*item, Value::String(value) | Value::Keyword(value) if value == needle)
        }),
        _ => false,
    }
}

fn node_accepts_drag_type(node: &LayoutNode, drag_type: &str) -> bool {
    // The patcher canvas accepts macro drops natively (no lisp on-drop prop):
    // the drop is handled inside the patcher widget and persisted through its
    // existing on-change writeback chain.
    if node.widget_type == "patcher" {
        return widget_render::patcher::patcher_accepts_drop(node, drag_type);
    }
    if !node.props.contains_key("on-drop") {
        return false;
    }
    node.props
        .get("drop-types")
        .is_some_and(|value| list_contains_string(value, drag_type))
        || node
            .props
            .get("accepts-drag-type")
            .is_some_and(|value| list_contains_string(value, drag_type))
}

/// The event `:on-drop` (and `:on-drag-over`) hears for a drag over
/// `target` at its local `(hit_col, hit_row)`.
fn drop_event(
    target: &LayoutNode,
    drag_type: &str,
    payload: Value,
    hit_col: f32,
    hit_row: f32,
) -> Value {
    if target.widget_type == "tree" {
        widget_render::tree::tree_drop_info(target, drag_type, payload, hit_col, hit_row)
    } else {
        widget_render::box_widget::box_drop_info(target, drag_type, payload, hit_col, hit_row)
    }
}

fn deepest_drop_target(
    node: &LayoutNode,
    row: f32,
    col: f32,
    drag_type: &str,
) -> Option<(LayoutNode, f32, f32)> {
    if node.widget_type == "scroll" {
        if !node_contains_point(node, row, col) {
            return None;
        }
        let state =
            widget_render::scroll::get_scroll_state(widget_render::scroll::scroll_state_key(node));
        let adjusted_row = row + state.offset_y;
        return node
            .children
            .iter()
            .rev()
            .find_map(|child| deepest_drop_target(child, adjusted_row, col, drag_type))
            .or_else(|| node_accepts_drag_type(node, drag_type).then(|| (node.clone(), row, col)));
    }

    let child_target = node
        .children
        .iter()
        .rev()
        .find_map(|child| deepest_drop_target(child, row, col, drag_type));
    if child_target.is_some() {
        return child_target;
    }

    if node_contains_point(node, row, col) && node_accepts_drag_type(node, drag_type) {
        Some((node.clone(), row, col))
    } else {
        None
    }
}

fn widget_drag_data(value: &Value) -> Option<(String, Value)> {
    let Value::Map(map) = value else {
        return None;
    };
    let kind = map.get("kind").and_then(|value| match &*value.borrow() {
        Value::String(value) => Some(value.clone()),
        _ => None,
    })?;
    if kind != "widget-drag" {
        return None;
    }
    let drag_type = map
        .get("drag-type")
        .and_then(|value| match &*value.borrow() {
            Value::String(value) | Value::Keyword(value) => Some(value.clone()),
            _ => None,
        })?;
    let payload = map
        .get("payload")
        .map(|value| value.borrow().clone())
        .unwrap_or(Value::Nil);
    Some((drag_type, payload))
}

pub(super) fn active_widget_drag(gesture: &WidgetGesture) -> Option<(String, Value)> {
    widget_drag_data(gesture.gesture_data.as_ref()?)
}

pub(super) fn widget_gesture_is_drag(gesture: &WidgetGesture) -> bool {
    active_widget_drag(gesture).is_some()
}

/// Columns are narrower than rows, so the column delta is scaled into row
/// heights before measuring: the threshold is the same on-screen distance in
/// every direction.
fn widget_drag_threshold_reached(
    gesture: &WidgetGesture,
    precise_col: f32,
    precise_row: f32,
    (cell_w, cell_h): (f32, f32),
) -> bool {
    let col_to_rows = if cell_w > 0.0 && cell_h > 0.0 { cell_w / cell_h } else { 0.5 };
    let dx = (precise_col - gesture.start_precise_col) * col_to_rows;
    let dy = precise_row - gesture.start_precise_row;
    dx.hypot(dy) >= WIDGET_DRAG_START_THRESHOLD_ROWS
}

/// Double-clicks fall back to the nearest ancestor of the hit node carrying an
/// `:on-double-click` handler when the hit node itself handles none (mirrors
/// `right_click_dispatch_node` and preserves scroll-adjusted hit-testing).
fn double_click_dispatch_node(layout: &LayoutNode, hit_node: &LayoutNode) -> Option<LayoutNode> {
    let mut path = Vec::new();
    if !path_to_widget_id(layout, hit_node.widget_id, &mut path) {
        return None;
    }
    path.into_iter()
        .rev()
        .find(|node| node.props.contains_key("on-double-click"))
        .cloned()
}

/// Whether `node` owns its own pointer/focus interaction rather than being a
/// passive visual child (such as a `label` or spacer `box`) inside an enclosing
/// `:on-double-click` target.
fn node_stops_double_click_identity(node: &LayoutNode) -> bool {
    node.focusable
        || node.props.contains_key("on-click")
        || node.props.contains_key("on-mouse-down")
        || node.props.contains_key("on-drag")
        || node.props.contains_key("on-change")
        || node.props.contains_key("on-action")
        || node.props.contains_key("on-activate")
        || matches!(
            node.widget_type.as_str(),
            "button"
                | "slider"
                | "hslider"
                | "vslider"
                | "knob"
                | "timeline"
                | "tree"
                | "patcher"
                | "matrix"
                | "waveform"
                | "scale-editor"
                | "curve-editor"
                | "eq8-editor"
                | "automation-lane"
                | "curve-lane"
                | "dropdown"
                | "text-input"
                | "number-picker"
                | "toggle"
                | "checkbox"
                | "clip-overview"
                | "preview"
        )
}

/// Nearest ancestor (including `hit_node`) carrying `:on-double-click`, without
/// crossing an intervening interactive control. Passive children (e.g. an
/// unkeyed `label` inside a keyed `:on-double-click` `box`) inherit their
/// handler's identity so a subtree re-render triggered by the first click does
/// not break double-click detection when unkeyed children receive fresh IDs.
/// `(widget_id, stable_widget_id)` of the nearest `:on-double-click`
/// ancestor of `hit_node` (inclusive), the identity a double click matches on.
fn double_click_identity(layout: &LayoutNode, hit_node: &LayoutNode) -> Option<(u64, Option<u64>)> {
    let mut path = Vec::new();
    if !path_to_widget_id(layout, hit_node.widget_id, &mut path) {
        return None;
    }
    for node in path.into_iter().rev() {
        if node.props.contains_key("on-double-click") {
            return Some((node.widget_id, node.stable_widget_id));
        }
        if node_stops_double_click_identity(node) {
            return None;
        }
    }
    None
}

fn path_to_widget_id<'a>(
    node: &'a LayoutNode,
    target_id: u64,
    path: &mut Vec<&'a LayoutNode>,
) -> bool {
    path.push(node);
    if node.widget_id == target_id {
        return true;
    }
    for child in &node.children {
        if path_to_widget_id(child, target_id, path) {
            return true;
        }
    }
    path.pop();
    false
}

fn truthy_prop(node: &LayoutNode, key: &str) -> bool {
    match node.props.get(key) {
        Some(Value::Bool(value)) => *value,
        Some(Value::Nil) | None => false,
        Some(_) => true,
    }
}

fn node_captures_pointer(node: &LayoutNode) -> bool {
    truthy_prop(node, "capture-pointer")
}

fn nearest_pointer_capture_node(layout: &LayoutNode, hit_node: &LayoutNode) -> Option<LayoutNode> {
    let mut path = Vec::new();
    if !path_to_widget_id(layout, hit_node.widget_id, &mut path) {
        return None;
    }
    path.into_iter()
        .rev()
        .find(|node| node_captures_pointer(node))
        .cloned()
}

fn pointer_dispatch_node(layout: &LayoutNode, hit_node: LayoutNode) -> LayoutNode {
    nearest_pointer_capture_node(layout, &hit_node).unwrap_or(hit_node)
}

/// Right-clicks dispatch to the nearest ancestor carrying an
/// `:on-right-click` handler when the hit node itself has none — a
/// right-click on a label inside a right-clickable box reaches the box. A
/// matrix with its stock menu keeps the click.
fn right_click_dispatch_node(layout: &LayoutNode, hit_node: LayoutNode) -> LayoutNode {
    if hit_node.props.contains_key("on-right-click")
        || widget_render::matrix::has_builtin_menu(&hit_node)
    {
        return hit_node;
    }
    let mut path = Vec::new();
    if !path_to_widget_id(layout, hit_node.widget_id, &mut path) {
        return hit_node;
    }
    path.into_iter()
        .rev()
        .find(|node| node.props.contains_key("on-right-click"))
        .cloned()
        .unwrap_or(hit_node)
}

fn nearest_widget_gesture_node(
    layout: &LayoutNode,
    hit_node: &LayoutNode,
    local_col: f32,
    local_row: f32,
    modifiers: KeyModifiers,
    cell_dims: (f32, f32),
) -> Option<(LayoutNode, Option<Value>)> {
    let mut path = Vec::new();
    if !path_to_widget_id(layout, hit_node.widget_id, &mut path) {
        return None;
    }
    let pointer_capture_id = path
        .iter()
        .rev()
        .find(|node| node_captures_pointer(node))
        .map(|node| node.widget_id);
    let hit_node_handles_pointer = widget_render::node_handles_pointer_events(hit_node);
    path.into_iter().rev().find_map(|node| {
        let is_pointer_capture = pointer_capture_id == Some(node.widget_id);
        if pointer_capture_id.is_some() && !is_pointer_capture {
            return None;
        }
        if node.widget_id != hit_node.widget_id && hit_node_handles_pointer && !is_pointer_capture {
            return None;
        }
        // Each candidate maps the pointer through its own scroll ancestors:
        // an ancestor outside the hit widget's container is not displaced.
        crate::widget_render::scroll::set_current_event_scroll_offset(
            event_scroll_offset_for(Some(layout), node.widget_id),
        );
        let gesture_data = begin_widget_gesture_data(&node, local_col, local_row, modifiers, cell_dims.0, cell_dims.1);
        if gesture_data.is_some() {
            Some((node.clone(), gesture_data))
        } else if widget_render::widget_captures_drag(&node.widget_type) {
            Some((node.clone(), None))
        } else {
            None
        }
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PatchPortDirection {
    In,
    Out,
}

#[derive(Clone)]
struct PatchPortLayout {
    direction: PatchPortDirection,
    track: usize,
    source: usize,
    dest_kind: String,
    dest: usize,
    input: usize,
    active: bool,
    pending: bool,
    center: (f32, f32),
    connected_sources: Vec<usize>,
    /// `:cable-hang`: how far this in port's cables sag (1 = stock).
    hang: f32,
    on_cable_click: Option<Value>,
    on_patch_drop: Option<Value>,
    on_patch_cancel: Option<Value>,
    on_patch_miss: Option<Value>,
}

fn patch_port_direction(node: &LayoutNode) -> Option<PatchPortDirection> {
    match node.props.get("direction") {
        Some(Value::Keyword(value)) | Some(Value::String(value)) if value == "in" => {
            Some(PatchPortDirection::In)
        }
        Some(Value::Keyword(value)) | Some(Value::String(value)) if value == "out" => {
            Some(PatchPortDirection::Out)
        }
        _ => None,
    }
}

fn node_bool_prop(node: &LayoutNode, key: &str) -> bool {
    matches!(node.props.get(key), Some(Value::Bool(true)))
}

fn node_usize_prop(node: &LayoutNode, key: &str) -> Option<usize> {
    match node.props.get(key) {
        Some(Value::Number(value)) if value.is_finite() && *value >= 0.0 => Some(*value as usize),
        _ => None,
    }
}

fn node_string_prop(node: &LayoutNode, key: &str) -> Option<String> {
    match node.props.get(key) {
        Some(Value::String(value)) | Some(Value::Keyword(value)) => Some(value.clone()),
        _ => None,
    }
}

fn node_usize_list_prop(node: &LayoutNode, key: &str) -> Vec<usize> {
    let Some(Value::List(values)) = node.props.get(key) else {
        return Vec::new();
    };
    values
        .iter()
        .filter_map(|value| match &*value.borrow() {
            Value::Number(value) if value.is_finite() && *value >= 0.0 => Some(*value as usize),
            _ => None,
        })
        .collect()
}

fn collect_patch_port_layouts(node: &LayoutNode, ports: &mut Vec<PatchPortLayout>) {
    if node_bool_prop(node, "patch-port") {
        if let Some(direction) = patch_port_direction(node) {
            let track = node_usize_prop(node, "track");
            let dest_kind = node_string_prop(node, "dest-kind").unwrap_or_else(|| "track".into());
            let dest = node_usize_prop(node, "dest").or(track);
            let Some(track_or_dest) = track.or(dest) else {
                for child in &node.children {
                    collect_patch_port_layouts(child, ports);
                }
                return;
            };
            ports.push(PatchPortLayout {
                direction,
                track: track.unwrap_or(track_or_dest),
                source: node_usize_prop(node, "source").unwrap_or(track.unwrap_or(track_or_dest)),
                dest_kind,
                dest: dest.unwrap_or(track_or_dest),
                input: node_usize_prop(node, "input").unwrap_or(0),
                active: node_bool_prop(node, "active"),
                pending: crate::widget_render::patch_port_pending(
                    &node.props,
                    track.unwrap_or(track_or_dest),
                ),
                center: (
                    node.rect.col + node.rect.width * 0.5,
                    node.rect.row + node.rect.height * 0.5,
                ),
                connected_sources: node_usize_list_prop(node, "connected-sources"),
                hang: crate::ui::gpu_geometry::cable_hang_prop(node),
                on_cable_click: node.props.get("on-cable-click").cloned(),
                on_patch_drop: node.props.get("on-patch-drop").cloned(),
                on_patch_cancel: node.props.get("on-patch-cancel").cloned(),
                on_patch_miss: node.props.get("on-patch-miss").cloned(),
            });
        }
    }
    for child in &node.children {
        collect_patch_port_layouts(child, ports);
    }
}

fn node_is_patch_port(node: &LayoutNode) -> bool {
    node_bool_prop(node, "patch-port")
}

/// A press on a port or a button keeps it even where a cable's curve passes
/// over: cables sag across the controls below a patch bay (its "× cable"
/// chip among them), and those controls have no other way to be reached.
fn node_wins_over_patch_cable(node: &LayoutNode) -> bool {
    node_is_patch_port(node) || node.widget_type == "button"
}

fn patch_cable_click_output(
    layout: &LayoutNode,
    layout_col: f32,
    layout_row: f32,
    cell_w: f32,
    cell_h: f32,
) -> Option<crate::widget_render::EventOutput> {
    let mut ports = Vec::new();
    collect_patch_port_layouts(layout, &mut ports);
    if ports.is_empty() {
        return None;
    }
    let outputs: std::collections::HashMap<usize, (f32, f32)> = ports
        .iter()
        // Match build_mod_patch_cables: retained routes from unavailable
        // outputs are not drawn and must not intercept clicks on widgets.
        .filter(|port| port.direction == PatchPortDirection::Out && port.active)
        .map(|port| (port.source, (port.center.0 * cell_w, port.center.1 * cell_h)))
        .collect();
    let point_px = (layout_col * cell_w, layout_row * cell_h);

    let mut best: Option<(f32, usize, usize, usize, Value)> = None;
    for port in ports
        .iter()
        .filter(|port| port.direction == PatchPortDirection::In)
    {
        let Some(callback) = port.on_cable_click.clone() else {
            continue;
        };
        for source in &port.connected_sources {
            let Some(start) = outputs.get(source).copied() else {
                continue;
            };
            let end = (port.center.0 * cell_w, port.center.1 * cell_h);
            let distance = distance_to_patch_cable_px(start, end, point_px, port.hang);
            if distance > 7.0 {
                continue;
            }
            match best {
                Some((best_distance, ..)) if best_distance <= distance => {}
                _ => best = Some((distance, *source, port.dest, port.input, callback.clone())),
            }
        }
    }

    let (_, source, dest, input, callback) = best?;
    Some(crate::widget_render::EventOutput {
        callback,
        args: vec![
            Value::Number(source as f64),
            Value::Number(dest as f64),
            Value::Number(input as f64),
        ],
    })
}

fn patch_miss_output(layout: &LayoutNode) -> Option<crate::widget_render::EventOutput> {
    let mut ports = Vec::new();
    collect_patch_port_layouts(layout, &mut ports);
    let callback = ports.iter().find_map(|port| port.on_patch_miss.clone())?;
    Some(crate::widget_render::EventOutput {
        callback,
        args: Vec::new(),
    })
}

fn patch_cancel_output(layout: &LayoutNode) -> Option<crate::widget_render::EventOutput> {
    let mut ports = Vec::new();
    collect_patch_port_layouts(layout, &mut ports);
    let source = ports
        .iter()
        .find(|port| port.direction == PatchPortDirection::Out && port.active && port.pending)?;
    let callback = source.on_patch_cancel.clone()?;
    Some(crate::widget_render::EventOutput {
        callback,
        args: vec![Value::Number(source.source as f64)],
    })
}

fn patch_drop_output(
    layout: &LayoutNode,
    layout_col: f32,
    layout_row: f32,
) -> Option<crate::widget_render::EventOutput> {
    let mut ports = Vec::new();
    collect_patch_port_layouts(layout, &mut ports);
    let source = ports
        .iter()
        .find(|port| port.direction == PatchPortDirection::Out && port.active && port.pending)?;
    if squared_distance(source.center, (layout_col, layout_row))
        <= PATCH_PORT_CANCEL_RADIUS_CELLS * PATCH_PORT_CANCEL_RADIUS_CELLS
    {
        return patch_cancel_output(layout);
    }
    let Some((dest, distance_sq)) = ports
        .iter()
        .filter(|port| {
            port.direction == PatchPortDirection::In
                && port.active
                && !(port.dest_kind == "track" && port.dest == source.track)
                && port.on_patch_drop.is_some()
        })
        .map(|port| {
            (
                port,
                squared_distance(port.center, (layout_col, layout_row)),
            )
        })
        .min_by(|(_, da), (_, db)| da.partial_cmp(db).unwrap_or(std::cmp::Ordering::Equal))
    else {
        return patch_cancel_output(layout);
    };
    if distance_sq > PATCH_PORT_DROP_RADIUS_CELLS * PATCH_PORT_DROP_RADIUS_CELLS {
        return patch_cancel_output(layout);
    }

    Some(crate::widget_render::EventOutput {
        callback: dest.on_patch_drop.clone()?,
        args: vec![
            Value::Number(source.source as f64),
            Value::Number(dest.dest as f64),
            Value::Number(dest.input as f64),
        ],
    })
}

fn has_pending_patch_drag(layout: &LayoutNode) -> bool {
    let mut ports = Vec::new();
    collect_patch_port_layouts(layout, &mut ports);
    ports
        .iter()
        .any(|port| port.direction == PatchPortDirection::Out && port.active && port.pending)
}

fn distance_to_patch_cable_px(
    start: (f32, f32),
    end: (f32, f32),
    point: (f32, f32),
    hang: f32,
) -> f32 {
    // The drawn curve's (SolidCablePath at SOLID_CABLE_TENSION).
    let slack = crate::ui::gpu_geometry::SOLID_CABLE_SLACK;
    let (c1, c2) = crate::ui::gpu_geometry::solid_cable_controls(start, end, slack, hang);

    let mut best = f32::MAX;
    let mut prev = start;
    for i in 1..=48 {
        let t = i as f32 / 48.0;
        let current = cubic_bezier_point(start, c1, c2, end, t);
        best = best.min(distance_to_segment(point, prev, current));
        prev = current;
    }
    best
}

fn cubic_bezier_point(
    p0: (f32, f32),
    p1: (f32, f32),
    p2: (f32, f32),
    p3: (f32, f32),
    t: f32,
) -> (f32, f32) {
    let mt = 1.0 - t;
    let a = mt * mt * mt;
    let b = 3.0 * mt * mt * t;
    let c = 3.0 * mt * t * t;
    let d = t * t * t;
    (
        a * p0.0 + b * p1.0 + c * p2.0 + d * p3.0,
        a * p0.1 + b * p1.1 + c * p2.1 + d * p3.1,
    )
}

fn distance_to_segment(point: (f32, f32), a: (f32, f32), b: (f32, f32)) -> f32 {
    let ab = (b.0 - a.0, b.1 - a.1);
    let ap = (point.0 - a.0, point.1 - a.1);
    let len_sq = ab.0 * ab.0 + ab.1 * ab.1;
    if len_sq <= f32::EPSILON {
        return ((point.0 - a.0).powi(2) + (point.1 - a.1).powi(2)).sqrt();
    }
    let t = ((ap.0 * ab.0 + ap.1 * ab.1) / len_sq).clamp(0.0, 1.0);
    let closest = (a.0 + ab.0 * t, a.1 + ab.1 * t);
    ((point.0 - closest.0).powi(2) + (point.1 - closest.1).powi(2)).sqrt()
}

fn squared_distance(a: (f32, f32), b: (f32, f32)) -> f32 {
    let dx = a.0 - b.0;
    let dy = a.1 - b.1;
    dx * dx + dy * dy
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use crate::layout::{LayoutNode, Rect};
    use crate::vm::Value;

    use super::{PatchPortDirection, patch_cable_click_output, patch_drop_output};

    fn port(
        direction: PatchPortDirection,
        track: usize,
        input: usize,
        center: (f32, f32),
        pending: bool,
    ) -> LayoutNode {
        let mut props = HashMap::new();
        props.insert("patch-port".to_string(), Value::Bool(true));
        props.insert("active".to_string(), Value::Bool(true));
        props.insert(
            "direction".to_string(),
            Value::String(match direction {
                PatchPortDirection::In => "in".to_string(),
                PatchPortDirection::Out => "out".to_string(),
            }),
        );
        props.insert("track".to_string(), Value::Number(track as f64));
        props.insert("input".to_string(), Value::Number(input as f64));
        if pending {
            props.insert("pending".to_string(), Value::Bool(true));
        }
        match direction {
            PatchPortDirection::In => {
                props.insert(
                    "on-patch-drop".to_string(),
                    Value::String("drop".to_string()),
                );
            }
            PatchPortDirection::Out => {
                props.insert(
                    "on-patch-cancel".to_string(),
                    Value::String("cancel".to_string()),
                );
            }
        }
        LayoutNode {
            widget_id: track as u64 + 1,
            stable_widget_id: None,
            subtree_root_id: None,
            parent_subtree_root_id: None,
            stable_key: None,
            widget_type: "button".to_string(),
            rect: Rect {
                row: center.1 - 0.5,
                col: center.0 - 0.5,
                width: 1.0,
                height: 1.0,
            },
            props,
            children: Vec::new(),
            focusable: false,
            animation: Default::default(),
        }
    }

    fn layout(children: Vec<LayoutNode>) -> LayoutNode {
        LayoutNode {
            widget_id: 0,
            stable_widget_id: None,
            subtree_root_id: None,
            parent_subtree_root_id: None,
            stable_key: None,
            widget_type: "root".to_string(),
            rect: Rect {
                row: 0.0,
                col: 0.0,
                width: 100.0,
                height: 30.0,
            },
            props: HashMap::new(),
            children,
            focusable: false,
            animation: Default::default(),
        }
    }

    #[test]
    fn patch_drop_far_from_input_cancels_pending_drag() {
        let root = layout(vec![
            port(PatchPortDirection::Out, 0, 0, (2.0, 2.0), true),
            port(PatchPortDirection::In, 1, 0, (20.0, 2.0), false),
        ]);

        let output = patch_drop_output(&root, 9.0, 12.0).expect("cancel output");

        assert!(matches!(output.callback, Value::String(ref value) if value == "cancel"));
        assert!(matches!(output.args.as_slice(), [Value::Number(track)] if *track == 0.0));
    }

    #[test]
    fn patch_drop_near_input_dispatches_drop() {
        let root = layout(vec![
            port(PatchPortDirection::Out, 0, 0, (2.0, 2.0), true),
            port(PatchPortDirection::In, 1, 3, (20.0, 2.0), false),
        ]);

        let output = patch_drop_output(&root, 20.4, 2.2).expect("drop output");

        assert!(matches!(output.callback, Value::String(ref value) if value == "drop"));
        assert!(matches!(
            output.args.as_slice(),
            [Value::Number(source), Value::Number(dest), Value::Number(input)]
                if *source == 0.0 && *dest == 1.0 && *input == 3.0
        ));
    }

    /// A port names the pending source by `:pending-port` (here a large id,
    /// exact as a float slot holds it) in place of a `:pending` flag: the
    /// one it names is the drag source, a neighbour id is not.
    #[test]
    fn patch_drop_takes_the_source_a_pending_port_prop_names() {
        let id = (5121usize * 4096 + 2) * 16 + 1;
        let with_pending_port = |track: usize| {
            let mut node = port(PatchPortDirection::Out, track, 0, (2.0, 2.0), false);
            node.props
                .insert("pending-port".into(), Value::Number(id as f64));
            node
        };
        let root = layout(vec![
            with_pending_port(id),
            port(PatchPortDirection::In, 1, 3, (20.0, 2.0), false),
        ]);
        let output = patch_drop_output(&root, 20.4, 2.2).expect("drop output");
        assert!(matches!(
            output.args.as_slice(),
            [Value::Number(source), ..] if *source == id as f64
        ));
        let root = layout(vec![
            with_pending_port(id + 1),
            port(PatchPortDirection::In, 1, 3, (20.0, 2.0), false),
        ]);
        assert!(
            patch_drop_output(&root, 20.4, 2.2).is_none(),
            "no pending source"
        );
    }

    #[test]
    fn patch_cable_click_ignores_inactive_sources() {
        let mut source = port(PatchPortDirection::Out, 0, 0, (2.0, 2.0), false);
        let mut dest = port(PatchPortDirection::In, 1, 3, (20.0, 2.0), false);
        dest.props.insert("connected-sources".into(), Value::List(vec![
            std::rc::Rc::new(std::cell::RefCell::new(Value::Number(0.0))),
        ]));
        dest.props.insert("on-cable-click".into(), Value::String("select".into()));
        dest.props.insert("dest-kind".into(), Value::String("bus".into()));
        dest.props.insert("dest".into(), Value::Number(7.0));

        // Midpoint of the rendered cable at 10 x 20 px cells. The same
        // stored route must stop intercepting clicks when its source loses
        // its modulation output, because the renderer hides that cable.
        let click = |source: LayoutNode| {
            patch_cable_click_output(&layout(vec![source, dest.clone()]), 11.0, 3.7745, 10.0, 20.0)
        };
        let output = click(source.clone()).expect("active cable remains selectable");
        assert_eq!(output.callback, Value::String("select".into()));
        assert_eq!(output.args, vec![Value::Number(0.0), Value::Number(7.0), Value::Number(3.0)]);

        source.props.insert("active".into(), Value::Bool(false));
        assert!(click(source).is_none(), "an invisible cable must not intercept clicks");
    }

    /// A track with several mod outputs gives each out port its own
    /// `:source` id: drops and cable clicks report that id, and a drop
    /// still refuses the track's own inputs.
    #[test]
    fn out_ports_with_a_source_id_are_distinct_cable_ends() {
        let out = |source: usize, center: (f32, f32), pending: bool| {
            let mut node = port(PatchPortDirection::Out, 2, 0, center, pending);
            node.props.insert("source".into(), Value::Number(source as f64));
            node
        };
        let root = layout(vec![
            out(8, (2.0, 2.0), false),
            out(9, (4.0, 2.0), true),
            port(PatchPortDirection::In, 1, 3, (20.0, 2.0), false),
        ]);
        let output = patch_drop_output(&root, 20.4, 2.2).expect("drop output");
        assert!(matches!(
            output.args.as_slice(),
            [Value::Number(source), Value::Number(dest), _] if *source == 9.0 && *dest == 1.0
        ));
        let own_input = layout(vec![
            out(9, (4.0, 2.0), true),
            port(PatchPortDirection::In, 2, 3, (20.0, 2.0), false),
        ]);
        let output = patch_drop_output(&own_input, 20.4, 2.2).expect("cancel output");
        assert!(matches!(output.callback, Value::String(ref value) if value == "cancel"));

        let mut dest = port(PatchPortDirection::In, 1, 3, (20.0, 2.0), false);
        dest.props.insert("connected-sources".into(), Value::List(vec![
            std::rc::Rc::new(std::cell::RefCell::new(Value::Number(9.0))),
        ]));
        dest.props.insert("on-cable-click".into(), Value::String("select".into()));
        let root = layout(vec![out(8, (2.0, 2.0), false), out(9, (2.0, 2.0), false), dest]);
        let output = patch_cable_click_output(&root, 11.0, 3.7745, 10.0, 20.0).expect("cable");
        assert_eq!(output.args[0], Value::Number(9.0));
    }
}

impl Editor {
    pub(super) fn active_layout_has_pending_patch_drag(&self) -> bool {
        self.runtime
            .current_layout
            .as_ref()
            .is_some_and(|layout| has_pending_patch_drag(layout))
    }

    /// Layout content coordinates for a pointer position in the active
    /// tile, with the scroll arithmetic widget hit-testing uses: text scroll
    /// counts only for buffers that show text (a UI-only buffer such as the
    /// sequencer scrolls its widget layout alone), and inline-widget buffers
    /// scale it. The patch-drag drop and the cable click used to add the
    /// text scroll unconditionally, so a scrolled sequencer armed a drag on
    /// the port under the pointer and then dropped it rows below.
    fn active_layout_pos(&self, local_col: f32, local_row: f32) -> (f32, f32) {
        let buffer = self.active_buffer();
        let leaf = self.active_leaf();
        let (text_width_scale, text_height_scale) = self.text_cell_scales_for_buffer(buffer);
        let has_inline_widgets = !buffer.inline_code_widgets().is_empty();
        let layout_scroll_left = if has_inline_widgets {
            leaf.widget_scroll_left * text_width_scale
        } else {
            leaf.widget_scroll_left
        };
        let text_scroll_top = if buffer.view_mode == super::ViewMode::UiOnly {
            0.0
        } else if has_inline_widgets {
            buffer.scroll_top as f32 * text_height_scale
        } else {
            buffer.scroll_top as f32
        };
        (
            local_col + layout_scroll_left,
            local_row + leaf.widget_scroll_top + text_scroll_top,
        )
    }

    pub(super) fn handle_active_patch_drag_mouse(
        &mut self,
        mouse: MouseEvent,
        content_col: u16,
        content_row: u16,
        precise_col: f32,
        precise_row: f32,
    ) -> bool {
        let Some(layout) = self.runtime.current_layout.as_ref() else {
            return false;
        };
        if !has_pending_patch_drag(layout) {
            return false;
        }
        match mouse.kind {
            MouseEventKind::Drag(MouseButton::Left) | MouseEventKind::Moved => {
                self.mark_needs_redraw();
                true
            }
            MouseEventKind::Up(MouseButton::Left) => {
                let Some((local_col, local_row)) =
                    hit::to_local(precise_col, precise_row, content_col, content_row)
                else {
                    let output = patch_cancel_output(layout);
                    let handled = output.is_some();
                    let _ = self.apply_widget_output(output);
                    self.mark_needs_redraw();
                    return handled;
                };
                let layout_pos = self.active_layout_pos(local_col, local_row);
                let output = patch_drop_output(layout, layout_pos.0, layout_pos.1);
                let handled = output.is_some();
                let _ = self.apply_widget_output(output);
                self.mark_needs_redraw();
                handled
            }
            _ => false,
        }
    }

    fn dispatch_slider_drag_to_node(
        &mut self,
        node: &LayoutNode,
        mouse: MouseEvent,
        content_col: u16,
        content_row: u16,
        start: (f32, f32),
        end: (f32, f32),
    ) {
        self.last_slider_drag_widget_id = Some(node.widget_id);
        let output = self.dispatch_widget_mouse_event(
            node,
            mouse.kind,
            content_col,
            content_row,
            end.0,
            end.1,
            Some(start),
            None,
            mouse.modifiers,
        );
        let _ = self.apply_widget_output(output);
    }

    fn dispatch_slider_drag_to_last(
        &mut self,
        mouse: MouseEvent,
        content_col: u16,
        content_row: u16,
        start: (f32, f32),
        end: (f32, f32),
    ) -> bool {
        let Some(widget_id) = self.last_slider_drag_widget_id else {
            return false;
        };
        let Some(layout) = self.runtime.current_layout.clone() else {
            return false;
        };
        let Some(node) = find_node_by_id(&layout, widget_id) else {
            self.last_slider_drag_widget_id = None;
            return false;
        };
        if !is_slider_widget(&node) {
            self.last_slider_drag_widget_id = None;
            return false;
        }
        self.dispatch_slider_drag_to_node(&node, mouse, content_col, content_row, start, end);
        true
    }

    pub(super) fn update_widget_cursor(
        &mut self,
        content_col: u16,
        content_row: u16,
        precise_col: f32,
        precise_row: f32,
    ) {
        let Some((local_col, local_row)) =
            hit::to_local(precise_col, precise_row, content_col, content_row)
        else {
            self.widget_cursor = WidgetCursor::Default;
            return;
        };
        let Some(node) = self.hover_node_at_local(local_col, local_row) else {
            self.widget_cursor = WidgetCursor::Default;
            return;
        };
        let scrolled_col = local_col + self.widget_layout_scroll_left();
        let scrolled_row = local_row + self.total_scroll_top();
        let offset =
            event_scroll_offset_for(self.runtime.current_layout.as_deref(), node.widget_id);
        crate::widget_render::scroll::set_current_event_scroll_offset(offset);
        self.widget_cursor = widget_render::cursor_for_node(&node, scrolled_col, scrolled_row);
        crate::widget_render::scroll::set_current_event_scroll_offset(None);
    }

    pub(super) fn try_handle_widget_mouse_precise(
        &mut self,
        mouse: MouseEvent,
        content_col: u16,
        content_row: u16,
        precise_col: f32,
        precise_row: f32,
    ) -> bool {
        // The topmost overlay intercepts pointer events before normal
        // hit-test. Compute its tile-local position directly: a frame-level
        // overlay may legitimately extend above or left of its originating
        // tile, where the normal content-area conversion rejects the point.
        //
        // Dropdown: dispatch every button event to the owner widget (its
        // mouse_event handles inside/outside itself). Modal: inside the panel
        // → ordinary subtree hit-testing rooted at the modal node; outside →
        // consume so the click can't reach the widgets underneath (the scrim
        // dismissal itself fires from the focus-click path on mouse-down).
        // A menu can receive input after layout but before the first GPU
        // frame registers overlays (including headless interaction captures).
        // Its laid-out panel geometry is already authoritative for hit testing.
        if widget_render::topmost_overlay().is_none()
            && let Some(menu) = self.runtime.current_layout.as_deref()
                .and_then(super::topmost_open_overlay_panel)
                .filter(|node| node.widget_type == "context-menu")
            && let Some(rect) = widget_render::context_menu::panel_bounds(menu)
        {
            widget_render::push_overlay(widget_render::OverlayEntry {
                widget_id: menu.widget_id,
                rect: crate::layout::Rect {
                    col: rect.col - self.widget_layout_scroll_left(),
                    row: rect.row - self.total_scroll_top(), ..rect
                },
                kind: widget_render::OverlayKind::Modal,
            });
        }
        if let Some(entry) = widget_render::topmost_overlay() {
            let local_col = precise_col - content_col as f32;
            let local_row = precise_row - content_row as f32;
            match entry.kind {
                widget_render::OverlayKind::Dropdown
                    if matches!(
                        mouse.kind,
                        MouseEventKind::Down(MouseButton::Left)
                            | MouseEventKind::Drag(MouseButton::Left)
                            | MouseEventKind::Up(MouseButton::Left)
                    ) =>
                {
                    let overlay_id = entry.widget_id;
                    let Some(layout) = self.runtime.current_layout.clone() else {
                        widget_render::dropdown::close_dropdown(overlay_id);
                        widget_render::remove_overlay(overlay_id);
                        self.mark_needs_redraw();
                        return false;
                    };
                    if let Some(node) = super::widget_focus::find_node_by_id(&layout, overlay_id) {
                        let (cell_w, cell_h) = self.runtime.layout_cell_dims();
                        let widget_event = map_mouse_event(
                            &node,
                            mouse.kind,
                            local_col,
                            local_row,
                            None,
                            None,
                            mouse.modifiers,
                            cell_w,
                            cell_h,
                        );
                        let output = match widget_event {
                            MouseEventOutcome::Ignore | MouseEventOutcome::Consume => None,
                            MouseEventOutcome::Dispatch(widget_event) => {
                                handle_event(&node, widget_event)
                            }
                        };
                        let _ = self.apply_widget_output(output);
                        return true;
                    }
                    widget_render::dropdown::close_dropdown(overlay_id);
                    widget_render::remove_overlay(overlay_id);
                    self.mark_needs_redraw();
                }
                widget_render::OverlayKind::Modal
                    if matches!(
                        mouse.kind,
                        MouseEventKind::Moved
                            | MouseEventKind::Down(MouseButton::Left)
                            | MouseEventKind::Drag(MouseButton::Left)
                            | MouseEventKind::Up(MouseButton::Left)
                            | MouseEventKind::Down(MouseButton::Right)
                            | MouseEventKind::Up(MouseButton::Right)
                            | MouseEventKind::ScrollUp
                            | MouseEventKind::ScrollDown
                            | MouseEventKind::ScrollLeft
                            | MouseEventKind::ScrollRight
                    ) =>
                {
                    // Both exits below return before the shared hover update
                    // further down, so refresh pointer hover here: inside the
                    // panel `hover_node_at_local` restricts the hit test to the
                    // modal subtree, outside it clears the stale pre-modal hover.
                    if matches!(mouse.kind, MouseEventKind::Moved)
                        && widget_render::set_pointer_hover_widget(
                            self.hover_node_at_local(local_col, local_row)
                                .map(|node| node.widget_id),
                        )
                    {
                        self.mark_needs_redraw();
                    }
                    if widget_render::overlay_contains(local_col, local_row) {
                        return self.handle_modal_pointer_event(
                            entry.widget_id,
                            mouse,
                            content_col,
                            content_row,
                            precise_col,
                            precise_row,
                        );
                    }
                    // Outside the panel: consume. The on-close request fires
                    // once, from try_click_focusable_widget's mouse-down path.
                    return true;
                }
                _ => {}
            }
        }

        let Some((local_col, local_row)) =
            hit::to_local(precise_col, precise_row, content_col, content_row)
        else {
            if matches!(mouse.kind, MouseEventKind::Moved) {
                for output in widget_render::sexp_slot::pointer_moved_to(None)
                    .into_iter()
                    .chain(widget_render::pointer_moved_over(None))
                {
                    let _ = self.apply_widget_output(Some(output));
                }
                if widget_render::set_pointer_hover_widget(None) {
                    self.mark_needs_redraw();
                }
            }
            return false;
        };
        if matches!(mouse.kind, MouseEventKind::Moved) {
            // A sexp-slot's :on-hover hears the pointer leave it; any other
            // widget's hears it enter and leave.
            let hovered = self.widget_node_at_local(local_col, local_row);
            for output in widget_render::sexp_slot::pointer_moved_to(hovered.as_ref().map(|node| node.widget_id))
                .into_iter()
                .chain(widget_render::pointer_moved_over(hovered.as_ref()))
            {
                let _ = self.apply_widget_output(Some(output));
            }
        }
        if matches!(mouse.kind, MouseEventKind::Moved)
            && widget_render::set_pointer_hover_widget(
                self.hover_node_at_local(local_col, local_row)
                    .map(|node| node.widget_id),
            )
        {
            // Pointer hover is render-only state: it invalidates scene caches,
            // but unlike dispatched widget events it does not schedule a frame.
            self.mark_needs_redraw();
        }

        let gen_before = widget_render::widget_state_generation();
        let layout_gen_before = widget_render::widget_layout_state_generation();
        // The widget under a left press, hit-tested before on-patch-miss runs:
        // the miss callback re-lays out, and a control it hides (the patch
        // bay's "× cable" chip, shown only while a cable is selected) must
        // still receive the press that landed on it.
        let mut pressed_node = None;
        if matches!(
            mouse.kind,
            MouseEventKind::Down(MouseButton::Left) | MouseEventKind::Up(MouseButton::Left)
        ) {
            if let Some(layout) = self.runtime.current_layout.as_ref() {
                let layout_pos = self.active_layout_pos(local_col, local_row);
                match mouse.kind {
                    MouseEventKind::Down(MouseButton::Left) => {
                        let hit_over_cable = hit_test_layout(layout, layout_pos.1, layout_pos.0)
                            .is_some_and(node_wins_over_patch_cable);
                        let (cell_w, cell_h) = self.runtime.layout_cell_dims();
                        if !hit_over_cable
                            && let Some(output) = patch_cable_click_output(
                                layout,
                                layout_pos.0,
                                layout_pos.1,
                                cell_w,
                                cell_h,
                            )
                        {
                            return self.apply_widget_output(Some(output));
                        }
                        if let Some(output) = patch_miss_output(layout) {
                            pressed_node = self.widget_node_at_local(local_col, local_row);
                            let _ = self.apply_widget_output(Some(output));
                        }
                    }
                    MouseEventKind::Up(MouseButton::Left) => {
                        if let Some(output) = patch_drop_output(layout, layout_pos.0, layout_pos.1)
                        {
                            return self.apply_widget_output(Some(output));
                        }
                    }
                    _ => {}
                }
            }
        }
        let output = {
            let Some(node) =
                pressed_node.or_else(|| self.widget_node_at_local(local_col, local_row))
            else {
                return false;
            };
            let node = self
                .runtime
                .current_layout
                .as_ref()
                .map(|layout| pointer_dispatch_node(layout, node.clone()))
                .unwrap_or(node);
            let node = if matches!(mouse.kind, MouseEventKind::Down(MouseButton::Right)) {
                self.runtime
                    .current_layout
                    .as_ref()
                    .map(|layout| right_click_dispatch_node(layout, node.clone()))
                    .unwrap_or(node)
            } else {
                node
            };

            self.dispatch_widget_mouse_event(
                &node,
                mouse.kind,
                content_col,
                content_row,
                precise_col,
                precise_row,
                None,
                None,
                mouse.modifiers,
            )
        };
        if self.apply_widget_output(output) {
            true
        } else if widget_render::widget_layout_state_generation() != layout_gen_before {
            self.runtime.invalidate_layout_deferred();
            self.mark_needs_redraw();
            true
        } else if widget_render::widget_state_generation() != gen_before {
            self.mark_needs_redraw();
            true
        } else if matches!(
            mouse.kind,
            MouseEventKind::ScrollUp
                | MouseEventKind::ScrollDown
                | MouseEventKind::ScrollLeft
                | MouseEventKind::ScrollRight
        ) && self
            .widget_node_at_local(local_col, local_row)
            .is_some_and(|node| captures_scroll_gesture(&node))
        {
            true
        } else if matches!(mouse.kind, MouseEventKind::Down(_) | MouseEventKind::Moved) {
            let has_widget = self.widget_node_at_local(local_col, local_row).is_some();
            // Only invalidate layout if widget state actually changed
            // (e.g. tree expand/collapse bumps the generation counter).
            if has_widget && widget_render::widget_state_generation() != gen_before {
                self.runtime.invalidate_layout();
                self.mark_needs_redraw();
            }
            has_widget
        } else {
            false
        }
    }

    /// Update SDF widget hover/pressed state and redraw if changed.
    pub(super) fn update_sdf_hover(
        &mut self,
        content_col: u16,
        content_row: u16,
        precise_col: f32,
        precise_row: f32,
        pressed: bool,
    ) {
        use crate::widget_render::sdf_widget::{self, SdfHitState};

        // Update time for SDF hit testing (once per event, not per hit test)
        sdf_widget::set_sdf_time_seconds(sdf_widget::current_sdf_time_fallback_seconds());

        let Some((local_col, local_row)) =
            hit::to_local(precise_col, precise_row, content_col, content_row)
        else {
            if sdf_widget::clear_sdf_hit_states_except(None) {
                self.mark_needs_redraw();
            }
            return;
        };
        let Some(node) = self.widget_node_at_local(local_col, local_row) else {
            if sdf_widget::clear_sdf_hit_states_except(None) {
                self.mark_needs_redraw();
            }
            return;
        };
        let background_sdf = if node.widget_type == "box" {
            node.props
                .get("background")
                .and_then(|value| match value {
                    Value::String(name) => Some(name.as_str()),
                    _ => None,
                })
                .filter(|name| sdf_widget::sdf_widget_def(name).is_some())
                .is_some()
        } else {
            false
        };
        let direct_sdf = sdf_widget::sdf_widget_def(&node.widget_type).is_some();
        if !direct_sdf && !background_sdf {
            if sdf_widget::clear_sdf_hit_states_except(None) {
                self.mark_needs_redraw();
            }
            return;
        }
        if sdf_widget::clear_sdf_hit_states_except(Some(node.widget_id)) {
            self.mark_needs_redraw();
        }

        let widget_col = local_col + self.widget_layout_scroll_left() - node.rect.col;
        let widget_row = local_row + self.total_scroll_top() - node.rect.row
            + event_scroll_offset_for(self.runtime.current_layout.as_deref(), node.widget_id)
                .unwrap_or(0.0);
        let (cell_w, cell_h) = self.runtime.layout_cell_dims();
        let px_w = node.rect.width * cell_w;
        let px_h = node.rect.height * cell_h;
        let pixel_aspect = if px_h > 0.0 { px_w / px_h } else { 1.0 };

        let region = if direct_sdf {
            sdf_widget::sdf_widget_hit_test(&node, widget_col, widget_row, pixel_aspect)
        } else {
            0
        };

        let old = sdf_widget::get_sdf_hit_state(node.widget_id);
        if old.hit_region != region || old.hit_pressed != pressed {
            sdf_widget::set_sdf_hit_state(
                node.widget_id,
                SdfHitState {
                    hit_region: region,
                    hit_pressed: pressed,
                },
            );
            self.mark_needs_redraw();
        }
    }

    pub(super) fn update_sdf_hover_for_inactive_tile(
        &mut self,
        tile_id: crate::tile::TileId,
        content_col: u16,
        content_row: u16,
        precise_col: f32,
        precise_row: f32,
    ) {
        use crate::widget_render::sdf_widget::{self, SdfHitState};

        sdf_widget::set_sdf_time_seconds(sdf_widget::current_sdf_time_fallback_seconds());

        let Some(leaf) = self.tile_root.find_leaf(tile_id) else {
            return;
        };
        let Some(layout) = leaf.cached_layout.clone() else {
            if sdf_widget::clear_sdf_hit_states_except(None) {
                self.mark_needs_redraw();
            }
            return;
        };
        let buffer = &self.buffers[leaf.buffer_idx];
        if buffer.view_mode == super::ViewMode::TextOnly {
            if sdf_widget::clear_sdf_hit_states_except(None) {
                self.mark_needs_redraw();
            }
            return;
        }

        let Some((local_col, local_row)) =
            hit::to_local(precise_col, precise_row, content_col, content_row)
        else {
            if sdf_widget::clear_sdf_hit_states_except(None) {
                self.mark_needs_redraw();
            }
            return;
        };

        let (text_width_scale, text_height_scale) = self.text_cell_scales_for_buffer(buffer);
        let has_inline_widgets = !buffer.inline_code_widgets().is_empty();
        let text_scroll = if buffer.view_mode == super::ViewMode::UiOnly {
            0.0
        } else if has_inline_widgets {
            buffer.scroll_top as f32 * text_height_scale
        } else {
            buffer.scroll_top as f32
        };
        let layout_scroll_left = if has_inline_widgets {
            leaf.widget_scroll_left * text_width_scale
        } else {
            leaf.widget_scroll_left
        };
        let layout_col = local_col + layout_scroll_left;
        let layout_row = local_row + leaf.widget_scroll_top + text_scroll;

        let Some(node) = hit_test_layout(&layout, layout_row, layout_col).cloned() else {
            self.widget_cursor = WidgetCursor::Default;
            if sdf_widget::clear_sdf_hit_states_except(None) {
                self.mark_needs_redraw();
            }
            return;
        };

        let offset = event_scroll_offset_for(Some(&layout), node.widget_id);
        crate::widget_render::scroll::set_current_event_scroll_offset(offset);
        self.widget_cursor = widget_render::cursor_for_node(&node, layout_col, layout_row);
        crate::widget_render::scroll::set_current_event_scroll_offset(None);

        let background_sdf = if node.widget_type == "box" {
            node.props
                .get("background")
                .and_then(|value| match value {
                    Value::String(name) => Some(name.as_str()),
                    _ => None,
                })
                .filter(|name| sdf_widget::sdf_widget_def(name).is_some())
                .is_some()
        } else {
            false
        };
        let direct_sdf = sdf_widget::sdf_widget_def(&node.widget_type).is_some();
        if !direct_sdf && !background_sdf {
            if sdf_widget::clear_sdf_hit_states_except(None) {
                self.mark_needs_redraw();
            }
            return;
        }
        if sdf_widget::clear_sdf_hit_states_except(Some(node.widget_id)) {
            self.mark_needs_redraw();
        }

        let widget_col = layout_col - node.rect.col;
        let widget_row = layout_row - node.rect.row
            + event_scroll_offset_for(Some(&layout), node.widget_id).unwrap_or(0.0);
        let (cell_w, cell_h) = self.runtime.layout_cell_dims();
        let px_w = node.rect.width * cell_w;
        let px_h = node.rect.height * cell_h;
        let pixel_aspect = if px_h > 0.0 { px_w / px_h } else { 1.0 };
        let region = if direct_sdf {
            sdf_widget::sdf_widget_hit_test(&node, widget_col, widget_row, pixel_aspect)
        } else {
            0
        };

        let old = sdf_widget::get_sdf_hit_state(node.widget_id);
        if old.hit_region != region || old.hit_pressed {
            sdf_widget::set_sdf_hit_state(
                node.widget_id,
                SdfHitState {
                    hit_region: region,
                    hit_pressed: false,
                },
            );
            self.mark_needs_redraw();
        }
    }

    pub(super) fn try_handle_widget_double_click(
        &mut self,
        content_col: u16,
        content_row: u16,
        precise_col: f32,
        precise_row: f32,
        modifiers: KeyModifiers,
    ) -> bool {
        let Some((local_col, local_row)) =
            hit::to_local(precise_col, precise_row, content_col, content_row)
        else {
            return false;
        };
        let Some(node) = self.widget_node_at_local(local_col, local_row) else {
            return false;
        };
        if !self.is_double_click_candidate(&node, precise_col, precise_row) {
            return false;
        }
        let scrolled_col = local_col + self.widget_layout_scroll_left();
        let scrolled_row = local_row + self.total_scroll_top();
        let event_scroll_offset =
            event_scroll_offset_for(self.runtime.current_layout.as_deref(), node.widget_id);
        crate::widget_render::scroll::set_current_event_scroll_offset(event_scroll_offset);
        if let Some(widget_event) = map_double_click_event(&node, scrolled_col, scrolled_row, modifiers) {
            let output = handle_event(&node, widget_event);
            crate::widget_render::scroll::set_current_event_scroll_offset(None);
            let _ = self.apply_widget_output(output);
            self.runtime.invalidate_layout_deferred();
            self.mark_needs_redraw();
            return true;
        }
        let Some(double_click_node) = self
            .runtime
            .current_layout
            .as_ref()
            .and_then(|layout| double_click_dispatch_node(layout, &node))
        else {
            crate::widget_render::scroll::set_current_event_scroll_offset(None);
            return false;
        };
        let double_click_scroll_offset = event_scroll_offset_for(
            self.runtime.current_layout.as_deref(),
            double_click_node.widget_id,
        );
        crate::widget_render::scroll::set_current_event_scroll_offset(double_click_scroll_offset);
        let Some(widget_event) =
            map_double_click_event(&double_click_node, scrolled_col, scrolled_row, modifiers)
        else {
            crate::widget_render::scroll::set_current_event_scroll_offset(None);
            return false;
        };
        let output = handle_event(&double_click_node, widget_event);
        crate::widget_render::scroll::set_current_event_scroll_offset(None);
        let _ = self.apply_widget_output(output);
        self.runtime.invalidate_layout_deferred();
        self.mark_needs_redraw();
        true
    }

    fn is_double_click_candidate(
        &self,
        node: &LayoutNode,
        precise_col: f32,
        precise_row: f32,
    ) -> bool {
        const DOUBLE_CLICK_WINDOW: Duration = Duration::from_millis(350);
        const DOUBLE_CLICK_SLOP: f32 = 1.5;
        let probe_enabled = std::env::var_os("ESEQLISP_DOUBLE_CLICK_PROBE").is_some();
        let Some(click) = self.active_leaf().last_widget_click.as_ref() else {
            if probe_enabled {
                eprintln!("double-click probe: no previous widget click");
            }
            return false;
        };
        let elapsed = click.at.elapsed();
        let delta_col = (click.precise_col - precise_col).abs();
        let delta_row = (click.precise_row - precise_row).abs();
        let direct_match = click.widget_id == node.widget_id
            || (click.stable_widget_id.is_some()
                && click.stable_widget_id == node.stable_widget_id);
        let identity_match = !direct_match
            && self
                .runtime
                .current_layout
                .as_deref()
                .and_then(|layout| double_click_identity(layout, node))
                .is_some_and(|(widget_id, stable_widget_id)| {
                    click.identity_widget_id == Some(widget_id)
                        || (click.identity_stable_widget_id.is_some()
                            && click.identity_stable_widget_id == stable_widget_id)
                });
        let same_widget = direct_match || identity_match;
        let within_window = elapsed <= DOUBLE_CLICK_WINDOW;
        let within_slop = delta_col <= DOUBLE_CLICK_SLOP && delta_row <= DOUBLE_CLICK_SLOP;
        let candidate = same_widget && within_window && within_slop;
        if probe_enabled {
            eprintln!(
                "double-click probe: elapsed_ms={} same_widget={} delta_col={:.3} delta_row={:.3} within_window={} within_slop={} candidate={}",
                elapsed.as_millis(),
                same_widget,
                delta_col,
                delta_row,
                within_window,
                within_slop,
                candidate,
            );
        }
        candidate
    }

    pub(super) fn remember_widget_click(
        &mut self,
        content_col: u16,
        content_row: u16,
        precise_col: f32,
        precise_row: f32,
    ) {
        let Some((local_col, local_row)) =
            hit::to_local(precise_col, precise_row, content_col, content_row)
        else {
            self.active_leaf_mut().last_widget_click = None;
            return;
        };
        let click = self.widget_node_at_local(local_col, local_row).map(|node| {
            let identity = self
                .runtime
                .current_layout
                .as_deref()
                .and_then(|layout| double_click_identity(layout, &node));
            WidgetClick {
                widget_id: node.widget_id,
                stable_widget_id: node.stable_widget_id,
                identity_widget_id: identity.map(|(id, _)| id),
                identity_stable_widget_id: identity.and_then(|(_, stable)| stable),
                precise_col,
                precise_row,
                at: std::time::Instant::now(),
            }
        });
        self.active_leaf_mut().last_widget_click = click;
    }

    pub(super) fn begin_widget_gesture(
        &mut self,
        content_col: u16,
        content_row: u16,
        precise_col: f32,
        precise_row: f32,
        modifiers: KeyModifiers,
    ) {
        let Some((local_col, local_row)) =
            hit::to_local(precise_col, precise_row, content_col, content_row)
        else {
            return;
        };
        let Some(hit_node) = self.widget_node_at_local(local_col, local_row) else {
            return;
        };
        self.begin_widget_gesture_for_hit(
            hit_node,
            local_col,
            local_row,
            precise_col,
            precise_row,
            modifiers,
        );
    }

    /// Gesture begin for an already-resolved hit node (the modal pointer
    /// intercept hit-tests within the modal subtree instead of the layout
    /// root, then shares this path).
    pub(super) fn begin_widget_gesture_for_hit(
        &mut self,
        hit_node: LayoutNode,
        local_col: f32,
        local_row: f32,
        precise_col: f32,
        precise_row: f32,
        modifiers: KeyModifiers,
    ) {
        let scrolled_col = local_col + self.widget_layout_scroll_left();
        let scrolled_row = local_row + self.total_scroll_top();
        let gesture_node = self.runtime.current_layout.as_ref().and_then(|layout| {
            nearest_widget_gesture_node(layout, &hit_node, scrolled_col, scrolled_row, modifiers, self.runtime.layout_cell_dims())
        });
        crate::widget_render::scroll::set_current_event_scroll_offset(None);
        if let Some((node, gesture_data)) = gesture_node {
            let hidden_drag = widget_render::node_hidden_drag(&node);
            self.active_leaf_mut().active_widget_gesture = Some(WidgetGesture {
                widget_id: node.widget_id,
                node,
                start_precise_col: precise_col,
                start_precise_row: precise_row,
                drag_active: false,
                hidden_drag,
                gesture_data,
                modifiers,
            });
        }
    }

    pub(super) fn try_handle_widget_drag_segment(
        &mut self,
        mouse: MouseEvent,
        content_col: u16,
        content_row: u16,
        start: (f32, f32),
        end: (f32, f32),
    ) {
        let _drag_path_profile = crate::ui::drag_profile::begin_drag_path();
        let start_local = (start.0 - content_col as f32, start.1 - content_row as f32);
        let end_local = (end.0 - content_col as f32, end.1 - content_row as f32);
        let start_node = self.widget_node_at_local(start_local.0, start_local.1);
        let end_node = self.widget_node_at_local(end_local.0, end_local.1);
        let layout = self.runtime.current_layout.clone();
        let start_node = start_node.map(|node| {
            layout
                .as_ref()
                .map(|layout| pointer_dispatch_node(layout, node.clone()))
                .unwrap_or(node)
        });
        let end_node = end_node.map(|node| {
            layout
                .as_ref()
                .map(|layout| pointer_dispatch_node(layout, node.clone()))
                .unwrap_or(node)
        });
        let allow_slider_drag = self.pointer_drag_started_on_slider;

        if let Some(node) = start_node.as_ref()
            && widget_render::widget_captures_drag(&node.widget_type)
        {
            let gen_before = widget_render::widget_state_generation();
            let (drag_col, drag_row) = if widget_render::widget_unclamped_drag(&node.widget_type) {
                // Pass raw mouse position — widget handles value clamping itself
                (end.0, end.1)
            } else {
                // Clamp drag to widget bounds in terminal-cell screen space
                let scroll = self.total_scroll_top();
                let horizontal_scroll = self.widget_layout_scroll_left();
                let screen_col = node.rect.col - horizontal_scroll;
                let screen_row = node.rect.row - scroll;
                let screen_height = node.rect.height;
                (
                    end.0.clamp(
                        content_col as f32 + screen_col,
                        content_col as f32 + screen_col + (node.rect.width - 1.0).max(0.0),
                    ),
                    end.1.clamp(
                        content_row as f32 + screen_row,
                        content_row as f32 + screen_row + (screen_height - 1.0).max(0.0),
                    ),
                )
            };
            let output = self.dispatch_widget_mouse_event(
                node,
                mouse.kind,
                content_col,
                content_row,
                drag_col,
                drag_row,
                Some(start),
                None,
                mouse.modifiers,
            );
            let _ = self.apply_widget_output(output);
            if widget_render::widget_state_generation() != gen_before {
                self.mark_needs_redraw();
            }
            return;
        }

        if allow_slider_drag {
            let steps = ((end.0 - start.0).abs().max((end.1 - start.1).abs()) * 2.0)
                .ceil()
                .max(1.0) as usize;
            crate::ui::drag_profile::note_interpolation_subsamples(steps + 1);
            let mut last_hit_slider_id: Option<u64> = None;
            let mut target_slider: Option<LayoutNode> = None;
            for step in 0..=steps {
                let t = step as f32 / steps as f32;
                let col = start.0 + (end.0 - start.0) * t;
                let row = start.1 + (end.1 - start.1) * t;
                let local_col = col - content_col as f32;
                let local_row = row - content_row as f32;
                let Some(node) = self.widget_node_at_local(local_col, local_row) else {
                    continue;
                };
                if !is_slider_widget(&node) || Some(node.widget_id) == last_hit_slider_id {
                    continue;
                }
                if step < steps {
                    self.dispatch_slider_drag_to_node(
                        &node,
                        mouse,
                        content_col,
                        content_row,
                        start,
                        (col, row),
                    );
                }
                last_hit_slider_id = Some(node.widget_id);
                target_slider = Some(node);
            }

            if let Some(node) = target_slider {
                self.dispatch_slider_drag_to_node(
                    &node,
                    mouse,
                    content_col,
                    content_row,
                    start,
                    end,
                );
            } else {
                let _ =
                    self.dispatch_slider_drag_to_last(mouse, content_col, content_row, start, end);
            }
            return;
        }

        if !allow_slider_drag
            && (start_node.as_ref().is_some_and(is_slider_widget)
                || end_node.as_ref().is_some_and(is_slider_widget))
        {
            return;
        }

        if HitGrid::same_hit(start_node.as_ref(), end_node.as_ref()) {
            let _ =
                self.try_handle_widget_mouse_precise(mouse, content_col, content_row, end.0, end.1);
            return;
        }

        let steps = ((end.0 - start.0).abs().max((end.1 - start.1).abs()) * 2.0)
            .ceil()
            .max(1.0) as usize;
        crate::ui::drag_profile::note_interpolation_subsamples(steps + 1);
        let mut last_hit: Option<LayoutNode> = None;
        for step in 0..=steps {
            let t = step as f32 / steps as f32;
            let col = start.0 + (end.0 - start.0) * t;
            let row = start.1 + (end.1 - start.1) * t;
            let local_col = col - content_col as f32;
            let local_row = row - content_row as f32;
            let node = self.widget_node_at_local(local_col, local_row);
            if !allow_slider_drag && node.as_ref().is_some_and(is_slider_widget) {
                last_hit = node;
                continue;
            }
            if node.is_some() && !HitGrid::same_hit(node.as_ref(), last_hit.as_ref()) {
                let _ =
                    self.try_handle_widget_mouse_precise(mouse, content_col, content_row, col, row);
            }
            last_hit = node;
        }
    }

    /// Hit-test the widget layout tree using f32 coordinates in layout row/col units.
    /// Takes local terminal-cell coords (relative to content area), adds scroll,
    /// and does a precise rect-contains walk.
    pub(super) fn widget_node_at_local(
        &mut self,
        local_col: f32,
        local_row: f32,
    ) -> Option<LayoutNode> {
        crate::ui::drag_profile::note_hit_test();
        let layout = self.runtime.current_layout.as_ref()?;
        let hscroll = self.widget_layout_scroll_left();

        let layout_col = local_col + hscroll;
        let layout_row = local_row + self.total_scroll_top();

        hit_test_layout(layout, layout_row, layout_col).cloned()
    }

    /// Pointer-event handling while a modal is the topmost overlay and the
    /// point is inside its panel: ordinary subtree hit-testing rooted at the
    /// modal node, dispatched through the normal widget-event path. Always
    /// consumes — clicks can never fall through the panel to the tile below.
    pub(super) fn handle_modal_pointer_event(
        &mut self,
        modal_widget_id: u64,
        mouse: MouseEvent,
        content_col: u16,
        content_row: u16,
        precise_col: f32,
        precise_row: f32,
    ) -> bool {
        let Some(layout) = self.runtime.current_layout.clone() else {
            return true;
        };
        // The overlay entry's widget id can go stale when a relayout (e.g. a
        // click handler growing an `each` list, or the window overlay becoming
        // the active tile) reassigns ids before the next render re-registers
        // the entry; a stale id can name another node, so it must still name
        // an overlay panel. Otherwise the open modal is the one.
        let Some(modal_node) = super::widget_focus::resolve_modal_node(&layout, modal_widget_id)
        else {
            return true;
        };
        let local_col = precise_col - content_col as f32;
        let local_row = precise_row - content_row as f32;
        let layout_col = local_col + self.widget_layout_scroll_left();
        let layout_row = local_row + self.total_scroll_top();

        if modal_node.widget_type == "context-menu"
            && matches!(mouse.kind, MouseEventKind::Down(_))
            && !widget_render::context_menu::contains_panel(&modal_node, layout_row, layout_col)
        {
            self.fire_modal_on_close(modal_node.widget_id);
            return true;
        }
        if modal_node.widget_type == "context-menu"
            && matches!(mouse.kind, MouseEventKind::ScrollUp | MouseEventKind::ScrollDown)
        {
            let amount = if mouse.kind == MouseEventKind::ScrollUp { -1 } else { 1 };
            if widget_render::context_menu::scroll_at(&modal_node, layout_row, layout_col, amount) {
                self.runtime.invalidate_layout();
                self.mark_needs_redraw();
            }
            return true;
        }
        let hit = hit_test_layout(&modal_node, layout_row, layout_col).cloned();

        if matches!(mouse.kind, MouseEventKind::Down(MouseButton::Left)) {
            // The normal focus-click and gesture-begin steps are skipped for
            // intercepted events; run their modal-rooted equivalents.
            self.focus_modal_child_at(&modal_node, layout_row, layout_col);
            // Double-click detection is part of the skipped normal path too:
            // without it a text field in a modal never saw a double-click.
            // Scoped to text inputs (select-all): other modal widgets with
            // double-click actions (a tree's folder rows) have never had
            // them in a modal and keep treating fast clicks as two clicks.
            if let Some(hit) = hit.as_ref().filter(|hit| hit.widget_type == "text-input") {
                if self.is_double_click_candidate(hit, precise_col, precise_row)
                    && let Some(event) = crate::widget_render::map_double_click_event(
                        hit,
                        layout_col,
                        layout_row,
                        mouse.modifiers,
                    )
                {
                    self.active_leaf_mut().last_widget_click = None;
                    let output = crate::widget_render::handle_event(hit, event);
                    let _ = self.apply_widget_output(output);
                    self.mark_needs_redraw();
                    return true;
                }
                self.active_leaf_mut().last_widget_click = Some(crate::tile::WidgetClick {
                    widget_id: hit.widget_id,
                    stable_widget_id: hit.stable_widget_id,
                    identity_widget_id: None,
                    identity_stable_widget_id: None,
                    precise_col,
                    precise_row,
                    at: std::time::Instant::now(),
                });
            }
            if let Some(hit) = hit.clone() {
                self.begin_widget_gesture_for_hit(
                    hit,
                    local_col,
                    local_row,
                    precise_col,
                    precise_row,
                    mouse.modifiers,
                );
            }
        }

        let Some(hit) = hit else {
            return true;
        };
        if modal_node.widget_type == "context-menu" && hit.widget_type == "menu-item"
            && !widget_render::context_menu::item_disabled(&hit.props)
            && matches!(mouse.kind, MouseEventKind::Moved | MouseEventKind::Down(MouseButton::Left)) {
            self.set_focused_widget(hit.clone());
        }
        if modal_node.widget_type == "context-menu"
            && matches!(mouse.kind, MouseEventKind::Moved | MouseEventKind::Down(MouseButton::Left))
            && let Some(path) = widget_render::context_menu::path_to_item(&modal_node, hit.widget_id)
            && widget_render::context_menu::set_branch(&modal_node, path)
        {
            self.runtime.invalidate_layout();
            self.remap_focused_widget_after_layout_change();
            self.mark_needs_redraw();
        }
        let hit = pointer_dispatch_node(&layout, hit);
        let hit = if matches!(mouse.kind, MouseEventKind::Down(MouseButton::Right)) {
            right_click_dispatch_node(&modal_node, hit)
        } else {
            hit
        };
        let selected_menu_item = matches!(mouse.kind, MouseEventKind::Down(MouseButton::Left))
            && modal_node.widget_type == "context-menu"
            && hit.widget_type == "menu-item"
            && hit.props.contains_key("on-select")
            && !widget_render::context_menu::has_submenu(&hit)
            && !widget_render::context_menu::item_disabled(&hit.props);
        let output = self.dispatch_widget_mouse_event(
            &hit,
            mouse.kind,
            content_col,
            content_row,
            precise_col,
            precise_row,
            None,
            None,
            mouse.modifiers,
        );
        if !self.apply_widget_output(output) {
            self.mark_needs_redraw();
        }
        if selected_menu_item {
            // Selecting an item closes the menu: fire the :on-close request
            // (idempotent if the :on-select handler already closed it).
            self.fire_modal_on_close(modal_node.widget_id);
        }
        true
    }

    /// The hit node for hover/cursor resolution, restricted to the modal
    /// subtree while a modal is the topmost overlay (a dropdown above it
    /// takes precedence via the ordinary overlay checks).
    pub(super) fn hover_node_at_local(
        &mut self,
        local_col: f32,
        local_row: f32,
    ) -> Option<LayoutNode> {
        if let Some(entry) = widget_render::topmost_overlay()
            && entry.kind == widget_render::OverlayKind::Modal
        {
            if !widget_render::overlay_contains(local_col, local_row) {
                return None;
            }
            let layout = self.runtime.current_layout.clone()?;
            let modal_node = super::widget_focus::resolve_modal_node(&layout, entry.widget_id)?;
            let layout_col = local_col + self.widget_layout_scroll_left();
            let layout_row = local_row + self.total_scroll_top();
            return hit_test_layout(&modal_node, layout_row, layout_col).cloned();
        }
        self.widget_node_at_local(local_col, local_row)
    }

    pub(super) fn widget_node_at_screen(
        &mut self,
        precise_col: f32,
        precise_row: f32,
        content_col: u16,
        content_row: u16,
    ) -> Option<LayoutNode> {
        let (local_col, local_row) =
            hit::to_local(precise_col, precise_row, content_col, content_row)?;
        self.widget_node_at_local(local_col, local_row)
    }

    pub(super) fn handle_text_click(
        &mut self,
        mouse: MouseEvent,
        content_col: u16,
        content_row: u16,
        content_width: u16,
        content_height: u16,
        precise_col: f32,
        precise_row: f32,
    ) {
        let Some(cursor) = self.text_cursor_from_mouse(
            mouse,
            content_col,
            content_row,
            content_width,
            content_height,
            precise_col,
            precise_row,
        ) else {
            return;
        };

        if self.active_buffer().read_only {
            return; // keep widget focus in read-only buffers
        }
        let previous_cursor = self.active_buffer().cursor;
        let buffer_id = self.active_buffer().id;
        self.clear_mark();
        self.active_text_drag_anchor = Some(crate::editor::Mark { buffer_id, cursor });
        self.active_buffer_mut().cursor = cursor;
        if cursor != previous_cursor {
            self.exit_search_mode_if_active();
        }
        let leaf = self.active_leaf_mut();
        leaf.focused_widget_id = None;
        leaf.focused_widget_node = None;
        leaf.active_widget_gesture = None;
        self.completion = None;
        self.minibuffer = None;
        self.sync_runtime_context();
        self.mark_needs_redraw();
    }

    pub(super) fn handle_text_drag(
        &mut self,
        mouse: MouseEvent,
        content_col: u16,
        content_row: u16,
        content_width: u16,
        content_height: u16,
        precise_col: f32,
        precise_row: f32,
    ) {
        let Some(anchor) = self.active_text_drag_anchor else {
            return;
        };
        if anchor.buffer_id != self.active_buffer().id {
            self.clear_text_drag_anchor();
            return;
        }
        let Some(cursor) = self.text_cursor_from_mouse(
            mouse,
            content_col,
            content_row,
            content_width,
            content_height,
            precise_col,
            precise_row,
        ) else {
            return;
        };

        let previous_cursor = self.active_buffer().cursor;
        self.active_buffer_mut().cursor = cursor;
        if cursor != previous_cursor {
            self.exit_search_mode_if_active();
        }
        self.mark = Some(anchor);
        self.completion = None;
        self.minibuffer = None;
        self.sync_runtime_context();
        self.mark_needs_redraw();
    }

    pub(super) fn finish_text_drag(&mut self) {
        let Some(anchor) = self.active_text_drag_anchor else {
            return;
        };
        self.clear_text_drag_anchor();
        if anchor.buffer_id != self.active_buffer().id
            || self.active_buffer().cursor == anchor.cursor
        {
            self.clear_mark();
        } else {
            self.mark = Some(anchor);
        }
        self.mark_needs_redraw();
    }

    fn text_cursor_from_mouse(
        &self,
        _mouse: MouseEvent,
        content_col: u16,
        content_row: u16,
        content_width: u16,
        content_height: u16,
        precise_col: f32,
        precise_row: f32,
    ) -> Option<(usize, usize)> {
        let buffer = self.active_buffer();
        let (text_cell_width_scale, text_cell_height_scale) =
            self.text_cell_scales_for_buffer(buffer);
        let local_col_f = (precise_col - content_col as f32) / text_cell_width_scale;
        let local_row_f = (precise_row - content_row as f32) / text_cell_height_scale;
        if local_col_f < 0.0 || local_row_f < 0.0 {
            return None;
        }
        let local_col = local_col_f.floor() as u16;
        let local_row = local_row_f.floor() as u16;
        let text_content_width = (content_width as f32 / text_cell_width_scale)
            .floor()
            .max(1.0) as u16;
        let text_content_height = (content_height as f32 / text_cell_height_scale)
            .floor()
            .max(1.0) as u16;
        if local_col >= text_content_width || local_row >= text_content_height {
            return None;
        }

        let scroll_left = if buffer.view_mode != crate::editor::ViewMode::UiOnly {
            self.active_leaf().widget_scroll_left.floor() as usize
        } else {
            0
        };
        let display_map = buffer.inline_display_row_map();
        let display_row = buffer
            .scroll_top
            .saturating_add(local_row as usize)
            .min(display_map.len().saturating_sub(1));
        let absolute_row = display_map.buffer_line_for_display_row(display_row)?;
        // A click in the line-number gutter lands at the start of the
        // visible text, whatever the horizontal scroll.
        let gutter_cols = self.line_number_gutter_cols(buffer);
        let display_col = (local_col as usize).saturating_sub(gutter_cols) + scroll_left;
        let absolute_col = buffer
            .buffer_col_for_display_col(absolute_row, display_col)?
            .min(buffer.lines[absolute_row].chars().count());
        Some((absolute_row, absolute_col))
    }

    pub(super) fn dispatch_widget_mouse_event(
        &mut self,
        node: &LayoutNode,
        mouse_kind: MouseEventKind,
        content_col: u16,
        content_row: u16,
        precise_col: f32,
        precise_row: f32,
        drag_start: Option<(f32, f32)>,
        explicit_gesture: Option<&Value>,
        modifiers: KeyModifiers,
    ) -> Option<crate::widget_render::EventOutput> {
        let total_scroll_top = self.total_scroll_top();
        let total_scroll_left = self.widget_layout_scroll_left();
        let local_col = precise_col - content_col as f32 + total_scroll_left;
        let local_row = precise_row - content_row as f32 + total_scroll_top;
        let event_scroll_offset =
            event_scroll_offset_for(self.runtime.current_layout.as_deref(), node.widget_id);
        let drag_start = drag_start.map(|(start_col, start_row)| {
            (
                start_col - content_col as f32 + total_scroll_left,
                start_row - content_row as f32 + total_scroll_top,
            )
        });
        let leaf = self.active_leaf();
        let active_gesture = leaf
            .active_widget_gesture
            .as_ref()
            .and_then(|gesture| (gesture.widget_id == node.widget_id).then_some(gesture));
        let hidden_drag = active_gesture.is_some_and(|gesture| gesture.hidden_drag);
        let gesture = active_gesture
            .and_then(|gesture| gesture.gesture_data.as_ref())
            .or(explicit_gesture);
        crate::widget_render::scroll::set_current_event_scroll_offset(event_scroll_offset);
        crate::widget_render::set_hidden_drag_event(hidden_drag);
        let (cell_w, cell_h) = self.runtime.layout_cell_dims();
        let outcome = map_mouse_event(
            node, mouse_kind, local_col, local_row, drag_start, gesture, modifiers, cell_w, cell_h,
        );
        crate::widget_render::set_hidden_drag_event(false);
        // Kept through `handle_event`: handlers that turn the pointer into
        // rect-relative positions (`pointer_event_info`) read it too.
        let output = match outcome {
            MouseEventOutcome::Ignore | MouseEventOutcome::Consume => None,
            MouseEventOutcome::Dispatch(widget_event) => handle_event(node, widget_event),
        };
        crate::widget_render::scroll::set_current_event_scroll_offset(None);
        self.drain_pending_preview_scrolls();
        output
    }

    /// A modifier key changed during a pointer gesture: tell the gesture's
    /// SDF widget through `:on-pointer` (phase `:modifiers`). Outside a
    /// gesture, or on a widget without `:on-pointer`, nothing happens.
    pub(crate) fn dispatch_gesture_modifiers(&mut self, modifiers: KeyModifiers) {
        let Some(gesture) = self.active_leaf().active_widget_gesture.clone() else {
            return;
        };
        if let Some(output) = crate::widget_render::sdf_widget::sdf_modifiers_event(
            &gesture.node,
            gesture.gesture_data.as_ref(),
            modifiers,
        ) {
            let _ = self.apply_widget_output(Some(output));
        }
    }

    pub(super) fn dispatch_gesture_widget_mouse_event(
        &mut self,
        gesture: WidgetGesture,
        mouse_kind: MouseEventKind,
        content_col: u16,
        content_row: u16,
        precise_col: f32,
        precise_row: f32,
        modifiers: KeyModifiers,
    ) -> Option<crate::widget_render::EventOutput> {
        let node = gesture.node;
        // SDF widgets see the modifiers held now, so a Shift pressed mid-drag
        // reaches their pointer dict; timelines also track live Cmd/Ctrl during
        // drag so holding or releasing Cmd toggles snap bypass immediately.
        let modifiers = if crate::widget_render::sdf_widget::sdf_widget_def(&node.widget_type).is_some() {
            modifiers
        } else if node.widget_type == "timeline" && matches!(mouse_kind, MouseEventKind::Drag(_)) {
            let snap_mask = KeyModifiers::SUPER | KeyModifiers::CONTROL;
            (gesture.modifiers & !snap_mask) | (modifiers & snap_mask)
        } else {
            gesture.modifiers
        };
        self.dispatch_widget_mouse_event(
            &node,
            mouse_kind,
            content_col,
            content_row,
            precise_col,
            precise_row,
            Some((gesture.start_precise_col, gesture.start_precise_row)),
            gesture.gesture_data.as_ref(),
            modifiers,
        )
    }

    pub(super) fn import_external_patcher_asset_at(
        &mut self,
        paths: &[std::path::PathBuf],
        content_col: u16,
        content_row: u16,
        precise_col: f32,
        precise_row: f32,
    ) -> Result<Option<usize>, String> {
        // Only a single .json file is a candidate tensor-asset import; anything
        // else (audio files, multi-file drops) falls through to the host's
        // sample importer even when the pointer is over a patcher.
        let [path] = paths else {
            return Ok(None);
        };
        if !path
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| extension.eq_ignore_ascii_case("json"))
        {
            return Ok(None);
        }
        let Some(layout) = self.runtime.current_layout.as_ref() else {
            return Ok(None);
        };
        let local_col = precise_col - content_col as f32 + self.widget_layout_scroll_left();
        let local_row = precise_row - content_row as f32 + self.total_scroll_top();
        let Some((target, hit_row, hit_col)) = deepest_drop_target(
            layout,
            local_row,
            local_col,
            widget_render::patcher::PATCHER_ASSET_DRAG_TYPE,
        ) else {
            return Ok(None);
        };
        let imported =
            widget_render::patcher::import_patcher_asset_file(&target, path, hit_col, hit_row)?;
        if !self.apply_widget_output(Some(imported.output)) {
            return Err(format!(
                "Imported {} but could not apply the patcher writeback",
                imported.destination.display()
            ));
        }
        Ok(Some(1))
    }

    pub(super) fn dispatch_widget_drop_event(
        &self,
        gesture: &WidgetGesture,
        content_col: u16,
        content_row: u16,
        precise_col: f32,
        precise_row: f32,
    ) -> Option<crate::widget_render::EventOutput> {
        let (drag_type, payload) = active_widget_drag(gesture)?;
        let layout = self.runtime.current_layout.as_ref()?;
        let local_col = precise_col - content_col as f32 + self.widget_layout_scroll_left();
        let local_row = precise_row - content_row as f32 + self.total_scroll_top();
        let (target, hit_row, hit_col) =
            deepest_drop_target(layout, local_row, local_col, &drag_type)?;
        if target.widget_type == "patcher" {
            return crate::widget_render::patcher::handle_patcher_drop(
                &target, &drag_type, &payload, hit_col, hit_row,
            );
        }
        let callback = target.props.get("on-drop")?.clone();
        eprintln!(
            "widget-drop: dispatch drag_type={drag_type}; target_type={}; target_key={:?}; payload={payload:?}",
            target.widget_type, target.stable_key
        );
        Some(crate::widget_render::EventOutput {
            callback,
            args: vec![drop_event(&target, &drag_type, payload, hit_col, hit_row)],
        })
    }

    /// Build a widget drop event for an OS file drop (e.g. from macOS Finder)
    /// landing on the deepest widget under `(precise_col, precise_row)` whose
    /// `:drop-types` accepts `drag_type` (such as `"sample"`).
    pub(super) fn dispatch_external_file_drop_at(
        &self,
        drag_type: &str,
        paths: &[std::path::PathBuf],
        content_col: u16,
        content_row: u16,
        precise_col: f32,
        precise_row: f32,
    ) -> Option<crate::widget_render::EventOutput> {
        let first_path = paths.first()?;
        let layout = self.runtime.current_layout.as_ref()?;
        let local_col = precise_col - content_col as f32 + self.widget_layout_scroll_left();
        let local_row = precise_row - content_row as f32 + self.total_scroll_top();
        let (target, hit_row, hit_col) =
            deepest_drop_target(layout, local_row, local_col, drag_type)?;
        if target.widget_type == "patcher" {
            return None;
        }
        let callback = target.props.get("on-drop")?.clone();
        let mut payload_map = std::collections::HashMap::new();
        payload_map.insert(
            "path".to_string(),
            std::rc::Rc::new(std::cell::RefCell::new(Value::String(
                first_path.to_string_lossy().to_string(),
            ))),
        );
        payload_map.insert(
            "paths".to_string(),
            std::rc::Rc::new(std::cell::RefCell::new(Value::List(
                paths
                    .iter()
                    .map(|p| {
                        std::rc::Rc::new(std::cell::RefCell::new(Value::String(
                            p.to_string_lossy().to_string(),
                        )))
                    })
                    .collect(),
            ))),
        );
        payload_map.insert(
            "type".to_string(),
            std::rc::Rc::new(std::cell::RefCell::new(Value::String(drag_type.to_string()))),
        );
        Some(crate::widget_render::EventOutput {
            callback,
            args: vec![drop_event(
                &target,
                drag_type,
                Value::Map(payload_map),
                hit_col,
                hit_row,
            )],
        })
    }

    /// Apply a `grab-pointer` a handler asked for during the event just
    /// dispatched: the gesture in progress becomes a captured one (drags go
    /// to its widget instead of hit-testing across boxes) and, when asked,
    /// a hidden-cursor one (the app loop starts the hidden drag on its next
    /// pass). Without a gesture the request is dropped.
    pub(super) fn apply_pointer_grab_request(&mut self) {
        let Some(hide) = widget_render::take_pointer_grab_request() else {
            return;
        };
        if let Some(gesture) = self.active_leaf_mut().active_widget_gesture.as_mut() {
            let box_pointer = matches!(
                gesture.gesture_data.as_ref(),
                Some(Value::String(kind)) if kind == "box-pointer"
            );
            if box_pointer {
                gesture.gesture_data = Some(Value::String("capture-pointer".to_string()));
            }
            gesture.hidden_drag |= hide;
        }
    }

    /// True while a pointer gesture on a hidden-cursor-drag widget (knob,
    /// knob-number, inline-knob, number-picker) is live. The app loop drives
    /// the backend's cursor hide/lock from edge transitions of this flag, so
    /// the un-hide path also fires when the gesture is dropped for a reason
    /// other than mouse-up (editor reload, tile close, focus loss).
    pub fn hidden_drag_gesture_active(&self) -> bool {
        self.active_leaf()
            .active_widget_gesture
            .as_ref()
            .is_some_and(|gesture| gesture.hidden_drag)
            || self
                .tile_root
                .docked_leaves()
                .any(|leaf| leaf.active_widget_gesture.as_ref().is_some_and(|g| g.hidden_drag))
    }

    pub(super) fn active_widget_drag_gesture(&self) -> Option<WidgetGesture> {
        let gesture = self.active_leaf().active_widget_gesture.clone()?;
        active_widget_drag(&gesture)?;
        Some(gesture)
    }

    /// The live widget drag's `(drag_type, payload)`, if any draggable widget
    /// gesture is currently in progress. Used by the host shell to hand off
    /// file-backed drags to the OS when the pointer leaves the window.
    pub fn active_widget_drag(&self) -> Option<(String, Value)> {
        let gesture = self.active_leaf().active_widget_gesture.as_ref()?;
        active_widget_drag(gesture)
    }

    /// Tear down an active widget drag without firing an in-app drop (e.g.
    /// after handing the drag off to a native OS dragging session).
    pub fn cancel_active_widget_drag(&mut self) {
        self.active_leaf_mut().active_widget_gesture = None;
        self.last_mouse_precise = None;
        self.tile_drag_ghost = None;
        widget_render::set_drop_hover_target(None);
        self.widget_cursor = WidgetCursor::Default;
        self.mark_needs_redraw();
    }

    pub(super) fn active_widget_drag_gesture_for_drag(
        &mut self,
        precise_col: f32,
        precise_row: f32,
    ) -> Option<WidgetGesture> {
        let gesture = self.active_widget_drag_gesture()?;
        if !gesture.drag_active
            && !widget_drag_threshold_reached(
                &gesture,
                precise_col,
                precise_row,
                self.runtime.layout_cell_dims(),
            )
        {
            return None;
        }
        if !gesture.drag_active
            && let Some(active) = self.active_leaf_mut().active_widget_gesture.as_mut()
            && active.widget_id == gesture.widget_id
        {
            active.drag_active = true;
        }
        self.active_widget_drag_gesture()
    }

    pub(super) fn active_widget_drag_gesture_for_drop(&self) -> Option<WidgetGesture> {
        let gesture = self.active_widget_drag_gesture()?;
        gesture.drag_active.then_some(gesture)
    }

    pub(super) fn update_widget_drop_hover(
        &mut self,
        gesture: &WidgetGesture,
        content_col: u16,
        content_row: u16,
        precise_col: f32,
        precise_row: f32,
    ) -> bool {
        let Some((drag_type, payload)) = active_widget_drag(gesture) else {
            widget_render::set_drop_hover_target(None);
            self.widget_cursor = WidgetCursor::Default;
            return false;
        };
        let target = self.runtime.current_layout.as_ref().and_then(|layout| {
            let local_col = precise_col - content_col as f32 + self.widget_layout_scroll_left();
            let local_row = precise_row - content_row as f32 + self.total_scroll_top();
            deepest_drop_target(layout, local_row, local_col, &drag_type)
        });
        let allowed = target.is_some();
        widget_render::set_drop_hover_target(target.as_ref().map(|(node, _, _)| node.widget_id));
        self.widget_cursor = if allowed {
            WidgetCursor::DragCopy
        } else {
            WidgetCursor::DragNotAllowed
        };
        // `:on-drag-over` hears every move over the target with the event
        // `:on-drop` would get there, so it can preview the drop. The preview
        // is the host's to draw only while the target is hovered.
        if let Some((node, hit_row, hit_col)) = target
            && let Some(callback) = node.props.get("on-drag-over").cloned()
        {
            self.apply_widget_output(Some(crate::widget_render::EventOutput {
                callback,
                args: vec![drop_event(&node, &drag_type, payload, hit_col, hit_row)],
            }));
        }
        self.mark_needs_redraw();
        allowed
    }

    pub(super) fn handle_touchpad_magnify_impl(
        &mut self,
        content_col: u16,
        content_row: u16,
        precise_col: f32,
        precise_row: f32,
        delta: f64,
    ) {
        let modal_entry = widget_render::topmost_overlay()
            .filter(|entry| entry.kind == widget_render::OverlayKind::Modal);
        // The window-centered panel can extend above/left of its owner
        // tile's content origin: negative local coordinates are still on it.
        let Some((local_col, local_row)) = modal_entry
            .map(|_| hit::to_local_unclamped(precise_col, precise_row, content_col, content_row))
            .or_else(|| hit::to_local(precise_col, precise_row, content_col, content_row))
        else {
            return;
        };
        let scrolled_col = local_col + self.widget_layout_scroll_left();
        let scrolled_row = local_row + self.total_scroll_top();
        // Like scroll: a topmost modal traps the pinch and hit-tests only its
        // own subtree. A whole-layout hit test lets underlay widgets later in
        // tree order win wherever they sit behind the panel.
        let node = match modal_entry {
            Some(entry) => {
                if !widget_render::overlay_contains(local_col, local_row) {
                    return;
                }
                let Some(layout) = self.runtime.current_layout.as_deref() else {
                    return;
                };
                super::widget_focus::resolve_modal_node(layout, entry.widget_id)
                    .and_then(|modal| {
                        hit_test_layout(&modal, scrolled_row, scrolled_col).cloned()
                    })
            }
            _ => self.widget_node_at_local(local_col, local_row),
        };
        let Some(node) = node else {
            return;
        };
        let gen_before = widget_render::widget_state_generation();
        let layout_gen_before = widget_render::widget_layout_state_generation();
        let offset =
            event_scroll_offset_for(self.runtime.current_layout.as_deref(), node.widget_id);
        crate::widget_render::scroll::set_current_event_scroll_offset(offset);
        let widget_event = map_magnify_event(&node, scrolled_col, scrolled_row, delta);
        crate::widget_render::scroll::set_current_event_scroll_offset(None);
        let Some(widget_event) = widget_event else {
            return;
        };
        let output = handle_event(&node, widget_event);
        if !self.apply_widget_output(output) {
            self.mark_needs_redraw();
        }
        if widget_render::widget_layout_state_generation() != layout_gen_before {
            self.runtime.invalidate_layout_deferred();
            self.mark_needs_redraw();
        } else if widget_render::widget_state_generation() != gen_before {
            self.mark_needs_redraw();
        }
    }

    pub(super) fn handle_touchpad_scroll_impl(
        &mut self,
        content_col: u16,
        content_row: u16,
        precise_col: f32,
        precise_row: f32,
        delta_x: f32,
        delta_y: f32,
    ) -> bool {
        // Topmost dropdown menus scroll their own list; a topmost modal
        // routes normal scroll, hit-tested within the modal subtree only
        // (scroll outside the panel is consumed, never reaching the tile).
        // Unclamped: the window-centered panel can extend above/left of its
        // owner tile's content origin, so negative local points are on it.
        let unclamped =
            hit::to_local_unclamped(precise_col, precise_row, content_col, content_row);
        let mut modal_root: Option<LayoutNode> = None;
        if let Some(entry) = widget_render::topmost_overlay() {
            match entry.kind {
                widget_render::OverlayKind::Dropdown => {
                    if widget_render::dropdown::scroll_overlay(entry.widget_id, delta_y) {
                        self.mark_needs_redraw();
                        return true;
                    }
                }
                widget_render::OverlayKind::Modal => {
                    let (local_col, local_row) = unclamped;
                    if !widget_render::overlay_contains(local_col, local_row) {
                        return true;
                    }
                    modal_root = self.runtime.current_layout.as_deref().and_then(|layout| {
                        super::widget_focus::resolve_modal_node(layout, entry.widget_id)
                    });
                    if modal_root.is_none() {
                        return true;
                    }
                }
            }
        }

        let Some((local_col, local_row)) = modal_root
            .is_some()
            .then_some(unclamped)
            .or_else(|| hit::to_local(precise_col, precise_row, content_col, content_row))
        else {
            return false;
        };
        if let Some(root) = &modal_root
            && root.widget_type == "context-menu"
        {
            if delta_y != 0.0 && widget_render::context_menu::scroll_at(root,
                local_row + self.total_scroll_top(), local_col + self.widget_layout_scroll_left(),
                if delta_y > 0.0 { 1 } else { -1 }) {
                self.runtime.invalidate_layout();
                self.mark_needs_redraw();
            }
            return true;
        }
        let scrolled_col = local_col + self.widget_layout_scroll_left();
        let scrolled_row = local_row + self.total_scroll_top();
        let node = modal_root.as_ref().or(self.runtime.current_layout.as_deref())
            .and_then(|root| hit_test_scroll_layout(root, scrolled_row, scrolled_col))
            .cloned();
        let Some(node) = node else {
            // Inside the panel but not over a scrollable child: still consume.
            return modal_root.is_some();
        };
        // Try the leaf widget first
        let offset =
            event_scroll_offset_for(self.runtime.current_layout.as_deref(), node.widget_id);
        crate::widget_render::scroll::set_current_event_scroll_offset(offset);
        let leaf_event =
            map_scroll_gesture_event(&node, scrolled_col, scrolled_row, delta_x, delta_y);
        crate::widget_render::scroll::set_current_event_scroll_offset(None);
        if let Some(widget_event) = leaf_event {
            let layout_gen_before = widget_render::widget_layout_state_generation();
            let output = handle_event(&node, widget_event);
            if !self.apply_widget_output(output) {
                // Scroll widgets update internal state without a Lisp callback,
                // so we still need to redraw even when there's no EventOutput.
                self.mark_needs_redraw();
            }
            if widget_render::widget_layout_state_generation() != layout_gen_before
                || (node.widget_type == "scroll" && scroll_layout_depends_on_offset(&node))
            {
                self.runtime.invalidate_layout_deferred();
            }
            self.mark_needs_redraw();
            return true;
        }
        // A capturing widget that declined the event (a vertical `scroll`
        // handed a sideways swipe) lets it reach the tile's own scroll.
        let horizontal = delta_x != 0.0 && delta_x.abs() > delta_y.abs();
        if captures_scroll_gesture(&node) && !horizontal {
            return true;
        }

        // Leaf doesn't capture scroll — walk up to find a scroll container ancestor
        if let Some(layout) = self.runtime.current_layout.as_ref() {
            if let Some(scroll_node) = find_scroll_ancestor(layout, node.widget_id) {
                // The container itself is not displaced by its own offset;
                // only OUTER scroll ancestors (nested scrolls) apply.
                let offset = event_scroll_offset_for(Some(layout), scroll_node.widget_id);
                crate::widget_render::scroll::set_current_event_scroll_offset(offset);
                let ancestor_event = map_scroll_gesture_event(
                    &scroll_node,
                    scrolled_col,
                    scrolled_row,
                    delta_x,
                    delta_y,
                );
                crate::widget_render::scroll::set_current_event_scroll_offset(None);
                if let Some(widget_event) = ancestor_event {
                    let layout_gen_before = widget_render::widget_layout_state_generation();
                    let output = handle_event(&scroll_node, widget_event);
                    if !self.apply_widget_output(output) {
                        self.mark_needs_redraw();
                    }
                    if widget_render::widget_layout_state_generation() != layout_gen_before
                        || (scroll_node.widget_type == "scroll"
                            && scroll_layout_depends_on_offset(&scroll_node))
                    {
                        self.runtime.invalidate_layout_deferred();
                    }
                    self.mark_needs_redraw();
                    return true;
                }
            }
        }

        // Scroll inside an open modal never falls through to the tile.
        modal_root.is_some()
    }
}

/// Walk the layout tree to find the nearest "scroll" ancestor of the widget with the given ID.
fn find_scroll_ancestor(node: &LayoutNode, target_id: u64) -> Option<LayoutNode> {
    find_scroll_ancestor_impl(node, target_id, None)
}

/// The widget-scroll-container offset a pointer event targeting `widget_id`
/// must be adjusted by (`scroll::set_current_event_scroll_offset`). Every
/// widget event path that hands node-local coordinates to a widget inside a
/// scrolled container needs this, or the widget's local row is off by the
/// container offset — hover cursors, scroll/zoom gestures, and hit regions
/// then miss for anything below the fold.
///
/// Nested containers add up, as `hit_test_layout` applies each one's offset
/// on the way down; `None` when no `scroll` encloses the widget.
fn event_scroll_offset_for(layout: Option<&LayoutNode>, widget_id: u64) -> Option<f32> {
    // `Some(offset)` once the target is found; offsets are added while
    // unwinding, so scroll containers off the target's path cost nothing.
    fn walk(node: &LayoutNode, target_id: u64) -> Option<Option<f32>> {
        if node.widget_id == target_id {
            return Some(None);
        }
        let inner = node.children.iter().find_map(|child| walk(child, target_id))?;
        Some(if node.widget_type == "scroll" {
            let key = crate::widget_render::scroll::scroll_state_key(node);
            Some(inner.unwrap_or(0.0) + crate::widget_render::scroll::scroll_offset_y(key))
        } else {
            inner
        })
    }
    walk(layout?, widget_id).flatten()
}

fn find_scroll_ancestor_impl(
    node: &LayoutNode,
    target_id: u64,
    current_scroll: Option<&LayoutNode>,
) -> Option<LayoutNode> {
    if node.widget_id == target_id {
        return current_scroll.cloned();
    }
    let next_scroll = if node.widget_type == "scroll" {
        Some(node)
    } else {
        current_scroll
    };
    for child in &node.children {
        if let Some(found) = find_scroll_ancestor_impl(child, target_id, next_scroll) {
            return Some(found);
        }
    }
    None
}

/// Whether moving `scroll_node`'s offset changes any layout geometry.
///
/// A `scroll` container lays its child out at full content height and applies
/// the offset at render time, so scrolling normally moves nothing the layout
/// engine computed. The exception is a virtualized stack inside it: that
/// materializes only the rows in the visible window, and the window comes from
/// the enclosing scroll offset (`LayoutCtx::with_scroll`, the only reader of
/// `scroll_offset_y`). A nested `scroll` installs its own offset, so the walk
/// stops there.
///
/// Scrolling a plain container therefore needs a repaint (which the dirty
/// scroll-key path already schedules) but not a relayout. Asking for one anyway
/// cost a full `LayoutEngine` pass per raw scroll event — the dominant cost in
/// the eseq-pzp scroll profile.
pub(super) fn scroll_layout_depends_on_offset(scroll_node: &LayoutNode) -> bool {
    scroll_node
        .children
        .iter()
        .any(subtree_virtualizes_on_scroll)
}

fn subtree_virtualizes_on_scroll(node: &LayoutNode) -> bool {
    if node.widget_type == "virtual-v-stack" {
        return true;
    }
    if node.widget_type == "scroll" {
        return false;
    }
    node.children.iter().any(subtree_virtualizes_on_scroll)
}

#[cfg(test)]
mod pointer_capture_tests {
    use std::collections::HashMap;

    use crate::layout::Rect;

    use super::*;

    fn test_node(
        widget_id: u64,
        widget_type: &str,
        props: HashMap<String, Value>,
        children: Vec<LayoutNode>,
    ) -> LayoutNode {
        LayoutNode {
            widget_id,
            stable_widget_id: None,
            subtree_root_id: None,
            parent_subtree_root_id: None,
            stable_key: None,
            widget_type: widget_type.to_string(),
            rect: Rect {
                row: 0.0,
                col: 0.0,
                width: 10.0,
                height: 10.0,
            },
            props,
            children,
            focusable: false,
            animation: Default::default(),
        }
    }

    fn props(entries: &[(&str, Value)]) -> HashMap<String, Value> {
        entries
            .iter()
            .map(|(key, value)| ((*key).to_string(), value.clone()))
            .collect()
    }

    #[test]
    fn pointer_dispatch_uses_nearest_capture_ancestor() {
        let hit = test_node(
            4,
            "knob-number",
            props(&[("bind", Value::String("param".to_string()))]),
            vec![],
        );
        let inner_capture = test_node(
            3,
            "box",
            props(&[("capture-pointer", Value::Bool(true))]),
            vec![hit.clone()],
        );
        let outer_capture = test_node(
            2,
            "box",
            props(&[("capture-pointer", Value::Bool(true))]),
            vec![inner_capture],
        );
        let root = test_node(1, "v-stack", HashMap::new(), vec![outer_capture]);

        let dispatch = pointer_dispatch_node(&root, hit);

        assert_eq!(
            dispatch.widget_id, 3,
            "the closest capture wrapper should receive the pointer event"
        );
    }

    #[test]
    fn gesture_node_uses_capture_wrapper_even_when_child_handles_pointer() {
        let hit = test_node(
            3,
            "knob-number",
            props(&[("bind", Value::String("param".to_string()))]),
            vec![],
        );
        let capture = test_node(
            2,
            "box",
            props(&[
                ("capture-pointer", Value::Bool(true)),
                ("on-click", Value::Symbol("bind-target".to_string())),
            ]),
            vec![hit.clone()],
        );
        let root = test_node(1, "v-stack", HashMap::new(), vec![capture]);

        let Some((gesture_node, gesture_data)) =
            nearest_widget_gesture_node(&root, &hit, 1.0, 1.0, KeyModifiers::empty(), (10.0, 20.0))
        else {
            panic!("capture wrapper should create a gesture");
        };

        assert_eq!(gesture_node.widget_id, 2);
        assert!(
            matches!(gesture_data, Some(Value::String(value)) if value == "capture-pointer"),
            "capture wrapper should prevent child drag handlers from taking over"
        );
    }
}
