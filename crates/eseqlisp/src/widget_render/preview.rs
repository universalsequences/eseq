//! `(preview ...)` — GPU-resident offscreen buffer preview widget.
//!
//! Renders a cached offscreen texture of another buffer (`:extent :viewport` or
//! `:extent :content`), with optional live 120fps viewport indicator
//! (`:show-viewport true`) and direct native tile-scroll scrubbing
//! (`:interactive-scroll true`).

use std::cell::RefCell;
use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use crossterm::event::{KeyModifiers, MouseButton, MouseEventKind};

use crate::backend::{Cell, CellStyle, Color};
use crate::layout::{
    Constraints, LayoutNode, MeasureCtx, Rect, Size, f64_to_f32, get_prop_num, prop_is_keyword,
};
use crate::theme;
use crate::ui::offscreen_surface::{
    self, SurfaceExtent, SurfaceKey, SurfaceRefresh, SurfaceTarget, SurfaceViewportMetrics,
    cells_to_tenths, fitted_content_rect,
};
use crate::vm::Value;

use super::{
    CellBuffer, EventOutput, GpuImagePrimitive, GpuImageSource, GpuPrimitive, GpuRectPrimitive,
    ImageFit, MouseEventOutcome, WidgetDefinition, WidgetEvent, WidgetViewport,
};

pub struct PreviewWidget;

pub static PREVIEW_WIDGET: PreviewWidget = PreviewWidget;

#[derive(Clone, Copy, Debug)]
struct ScrubDragState {
    /// Offset from the viewport box's left/top edge in content cells when the
    /// user grabbed inside the existing viewport indicator; `None` means center
    /// the viewport on the pointer.
    grab_offset_col: Option<f32>,
    grab_offset_row: Option<f32>,
}

thread_local! {
    static SCRUB_DRAGS: RefCell<HashMap<u64, ScrubDragState>> = RefCell::new(HashMap::new());
}

fn prop_str<'a>(props: &'a HashMap<String, Value>, key: &str) -> Option<&'a str> {
    match props.get(key) {
        Some(Value::String(s)) if !s.is_empty() => Some(s.as_str()),
        _ => None,
    }
}

fn prop_truthy(props: &HashMap<String, Value>, key: &str) -> bool {
    match props.get(key) {
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => *n != 0.0,
        _ => false,
    }
}

fn prop_bool_default(props: &HashMap<String, Value>, key: &str, default: bool) -> bool {
    match props.get(key) {
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => *n != 0.0,
        _ => default,
    }
}

fn prop_f32(props: &HashMap<String, Value>, key: &str) -> Option<f32> {
    match props.get(key) {
        Some(Value::Number(n)) if n.is_finite() => Some(*n as f32),
        _ => None,
    }
}

fn parse_extent(props: &HashMap<String, Value>) -> SurfaceExtent {
    match props.get("extent") {
        Some(Value::Keyword(s)) | Some(Value::String(s)) if s == "content" => {
            SurfaceExtent::Content
        }
        _ => SurfaceExtent::Viewport,
    }
}

fn parse_extent_value(node: &Value) -> SurfaceExtent {
    if prop_is_keyword(node, "extent", "content") {
        SurfaceExtent::Content
    } else {
        SurfaceExtent::Viewport
    }
}

pub fn preview_refresh_mode(props: &HashMap<String, Value>) -> SurfaceRefresh {
    match props.get("refresh") {
        Some(Value::Keyword(s)) | Some(Value::String(s)) => match s.as_str() {
            "manual" => SurfaceRefresh::Manual,
            "live" => SurfaceRefresh::Live,
            _ => SurfaceRefresh::OnChange,
        },
        _ => SurfaceRefresh::OnChange,
    }
}

