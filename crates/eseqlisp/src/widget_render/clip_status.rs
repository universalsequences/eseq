//! Ableton-style track clip playback status beside the mixer clip-stop button.
//!
//! Renders:
//! - Optional dimmed active pattern / rack-clip number (`:pattern-number`,
//!   hidden when <= 0) left-aligned beside the stop button,
//! - Session clip progress (`[passes] [pie] [length]`) while `:beats > 0`, or
//! - Mini arrangement timeline with clip spans, bar notches, and a live
//!   playhead when `:beats <= 0`, `:latched` is false, and `:spans` is
//!   non-empty, or
//! - Just the dimmed pattern number (or empty space when none) otherwise.
//!
//! Every playback-varying input (`:beats`, `:phase`, `:passes`, `:looping`,
//! `:latched`, `:pos`, `:playing`, `:pattern-number`) is bindable via `#'`
//! refs, so play/stop transitions, steady-state playback, loop-pass wraps, and
//! pattern switches repaint only this widget without re-evaluating Lisp or
//! triggering a layout pass.

use std::collections::HashMap;

use crossterm::event::{KeyModifiers, MouseButton, MouseEventKind};

use super::{
    CellBuffer, EventOutput, GpuPrimitive, GpuProportionalTextPrimitive, GpuRectPrimitive,
    MouseEventOutcome, WidgetDefinition, WidgetEvent, WidgetViewport, get_bool_prop, get_f32_prop,
    resolve_named_color, stroke::ShadedMesh, styled_cell, with_render_text_measurer,
};
use crate::backend::Color;
use crate::layout::{
    Constraints, LayoutNode, MeasureCtx, Rect, Size, f64_to_f32, get_prop_num, prop_is_keyword,
};
use crate::theme;
use crate::ui::glyph_atlas::TextFace;
use crate::vm::Value;

pub struct ClipStatusWidget;
pub static CLIP_STATUS_WIDGET: ClipStatusWidget = ClipStatusWidget;

fn parse_spans(props: &HashMap<String, Value>) -> Vec<(f32, f32)> {
    let Some(Value::List(items)) = props.get("spans") else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(items.len() / 2);
    let mut i = 0;
    while i + 1 < items.len() && out.len() < 64 {
        let s0 = match &*items[i].borrow() {
            Value::Number(n) => (*n as f32).clamp(0.0, 1.0),
            _ => 0.0,
        };
        let s1 = match &*items[i + 1].borrow() {
            Value::Number(n) => (*n as f32).clamp(0.0, 1.0),
            _ => 0.0,
        };
        if s1 > s0 {
            out.push((s0, s1));
        }
        i += 2;
    }
    out
}

fn has_spans(props: &HashMap<String, Value>) -> bool {
    matches!(props.get("spans"), Some(Value::List(items)) if items.len() >= 2)
}

fn format_clip_length(beats: f32) -> String {
    let whole = beats.max(0.0).round() as u32;
    let bars = whole / 4;
    let rest = whole % 4;
    if rest == 0 {
        format!("{bars}")
    } else {
        format!("{bars}.{rest}")
    }
}

fn track_rgb(props: &HashMap<String, Value>) -> (f32, f32, f32) {
    (
        get_f32_prop(props, "cr", 0.5).clamp(0.0, 1.0),
        get_f32_prop(props, "cg", 0.5).clamp(0.0, 1.0),
        get_f32_prop(props, "cb", 0.5).clamp(0.0, 1.0),
    )
}

fn showing_session_progress(props: &HashMap<String, Value>) -> bool {
    get_f32_prop(props, "beats", 0.0) > 0.0
}

fn showing_arrangement_strip(props: &HashMap<String, Value>) -> bool {
    !showing_session_progress(props)
        && !get_bool_prop(props, "latched", false)
        && has_spans(props)
}

fn pattern_number_text(props: &HashMap<String, Value>) -> Option<String> {
    let n = get_f32_prop(props, "pattern-number", 0.0);
    if n.is_finite() && n >= 1.0 {
        Some(format!("{}", n.round() as u32))
    } else {
        None
    }
}

fn measure_text_cells(text: &str, font_size: f32, cell_w: f32) -> f32 {
    with_render_text_measurer(|m| m.measure_text_face_px(text, font_size, TextFace::Regular) / cell_w)
        .unwrap_or_else(|| text.chars().count() as f32 * 0.65)
}

