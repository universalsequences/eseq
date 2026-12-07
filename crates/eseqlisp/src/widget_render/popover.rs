//! Popover: an anchored floating panel overlay (modal family, no scrim).
//!
//! Combines `modal`'s arbitrary widget subtree, zero parent footprint, focus
//! trap, and `:on-close` dismissal with `context-menu`'s anchored placement
//! (flip + clamp against the frame viewport) and crisp floating panel chrome.
//!
//! ```lisp
//! (popover :is-open picker.open
//!          :anchor picker.at
//!          :placement :above
//!          :width 26 :height 20
//!          :on-close (lambda () (close-picker!))
//!   (v-stack :gap 0.35 :width :fill :height :fill
//!     (text-input :value picker.search :auto-focus true ...)
//!     (scroll :width :fill :flex 1 (tree ...))))
//! ```

use std::collections::HashMap;

use super::WidgetDefinition;
use super::{WidgetViewport, resolve_named_color};
use crate::layout::{
    Constraints, LayoutCtx, LayoutNode, MeasureCtx, Rect, Size, current_frame_viewport,
    current_layout_cell_dims, f64_to_f32, get_prop_num, get_prop_str,
};
use crate::vm::Value;

const DEFAULT_WIDTH_COLS: f32 = 28.0;
const DEFAULT_HEIGHT_ROWS: f32 = 20.0;
const DEFAULT_PADDING_COLS: f32 = 0.5;
const DEFAULT_PADDING_ROWS: f32 = 0.35;

pub struct PopoverWidget;

pub static POPOVER_WIDGET: PopoverWidget = PopoverWidget;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PopoverPlacement {
    Below,
    Above,
}

fn value_is_open(node: &Value) -> bool {
    let Value::Map(map) = node else {
        return false;
    };
    if matches!(anchor_point(node), Some(None)) {
        return false;
    }
    match map.get("is-open").map(|value| value.borrow().clone()) {
        Some(Value::Bool(open)) => open,
        Some(Value::Number(n)) => n > 0.5,
        Some(Value::ReactiveRef { slot, .. }) => crate::reactive::read_float_slot(&slot) > 0.5,
        _ => false,
    }
}

fn prop_f32(node: &Value, key: &str) -> Option<f32> {
    let Value::Map(map) = node else {
        return None;
    };
    match map.get(key).map(|value| value.borrow().clone()) {
        Some(Value::Number(n)) => Some(n as f32),
        Some(Value::ReactiveRef { slot, .. }) => {
            Some(crate::reactive::read_float_slot(&slot) as f32)
        }
        _ => None,
    }
}

/// The `:anchor` prop: `None` when absent, `Some(None)` when nil (or not a
/// point), else the point's `(col, row)`. A point is a map with `:col` and
/// `:row`, matching `context-menu` and pointer events' `e.at`.
fn anchor_point(node: &Value) -> Option<Option<(f32, f32)>> {
    let Value::Map(map) = node else {
        return None;
    };
    let anchor = map.get("anchor")?.borrow().clone();
    let Value::Map(point) = anchor else {
        return Some(None);
    };
    let coord = |key: &str| match point.get(key).map(|value| value.borrow().clone()) {
        Some(Value::Number(n)) => Some(n as f32),
        _ => None,
    };
    Some(coord("col").zip(coord("row")))
}

fn placement_from_node(node: &Value) -> PopoverPlacement {
    match get_prop_str(node, "placement").as_deref() {
        Some("above") => PopoverPlacement::Above,
        _ => PopoverPlacement::Below,
    }
}