fn hash_lisp_value(value: &Value, hasher: &mut DefaultHasher) {
    match value {
        Value::Nil => 0u8.hash(hasher),
        Value::Bool(b) => {
            1u8.hash(hasher);
            b.hash(hasher);
        }
        Value::Number(n) => {
            2u8.hash(hasher);
            n.to_bits().hash(hasher);
        }
        Value::String(s) => {
            3u8.hash(hasher);
            s.hash(hasher);
        }
        Value::Keyword(k) => {
            4u8.hash(hasher);
            k.hash(hasher);
        }
        Value::Symbol(s) => {
            5u8.hash(hasher);
            s.hash(hasher);
        }
        Value::List(items) => {
            6u8.hash(hasher);
            items.len().hash(hasher);
            for item in items {
                hash_lisp_value(&item.borrow(), hasher);
            }
        }
        Value::Map(map) => {
            7u8.hash(hasher);
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            keys.len().hash(hasher);
            for key in keys {
                key.hash(hasher);
                if let Some(cell) = map.get(key) {
                    hash_lisp_value(&cell.borrow(), hasher);
                }
            }
        }
        _ => {
            8u8.hash(hasher);
        }
    }
}

pub fn preview_user_revision(props: &HashMap<String, Value>) -> u64 {
    let Some(value) = props.get("revision") else {
        return 0;
    };
    let mut hasher = DefaultHasher::new();
    hash_lisp_value(value, &mut hasher);
    hasher.finish()
}

pub fn preview_surface_key(props: &HashMap<String, Value>) -> Option<SurfaceKey> {
    let buffer = prop_str(props, "buffer")?.to_string();
    let extent = parse_extent(props);
    let layout_hint = match (prop_f32(props, "layout-width"), prop_f32(props, "layout-height")) {
        (Some(w), Some(h)) if w > 0.0 && h > 0.0 => Some(cells_to_tenths([w, h])),
        (Some(w), None) if w > 0.0 => Some(cells_to_tenths([w, 0.0])),
        (None, Some(h)) if h > 0.0 => Some(cells_to_tenths([0.0, h])),
        _ => None,
    };
    let omit_preview_hidden = prop_bool_default(props, "omit-preview-hidden", true);
    Some(SurfaceKey {
        target: SurfaceTarget::Buffer(buffer),
        extent,
        layout_hint_tenths: layout_hint,
        omit_preview_hidden,
    })
}

fn surface_key_from_value(node: &Value) -> Option<SurfaceKey> {
    let buffer = crate::layout::with_prop(node, "buffer", |v| match v {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        _ => None,
    })??;
    let extent = parse_extent_value(node);
    let lw = get_prop_num(node, "layout-width").map(f64_to_f32);
    let lh = get_prop_num(node, "layout-height").map(f64_to_f32);
    let layout_hint = match (lw, lh) {
        (Some(w), Some(h)) if w > 0.0 && h > 0.0 => Some(cells_to_tenths([w, h])),
        (Some(w), None) if w > 0.0 => Some(cells_to_tenths([w, 0.0])),
        (None, Some(h)) if h > 0.0 => Some(cells_to_tenths([0.0, h])),
        _ => None,
    };
    let omit_preview_hidden = crate::layout::with_prop(node, "omit-preview-hidden", |v| match v {
        Value::Bool(b) => *b,
        Value::Number(n) => *n != 0.0,
        _ => true,
    })
    .unwrap_or(true);
    Some(SurfaceKey {
        target: SurfaceTarget::Buffer(buffer),
        extent,
        layout_hint_tenths: layout_hint,
        omit_preview_hidden,
    })
}

pub fn preview_shows_viewport(props: &HashMap<String, Value>) -> bool {
    prop_truthy(props, "show-viewport")
}

fn preview_interactive_scroll(props: &HashMap<String, Value>) -> bool {
    prop_truthy(props, "interactive-scroll")
}

fn preview_fit(props: &HashMap<String, Value>) -> ImageFit {
    match props.get("fit") {
        Some(Value::Keyword(s)) | Some(Value::String(s)) => match s.as_str() {
            "cover" => ImageFit::Cover,
            "stretch" => ImageFit::Stretch,
            _ => ImageFit::Contain,
        },
        _ => ImageFit::Contain,
    }
}

fn preview_opacity(props: &HashMap<String, Value>) -> f32 {
    prop_f32(props, "opacity").unwrap_or(1.0).clamp(0.0, 1.0)
}

fn preview_radius_px(props: &HashMap<String, Value>) -> f32 {
    prop_f32(props, "corner-radius")
        .or_else(|| prop_f32(props, "radius"))
        .unwrap_or(0.0)
        .max(0.0)
}

fn resolve_optional_color(props: &HashMap<String, Value>, key: &str) -> Option<Color> {
    let val = props.get(key)?;
    match val {
        Value::Nil => None,
        _ => theme::parse_color_value(val),
    }
}

