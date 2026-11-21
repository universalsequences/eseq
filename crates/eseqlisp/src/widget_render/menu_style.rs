//! Shared visual metrics and Metal primitives for popup menus.
//!
//! Dropdown menus and pointer-anchored context menus have different state and
//! placement policies, but their panel chrome and rows intentionally share this
//! style so the two renderers cannot drift apart.

/// Font size (points) for popup-menu rows — dropdown options and `menu-item`
/// labels alike. Popup rows are chrome, not tile content, so they deliberately
/// ignore the surrounding tile's inherited font size; an explicit `:font-size`
/// prop still overrides this.
pub(crate) const MENU_FONT_SIZE: f32 = 10.0;
pub(crate) const ROW_HEIGHT: f32 = 1.4;
pub(crate) const PANEL_PADDING_V: f32 = 0.15;
pub(crate) const TEXT_PADDING_H: f32 = 1.0;
pub(crate) const CORNER_RADIUS_PX: f32 = 20.0;
pub(crate) const APPROX_CHAR_WIDTH: f32 = 0.55;

use super::{GpuPrimitive, WidgetInstance, WidgetViewport, ndc_bounds};
use crate::backend::Color;
use crate::layout::Rect;

fn normalized_corner_radius(rect: Rect, viewport: WidgetViewport, radius_px: f32) -> f32 {
    // The shared shader's radius is normalized to half the primitive height.
    // A tiny positive value opts out of its historical pill default for rows
    // that are intentionally square.
    if radius_px <= 0.0 {
        return 0.001;
    }
    let px_h = (rect.height * viewport.cell_h).max(1.0);
    ((super::ui_design_px(radius_px) * 2.0) / px_h).clamp(0.001, 1.0)
}

fn shape_primitive(
    widget_type: &str,
    rect: Rect,
    color: Color,
    radius_px: f32,
    is_background: bool,
    viewport: WidgetViewport,
) -> GpuPrimitive {
    let (ndc_min, ndc_max) = ndc_bounds(rect, viewport);
    let px_w = rect.width * viewport.cell_w;
    let px_h = rect.height * viewport.cell_h;
    GpuPrimitive::WidgetInstance {
        widget_type: widget_type.to_string(),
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
            color_a: [color.r, color.g, color.b, color.a],
            color_b: [0.0; 4],
            color_c: [0.0; 4],
            color_d: [0.0; 4],
            corner_radius: normalized_corner_radius(rect, viewport, radius_px),
            pixel_aspect: if px_h > 0.0 { px_w / px_h } else { 1.0 },
        },
        is_background,
    }
}

pub(crate) fn rounded_rect_primitive(
    rect: Rect, color: Color, radius_px: f32, viewport: WidgetViewport,
) -> GpuPrimitive {
    shape_primitive("dropdown", rect, color, radius_px, true, viewport)
}

/// A soft drop shadow under a floating panel (modals, the command palette),
/// in the theme's `:modal-shadow`: stacked rounded rects, each a step wider
/// and carrying a share of its alpha, so the overlap darkens toward the
/// panel. Transparent draws nothing.
pub(crate) fn drop_shadow_primitives(
    panel: Rect, radius_px: f32, viewport: WidgetViewport,
) -> Vec<GpuPrimitive> {
    const LAYERS: usize = 8;
    const SPREAD_PX: f32 = 14.0;
    const DROP_PX: f32 = 4.0;
    let shadow = crate::theme::MODAL_SHADOW();
    if shadow.a <= 0.0 {
        return Vec::new();
    }
    let cell_w = viewport.cell_w.max(1.0);
    let cell_h = viewport.cell_h.max(1.0);
    let layer_color = Color::rgba(shadow.r, shadow.g, shadow.b, shadow.a / LAYERS as f32);
    (1..=LAYERS)
        .map(|layer| {
            let spread_px = SPREAD_PX * layer as f32 / LAYERS as f32;
            let rect = Rect {
                row: panel.row + (DROP_PX - spread_px) / cell_h,
                col: panel.col - spread_px / cell_w,
                width: panel.width + spread_px * 2.0 / cell_w,
                height: panel.height + spread_px * 2.0 / cell_h,
            };
            rounded_rect_primitive(rect, layer_color, radius_px + spread_px, viewport)
        })
        .collect()
}

