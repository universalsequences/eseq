use std::cell::RefCell;
use std::rc::Rc;

use super::{Align, EventOutput, MouseEventOutcome, WidgetDefinition, WidgetEvent, resolve_align};
use super::{
    GpuCirclePrimitive, GpuCircleVisibleHalf, GpuPrimitive, GpuRectPrimitive,
    WidgetInstance, WidgetViewport, get_f32_prop, ndc_bounds, resolve_named_color,
};
use crate::backend::Color;
use crate::layout::{
    Constraints, LayoutCtx, LayoutNode, MeasureCtx, Rect, Size, f64_to_f32, get_prop_num,
    prop_is_keyword, shrink_constraints_xy,
};
use crate::vm::Value;
use crossterm::event::{KeyModifiers, MouseButton, MouseEventKind};

/// Compute the bounding rect that covers the box and its in-flow descendants.
/// This ensures the SDF background covers the full scrollable content.
fn content_extent(node: &LayoutNode) -> Rect {
    let mut rect = node.rect;
    for child in &node.children {
        // Overlay panels paint in frame space and never belong to this surface.
        if super::is_overlay_panel_widget(&child.widget_type) { continue; }
        let cr = child_extent(child);
        // Use the child's actual laid out inset rather than raw padding.
        // This keeps the background extent aligned with aspect-corrected vertical padding.
        let inset_x = (child.rect.col - node.rect.col).max(0.0);
        let inset_y = (child.rect.row - node.rect.row).max(0.0);
        let right = (cr.col + cr.width + inset_x).max(rect.col + rect.width);
        let bottom = (cr.row + cr.height + inset_y).max(rect.row + rect.height);
        rect.width = right - rect.col;
        rect.height = bottom - rect.row;
    }
    rect
}

pub(super) fn background_rect(node: &LayoutNode) -> Rect {
    if node.children.iter().any(|child| child.widget_type == "scroll") {
        node.rect
    } else {
        content_extent(node)
    }
}

const STATE_DOT_OUTER_PX: f32 = 12.0;
const STATE_DOT_MARGIN_PX: f32 = 2.5;

/// Bounds of the box's own paint, including the expanded SDF background and
/// corner state dots. Children have a separate clipping/overflow contract.
pub(super) fn paint_bounds(node: &LayoutNode, viewport: WidgetViewport, background: Rect) -> Option<Rect> {
    let mut bounds = node.rect;
    if let Some(Value::String(name)) = node.props.get("background")
        && let Some(definition) = super::sdf_widget::sdf_widget_def(name)
    {
        let paint = super::sdf_widget::sdf_widget_paint_rect(background, definition.paint_margin);
        let paint = super::sdf_widget::visual_style_paint_bounds(node.widget_id, &node.props, paint)?;
        let col = bounds.col.min(paint.col);
        let row = bounds.row.min(paint.row);
        bounds = Rect { col, row,
            width: (bounds.col + bounds.width).max(paint.col + paint.width) - col,
            height: (bounds.row + bounds.height).max(paint.row + paint.height) - row };
    }
    // Reserve every declared indicator, even while a reactive flag is off.
    let dots = ["macro-owned", "plock-any", "automated"].iter().filter(|prop| node.props.contains_key(**prop)).count();
    if dots > 0 {
        let outer = super::ui_design_px(STATE_DOT_OUTER_PX);
        let margin = super::ui_design_px(STATE_DOT_MARGIN_PX);
        bounds.width = bounds.width.max(node.rect.col + (margin + outer * dots as f32) / viewport.cell_w.max(1.0) - bounds.col);
        bounds.height = bounds.height.max(node.rect.row + (margin + outer) / viewport.cell_h.max(1.0) - bounds.row);
    }
    Some(bounds)
}

fn child_extent(node: &LayoutNode) -> Rect {
    let mut rect = node.rect;
    // Don't recurse into scroll containers — their children may be much
    // taller than the viewport, which would inflate the parent's extent.
    if node.widget_type == "scroll" {
        return rect;
    }
    for child in &node.children {
        if super::is_overlay_panel_widget(&child.widget_type) { continue; }
        let cr = child_extent(child);
        let right = (cr.col + cr.width).max(rect.col + rect.width);
        let bottom = (cr.row + cr.height).max(rect.row + rect.height);
        rect.width = right - rect.col;
        rect.height = bottom - rect.row;
    }
    rect
}

pub struct BoxWidget;

pub static BOX_WIDGET: BoxWidget = BoxWidget;

fn prop_truthy(props: &std::collections::HashMap<String, Value>, key: &str) -> bool {
    match props.get(key) {
        Some(Value::Bool(value)) => *value,
        Some(Value::Nil) | None => false,
        Some(_) => true,
    }
}

fn box_state_active(props: &std::collections::HashMap<String, Value>, key: &str) -> bool {
    match props.get(key) {
        Some(Value::Bool(value)) => *value,
        Some(Value::Number(value)) => *value != 0.0,
        Some(Value::ReactiveRef { .. }) => get_f32_prop(props, key, 0.0) != 0.0,
        _ => false,
    }
}