fn build_pattern_number_primitive(
    node: &LayoutNode,
    viewport: WidgetViewport,
    text: String,
    gap_cells: f32,
) -> (GpuPrimitive, f32) {
    let font_size = get_f32_prop(&node.props, "font-size", 10.5);
    let pat_fg = resolve_named_color(&node.props, "pattern-color", theme::DIM());
    let bg = theme::BG();
    let cell_w = viewport.cell_w.max(1.0);
    let pat_w = measure_text_cells(&text, font_size, cell_w);
    let pat_col = node.rect.col + gap_cells.max(0.25);
    let text_row = node.rect.row + (node.rect.height - 1.0) * 0.5;
    let prim = GpuPrimitive::ProportionalText(GpuProportionalTextPrimitive {
        row: text_row,
        col: pat_col,
        align_width: pat_w,
        h_align: 0.0,
        text,
        font_size,
        scale: 1.0,
        fg: pat_fg,
        bg,
        face: TextFace::Regular,
        fade_width: 0.0,
    });
    (prim, pat_col + pat_w)
}

fn build_session_progress_primitives(
    node: &LayoutNode,
    viewport: WidgetViewport,
) -> Vec<GpuPrimitive> {
    let beats = get_f32_prop(&node.props, "beats", 0.0);
    if !(beats > 0.0) || node.rect.width <= 0.0 || node.rect.height <= 0.0 {
        return Vec::new();
    }
    let phase = get_f32_prop(&node.props, "phase", 0.0).clamp(0.0, 1.0);
    let passes = get_f32_prop(&node.props, "passes", 0.0).max(0.0).floor() as u32;
    let looping = get_bool_prop(&node.props, "looping", true);
    let (cr, cg, cb) = track_rgb(&node.props);
    let font_size = get_f32_prop(&node.props, "font-size", 10.5);
    let fg = resolve_named_color(&node.props, "color", theme::WIDGET_LABEL_FG());
    let bg = theme::BG();
    let cell_w = viewport.cell_w.max(1.0);
    let cell_h = viewport.cell_h.max(1.0);

    // Match the previous `clip-progress-pie` visual scale: height 0.8 * row,
    // disc radius 0.8 of half that height (= 0.32 * row height in pixels).
    let pie_h_px = node.rect.height * 0.8 * cell_h;
    let pie_w_px = (get_f32_prop(&node.props, "pie-width", 1.6) * cell_w).max(1.0);
    let radius_px = (0.4 * pie_h_px.min(pie_w_px)).max(1.5);
    let pie_diam_cells = (radius_px * 2.0) / cell_w;
    let gap_cells = get_f32_prop(&node.props, "gap", 0.3).max(0.0);

    let pass_text = looping.then(|| format!("{}", passes + 1));
    let len_text = format_clip_length(beats);
    let pass_w = pass_text
        .as_deref()
        .map_or(0.0, |t| measure_text_cells(t, font_size, cell_w));
    let len_w = measure_text_cells(&len_text, font_size, cell_w);

    let total_w = if pass_text.is_some() {
        pass_w + gap_cells + pie_diam_cells + gap_cells + len_w
    } else {
        pie_diam_cells + gap_cells + len_w
    };
    let text_row = node.rect.row + (node.rect.height - 1.0) * 0.5;
    let center_row = node.rect.row + node.rect.height * 0.5;

    let mut prims = Vec::with_capacity(4);
    let (region_start, region_w) = if let Some(pat) = pattern_number_text(&node.props) {
        let (pat_prim, pat_end) = build_pattern_number_primitive(node, viewport, pat, gap_cells);
        prims.push(pat_prim);
        let start = pat_end + (gap_cells * 1.4).max(0.35);
        let right = node.rect.col + node.rect.width;
        (start, (right - start).max(0.0))
    } else {
        (node.rect.col, node.rect.width)
    };
    let start_col = region_start + ((region_w - total_w) * 0.5).max(0.0);

    let mut cursor = start_col;
    if let Some(text) = pass_text {
        prims.push(GpuPrimitive::ProportionalText(GpuProportionalTextPrimitive {
            row: text_row,
            col: cursor,
            align_width: pass_w,
            h_align: 0.5,
            text,
            font_size,
            scale: 1.0,
            fg,
            bg,
            face: TextFace::Regular,
            fade_width: 0.0,
        }));
        cursor += pass_w + gap_cells;
    }

    let pie_center_col = cursor + pie_diam_cells * 0.5;
    let lit = Color::rgba(cr, cg, cb, 1.0);
    let dim = Color::rgba(cr * 0.35, cg * 0.35, cb * 0.35, 1.0);
    let mut mesh = ShadedMesh::new();
    mesh.push_pie_px([pie_center_col, center_row], radius_px, phase, dim, lit, viewport);
    mesh.push_into(&mut prims);
    cursor += pie_diam_cells + gap_cells;

    prims.push(GpuPrimitive::ProportionalText(GpuProportionalTextPrimitive {
        row: text_row,
        col: cursor,
        align_width: len_w,
        h_align: 0.5,
        text: len_text,
        font_size,
        scale: 1.0,
        fg,
        bg,
        face: TextFace::Regular,
        fade_width: 0.0,
    }));

    prims
}