pub(crate) fn emit_rounded_rect_overlay(
    rect: Rect, color: Color, radius_px: f32, viewport: WidgetViewport,
) {
    super::push_overlay_primitive(rounded_rect_primitive(rect, color, radius_px, viewport));
}

pub(crate) fn emit_panel_chrome(
    panel_rect: Rect,
    background: Color,
    border: Color,
    viewport: WidgetViewport,
) {
    for primitive in panel_chrome_primitives(panel_rect, background, border, CORNER_RADIUS_PX, viewport) {
        super::push_overlay_primitive(primitive);
    }
}

/// A popup panel's 1px border and fill, as primitives.
pub(crate) fn panel_chrome_primitives(
    panel_rect: Rect,
    background: Color,
    border: Color,
    radius_px: f32,
    viewport: WidgetViewport,
) -> [GpuPrimitive; 2] {
    let border_design_px = 1.0;
    let border_px = super::ui_design_px(border_design_px);
    let border_row = border_px / viewport.cell_h.max(1.0);
    let border_col = border_px / viewport.cell_w.max(1.0);
    let border_rect = Rect {
        row: panel_rect.row - border_row,
        col: panel_rect.col - border_col,
        width: panel_rect.width + border_col * 2.0,
        height: panel_rect.height + border_row * 2.0,
    };
    [
        rounded_rect_primitive(border_rect, border, radius_px + border_design_px, viewport),
        rounded_rect_primitive(panel_rect, background, radius_px, viewport),
    ]
}

/// Use the panel's vertical padding on both axes in framebuffer space. Cell
/// widths and heights differ, so equal cell counts would not be equal insets.
pub(crate) fn row_highlight_rect(row_rect: Rect, viewport: WidgetViewport) -> Rect {
    let inset = PANEL_PADDING_V * viewport.cell_h / viewport.cell_w.max(1.0);
    Rect {
        col: row_rect.col + inset,
        width: (row_rect.width - inset * 2.0).max(0.0),
        ..row_rect
    }
}

pub(crate) fn row_highlight_primitive(
    row_rect: Rect, color: Color, viewport: WidgetViewport,
) -> GpuPrimitive {
    // Concentric curves: the inner radius is the outer radius minus the gap.
    let inset_px = PANEL_PADDING_V * viewport.cell_h;
    let radius = (CORNER_RADIUS_PX - inset_px / super::ui_px_scale()).max(0.0);
    shape_primitive("dropdown", row_highlight_rect(row_rect, viewport), color, radius, true, viewport)
}

pub(crate) fn emit_row_highlight(row_rect: Rect, color: Color, viewport: WidgetViewport) {
    super::push_overlay_primitive(row_highlight_primitive(row_rect, color, viewport));
}

/// Same vector mark for dropdown selections and checked context-menu actions.
/// Menu fonts are point-sized; primitive bounds must use backing pixels.
pub(crate) fn checkmark_primitive(
    row_rect: Rect, font_size: f32, color: Color, viewport: WidgetViewport,
) -> GpuPrimitive {
    checkmark_primitive_at(row_rect, row_rect.col + TEXT_PADDING_H, font_size, color, viewport)
}

/// [`checkmark_primitive`] centered in a 1.5-column slot starting at `col`.
pub(crate) fn checkmark_primitive_at(
    row_rect: Rect, col: f32, font_size: f32, color: Color, viewport: WidgetViewport,
) -> GpuPrimitive {
    let height_px = super::ui_design_px(font_size * super::UI_DESIGN_REFERENCE_SCALE * 1.2);
    let width_px = height_px * 0.85;
    let width = width_px / viewport.cell_w.max(1.0);
    let height = height_px / viewport.cell_h.max(1.0);
    let rect = Rect {
        row: row_rect.row + (row_rect.height - height) * 0.5,
        col: col + (1.5 - width) * 0.5,
        width,
        height,
    };
    shape_primitive("dropdown-checkmark", rect, color, 0.0, false, viewport)
}