/// The defwidget a background color prop paints with instead of a flat
/// color: set when the prop names a theme slot that a container's `:faces`
/// maps to a widget, or that holds `(:widget "name")` (see
/// `theme::named_widget`), and that widget is defined.
fn theme_background_widget(
    props: &std::collections::HashMap<String, Value>,
    prop: &str,
) -> Option<String> {
    let name = match props.get(prop)? {
        Value::Keyword(text) | Value::String(text) => text,
        _ => return None,
    };
    super::sdf_widget::slot_widget(props, name)
}

fn state_color_prop<'a>(
    props: &'a std::collections::HashMap<String, Value>,
    base_prop: &'a str,
    selected_prop: &'a str,
    muted_prop: &'a str,
) -> Option<&'a str> {
    if box_state_active(props, "selected") && props.contains_key(selected_prop) {
        Some(selected_prop)
    } else if box_state_active(props, "muted") && props.contains_key(muted_prop) {
        Some(muted_prop)
    } else if props.contains_key(base_prop) {
        Some(base_prop)
    } else {
        None
    }
}



pub(crate) fn box_drop_info(
    node: &LayoutNode,
    drag_type: &str,
    payload: Value,
    local_col: f32,
    local_row: f32,
) -> Value {
    let mut info = match super::pointer_event_info("drop", KeyModifiers::empty(), node, local_col, local_row) {
        Value::Map(map) => map,
        _ => std::collections::HashMap::new(),
    };
    info.insert(
        "drag-type".to_string(),
        Rc::new(RefCell::new(Value::String(drag_type.to_string()))),
    );
    info.insert("payload".to_string(), Rc::new(RefCell::new(payload)));
    info.insert(
        "target".to_string(),
        Rc::new(RefCell::new(
            node.props.get("drop-meta").cloned().unwrap_or(Value::Nil),
        )),
    );
    Value::Map(info)
}

pub(super) fn box_drag_value(node: &LayoutNode, drag_type: &str) -> Value {
    let mut map = std::collections::HashMap::new();
    map.insert(
        "kind".to_string(),
        Rc::new(RefCell::new(Value::String("widget-drag".to_string()))),
    );
    map.insert(
        "drag-type".to_string(),
        Rc::new(RefCell::new(Value::String(drag_type.to_string()))),
    );
    map.insert(
        "payload".to_string(),
        Rc::new(RefCell::new(
            node.props
                .get("drag-payload")
                .cloned()
                .unwrap_or(Value::Nil),
        )),
    );
    Value::Map(map)
}

/// `:corner-radius :pill`, as a radius: past any box's half height, so the
/// short ends round fully (the shader caps it at the half extent).
const PILL_RADIUS_PX: f32 = 1.0e6;

fn normalized_corner_radius(rect: Rect, viewport: WidgetViewport, radius_px: f32) -> f32 {
    if radius_px <= 0.0 {
        return 0.001;
    }
    // A pill's inner radius (less its border) is still a pill.
    if radius_px >= PILL_RADIUS_PX * 0.5 {
        return 1.0;
    }
    let radius_px = super::ui_design_px(radius_px);
    let px_h = (rect.height * viewport.cell_h).max(1.0);
    ((radius_px * 2.0) / px_h).clamp(0.001, 0.5)
}

fn push_rounded_rect(
    prims: &mut Vec<GpuPrimitive>,
    rect: Rect,
    color: Color,
    viewport: WidgetViewport,
    radius_px: f32,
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
        is_background: true,
    });
}

fn inset_rect(rect: Rect, inset_x: f32, inset_y: f32) -> Rect {
    Rect {
        row: rect.row + inset_y,
        col: rect.col + inset_x,
        width: (rect.width - inset_x * 2.0).max(0.0),
        height: (rect.height - inset_y * 2.0).max(0.0),
    }
}