fn build_arrangement_strip_primitives(
    node: &LayoutNode,
    viewport: WidgetViewport,
) -> Vec<GpuPrimitive> {
    let spans = parse_spans(&node.props);
    if spans.is_empty() || node.rect.width <= 0.0 || node.rect.height <= 0.0 {
        return Vec::new();
    }
    let pad = get_f32_prop(&node.props, "padding", 0.06).max(0.0);
    let cell_w = viewport.cell_w.max(1.0);
    let cell_h = viewport.cell_h.max(1.0);
    let pad_y = pad * (cell_w / cell_h);
    let rect = Rect {
        col: node.rect.col + pad,
        row: node.rect.row + pad_y,
        width: (node.rect.width - pad * 2.0).max(0.0),
        height: (node.rect.height - pad_y * 2.0).max(0.0),
    };
    if rect.width <= 0.0 || rect.height <= 0.0 {
        return Vec::new();
    }

    let (cr, cg, cb) = track_rgb(&node.props);
    let playing = get_bool_prop(&node.props, "playing", false);
    let total = get_f32_prop(&node.props, "total", 4.0).max(0.001);
    let pos = get_f32_prop(&node.props, "pos", 0.0);
    let bars = get_f32_prop(&node.props, "bars", total / 4.0);

    let tone = if playing { 1.0 } else { 0.65 };
    let well_col = Color::rgba(0.08, 0.085, 0.10, 0.92);
    let clip_col = Color::rgba(cr * tone, cg * tone, cb * tone, 1.0);
    let seam_col = Color::rgba(cr * 0.22, cg * 0.22, cb * 0.22, 1.0);
    let ph_col = if playing {
        Color::rgba(0.96, 0.97, 1.0, 1.0)
    } else {
        Color::rgba(0.78, 0.80, 0.86, 0.75)
    };

    let px_w = 1.0 / cell_w;
    let seam_w = (1.3 * px_w).min(rect.width * 0.25);

    let mut prims = Vec::with_capacity(spans.len() * 3 + 4);
    prims.push(GpuPrimitive::Rect(GpuRectPrimitive { rect, color: well_col }));

    for &(s0, s1) in &spans {
        let x0 = rect.col + s0 * rect.width;
        let w = ((s1 - s0) * rect.width).max(px_w);
        prims.push(GpuPrimitive::Rect(GpuRectPrimitive {
            rect: Rect {
                col: x0,
                row: rect.row,
                width: w,
                height: rect.height,
            },
            color: clip_col,
        }));
        if w > seam_w * 2.5 {
            prims.push(GpuPrimitive::Rect(GpuRectPrimitive {
                rect: Rect {
                    col: x0,
                    row: rect.row,
                    width: seam_w,
                    height: rect.height,
                },
                color: seam_col,
            }));
            prims.push(GpuPrimitive::Rect(GpuRectPrimitive {
                rect: Rect {
                    col: x0 + w - seam_w,
                    row: rect.row,
                    width: seam_w,
                    height: rect.height,
                },
                color: seam_col,
            }));
        }
    }

    if bars > 1.0 && bars <= 32.0 {
        let bar_count = bars.floor() as u32;
        let notch_h = rect.height * 0.22;
        let notch_w = (1.1 * px_w).max(px_w);
        for b in 1..bar_count {
            let u = b as f32 / bars;
            if spans.iter().any(|&(s0, s1)| u > s0 && u < s1) {
                let nx = rect.col + u * rect.width - notch_w * 0.5;
                prims.push(GpuPrimitive::Rect(GpuRectPrimitive {
                    rect: Rect {
                        col: nx,
                        row: rect.row,
                        width: notch_w,
                        height: notch_h,
                    },
                    color: seam_col,
                }));
                prims.push(GpuPrimitive::Rect(GpuRectPrimitive {
                    rect: Rect {
                        col: nx,
                        row: rect.row + rect.height - notch_h,
                        width: notch_w,
                        height: notch_h,
                    },
                    color: seam_col,
                }));
            }
        }
    }

    let ph_u = (pos / total).clamp(0.0, 1.0);
    let ph_w = (2.2 * px_w).max(px_w);
    let ph_x = (rect.col + ph_u * rect.width - ph_w * 0.5)
        .clamp(rect.col, (rect.col + rect.width - ph_w).max(rect.col));
    prims.push(GpuPrimitive::Rect(GpuRectPrimitive {
        rect: Rect {
            col: ph_x,
            row: rect.row,
            width: ph_w,
            height: rect.height,
        },
        color: ph_col,
    }));

    prims
}