/// Columns a `menu-item`'s leading `:icon` reserves before its label.
pub(crate) const ICON_SLOT_COLS: f32 = 2.1;

/// A `menu-item`'s leading `:icon`: the shared `button-icon` glyph in its
/// stroke style, square in pixels and centered in an [`ICON_SLOT_COLS`] slot
/// starting at `col`.
pub(crate) fn icon_primitive(
    row_rect: Rect, col: f32, font_size: f32, icon: f32, color: Color, viewport: WidgetViewport,
) -> GpuPrimitive {
    let size_px = super::ui_design_px(font_size * super::UI_DESIGN_REFERENCE_SCALE * 1.35);
    let width = size_px / viewport.cell_w.max(1.0);
    let height = size_px / viewport.cell_h.max(1.0);
    let rect = Rect {
        row: row_rect.row + (row_rect.height - height) * 0.5,
        col: col + (ICON_SLOT_COLS - 0.5 - width) * 0.5,
        width,
        height,
    };
    let (ndc_min, ndc_max) = ndc_bounds(rect, viewport);
    let px_w = rect.width * viewport.cell_w;
    let px_h = rect.height * viewport.cell_h;
    GpuPrimitive::WidgetInstance {
        widget_type: "button-icon".to_string(),
        instance: WidgetInstance {
            ndc_min,
            ndc_max,
            value_t: icon,
            orientation: 0.0,
            itime: viewport.time_seconds,
            uniform_a: [0.0; 4],
            uniform_b: [0.0; 4],
            uniform_c: [0.0; 4],
            uniform_d: [0.0; 4],
            color_a: [color.r, color.g, color.b, color.a],
            color_b: [0.0; 4],
            color_c: [0.0; 4],
            color_d: [0.0; 4],
            corner_radius: 0.0,
            pixel_aspect: if px_h > 0.0 { px_w / px_h } else { 1.0 },
        },
        is_background: false,
    }
}

/// A left-aligned popup text run.
pub(crate) fn text_primitive(
    row: f32, col: f32, text: String, font_size: f32, fg: Color,
) -> super::GpuProportionalTextPrimitive {
    super::GpuProportionalTextPrimitive {
        row,
        col,
        align_width: 0.0,
        h_align: 0.0,
        text,
        font_size,
        scale: 1.0,
        fg,
        bg: Color::rgba(0.0, 0.0, 0.0, 0.0),
        face: crate::ui::glyph_atlas::TextFace::Regular,
        fade_width: 0.0,
    }
}

/// The recessed fill filterable dropdowns give their search field.
pub(crate) const RECESSED_FIELD_FILL: Color = Color { r: 0.0, g: 0.0, b: 0.0, a: 0.28 };

/// The round clear button at the right edge of a search `field`, `inset`
/// columns in: shared by the command palette and `:clearable` text inputs.
pub(crate) fn clear_button_rect(field: Rect, inset: f32, cell_w: f32, cell_h: f32) -> Rect {
    let height = field.height * 0.56;
    let width = height * cell_h / cell_w.max(1.0);
    Rect {
        row: field.row + (field.height - height) * 0.5,
        col: field.col + field.width - width - inset,
        width,
        height,
    }
}

/// A `fg` pill with a × cut out in the field's own `field_bg`.
pub(crate) fn clear_button_primitives(
    button: Rect, fg: Color, field_bg: Color, font_size: f32, viewport: WidgetViewport,
) -> [GpuPrimitive; 2] {
    [
        rounded_rect_primitive(button, fg.with_alpha(0.45), 100.0, viewport),
        GpuPrimitive::ProportionalText(super::GpuProportionalTextPrimitive {
            align_width: button.width,
            h_align: 0.5,
            ..text_primitive(button.row + (button.height - 1.0) * 0.5, button.col, "×".to_string(), font_size, field_bg)
        }),
    ]
}