fn preview_bg_color(props: &HashMap<String, Value>) -> Option<Color> {
    resolve_optional_color(props, "bg").or_else(|| resolve_optional_color(props, "background-color"))
}

fn preview_viewport_color(props: &HashMap<String, Value>) -> Color {
    resolve_optional_color(props, "viewport-color").unwrap_or_else(theme::ACCENT)
}

fn hide_viewport_when_fits(props: &HashMap<String, Value>) -> bool {
    matches!(
        props.get("viewport-when-fits"),
        Some(Value::Keyword(s)) | Some(Value::String(s)) if s == "hide"
    )
}

fn resolved_pixel_aspect(
    key: &SurfaceKey,
    cell_pixel_aspect: f32,
    fallback_aspect: f32,
) -> f32 {
    if let Some([cols, rows]) = offscreen_surface::surface_scene_cells(key)
        && cols > 0.01
        && rows > 0.01
    {
        return (cols * cell_pixel_aspect) / rows;
    }
    if let Some(buf) = key.target.buffer_name()
        && let Some(metrics) = offscreen_surface::buffer_metrics(buf)
    {
        let (w, h) = match key.extent {
            SurfaceExtent::Content => (metrics.content_width, metrics.content_height),
            SurfaceExtent::Viewport => (metrics.viewport_width, metrics.viewport_height),
        };
        if w > 0.01 && h > 0.01 {
            return (w * cell_pixel_aspect) / h;
        }
    }
    if let Some([wt, ht]) = key.layout_hint_tenths
        && wt > 0
        && ht > 0
    {
        return (wt as f32 * cell_pixel_aspect) / ht as f32;
    }
    fallback_aspect.max(0.05)
}