impl WidgetDefinition for ClipStatusWidget {
    fn names(&self) -> &'static [&'static str] {
        &["clip-status"]
    }

    fn doc(&self) -> &'static str {
        "Track playback status beside a mixer clip-stop button: shows an \
optional dimmed active pattern/clip number (:pattern-number) on the left, plus \
a live session clip pie readout (`passes [pie] length`) while :beats > 0, or a \
mini arrangement timeline when :beats <= 0, :latched is false, and :spans is \
non-empty. Every playback-varying prop (:beats :phase :passes :looping \
:latched :pos :playing :pattern-number) is bindable via #' refs so play/stop, \
loop wraps, and pattern switches repaint in place without relayout."
    }

    fn completion_props(&self) -> &'static [&'static str] {
        &[
            "beats", "phase", "passes", "looping", "latched", "pos", "playing",
            "pattern-number", "pattern-color",
            "total", "bars", "spans", "cr", "cg", "cb", "font-size", "color",
            "pie-width", "gap", "padding", "width", "height", "on-click",
        ]
    }

    fn size_affecting_props(&self) -> &'static [&'static str] {
        &["width", "height", "font-size"]
    }

    fn bindable_props(&self) -> &'static [&'static str] {
        &[
            "beats",
            "phase",
            "passes",
            "looping",
            "latched",
            "pos",
            "playing",
            "pattern-number",
        ]
    }

    fn measure(
        &self,
        node: &Value,
        _children: &[&Value],
        constraints: Constraints,
        _ctx: &MeasureCtx<'_>,
        _measure_child: &mut dyn FnMut(&Value, Constraints) -> Option<Size>,
    ) -> Option<Size> {
        let width = if prop_is_keyword(node, "width", "fill") && constraints.max_width.is_finite() {
            constraints.max_width
        } else {
            get_prop_num(node, "width").map(f64_to_f32).unwrap_or(4.0)
        };
        let height = if prop_is_keyword(node, "height", "fill") && constraints.max_height.is_finite()
        {
            constraints.max_height
        } else {
            get_prop_num(node, "height").map(f64_to_f32).unwrap_or(1.0)
        };
        Some(Size {
            width: width.max(0.0),
            height: height.max(0.0),
        })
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
        if matches!(mouse_kind, MouseEventKind::Down(MouseButton::Left))
            && !modifiers.contains(KeyModifiers::CONTROL)
            && showing_arrangement_strip(&node.props)
            && node.props.contains_key("on-click")
        {
            MouseEventOutcome::Dispatch(WidgetEvent::Custom(super::pointer_event_info(
                "click", modifiers, node, local_col, local_row,
            )))
        } else {
            MouseEventOutcome::Ignore
        }
    }

    fn handle_event(
        &self,
        node: &LayoutNode,
        event: WidgetEvent,
    ) -> Option<EventOutput> {
        let arg = match event {
            WidgetEvent::Custom(value) => value,
            _ => return None,
        };
        let callback = node.props.get("on-click")?.clone();
        Some(EventOutput {
            callback,
            args: vec![arg],
        })
    }

    fn tui_render(&self, props: &HashMap<String, Value>, rect: Rect, buf: &mut CellBuffer) {
        let pat = pattern_number_text(props);
        let text = if showing_session_progress(props) {
            let beats = get_f32_prop(props, "beats", 0.0);
            let passes = get_f32_prop(props, "passes", 0.0).max(0.0).floor() as u32;
            let looping = get_bool_prop(props, "looping", true);
            let progress = if looping {
                format!("{} {}", passes + 1, format_clip_length(beats))
            } else {
                format_clip_length(beats)
            };
            match pat {
                Some(p) => format!("{p} {progress}"),
                None => progress,
            }
        } else if showing_arrangement_strip(props) {
            return;
        } else if let Some(p) = pat {
            p
        } else {
            return;
        };
        let fg = resolve_named_color(props, "color", theme::WIDGET_LABEL_FG());
        let row = rect.row.round() as u16;
        let col = rect.col.round() as u16;
        let width = rect.width.round().max(0.0) as u16;
        for (idx, ch) in text.chars().take(width as usize).enumerate() {
            buf.set(row, col + idx as u16, styled_cell(ch, fg, None));
        }
    }

    fn build_primitives(
        &self,
        _widget_type: &str,
        node: &LayoutNode,
        viewport: WidgetViewport,
    ) -> Vec<GpuPrimitive> {
        if showing_session_progress(&node.props) {
            build_session_progress_primitives(node, viewport)
        } else if showing_arrangement_strip(&node.props) {
            build_arrangement_strip_primitives(node, viewport)
        } else if node.rect.width > 0.0 && node.rect.height > 0.0 {
            if let Some(pat) = pattern_number_text(&node.props) {
                let gap_cells = get_f32_prop(&node.props, "gap", 0.3).max(0.0);
                let (prim, _) = build_pattern_number_primitive(node, viewport, pat, gap_cells);
                vec![prim]
            } else {
                Vec::new()
            }
        } else {
            Vec::new()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::LayoutAnimationHints;
    use std::cell::RefCell;
    use std::rc::Rc;

    fn make_node(props: HashMap<String, Value>) -> LayoutNode {
        LayoutNode {
            widget_id: 1,
            stable_widget_id: Some(1),
            subtree_root_id: None,
            parent_subtree_root_id: None,
            stable_key: Some("status-0".to_string()),
            widget_type: "clip-status".to_string(),
            rect: Rect {
                col: 0.0,
                row: 0.0,
                width: 8.0,
                height: 1.0,
            },
            props,
            children: Vec::new(),
            focusable: false,
            animation: LayoutAnimationHints::default(),
        }
    }

    fn test_viewport() -> WidgetViewport {
        WidgetViewport {
            cell_w: 8.0,
            cell_h: 16.0,
            vp_w: 800.0,
            vp_h: 600.0,
            time_seconds: 0.0,
            focused_widget_id: None,
            focused_branch: false,
            scroll_top: 0.0,
            overlay_viewport_bottom: 600.0,
            scroll_left: 0.0,
            inherited_hover: false,
        }
    }

    #[test]
    fn clip_status_switches_between_empty_arrangement_and_session_pie_purely_via_props() {
        let spans = Value::List(vec![
            Rc::new(RefCell::new(Value::Number(0.0))),
            Rc::new(RefCell::new(Value::Number(0.5))),
        ]);

        // Empty when stopped and no spans.
        let empty = make_node(HashMap::from([("beats".to_string(), Value::Number(0.0))]));
        assert!(CLIP_STATUS_WIDGET.build_primitives("clip-status", &empty, test_viewport()).is_empty());

        // Mini arrangement timeline when stopped, unlatched, with spans.
        let arr = make_node(HashMap::from([
            ("beats".to_string(), Value::Number(0.0)),
            ("latched".to_string(), Value::Bool(false)),
            ("spans".to_string(), spans.clone()),
            ("total".to_string(), Value::Number(8.0)),
            ("pos".to_string(), Value::Number(2.0)),
        ]));
        let arr_prims = CLIP_STATUS_WIDGET.build_primitives("clip-status", &arr, test_viewport());
        assert!(arr_prims.iter().any(|p| matches!(p, GpuPrimitive::Rect(_))));
        assert!(!arr_prims.iter().any(|p| matches!(p, GpuPrimitive::ForegroundMesh(_))));

        // Session pie progress replaces mini arrangement timeline when beats > 0.
        let pie = make_node(HashMap::from([
            ("beats".to_string(), Value::Number(4.0)),
            ("phase".to_string(), Value::Number(0.25)),
            ("passes".to_string(), Value::Number(3.0)),
            ("looping".to_string(), Value::Bool(true)),
            ("latched".to_string(), Value::Bool(false)),
            ("spans".to_string(), spans),
            ("font-size".to_string(), Value::Number(crate::layout::DEFAULT_FONT_SIZE as f64)),
        ]));
        let pie_prims = CLIP_STATUS_WIDGET.build_primitives("clip-status", &pie, test_viewport());
        let texts: Vec<&str> = pie_prims
            .iter()
            .filter_map(|p| match p {
                GpuPrimitive::ProportionalText(t) => Some(t.text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(texts, vec!["4", "1"]);
        assert!(pie_prims.iter().any(|p| matches!(p, GpuPrimitive::ForegroundMesh(_))));
        assert!(!pie_prims.iter().any(|p| matches!(p, GpuPrimitive::Rect(_))));
    }

    #[test]
    fn clip_status_renders_dimmed_pattern_number_left_of_pie_and_when_stopped() {
        let stopped = make_node(HashMap::from([
            ("beats".to_string(), Value::Number(0.0)),
            ("pattern-number".to_string(), Value::Number(20.0)),
            ("pattern-color".to_string(), Value::Keyword("dim".to_string())),
            ("color".to_string(), Value::Keyword("fg".to_string())),
            ("font-size".to_string(), Value::Number(crate::layout::DEFAULT_FONT_SIZE as f64)),
        ]));
        let stopped_prims =
            CLIP_STATUS_WIDGET.build_primitives("clip-status", &stopped, test_viewport());
        let stopped_texts: Vec<&GpuProportionalTextPrimitive> = stopped_prims
            .iter()
            .filter_map(|p| match p {
                GpuPrimitive::ProportionalText(t) => Some(t),
                _ => None,
            })
            .collect();
        assert_eq!(stopped_texts.len(), 1);
        assert_eq!(stopped_texts[0].text, "20");
        let stopped_col = stopped_texts[0].col;

        let playing = make_node(HashMap::from([
            ("beats".to_string(), Value::Number(4.0)),
            ("phase".to_string(), Value::Number(0.25)),
            ("passes".to_string(), Value::Number(109.0)),
            ("looping".to_string(), Value::Bool(true)),
            ("pattern-number".to_string(), Value::Number(20.0)),
            ("pattern-color".to_string(), Value::Keyword("dim".to_string())),
            ("color".to_string(), Value::Keyword("fg".to_string())),
            ("font-size".to_string(), Value::Number(crate::layout::DEFAULT_FONT_SIZE as f64)),
        ]));
        let playing_prims =
            CLIP_STATUS_WIDGET.build_primitives("clip-status", &playing, test_viewport());
        let playing_texts: Vec<&GpuProportionalTextPrimitive> = playing_prims
            .iter()
            .filter_map(|p| match p {
                GpuPrimitive::ProportionalText(t) => Some(t),
                _ => None,
            })
            .collect();
        assert_eq!(
            playing_texts.iter().map(|t| t.text.as_str()).collect::<Vec<_>>(),
            vec!["20", "110", "1"]
        );
        // Pattern number stays pinned at the exact same x-coordinate across Stop <-> Play
        // and sits strictly to the left of the pass counter with a dimmed color.
        assert!((playing_texts[0].col - stopped_col).abs() < 1e-4);
        assert!(
            playing_texts[0].col + playing_texts[0].align_width < playing_texts[1].col,
            "pattern number should sit cleanly to the left of the pass counter"
        );
        assert_ne!(playing_texts[0].fg, playing_texts[1].fg);
    }

    #[test]
    fn clip_status_declares_all_playback_props_bindable() {
        let bindable = CLIP_STATUS_WIDGET.bindable_props();
        for prop in [
            "beats",
            "phase",
            "passes",
            "looping",
            "latched",
            "pos",
            "playing",
            "pattern-number",
        ] {
            assert!(bindable.contains(&prop), "missing bindable prop {prop}");
        }
    }
}