/// Anchored popover placement with flip + clamp against `frame`.
///
/// Horizontal axis tries left-aligned at `anchor_col`, flips to right-aligned
/// at `anchor_col` if it would overflow the frame's right edge, then clamps.
/// Vertical axis tries below (`anchor_row`) or above (`anchor_row - height`)
/// according to `placement`, flips to the opposite side if that overflows, and
/// finally clamps fully inside `frame` on both axes.
pub(crate) fn compute_popover_rect(
    anchor_col: f32,
    anchor_row: f32,
    width: f32,
    height: f32,
    placement: PopoverPlacement,
    frame: Rect,
) -> Rect {
    let width = width.clamp(1.0, frame.width.max(1.0));
    let height = height.clamp(1.0, frame.height.max(1.0));
    let right = frame.col + frame.width;
    let bottom = frame.row + frame.height;

    let col = if anchor_col + width <= right {
        anchor_col
    } else if anchor_col - width >= frame.col {
        anchor_col - width
    } else {
        right - width
    };

    let row = match placement {
        PopoverPlacement::Below => {
            if anchor_row + height <= bottom {
                anchor_row
            } else if anchor_row - height >= frame.row {
                anchor_row - height
            } else {
                bottom - height
            }
        }
        PopoverPlacement::Above => {
            if anchor_row - height >= frame.row {
                anchor_row - height
            } else if anchor_row + height <= bottom {
                anchor_row
            } else {
                frame.row
            }
        }
    };

    Rect {
        row: row.clamp(frame.row, (bottom - height).max(frame.row)),
        col: col.clamp(frame.col, (right - width).max(frame.col)),
        width,
        height,
    }
}

/// Popover rect for a widget-tree node laid out against `frame`.
pub(crate) fn popover_rect_for_value(node: &Value, frame: Rect, fallback_area: Rect) -> Rect {
    let (cell_w, cell_h) = current_layout_cell_dims().unwrap_or((1.0, 1.0));
    let dimension = |cell_prop: &str, pixel_prop: &str, cell_px: f32, default: f32| {
        get_prop_num(node, pixel_prop)
            .map(f64_to_f32)
            .map(|pixels| super::ui_design_px(pixels) / cell_px.max(1.0))
            .or_else(|| get_prop_num(node, cell_prop).map(f64_to_f32))
            .unwrap_or(default)
    };
    let (anchor_col, anchor_row) = anchor_point(node).flatten().unwrap_or_else(|| {
        (
            prop_f32(node, "anchor-col").unwrap_or(fallback_area.col),
            prop_f32(node, "anchor-row").unwrap_or(fallback_area.row),
        )
    });
    let width = dimension("width", "width-px", cell_w, DEFAULT_WIDTH_COLS);
    let height = dimension("height", "height-px", cell_h, DEFAULT_HEIGHT_ROWS);
    let placement = placement_from_node(node);
    compute_popover_rect(anchor_col, anchor_row, width, height, placement, frame)
}

/// Floating panel drop shadow, 1px border, and fill (no scrim).
pub(crate) fn emit_popover_chrome(
    props: &HashMap<String, Value>,
    panel_rect: Rect,
    viewport: WidgetViewport,
) {
    let radius_px = super::get_f32_prop(props, "corner-radius", super::menu_style::CORNER_RADIUS_PX);
    for shadow in super::menu_style::drop_shadow_primitives(panel_rect, radius_px, viewport) {
        super::push_overlay_primitive(shadow);
    }
    let border_color =
        resolve_named_color(props, "border-color", crate::theme::DROPDOWN_MENU_BORDER());
    let panel_bg = resolve_named_color(props, "background-color", crate::theme::DROPDOWN_MENU_BG());
    for primitive in
        super::menu_style::panel_chrome_primitives(panel_rect, panel_bg, border_color, radius_px, viewport)
    {
        super::push_overlay_primitive(primitive);
    }
}