/// Compute `(u, v)` normalized coordinates inside the fitted content rect for a
/// Convert tile-content pointer position `(local_col, local_row)` into
/// normalized `(u, v)` inside the fitted image rect and target buffer content
/// cell coordinates `(content_col, content_row)`.
fn pointer_uv_and_content(
    node: &LayoutNode,
    key: &SurfaceKey,
    metrics: Option<SurfaceViewportMetrics>,
    local_col: f32,
    local_row: f32,
    cell_w: f32,
    cell_h: f32,
) -> (f32, f32, f32, f32) {
    let cell_w = cell_w.max(1.0);
    let cell_h = cell_h.max(1.0);
    let cell_pixel_aspect = cell_w / cell_h;
    let src_aspect = resolved_pixel_aspect(
        key,
        cell_pixel_aspect,
        prop_f32(&node.props, "aspect").unwrap_or(16.0 / 9.0),
    );
    let fitted = fitted_content_rect(node.rect, src_aspect, preview_fit(&node.props), cell_w, cell_h);
    let content_row_pos = super::scroll::event_content_row(local_row);
    let u = if fitted.width > 0.001 {
        ((local_col - fitted.col) / fitted.width).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let v = if fitted.height > 0.001 {
        ((content_row_pos - fitted.row) / fitted.height).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let (content_w, content_h) = metrics
        .map(|m| (m.content_width.max(m.viewport_width), m.content_height.max(m.viewport_height)))
        .or_else(|| offscreen_surface::surface_scene_cells(key).map(|c| (c[0], c[1])))
        .unwrap_or((0.0, 0.0));
    (u, v, u * content_w, v * content_h)
}

fn build_preview_event_value(
    kind: &str,
    modifiers: KeyModifiers,
    node: &LayoutNode,
    local_col: f32,
    local_row: f32,
    cell_w: f32,
    cell_h: f32,
) -> Value {
    let base = super::pointer_event_info(kind, modifiers, node, local_col, local_row);
    let Value::Map(mut map) = base else {
        return base;
    };
    if let Some(key) = preview_surface_key(&node.props)
        && let Some(buf) = key.target.buffer_name()
    {
        let metrics = offscreen_surface::buffer_metrics(buf);
        let (u, v, content_col, content_row) =
            pointer_uv_and_content(node, &key, metrics, local_col, local_row, cell_w, cell_h);
        map.insert(
            "buffer".to_string(),
            Rc::new(RefCell::new(Value::String(buf.to_string()))),
        );
        map.insert("u".to_string(), Rc::new(RefCell::new(Value::Number(u as f64))));
        map.insert("v".to_string(), Rc::new(RefCell::new(Value::Number(v as f64))));
        map.insert(
            "content-col".to_string(),
            Rc::new(RefCell::new(Value::Number(content_col as f64))),
        );
        map.insert(
            "content-row".to_string(),
            Rc::new(RefCell::new(Value::Number(content_row as f64))),
        );
    }
    Value::Map(map)
}

fn apply_interactive_scrub(
    node: &LayoutNode,
    is_press: bool,
    local_col: f32,
    local_row: f32,
    cell_w: f32,
    cell_h: f32,
) -> bool {
    let Some(key) = preview_surface_key(&node.props) else {
        return false;
    };
    let Some(buf) = key.target.buffer_name() else {
        return false;
    };
    let Some(metrics) = offscreen_surface::buffer_metrics(buf) else {
        return false;
    };
    let max_left = metrics.max_scroll_left();
    let max_top = metrics.max_scroll_top();
    if max_left <= 0.001 && max_top <= 0.001 {
        return false;
    }
    let (_u, _v, content_col, content_row) =
        pointer_uv_and_content(node, &key, Some(metrics), local_col, local_row, cell_w, cell_h);

    let drag_state = if is_press {
        let inside_x = content_col >= metrics.scroll_left
            && content_col <= metrics.scroll_left + metrics.viewport_width;
        let inside_y = content_row >= metrics.scroll_top
            && content_row <= metrics.scroll_top + metrics.viewport_height;
        let state = ScrubDragState {
            grab_offset_col: (inside_x && max_left > 0.001)
                .then_some(content_col - metrics.scroll_left),
            grab_offset_row: (inside_y && max_top > 0.001)
                .then_some(content_row - metrics.scroll_top),
        };
        SCRUB_DRAGS.with(|map| map.borrow_mut().insert(node.widget_id, state));
        state
    } else {
        SCRUB_DRAGS.with(|map| {
            map.borrow().get(&node.widget_id).copied().unwrap_or(ScrubDragState {
                grab_offset_col: None,
                grab_offset_row: None,
            })
        })
    };

    let target_left = (max_left > 0.001).then(|| {
        let raw = match drag_state.grab_offset_col {
            Some(offset) => content_col - offset,
            None => content_col - metrics.viewport_width * 0.5,
        };
        raw.clamp(0.0, max_left)
    });
    let target_top = (max_top > 0.001).then(|| {
        let raw = match drag_state.grab_offset_row {
            Some(offset) => content_row - offset,
            None => content_row - metrics.viewport_height * 0.5,
        };
        raw.clamp(0.0, max_top)
    });
    if target_left.is_some() || target_top.is_some() {
        offscreen_surface::queue_tile_scroll(buf.to_string(), target_left, target_top);
        true
    } else {
        false
    }
}

impl WidgetDefinition for PreviewWidget {
    fn names(&self) -> &'static [&'static str] {
        &["preview"]
    }

    fn doc(&self) -> &'static str {
        "GPU-resident offscreen preview of another buffer. Pass the buffer name as \
the first argument or via :buffer. :extent is :viewport (default, current tile \
viewport and scroll) or :content (full laid-out content with scroll = 0). \
:fit is :contain (default), :cover, or :stretch. :refresh is :on-change (default, \
re-captures only on structural/layout/text/theme/:revision changes), :manual, or :live. \
With :show-viewport true, draws the live tile viewport frame at 120fps without Lisp \
re-evaluation; with :interactive-scroll true, dragging scrubs the target tile's native \
scroll directly. Example: (preview \"*fx*\" :extent :content :height 1.8 :max-width 40 \
:show-viewport true :interactive-scroll true)"
    }

    fn completion_props(&self) -> &'static [&'static str] {
        &[
            "buffer",
            "extent",
            "refresh",
            "revision",
            "width",
            "height",
            "min-width",
            "max-width",
            "min-height",
            "max-height",
            "layout-width",
            "layout-height",
            "aspect",
            "fit",
            "omit-preview-hidden",
            "corner-radius",
            "radius",
            "opacity",
            "bg",
            "background-color",
            "show-viewport",
            "interactive-scroll",
            "viewport-when-fits",
            "viewport-color",
            "viewport-border-width",
            "on-click",
            "on-mouse-down",
            "on-drag",
            "on-mouse-up",
            "on-right-click",
        ]
    }

    fn size_affecting_props(&self) -> &'static [&'static str] {
        &[
            "buffer",
            "extent",
            "width",
            "height",
            "min-width",
            "max-width",
            "min-height",
            "max-height",
            "layout-width",
            "layout-height",
            "aspect",
        ]
    }

    fn captures_drag(&self) -> bool {
        true
    }

    fn unclamped_drag(&self) -> bool {
        true
    }

    fn measure(
        &self,
        node: &Value,
        _children: &[&Value],
        constraints: Constraints,
        ctx: &MeasureCtx<'_>,
        _measure_child: &mut dyn FnMut(&Value, Constraints) -> Option<Size>,
    ) -> Option<Size> {
        let cell_pixel_aspect = if ctx.cell_h > 0.0 && ctx.cell_w > 0.0 {
            ctx.cell_w / ctx.cell_h
        } else {
            offscreen_surface::cell_aspect()
        };
        let fallback_aspect = get_prop_num(node, "aspect")
            .map(f64_to_f32)
            .filter(|v| *v > 0.0)
            .unwrap_or(16.0 / 9.0);
        let pixel_aspect = surface_key_from_value(node)
            .map(|key| resolved_pixel_aspect(&key, cell_pixel_aspect, fallback_aspect))
            .unwrap_or(fallback_aspect);

        let min_w = get_prop_num(node, "min-width").map(f64_to_f32).unwrap_or(0.0).max(0.0);
        let max_w = get_prop_num(node, "max-width")
            .map(f64_to_f32)
            .filter(|v| *v > 0.0)
            .unwrap_or(f32::INFINITY);
        let min_h = get_prop_num(node, "min-height").map(f64_to_f32).unwrap_or(0.0).max(0.0);
        let max_h = get_prop_num(node, "max-height")
            .map(f64_to_f32)
            .filter(|v| *v > 0.0)
            .unwrap_or(f32::INFINITY);

        let explicit_w = if prop_is_keyword(node, "width", "fill") && constraints.max_width.is_finite() {
            Some(constraints.max_width)
        } else {
            get_prop_num(node, "width").map(f64_to_f32)
        };
        let explicit_h = if prop_is_keyword(node, "height", "fill") && constraints.max_height.is_finite() {
            Some(constraints.max_height)
        } else {
            get_prop_num(node, "height").map(f64_to_f32)
        };

        let (width, height) = match (explicit_w, explicit_h) {
            (Some(w), Some(h)) => (w.clamp(min_w, max_w), h.clamp(min_h, max_h)),
            (None, Some(h)) => {
                let h = h.clamp(min_h, max_h);
                let w = (h * pixel_aspect / cell_pixel_aspect.max(0.05)).clamp(min_w, max_w);
                (w, h)
            }
            (Some(w), None) => {
                let w = w.clamp(min_w, max_w);
                let h = (w / pixel_aspect.max(0.05) * cell_pixel_aspect).clamp(min_h, max_h);
                (w, h)
            }
            (None, None) => {
                let w = 24.0_f32.clamp(min_w, max_w);
                let h = (w / pixel_aspect.max(0.05) * cell_pixel_aspect).clamp(min_h, max_h);
                (w, h)
            }
        };

        Some(Size {
            width: width.max(0.0),
            height: height.max(0.0),
        })
    }

    fn tui_render(&self, props: &HashMap<String, Value>, rect: Rect, buf: &mut CellBuffer) {
        let Some(buffer_name) = prop_str(props, "buffer") else {
            return;
        };
        let fg = Color::rgba(0.65, 0.7, 0.78, 1.0);
        let label = format!("[{buffer_name}]");
        for (idx, ch) in label
            .chars()
            .take(rect.width.max(0.0).round() as usize)
            .enumerate()
        {
            buf.set(
                rect.row.round() as u16,
                rect.col.round() as u16 + idx as u16,
                Cell {
                    ch,
                    style: CellStyle {
                        fg,
                        bg: None,
                        bold: false,
                    },
                },
            );
        }
    }

    fn build_primitives(
        &self,
        _widget_type: &str,
        node: &LayoutNode,
        viewport: WidgetViewport,
    ) -> Vec<GpuPrimitive> {
        let Some(key) = preview_surface_key(&node.props) else {
            return Vec::new();
        };
        if node.rect.width <= 0.0 || node.rect.height <= 0.0 {
            return Vec::new();
        }

        let mut prims = Vec::new();
        if let Some(bg) = preview_bg_color(&node.props) {
            // Draw fallback/letterbox background in an earlier Z-layer so it
            // sits behind the image (within a single Z-layer, Rects draw after Images).
            prims.push(GpuPrimitive::ZLayer {
                z_index: -1,
                primitive: Box::new(GpuPrimitive::Rect(GpuRectPrimitive {
                    rect: node.rect,
                    color: bg,
                })),
            });
        }

        prims.push(GpuPrimitive::Image(GpuImagePrimitive {
            widget_id: node.widget_id,
            rect: node.rect,
            source: GpuImageSource::OffscreenSurface(key.clone()),
            fit: preview_fit(&node.props),
            radius_px: super::ui_design_px(preview_radius_px(&node.props)),
            opacity: preview_opacity(&node.props),
            rotation: 0.0,
            rotation_speed: 0.0,
            clip_circle: false,
        }));

        if preview_shows_viewport(&node.props)
            && let Some(buf) = key.target.buffer_name()
            && let Some(metrics) = offscreen_surface::buffer_metrics(buf)
        {
            let content_w = metrics.content_width.max(metrics.viewport_width);
            let content_h = metrics.content_height.max(metrics.viewport_height);
            let fits_entirely =
                metrics.max_scroll_left() <= 0.01 && metrics.max_scroll_top() <= 0.01;
            if content_w > 0.01
                && content_h > 0.01
                && !(fits_entirely && hide_viewport_when_fits(&node.props))
            {
                let cell_w = viewport.cell_w.max(1.0);
                let cell_h = viewport.cell_h.max(1.0);
                let src_aspect = resolved_pixel_aspect(
                    &key,
                    cell_w / cell_h,
                    prop_f32(&node.props, "aspect").unwrap_or(16.0 / 9.0),
                );
                let fitted =
                    fitted_content_rect(node.rect, src_aspect, preview_fit(&node.props), cell_w, cell_h);

                let vx0 = (metrics.scroll_left / content_w).clamp(0.0, 1.0);
                let vx1 = ((metrics.scroll_left + metrics.viewport_width) / content_w).clamp(vx0, 1.0);
                let vy0 = (metrics.scroll_top / content_h).clamp(0.0, 1.0);
                let vy1 = ((metrics.scroll_top + metrics.viewport_height) / content_h).clamp(vy0, 1.0);

                let vr = Rect {
                    col: fitted.col + vx0 * fitted.width,
                    row: fitted.row + vy0 * fitted.height,
                    width: ((vx1 - vx0) * fitted.width).max(2.0 / cell_w),
                    height: ((vy1 - vy0) * fitted.height).max(2.0 / cell_h),
                };

                let border_px = super::ui_design_px(
                    prop_f32(&node.props, "viewport-border-width").unwrap_or(2.0).max(1.0),
                );
                let bx = (border_px / cell_w).min(vr.width * 0.5);
                let by = (border_px / cell_h).min(vr.height * 0.5);
                let color = preview_viewport_color(&node.props);

                // Top, bottom, left, right border bars drawn above the image.
                prims.push(GpuPrimitive::ForegroundRect(GpuRectPrimitive {
                    rect: Rect { col: vr.col, row: vr.row, width: vr.width, height: by },
                    color,
                }));
                prims.push(GpuPrimitive::ForegroundRect(GpuRectPrimitive {
                    rect: Rect {
                        col: vr.col,
                        row: vr.row + vr.height - by,
                        width: vr.width,
                        height: by,
                    },
                    color,
                }));
                prims.push(GpuPrimitive::ForegroundRect(GpuRectPrimitive {
                    rect: Rect {
                        col: vr.col,
                        row: vr.row + by,
                        width: bx,
                        height: (vr.height - 2.0 * by).max(0.0),
                    },
                    color,
                }));
                prims.push(GpuPrimitive::ForegroundRect(GpuRectPrimitive {
                    rect: Rect {
                        col: vr.col + vr.width - bx,
                        row: vr.row + by,
                        width: bx,
                        height: (vr.height - 2.0 * by).max(0.0),
                    },
                    color,
                }));
            }
        }

        prims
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
        cell_w: f32,
        cell_h: f32,
    ) -> MouseEventOutcome {
        let interactive = preview_interactive_scroll(&node.props);
        match mouse_kind {
            MouseEventKind::Down(MouseButton::Right) => {
                if node.props.contains_key("on-right-click") {
                    return MouseEventOutcome::Dispatch(WidgetEvent::Custom(
                        build_preview_event_value(
                            "right-click", modifiers, node, local_col, local_row, cell_w, cell_h,
                        ),
                    ));
                }
            }
            MouseEventKind::Down(MouseButton::Left) => {
                let scrubbed =
                    interactive && apply_interactive_scrub(node, true, local_col, local_row, cell_w, cell_h);
                if node.props.contains_key("on-mouse-down") {
                    return MouseEventOutcome::Dispatch(WidgetEvent::Custom(
                        build_preview_event_value(
                            "down", modifiers, node, local_col, local_row, cell_w, cell_h,
                        ),
                    ));
                }
                if node.props.contains_key("on-click") {
                    return MouseEventOutcome::Dispatch(WidgetEvent::Custom(
                        build_preview_event_value(
                            "click", modifiers, node, local_col, local_row, cell_w, cell_h,
                        ),
                    ));
                }
                if scrubbed {
                    return MouseEventOutcome::Consume;
                }
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                let scrubbed =
                    interactive && apply_interactive_scrub(node, false, local_col, local_row, cell_w, cell_h);
                if node.props.contains_key("on-drag") {
                    return MouseEventOutcome::Dispatch(WidgetEvent::Custom(
                        build_preview_event_value(
                            "drag", modifiers, node, local_col, local_row, cell_w, cell_h,
                        ),
                    ));
                }
                if scrubbed {
                    return MouseEventOutcome::Consume;
                }
            }
            MouseEventKind::Up(MouseButton::Left) => {
                SCRUB_DRAGS.with(|map| map.borrow_mut().remove(&node.widget_id));
                if node.props.contains_key("on-mouse-up") {
                    return MouseEventOutcome::Dispatch(WidgetEvent::Custom(
                        build_preview_event_value(
                            "up", modifiers, node, local_col, local_row, cell_w, cell_h,
                        ),
                    ));
                }
                if interactive {
                    return MouseEventOutcome::Consume;
                }
            }
            _ => {}
        }
        MouseEventOutcome::Ignore
    }

    fn handle_event(&self, node: &LayoutNode, event: WidgetEvent) -> Option<EventOutput> {
        let WidgetEvent::Custom(payload) = event else {
            return None;
        };
        let kind = match &payload {
            Value::Map(map) => match map
                .get("phase")
                .or_else(|| map.get("type"))
                .map(|v| v.borrow().clone())
            {
                Some(Value::Keyword(k)) | Some(Value::String(k)) => k,
                _ => return None,
            },
            _ => return None,
        };
        let prop_name = match kind.as_str() {
            "down" => "on-mouse-down",
            "click" => "on-click",
            "drag" => "on-drag",
            "up" => "on-mouse-up",
            "right-click" => "on-right-click",
            _ => return None,
        };
        let callback = node.props.get(prop_name)?.clone();
        Some(EventOutput {
            callback,
            args: vec![payload],
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::offscreen_surface;

    #[test]
    fn preview_measures_elastic_width_from_height_and_content_aspect() {
        offscreen_surface::reset_live_surface_registry_for_tests();
        let key = SurfaceKey {
            target: SurfaceTarget::Buffer("*fx*".to_string()),
            extent: SurfaceExtent::Content,
            layout_hint_tenths: None,
            omit_preview_hidden: true,
        };
        // Content is 160x20 cells; at cell aspect 0.5 (10x20px), pixel aspect is 4.0.
        // At height = 2.0 cells, elastic width = 2.0 * 4.0 / 0.5 = 16.0 cells.
        offscreen_surface::publish_surface_scene_cells(&key, [160.0, 20.0]);

        let node = crate::widgets::build_widget(
            "preview",
            vec![
                Value::String("*fx*".to_string()),
                Value::Keyword("extent".to_string()),
                Value::Keyword("content".to_string()),
                Value::Keyword("height".to_string()),
                Value::Number(2.0),
                Value::Keyword("max-width".to_string()),
                Value::Number(40.0),
            ],
        );
        let ctx = MeasureCtx {
            cell_w: 10.0,
            cell_h: 20.0,
            text_measurer: None,
            inherited_font_size: 12.0,
        };
        let unbounded = Constraints {
            min_width: 0.0,
            max_width: f32::INFINITY,
            min_height: 0.0,
            max_height: f32::INFINITY,
            aspect: 0.5,
        };
        let size = PREVIEW_WIDGET
            .measure(&node, &[], unbounded, &ctx, &mut |_, _| None)
            .expect("measured");
        assert!((size.width - 16.0).abs() < 1e-3, "got {}", size.width);
        assert!((size.height - 2.0).abs() < 1e-3);

        // When content is super wide, max-width clamps cleanly.
        offscreen_surface::publish_surface_scene_cells(&key, [800.0, 20.0]);
        let clamped = PREVIEW_WIDGET
            .measure(&node, &[], unbounded, &ctx, &mut |_, _| None)
            .expect("measured");
        assert!((clamped.width - 40.0).abs() < 1e-3);
        assert!((clamped.height - 2.0).abs() < 1e-3);
    }

    #[test]
    fn preview_interactive_scrub_queues_tile_scroll_on_click_and_drag() {
        offscreen_surface::reset_live_surface_registry_for_tests();
        offscreen_surface::publish_buffer_metrics(
            "*fx*",
            SurfaceViewportMetrics {
                mounted: true,
                scroll_left: 0.0,
                scroll_top: 0.0,
                viewport_width: 40.0,
                viewport_height: 20.0,
                content_width: 200.0,
                content_height: 20.0,
            },
        );
        let mut props = HashMap::new();
        props.insert("buffer".to_string(), Value::String("*fx*".to_string()));
        props.insert("extent".to_string(), Value::Keyword("content".to_string()));
        props.insert("interactive-scroll".to_string(), Value::Bool(true));
        props.insert("fit".to_string(), Value::Keyword("stretch".to_string()));
        let node = LayoutNode {
            widget_id: 42,
            stable_widget_id: None,
            subtree_root_id: None,
            parent_subtree_root_id: None,
            stable_key: None,
            widget_type: "preview".to_string(),
            rect: Rect { col: 150.0, row: 40.0, width: 40.0, height: 2.0 },
            props,
            children: Vec::new(),
            focusable: false,
            animation: Default::default(),
        };
        // Clicking at the widget's midpoint in tile-content coordinates
        // (col = 150 + 20 = 170 => u = 0.5 => content_col = 100) centers the
        // 40-cell viewport at scroll_left = 80 (not clamped to the end!).
        let outcome = PREVIEW_WIDGET.mouse_event(
            &node,
            MouseEventKind::Down(MouseButton::Left),
            170.0,
            41.0,
            None,
            None,
            KeyModifiers::NONE,
            10.0,
            20.0,
        );
        assert!(matches!(outcome, MouseEventOutcome::Consume));
        let queued = offscreen_surface::take_pending_tile_scrolls();
        assert_eq!(queued.len(), 1);
        assert_eq!(queued[0].buffer_name, "*fx*");
        assert!((queued[0].left.unwrap() - 80.0).abs() < 1e-2);
        assert!(queued[0].top.is_none());

        // Clicking near the left edge (col = 150 + 4 = 154 => u = 0.1 => content_col = 20)
        // centers the 40-cell viewport at scroll_left = 0.
        let outcome2 = PREVIEW_WIDGET.mouse_event(
            &node,
            MouseEventKind::Down(MouseButton::Left),
            154.0,
            41.0,
            None,
            None,
            KeyModifiers::NONE,
            10.0,
            20.0,
        );
        assert!(matches!(outcome2, MouseEventOutcome::Consume));
        let queued2 = offscreen_surface::take_pending_tile_scrolls();
        assert_eq!(queued2.len(), 1);
        assert!((queued2[0].left.unwrap() - 0.0).abs() < 1e-2);
    }
}