impl WidgetDefinition for BoxWidget {
    fn names(&self) -> &'static [&'static str] {
        &["box"]
    }

    fn doc(&self) -> &'static str {
        "A one-child container that paints a background, border and rounded corners, and the \
usual target for pointer handlers and drag and drop. It lays out ONLY its first \
child; wrap several in a v-stack or h-stack. The exception is :overlay true: the \
first child still sizes and fills the box, and every later child floats over it at \
its own size from the top-left inner corner (controls on top of a plot); give the \
floating widgets :z-index 1 so they paint above the first child whatever it draws \
with, and inset them by wrapping them in a box with :padding. :padding insets the child; :align \
(default :stretch, the child fills the inner area) or the per-axis :h-align / \
:v-align (:start, :center, :end, :stretch) place it. Without :width/:height the box \
is its child's size plus padding; :width N with :aspect R (pixel width over height) \
derives the height. Look: :background-color, :border-color, :border-width (px, \
default 1, drawn only when a border colour is set), :corner-radius (px); :selected \
true or :muted true switch to :selected-background-color / :muted-background-color \
and the matching -border-color; :background \"name\" paints a defwidget instead of a \
flat colour. :on-click, :on-mouse-down, :on-drag, :on-mouse-up, :on-right-click \
(ctrl+click too) and :on-double-click each receive one pointer event map (e.phase, \
e.u, e.v, e.x, e.y, e.at, e.shift, e.cmd ...). :on-click fires on press, and when \
:on-mouse-down is also set only :on-mouse-down runs; :focusable true lets \
Enter/Space fire :on-click. Drag and drop: :drag-type \"t\" with :drag-payload makes \
the box a drag source (:drag-modifier :shift, :alt, :ctrl or :cmd requires that \
key); a box with :on-drop and :drop-types (list \"t\") accepts it, highlights with \
:drop-hover-background-color, and :on-drop receives the pointer map plus :drag-type, \
:payload and :target (its own :drop-meta). Example: (box :padding 0.5 :corner-radius \
6 :background-color :buffer-bg :on-click (lambda (e) (select! i)) (v-stack (label \
name) (label detail :color :dim)))"
    }

    fn is_container(&self) -> bool {
        true
    }

    fn size_affecting_props(&self) -> &'static [&'static str] {
        &[
            "padding", "width", "height", "aspect", "align", "h-align", "v-align",
        ]
    }

    fn bindable_props(&self) -> &'static [&'static str] {
        &["selected", "muted", "macro-owned", "plock-any", "automated"]
    }

    fn completion_props(&self) -> &'static [&'static str] {
        &[
            "background", "background-color", "border-color", "border-width", "corner-radius",
            "padding", "width", "height", "min-width", "min-height", "aspect", "align",
            "h-align", "v-align", "flex",
            "overlay", "selected", "selected-background-color", "selected-border-color", "muted",
            "muted-background-color", "muted-border-color", "drop-hover-background-color",
            "drop-hover-border-color", "drag-type", "drag-payload", "drag-modifier",
            "capture-pointer", "hidden-drag", "cursor", "focusable", "focus-decoration", "focus-color",
            "key", "on-click", "on-right-click",
            "on-double-click", "on-drag", "on-drop", "on-mouse-down", "on-mouse-up",
            "drop-types", "drop-meta", "macro-owned", "plock-any", "automated",
        ]
    }

    fn measure(
        &self,
        node: &Value,
        children: &[&Value],
        constraints: Constraints,
        ctx: &MeasureCtx<'_>,
        measure_child: &mut dyn FnMut(&Value, Constraints) -> Option<Size>,
    ) -> Option<Size> {
        let padding = get_prop_num(node, "padding").map(f64_to_f32).unwrap_or(0.0);
        let pad_y = padding / constraints.aspect;
        let fixed_width =
            if prop_is_keyword(node, "width", "fill") && constraints.max_width.is_finite() {
                Some(constraints.max_width)
            } else {
                get_prop_num(node, "width").map(f64_to_f32)
            };
        let fixed_height =
            if prop_is_keyword(node, "height", "fill") && constraints.max_height.is_finite() {
                Some(constraints.max_height)
            } else {
                get_prop_num(node, "height").map(f64_to_f32)
            };
        let aspect_height = fixed_width.and_then(|width| {
            get_prop_num(node, "aspect")
                .map(f64_to_f32)
                .filter(|value| *value > 0.0)
                .map(|pixel_aspect| {
                    let cell_pixel_aspect = if ctx.cell_h > 0.0 {
                        ctx.cell_w / ctx.cell_h
                    } else {
                        1.0
                    };
                    width / pixel_aspect * cell_pixel_aspect
                })
        });
        let child_constraints = if let Some(width) = fixed_width {
            let mut constrained = constraints;
            constrained.max_width = (width - padding * 2.0).max(0.0);
            constrained.min_width = constrained.min_width.min(constrained.max_width);
            shrink_constraints_xy(constrained, 0.0, pad_y)
        } else {
            shrink_constraints_xy(constraints, padding, pad_y)
        };
        let child_size =
            if fixed_width.is_some() && (fixed_height.is_some() || aspect_height.is_some()) {
                None
            } else {
                children
                    .first()
                    .and_then(|child| measure_child(child, child_constraints))
            };
        let width = fixed_width.unwrap_or_else(|| {
            child_size
                .map(|size| size.width + padding * 2.0)
                .unwrap_or(padding * 2.0)
        });
        let height = if let Some(height) = fixed_height {
            height
        } else if let Some(height) = aspect_height {
            height
        } else if let Some(pixel_aspect) = get_prop_num(node, "aspect")
            .map(f64_to_f32)
            .filter(|value| *value > 0.0)
        {
            let cell_pixel_aspect = if ctx.cell_h > 0.0 {
                ctx.cell_w / ctx.cell_h
            } else {
                1.0
            };
            width / pixel_aspect * cell_pixel_aspect
        } else {
            child_size
                .map(|size| size.height + pad_y * 2.0)
                .unwrap_or(pad_y * 2.0)
        };
        Some(Size { width, height })
    }

    fn layout_children(
        &self,
        node: &Value,
        area: Rect,
        children: &[&Value],
        aspect: f32,
        _measure_ctx: &MeasureCtx<'_>,
        _layout_ctx: LayoutCtx,
        measure_child: &mut dyn FnMut(&Value, Constraints) -> Option<Size>,
        build_child: &mut dyn FnMut(&Value, Rect, LayoutCtx) -> LayoutNode,
    ) -> Vec<LayoutNode> {
        let padding = get_prop_num(node, "padding").map(f64_to_f32).unwrap_or(0.0);
        let pad_y = padding / aspect;
        let fallback = resolve_align(node, "align", Align::Stretch);
        let h_align = resolve_align(node, "h-align", fallback);
        let v_align = resolve_align(node, "v-align", fallback);

        let inner_width = (area.width - padding * 2.0).max(0.0);
        let inner_height = (area.height - pad_y * 2.0).max(0.0);

        let mut nodes = children
            .first()
            .map(|child| {
                // If both axes stretch, skip measurement (current behavior)
                if h_align == Align::Stretch && v_align == Align::Stretch {
                    return build_child(
                        child,
                        Rect {
                            row: area.row + pad_y,
                            col: area.col + padding,
                            width: inner_width,
                            height: inner_height,
                        },
                        LayoutCtx::default(),
                    );
                }

                // An aligned (non-stretch) child keeps its natural height and
                // overflows a shorter box, as a tile-filling backdrop around a
                // body taller than the tile needs; only a `:height :fill`
                // child takes the box's height.
                let max_height = if v_align == Align::Stretch || prop_is_keyword(child, "height", "fill") {
                    inner_height
                } else {
                    f32::INFINITY
                };
                let inner_constraints = Constraints {
                    min_width: 0.0,
                    max_width: inner_width,
                    min_height: 0.0,
                    max_height,
                    aspect: 1.0,
                };
                let size = measure_child(child, inner_constraints).unwrap_or(Size {
                    width: inner_width,
                    height: inner_height,
                });

                let child_width =
                    if h_align == Align::Stretch || prop_is_keyword(child, "width", "fill") {
                        inner_width
                    } else {
                        size.width
                    };
                let child_height = if v_align == Align::Stretch {
                    inner_height
                } else {
                    size.height
                };

                let col = match h_align {
                    Align::Start | Align::Stretch | Align::Baseline => area.col + padding,
                    Align::Center => area.col + padding + (inner_width - child_width) / 2.0,
                    Align::End => area.col + padding + inner_width - child_width,
                };
                let row = match v_align {
                    Align::Start | Align::Stretch | Align::Baseline => area.row + pad_y,
                    Align::Center => area.row + pad_y + (inner_height - child_height) / 2.0,
                    Align::End => area.row + pad_y + inner_height - child_height,
                };

                build_child(
                    child,
                    Rect {
                        row,
                        col,
                        width: child_width,
                        height: child_height,
                    },
                    LayoutCtx::default(),
                )
            })
            .into_iter()
            .collect::<Vec<_>>();
        // `:overlay true`: every child after the first floats over it at its
        // own size, from the box's top-left inner corner.
        let overlay = crate::layout::with_prop(node, "overlay", |value| super::bool_prop_value(Some(value), false))
            .unwrap_or(false);
        if overlay {
            for child in children.iter().skip(1) {
                let size = measure_child(
                    child,
                    Constraints {
                        min_width: 0.0,
                        max_width: inner_width,
                        min_height: 0.0,
                        max_height: inner_height,
                        aspect: 1.0,
                    },
                )
                .unwrap_or(Size { width: inner_width, height: inner_height });
                let width = if prop_is_keyword(child, "width", "fill") {
                    inner_width
                } else {
                    size.width.min(inner_width)
                };
                nodes.push(build_child(
                    child,
                    Rect {
                        row: area.row + pad_y,
                        col: area.col + padding,
                        width,
                        height: size.height.min(inner_height),
                    },
                    LayoutCtx::default(),
                ));
            }
        }
        nodes
    }

    /// `:focus-decoration :corners` marks a focused box with the corner
    /// brackets knobs use (`:focus-color` tints them) instead of the default
    /// container highlight: the box is one control made of several widgets.
    fn focus_decoration(&self, node: &LayoutNode) -> super::FocusDecoration {
        match node.props.get("focus-decoration") {
            Some(Value::Keyword(kind) | Value::String(kind)) if kind == "corners" => {
                super::FocusDecoration::Corners(super::FocusCornerStyle::new(resolve_named_color(
                    &node.props,
                    "focus-color",
                    super::FocusCornerStyle::DEFAULT_COLOR,
                )))
            }
            _ => super::FocusDecoration::None,
        }
    }

    fn cursor(&self, node: &LayoutNode, _local_col: f32, _local_row: f32) -> super::WidgetCursor {
        match node.props.get("cursor") {
            Some(Value::Keyword(kind) | Value::String(kind)) => match kind.as_str() {
                "ns-resize" => super::WidgetCursor::NsResize,
                "ew-resize" => super::WidgetCursor::EwResize,
                "grab" => super::WidgetCursor::Grab,
                _ => super::WidgetCursor::Default,
            },
            _ => super::WidgetCursor::Default,
        }
    }

    fn begin_gesture(
        &self,
        node: &LayoutNode,
        _local_col: f32,
        _local_row: f32,
        modifiers: KeyModifiers,
    ) -> Option<Value> {
        let drag_modifier_matches = match node.props.get("drag-modifier") {
            None => true,
            Some(Value::String(value) | Value::Keyword(value)) if value == "none" => {
                modifiers.is_empty()
            }
            Some(Value::String(value) | Value::Keyword(value)) if value == "shift" => {
                modifiers.contains(KeyModifiers::SHIFT)
            }
            Some(Value::String(value) | Value::Keyword(value)) if value == "ctrl" => {
                modifiers.contains(KeyModifiers::CONTROL)
            }
            Some(Value::String(value) | Value::Keyword(value)) if value == "alt" => {
                modifiers.contains(KeyModifiers::ALT)
            }
            Some(Value::String(value) | Value::Keyword(value))
                if matches!(value.as_str(), "super" | "cmd" | "meta") =>
            {
                modifiers.contains(KeyModifiers::SUPER)
            }
            Some(_) => false,
        };
        if drag_modifier_matches
            && let Some(Value::String(drag_type) | Value::Keyword(drag_type)) =
                node.props.get("drag-type")
        {
            Some(box_drag_value(node, drag_type))
        } else if prop_truthy(&node.props, "capture-pointer")
            && (node.props.contains_key("on-click")
                || node.props.contains_key("on-drag")
                || node.props.contains_key("on-mouse-up"))
        {
            Some(Value::String("capture-pointer".to_string()))
        } else if node.props.contains_key("on-drag") || node.props.contains_key("on-mouse-up") {
            Some(Value::String("box-pointer".to_string()))
        } else {
            None
        }
    }

    fn mouse_event(
        &self,
        node: &LayoutNode,
        mouse_kind: MouseEventKind,
        local_col: f32,
        local_row: f32,
        _drag_start: Option<(f32, f32)>,
        _gesture: Option<&Value>,
        modifiers: KeyModifiers,
        _cell_w: f32,
        _cell_h: f32,
    ) -> MouseEventOutcome {
        match mouse_kind {
            MouseEventKind::Down(MouseButton::Right) => {
                if node.props.contains_key("on-right-click") {
                    return MouseEventOutcome::Dispatch(WidgetEvent::Custom(super::pointer_event_info(
                        "right-click",
                        modifiers,
                        node,
                        local_col,
                        local_row,
                    )));
                }
            }
            MouseEventKind::Down(MouseButton::Left) => {
                // macOS convention: ctrl+click is a right-click synonym (some
                // terminals swallow the right button). Only when the widget
                // opts in via :on-right-click.
                if modifiers.contains(KeyModifiers::CONTROL)
                    && node.props.contains_key("on-right-click")
                {
                    return MouseEventOutcome::Dispatch(WidgetEvent::Custom(super::pointer_event_info(
                        "right-click",
                        modifiers,
                        node,
                        local_col,
                        local_row,
                    )));
                }
                if node.props.contains_key("on-mouse-down") {
                    return MouseEventOutcome::Dispatch(WidgetEvent::Custom(super::pointer_event_info(
                        "down", modifiers, node, local_col, local_row,
                    )));
                }
                if node.props.contains_key("on-click") {
                    return MouseEventOutcome::Dispatch(WidgetEvent::Custom(super::pointer_event_info(
                        "click", modifiers, node, local_col, local_row,
                    )));
                }
            }
            MouseEventKind::Drag(MouseButton::Left) if node.props.contains_key("on-drag") => {
                return MouseEventOutcome::Dispatch(WidgetEvent::Custom(super::pointer_event_info(
                    "drag", modifiers, node, local_col, local_row,
                )));
            }
            MouseEventKind::Up(MouseButton::Left) if node.props.contains_key("on-mouse-up") => {
                return MouseEventOutcome::Dispatch(WidgetEvent::Custom(super::pointer_event_info(
                    "up", modifiers, node, local_col, local_row,
                )));
            }
            _ => {}
        }
        MouseEventOutcome::Ignore
    }

    fn double_click_event(
        &self,
        node: &LayoutNode,
        local_col: f32,
        local_row: f32,
        modifiers: KeyModifiers,
    ) -> Option<WidgetEvent> {
        if node.props.contains_key("on-double-click") {
            Some(WidgetEvent::Custom(super::pointer_event_info(
                "double-click",
                modifiers,
                node,
                local_col,
                local_row,
            )))
        } else {
            None
        }
    }

    fn handle_event(&self, node: &LayoutNode, event: WidgetEvent) -> Option<EventOutput> {
        let (callback_name, arg) = match event {
            WidgetEvent::Activate(modifiers) => (
                "on-click",
                super::pointer_event_info(
                    "click", modifiers, node, node.rect.col,
                    super::scroll::event_viewport_row(node.rect.row),
                ),
            ),
            WidgetEvent::Custom(value) => {
                let phase = match &value {
                    Value::Map(map) => map.get("phase").and_then(|v| match &*v.borrow() {
                        Value::String(s) => Some(s.clone()),
                        _ => None,
                    }),
                    _ => None,
                }?;
                let callback_name = match phase.as_str() {
                    "click" => "on-click",
                    "right-click" => "on-right-click",
                    "double-click" => "on-double-click",
                    "down" => "on-mouse-down",
                    "drag" => "on-drag",
                    "up" => "on-mouse-up",
                    _ => return None,
                };
                (callback_name, value)
            }
            _ => return None,
        };
        let callback = node.props.get(callback_name)?.clone();
        Some(EventOutput {
            callback,
            args: vec![arg],
        })
    }

    fn fragment_shader(
        &self,
        _widget_type: &str,
        backend: super::ShaderBackend,
    ) -> Option<&'static str> {
        super::ROUNDED_RECT_SHADER.source(backend)
    }

    fn build_primitives(
        &self,
        _widget_type: &str,
        node: &LayoutNode,
        viewport: WidgetViewport,
    ) -> Vec<GpuPrimitive> {
        let mut prims = Vec::new();
        let corner_radius_px = match node.props.get("corner-radius") {
            Some(Value::Number(n)) => (*n as f32).max(0.0),
            Some(Value::Keyword(k)) if k == "pill" => PILL_RADIUS_PX,
            _ => 0.0,
        };
        let border_width_design_px = match node.props.get("border-width") {
            Some(Value::Number(n)) => (*n as f32).max(0.0),
            _ => 1.0,
        };
        let border_width_px = super::ui_design_px(border_width_design_px);
        let has_rounded_corners = corner_radius_px > 0.0;
        let hover_drop = super::drop_target_hovered(node.widget_id);
        let background_prop =
            if hover_drop && node.props.contains_key("drop-hover-background-color") {
                Some("drop-hover-background-color")
            } else {
                state_color_prop(
                    &node.props,
                    "background-color",
                    "selected-background-color",
                    "muted-background-color",
                )
            };
        // A theme slot holding a widget paints that widget where the flat
        // background would go (it takes its state from the box's props, as a
        // `:background` widget does).
        let background_widget =
            background_prop.and_then(|prop| theme_background_widget(&node.props, prop));
        let background_color = if background_widget.is_some() {
            None
        } else {
            background_prop
                .map(|prop| resolve_named_color(&node.props, prop, Color::rgba(0.0, 0.0, 0.0, 0.0)))
        };
        // The rect the box paints as its shape: its own, or with
        // `:background-extent :content` everything it holds (a backdrop that
        // follows its contents past a rect layout capped at the viewport).
        let shape_rect = if matches!(node.props.get("background-extent"),
            Some(Value::Keyword(k)) if k == "content")
        {
            background_rect(node)
        } else {
            node.rect
        };
        // A rounded box's area inside its border, and that area's corner
        // radius as the box shader takes it: a background widget paints
        // there, clipped to the same shape a flat background fills.
        let inner_rect = if viewport.cell_w > 0.0 && viewport.cell_h > 0.0 {
            inset_rect(shape_rect, border_width_px / viewport.cell_w, border_width_px / viewport.cell_h)
        } else {
            shape_rect
        };
        let inner_radius_px = (corner_radius_px - border_width_design_px).max(0.0);
        let push_shaped_background = |prims: &mut Vec<GpuPrimitive>, widget: &str| {
            let mut background = super::sdf_widget::sdf_widget_background_primitives(
                widget,
                node.widget_id,
                inner_rect,
                viewport,
                &node.props,
            );
            let clip = normalized_corner_radius(inner_rect, viewport, inner_radius_px);
            for primitive in &mut background {
                if let GpuPrimitive::WidgetInstance { instance, .. } = primitive {
                    instance.orientation = clip;
                }
            }
            prims.extend(background);
        };
        let border_color = if hover_drop && node.props.contains_key("drop-hover-border-color") {
            Some(resolve_named_color(
                &node.props,
                "drop-hover-border-color",
                Color::rgba(0.0, 0.0, 0.0, 0.0),
            ))
        } else {
            state_color_prop(
                &node.props,
                "border-color",
                "selected-border-color",
                "muted-border-color",
            )
            .map(|prop| resolve_named_color(&node.props, prop, Color::rgba(0.0, 0.0, 0.0, 0.0)))
        };

        if has_rounded_corners {
            if let Some(color) = border_color {
                if color.a > 0.0 && border_width_px > 0.0 {
                    push_rounded_rect(&mut prims, shape_rect, color, viewport, corner_radius_px);
                }
            }
            if let Some(color) = background_color {
                if color.a > 0.0 {
                    push_rounded_rect(&mut prims, inner_rect, color, viewport, inner_radius_px);
                }
            }
            if let Some(widget) = &background_widget {
                push_shaped_background(&mut prims, widget);
            }
        } else if let Some(color) = background_color {
            if color.a > 0.0 {
                push_rounded_rect(&mut prims, shape_rect, color, viewport, 0.0);
            }
        } else if let Some(widget) = &background_widget {
            prims.extend(super::sdf_widget::sdf_widget_background_primitives(
                widget,
                node.widget_id,
                node.rect,
                viewport,
                &node.props,
            ));
        }

        // A borderless box still draws its background and state indicators below.
        if !has_rounded_corners && let Some(color) = border_color {
            if color.a > 0.0 {
                let px = border_width_px;
                let bw_x = if viewport.cell_w > 0.0 {
                    px / viewport.cell_w
                } else {
                    0.0
                };
                let bw_y = if viewport.cell_h > 0.0 {
                    px / viewport.cell_h
                } else {
                    0.0
                };
                if bw_x > 0.0 && bw_y > 0.0 {
                    let top = Rect {
                        height: bw_y.min(node.rect.height),
                        ..node.rect
                    };
                    let bottom = Rect {
                        row: node.rect.row + (node.rect.height - bw_y).max(0.0),
                        height: bw_y.min(node.rect.height),
                        ..node.rect
                    };
                    let left = Rect {
                        width: bw_x.min(node.rect.width),
                        ..node.rect
                    };
                    let right = Rect {
                        col: node.rect.col + (node.rect.width - bw_x).max(0.0),
                        width: bw_x.min(node.rect.width),
                        ..node.rect
                    };
                    for rect in [top, bottom, left, right] {
                        prims.push(GpuPrimitive::Rect(GpuRectPrimitive { rect, color }));
                    }
                }
            }
        }

        if let Some(Value::String(bg_type)) = node.props.get("background") {
            if has_rounded_corners {
                // A rounded box owns its shape: the widget paints a pattern
                // in it, clipped as a flat background would be.
                push_shaped_background(&mut prims, bg_type);
            } else {
                // Scroll-containing boxes use their own layout rect: content_extent
                // would include scroll children, but node.rect is the viewport.
                let bg_rect = background_rect(node);
                prims.extend(super::sdf_widget::sdf_widget_background_primitives(
                    bg_type,
                    node.widget_id,
                    bg_rect,
                    viewport,
                    &node.props,
                ));
            }
        }

        // Corner state dots. `macro-owned` marks a param a macro drives;
        // `plock-any` (bead eseq-yr6w) marks a param that has at least one
        // p-lock somewhere in the pattern; `automated` one the arrangement
        // automates. They can be true at once: the dots sit side by side.
        let macro_owned = box_state_active(&node.props, "macro-owned");
        let plock_any = box_state_active(&node.props, "plock-any");
        let automated = box_state_active(&node.props, "automated");
        if macro_owned || plock_any || automated {
            let outer_px = super::ui_design_px(STATE_DOT_OUTER_PX);
            let inner_px = super::ui_design_px(8.0);
            let margin_px = super::ui_design_px(STATE_DOT_MARGIN_PX);
            let mut push_dot = |slot: f32, inner: Color| {
                let center = [
                    node.rect.col
                        + (margin_px + outer_px * (0.5 + slot)) / viewport.cell_w.max(1.0),
                    node.rect.row + (margin_px + outer_px * 0.5) / viewport.cell_h.max(1.0),
                ];
                for (radius_px, color) in [
                    (outer_px * 0.5, Color::rgba(0.02, 0.04, 0.025, 1.0)),
                    (inner_px * 0.5, inner),
                ] {
                    prims.push(GpuPrimitive::Circle(GpuCirclePrimitive {
                        center,
                        radius_px,
                        color,
                        visible_half: GpuCircleVisibleHalf::Full,
                    }));
                }
            };
            if macro_owned {
                push_dot(0.0, Color::rgba(0.12, 0.95, 0.38, 1.0));
            }
            let mut slot = if macro_owned { 1.0 } else { 0.0 };
            if plock_any {
                push_dot(slot, crate::theme::WIDGET_PLOCK_ACCENT());
                slot += 1.0;
            }
            if automated {
                push_dot(slot, Color::rgba(0.95, 0.33, 0.30, 1.0));
            }
        }

        prims
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use crate::theme;

    #[test]
    fn overlay_panels_do_not_expand_ancestor_backgrounds() {
        let mut runtime = crate::Runtime::new();
        let engine = crate::layout::LayoutEngine::new(100, 40, 1.0);
        for menu in ["context-menu :anchor-col 30 :anchor-row 10", "modal"] {
            let layout = |runtime: &mut crate::Runtime, open| {
                let tree = runtime.eval_str(&format!(r#"
                    (box :width 12 :height 2 :padding 0.2
                      (h-stack :gap 0
                        (box :width 8 :height 1)
                        ({menu} :is-open {open}
                          (menu-item "An action"))))
                "#)).unwrap().unwrap();
                engine.layout(&tree).unwrap()
            };
            let closed = layout(&mut runtime, false);
            let open = layout(&mut runtime, true);
            let panel = &open.children[0].children[1];
            assert!(!panel.children.is_empty(), "the overlay must be laid out");
            for child in &panel.children {
                assert!(child.rect.width.is_finite() && child.rect.width > 0.0);
                assert!(child.rect.height.is_finite() && child.rect.height > 0.0);
            }
            assert_eq!(open.rect, closed.rect, "opening an overlay must preserve layout size");
            assert_eq!(background_rect(&open), background_rect(&closed),
                "opening an overlay must preserve its ancestor's painted size");

            // Ordinary overflowing content must still extend the background.
            let mut overflowing = closed.clone();
            overflowing.children[0].children[0].rect.width = 20.0;
            assert!(background_rect(&overflowing).width > background_rect(&closed).width);
        }
    }

    #[test]
    fn borderless_boxes_render_state_indicators() {
        let mut node = LayoutNode {
            widget_id: 1,
            stable_widget_id: None,
            subtree_root_id: None,
            parent_subtree_root_id: None,
            stable_key: None,
            widget_type: "box".to_string(),
            rect: Rect { col: 0.0, row: 0.0, width: 4.0, height: 2.0 },
            props: std::collections::HashMap::new(),
            children: Vec::new(),
            focusable: false,
            animation: Default::default(),
        };
        let viewport = WidgetViewport {
            cell_w: 10.0,
            cell_h: 20.0,
            vp_w: 100.0,
            vp_h: 100.0,
            time_seconds: 0.0,
            focused_widget_id: None,
            focused_branch: false,
            overlay_viewport_bottom: 5.0,
            scroll_top: 0.0,
            scroll_left: 0.0,
            inherited_hover: false,
        };
        for prop in ["macro-owned", "plock-any", "automated"] {
            node.props.clear();
            node.props.insert(prop.to_string(), Value::Number(1.0));
            let primitives = BOX_WIDGET.build_primitives("box", &node, viewport);
            assert!(primitives.iter().any(|primitive| matches!(primitive, GpuPrimitive::Circle(_))),
                "borderless box must render its {prop} indicator");
            node.props.insert(prop.to_string(), Value::Number(0.0));
            assert!(BOX_WIDGET.build_primitives("box", &node, viewport).is_empty(),
                "inactive {prop} should leave a plain borderless box empty");
        }
    }

    #[test]
    fn pill_corners_and_content_extent_shape_the_box() {
        let node = |props: &[(&str, Value)], child_width: f32| LayoutNode {
            widget_id: 2,
            stable_widget_id: None,
            subtree_root_id: None,
            parent_subtree_root_id: None,
            stable_key: None,
            widget_type: "box".to_string(),
            rect: Rect { col: 0.0, row: 0.0, width: 10.0, height: 2.0 },
            props: props.iter().map(|(key, value)| (key.to_string(), value.clone())).collect(),
            children: vec![LayoutNode {
                widget_id: 3,
                stable_widget_id: None,
                subtree_root_id: None,
                parent_subtree_root_id: None,
                stable_key: None,
                widget_type: "box".to_string(),
                rect: Rect { col: 0.0, row: 0.0, width: child_width, height: 2.0 },
                props: std::collections::HashMap::new(),
                children: Vec::new(),
                focusable: false,
                animation: Default::default(),
            }],
            focusable: false,
            animation: Default::default(),
        };
        let viewport = WidgetViewport {
            cell_w: 10.0, cell_h: 20.0, vp_w: 400.0, vp_h: 100.0, time_seconds: 0.0,
            focused_widget_id: None, focused_branch: false, overlay_viewport_bottom: 5.0,
            scroll_top: 0.0, scroll_left: 0.0, inherited_hover: false,
        };
        let fill = |node: &LayoutNode| {
            BOX_WIDGET.build_primitives("box", node, viewport).into_iter().find_map(|primitive| match primitive {
                GpuPrimitive::WidgetInstance { instance, .. } => Some(instance),
                _ => None,
            }).expect("a rounded fill")
        };
        let flat = ("background-color", Value::Keyword("blue".into()));

        // A pill rounds its short ends fully; a number keeps its cap.
        let pill = fill(&node(&[flat.clone(), ("corner-radius", Value::Keyword("pill".into()))], 4.0));
        assert_eq!(pill.corner_radius, 1.0);
        let rounded = fill(&node(&[flat.clone(), ("corner-radius", Value::Number(400.0))], 4.0));
        assert!(rounded.corner_radius <= 0.5);

        // Overflowing contents widen the shape only with :background-extent :content.
        let own = fill(&node(&[flat.clone(), ("corner-radius", Value::Number(8.0))], 30.0));
        let content = fill(&node(&[flat, ("corner-radius", Value::Number(8.0)),
            ("background-extent", Value::Keyword("content".into()))], 30.0));
        assert!(content.ndc_max[0] > own.ndc_max[0] + 0.1, "{:?} vs {:?}", content.ndc_max, own.ndc_max);
    }

    #[test]
    fn selected_state_color_takes_precedence_over_muted_and_default() {
        let props = std::collections::HashMap::from([
            (
                "background-color".to_string(),
                Value::Keyword("black".to_string()),
            ),
            (
                "muted-background-color".to_string(),
                Value::Keyword("gray".to_string()),
            ),
            (
                "selected-background-color".to_string(),
                Value::Keyword("blue".to_string()),
            ),
            ("selected".to_string(), Value::Number(1.0)),
            ("muted".to_string(), Value::Bool(true)),
        ]);

        let prop = state_color_prop(
            &props,
            "background-color",
            "selected-background-color",
            "muted-background-color",
        );

        assert_eq!(prop, Some("selected-background-color"));
        assert_eq!(
            resolve_named_color(&props, prop.unwrap(), theme::BLACK()),
            theme::BLUE()
        );
    }
}