/// A popup search field: a `fill`ed rounded field, an optional magnifier at
/// `icon_col`, then the input (or a dim placeholder) at `text_col` with a
/// caret — after the input, or before the placeholder when empty. Shared by
/// filterable dropdowns and the command palette.
pub(crate) fn search_field_primitives(
    field: Rect,
    fill: Color,
    radius_px: f32,
    icon_col: Option<f32>,
    text_col: f32,
    input: &str,
    placeholder: &str,
    font_size: f32,
    viewport: WidgetViewport,
) -> Vec<GpuPrimitive> {
    let mut prims = vec![rounded_rect_primitive(field, fill, radius_px, viewport)];
    if let Some(col) = icon_col {
        prims.push(magnifier_primitive(field, col, font_size, crate::theme::DIM(), viewport));
    }
    let text_row = field.row + (field.height - 1.0) * 0.5;
    let (shown, fg, shown_col, caret_col) = if input.is_empty() {
        (placeholder.to_string(), crate::theme::DIM(), text_col + 0.3, text_col)
    } else {
        let width = super::dropdown::render_text_width_cells(input, font_size, viewport.cell_w);
        (input.to_string(), crate::theme::FG(), text_col, text_col + width + 0.08)
    };
    prims.push(GpuPrimitive::ProportionalText(text_primitive(text_row, shown_col, shown, font_size, fg)));
    let inset = field.height * 0.2;
    prims.push(rounded_rect_primitive(
        Rect { row: field.row + inset, col: caret_col, width: 0.09, height: field.height - inset * 2.0 },
        crate::theme::FG(),
        1.0,
        viewport,
    ));
    prims
}

/// The search glyph at the left of a filterable dropdown's filter row,
/// sized to the row's font like [`checkmark_primitive`].
pub(crate) fn magnifier_primitive(
    row_rect: Rect, col: f32, font_size: f32, color: Color, viewport: WidgetViewport,
) -> GpuPrimitive {
    let size_px = super::ui_design_px(font_size * super::UI_DESIGN_REFERENCE_SCALE * 0.95);
    let width = size_px / viewport.cell_w.max(1.0);
    let height = size_px / viewport.cell_h.max(1.0);
    let rect = Rect {
        row: row_rect.row + (row_rect.height - height) * 0.5,
        col,
        width,
        height,
    };
    shape_primitive("dropdown-magnifier", rect, color, 0.0, false, viewport)
}

/// Marker prop stamped by the layout pass next to an *inherited* `font-size`
/// injection (see `ui::layout::build_layout_node`). Popup rows use it to tell
/// "the tile around me happens to use this font" apart from "the call site
/// explicitly asked for this font", which the raw pre-layout node the measure
/// pass sees can distinguish for free.
pub(crate) const INHERITED_FONT_SIZE_MARKER: &str = "_font-size-inherited";

/// Popup-row font size resolved from the raw widget node — the measure pass.
///
/// Measurement drives the panel width, so it MUST agree with
/// [`menu_font_size_from_props`], which the render pass uses for the draw call.
pub(crate) fn menu_font_size_from_node(node: &crate::vm::Value) -> f32 {
    crate::layout::get_prop_num(node, "font-size")
        .map(crate::layout::f64_to_f32)
        .filter(|size| size.is_finite() && *size > 0.0)
        .unwrap_or(MENU_FONT_SIZE)
}

/// Popup-row font size resolved from laid-out props — the render pass.
///
/// An inherited (injected) `font-size` is deliberately ignored so popup chrome
/// keeps one size everywhere; only an explicit `:font-size` at the call site
/// overrides. Must stay in lockstep with [`menu_font_size_from_node`].
pub(crate) fn menu_font_size_from_props(
    props: &std::collections::HashMap<String, crate::vm::Value>,
) -> f32 {
    if props.contains_key(INHERITED_FONT_SIZE_MARKER) {
        return MENU_FONT_SIZE;
    }
    let size = super::get_f32_prop(props, "font-size", MENU_FONT_SIZE);
    if size > 0.0 { size } else { MENU_FONT_SIZE }
}