impl WidgetDefinition for PopoverWidget {
    fn names(&self) -> &'static [&'static str] {
        &["popover"]
    }

    fn doc(&self) -> &'static str {
        "An anchored floating panel drawn above everything with no scrim; it takes no space \
where it is written. :is-open (a bool or bound value) shows it, and while closed it builds \
nothing. Position is given by :anchor (a point map {:col :row}, e.g. e.at; nil keeps it \
closed) or :anchor-col and :anchor-row, with :placement :below (default) or :above; the \
panel flips to the opposite side if it would overflow the window and clamps inside it. It \
lays out ONLY its first child (wrap several in a v-stack), inset by :padding. Size is \
:width/:height in cells or :width-px/:height-px in design pixels. While open it traps focus \
and pointer input; Escape or a click outside calls :on-close with no arguments. Look: \
:background-color, :border-color, :corner-radius."
    }

    fn completion_props(&self) -> &'static [&'static str] {
        &[
            "is-open",
            "anchor",
            "anchor-col",
            "anchor-row",
            "placement",
            "width",
            "height",
            "width-px",
            "height-px",
            "padding",
            "on-close",
            "background-color",
            "border-color",
            "corner-radius",
        ]
    }

    fn is_container(&self) -> bool {
        true
    }

    fn size_affecting_props(&self) -> &'static [&'static str] {
        &[
            "is-open",
            "anchor",
            "anchor-col",
            "anchor-row",
            "placement",
            "width",
            "height",
            "width-px",
            "height-px",
            "padding",
        ]
    }

    fn bindable_props(&self) -> &'static [&'static str] {
        &["is-open", "anchor-col", "anchor-row"]
    }

    fn renders_own_focus(&self) -> bool {
        true
    }

    fn measure(
        &self,
        _node: &Value,
        _children: &[&Value],
        _constraints: Constraints,
        _ctx: &MeasureCtx<'_>,
        _measure_child: &mut dyn FnMut(&Value, Constraints) -> Option<Size>,
    ) -> Option<Size> {
        Some(Size {
            width: 0.0,
            height: 0.0,
        })
    }

    fn layout_children(
        &self,
        node: &Value,
        area: Rect,
        children: &[&Value],
        aspect: f32,
        _measure_ctx: &MeasureCtx<'_>,
        _layout_ctx: LayoutCtx,
        _measure_child: &mut dyn FnMut(&Value, Constraints) -> Option<Size>,
        build_child: &mut dyn FnMut(&Value, Rect, LayoutCtx) -> LayoutNode,
    ) -> Vec<LayoutNode> {
        if !value_is_open(node) {
            return vec![];
        }
        let frame = current_frame_viewport().unwrap_or(area);
        let popover_rect = popover_rect_for_value(node, frame, area);
        let (pad_x, pad_y) = match get_prop_num(node, "padding").map(f64_to_f32) {
            Some(pad) => (pad, pad / aspect.max(0.1)),
            None => (DEFAULT_PADDING_COLS, DEFAULT_PADDING_ROWS),
        };
        let inner = Rect {
            row: popover_rect.row + pad_y,
            col: popover_rect.col + pad_x,
            width: (popover_rect.width - pad_x * 2.0).max(0.0),
            height: (popover_rect.height - pad_y * 2.0).max(0.0),
        };
        children
            .first()
            .map(|child| build_child(child, inner, LayoutCtx::default()))
            .into_iter()
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn popover_above_opens_upward_from_anchor_when_space_available() {
        let frame = Rect {
            row: -30.0,
            col: 0.0,
            width: 120.0,
            height: 42.0,
        };
        let rect = compute_popover_rect(
            40.0,
            0.0,
            28.0,
            20.0,
            PopoverPlacement::Above,
            frame,
        );
        assert!((rect.col - 40.0).abs() < 0.001);
        assert!((rect.row - (-20.0)).abs() < 0.001);
        assert!((rect.width - 28.0).abs() < 0.001);
        assert!((rect.height - 20.0).abs() < 0.001);
    }

    #[test]
    fn popover_above_flips_below_or_clamps_in_short_frame() {
        let frame = Rect {
            row: 0.0,
            col: 0.0,
            width: 100.0,
            height: 12.0,
        };
        // Anchor near top of a short frame: height clamps to frame height and stays inside.
        let rect = compute_popover_rect(
            10.0,
            0.0,
            28.0,
            20.0,
            PopoverPlacement::Above,
            frame,
        );
        assert!((rect.col - 10.0).abs() < 0.001);
        assert!((rect.row - 0.0).abs() < 0.001);
        assert!((rect.height - 12.0).abs() < 0.001);
    }

    #[test]
    fn popover_flips_left_when_overflowing_right_edge() {
        let frame = Rect {
            row: -30.0,
            col: 0.0,
            width: 80.0,
            height: 42.0,
        };
        let rect = compute_popover_rect(
            70.0,
            0.0,
            28.0,
            20.0,
            PopoverPlacement::Above,
            frame,
        );
        assert!((rect.col - 42.0).abs() < 0.001);
        assert!((rect.row - (-20.0)).abs() < 0.001);
    }
}
