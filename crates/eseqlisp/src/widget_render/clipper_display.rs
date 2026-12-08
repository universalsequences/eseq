//! Scrolling peak-shaving activity display for the built-in Clipper
//! (Ableton Clipper style).
//!
//! Draws a scrolling `+6..-18 dB` envelope graph:
//! - Left gutter: `+6`, `0`, `-6`, `-12`, `-18` dB axis labels and tick marks.
//! - Pre-clip input envelope filled in teal/cyan wherever peaks extend above
//!   the clipped output.
//! - Post-clip output envelope filled solid in warm golden-amber.
//! - Draggable horizontal cyan Ceiling line across the graph (`:ceiling`,
//!   bindable; vertical drag calls `:on-change`).
//! - Top-right peak shaved-dB readout (`3.41 dB`) in golden-amber plus an
//!   interactive cyan-bordered `Δ` Delta monitor toggle (`:delta`, bindable;
//!   click calls `:on-delta`).

use std::collections::HashMap;

use crossterm::event::{KeyModifiers, MouseButton, MouseEventKind};

use super::live_audio::{LiveAudioSourceSelector, source_from_props};
use super::{
    CellBuffer, EventOutput, GpuPrimitive, GpuProportionalTextPrimitive, GpuRectPrimitive,
    GpuTrianglePrimitive, MouseEventOutcome, WidgetDefinition, WidgetEvent, WidgetViewport,
    resolve_named_color, styled_cell,
};
use crate::backend::Color;
use crate::layout::{Constraints, LayoutNode, MeasureCtx, Rect, Size, f64_to_f32, get_prop_num};
use crate::live_audio::ClipperMeterFrame;
use crate::vm::Value;

pub struct ClipperDisplayWidget;

pub static CLIPPER_DISPLAY_WIDGET: ClipperDisplayWidget = ClipperDisplayWidget;

/// Shared dB axis: +6 dB at top, -18 dB at bottom (matching Ableton Clipper).
const AXIS_MAX_DB: f32 = 6.0;
const AXIS_MIN_DB: f32 = -18.0;
const CEILING_MIN_DB: f32 = -18.0;
const CEILING_MAX_DB: f32 = 0.0;
const DEFAULT_WINDOW_SECONDS: f32 = 2.5;
const TOP_PAD: f32 = 0.35;
const BOTTOM_PAD: f32 = 0.12;
const AXIS_GUTTER_W: f32 = 3.0;

#[derive(Clone, Debug, PartialEq)]
pub struct ClipperMeterRequest {
    pub data_key: String,
    pub source: LiveAudioSourceSelector,
}

pub fn request_from_props(props: &HashMap<String, Value>) -> ClipperMeterRequest {
    let source = source_from_props(props);
    let data_key = format!("clip-meter:{}", source.key_fragment());
    ClipperMeterRequest { data_key, source }
}

/// Collects live meter requests for every visible `clipper-display` widget.
pub fn collect_clipper_meter_requests(layout: &LayoutNode) -> Vec<ClipperMeterRequest> {
    fn collect(node: &LayoutNode, requests: &mut Vec<ClipperMeterRequest>) {
        if node.widget_type == "clipper-display"
            && node.rect.width > 0.0
            && node.rect.height > 0.0
        {
            requests.push(request_from_props(&node.props));
        }
        for child in &node.children {
            collect(child, requests);
        }
    }
    let mut requests = Vec::new();
    collect(layout, &mut requests);
    requests
}

fn value_num(value: &Value) -> Option<f32> {
    match value {
        Value::Number(n) => Some(*n as f32),
        Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        Value::ReactiveRef { slot, .. } => Some(crate::reactive::read_float_slot(slot) as f32),
        _ => None,
    }
}

fn prop_num(props: &HashMap<String, Value>, key: &str, default: f32) -> f32 {
    props.get(key).and_then(value_num).unwrap_or(default)
}

/// 0.0 at `+6 dB` (top) to 1.0 at `-18 dB` (bottom).
pub fn axis_norm(db: f32) -> f32 {
    ((AXIS_MAX_DB - db) / (AXIS_MAX_DB - AXIS_MIN_DB)).clamp(0.0, 1.0)
}

/// Inverse of [`axis_norm`] clamped to Ceiling range (`-18..0 dB`).
pub fn y_norm_to_ceiling_db(y_norm: f32) -> f32 {
    let db = AXIS_MAX_DB - y_norm.clamp(0.0, 1.0) * (AXIS_MAX_DB - AXIS_MIN_DB);
    db.clamp(CEILING_MIN_DB, CEILING_MAX_DB)
}

fn delta_button_rect(area: Rect) -> Rect {
    let size_w = 2.0;
    let size_h = 1.05;
    Rect {
        row: area.row + 0.22,
        col: area.col + area.width - size_w - 0.35,
        width: size_w,
        height: size_h,
    }
}

fn rect(col: f32, row: f32, width: f32, height: f32, color: Color) -> GpuPrimitive {
    GpuPrimitive::Rect(GpuRectPrimitive {
        rect: Rect {
            row,
            col,
            width: width.max(0.0),
            height: height.max(0.0),
        },
        color,
    })
}

fn text(
    row: f32,
    col: f32,
    width: f32,
    h_align: f32,
    body: String,
    font_size: f32,
    fg: Color,
) -> GpuPrimitive {
    GpuPrimitive::ProportionalText(GpuProportionalTextPrimitive {
        row,
        col,
        align_width: width,
        h_align,
        text: body,
        font_size,
        scale: 1.0,
        fg,
        bg: Color::rgba(0.0, 0.0, 0.0, 0.0),
        face: crate::ui::glyph_atlas::TextFace::Regular,
        fade_width: 0.0,
    })
}

/// Resample `(pre_clip_db, post_clip_db)` history onto `columns` evenly spaced
/// bins spanning `window_seconds`. Preserves transient peaks with max-pooling
/// so shaved spikes stay sharp and readable.
fn column_values(
    frame: Option<&ClipperMeterFrame>,
    columns: usize,
    window_seconds: f32,
) -> Vec<[f32; 2]> {
    let columns = columns.max(2);
    let Some(frame) = frame else {
        return vec![[AXIS_MIN_DB, AXIS_MIN_DB]; columns];
    };
    let entry_seconds = frame.stride as f32 / frame.sample_rate.max(1.0);
    let entries_in_window =
        ((window_seconds.max(0.25) / entry_seconds.max(1.0e-6)) as usize).max(2);
    let history = frame.history.as_slice();
    let available = history.len().min(entries_in_window);
    let start = history.len() - available;
    let window = &history[start..];
    let span = window.len() as f32 / columns as f32;
    (0..columns)
        .map(|column| {
            let f0 = column as f32 * span;
            let f1 = f0 + span;
            if span >= 1.0 {
                let lo = f0 as usize;
                let hi = ((f1.ceil() as usize).max(lo + 1)).min(window.len());
                let mut peak_in = AXIS_MIN_DB;
                let mut peak_out = AXIS_MIN_DB;
                for entry in &window[lo..hi] {
                    peak_in = peak_in.max(entry[0]);
                    peak_out = peak_out.max(entry[1]);
                }
                [peak_in, peak_out]
            } else {
                let mid = ((f0 + f1) * 0.5).min(window.len() as f32 - 1.0);
                let idx = mid as usize;
                let frac = mid - idx as f32;
                let a = window[idx];
                let b = window[(idx + 1).min(window.len() - 1)];
                [a[0] + (b[0] - a[0]) * frac, a[1] + (b[1] - a[1]) * frac]
            }
        })
        .collect()
}

impl WidgetDefinition for ClipperDisplayWidget {
    fn names(&self) -> &'static [&'static str] {
        &["clipper-display"]
    }

    fn doc(&self) -> &'static str {
        "Ableton Clipper scrolling waveform/envelope display on a +6..-18 dB axis. \
Draws pre-clip peaks in teal above the draggable cyan Ceiling line, post-clip audio \
filled in golden-amber below, peak shaved dB at top-right, and a clickable Delta (Δ) \
toggle button. :source is (dict :kind :track-effect :index track :slot slot) or :bus-effect. \
:ceiling (-18..0 dB, bindable), :delta (0/1, bindable), :on-change (ceiling drag), :on-delta (delta click)."
    }

    fn completion_props(&self) -> &'static [&'static str] {
        &[
            "source",
            "ceiling",
            "delta",
            "window",
            "on-change",
            "on-delta",
            "background-color",
            "clipped-color",
            "output-color",
            "ceiling-color",
            "width",
            "height",
        ]
    }

    fn size_affecting_props(&self) -> &'static [&'static str] {
        &["width", "height"]
    }

    fn bindable_props(&self) -> &'static [&'static str] {
        &["ceiling", "delta"]
    }

    fn measure(
        &self,
        node: &Value,
        _children: &[&Value],
        constraints: Constraints,
        _ctx: &MeasureCtx<'_>,
        _measure_child: &mut dyn FnMut(&Value, Constraints) -> Option<Size>,
    ) -> Option<Size> {
        Some(Size {
            width: get_prop_num(node, "width")
                .map(f64_to_f32)
                .unwrap_or(28.0)
                .min(constraints.max_width)
                .max(10.0),
            height: get_prop_num(node, "height")
                .map(f64_to_f32)
                .unwrap_or(4.8)
                .max(2.5),
        })
    }

    fn mouse_event(
        &self,
        node: &LayoutNode,
        mouse_kind: MouseEventKind,
        local_col: f32,
        local_row: f32,
        drag_start: Option<(f32, f32)>,
        _gesture: Option<&Value>,
        modifiers: KeyModifiers,
        _cell_w: f32,
        _cell_h: f32,
    ) -> MouseEventOutcome {
        let local_row = super::scroll::event_content_row(local_row);
        let delta_rect = delta_button_rect(node.rect);
        let in_delta = |c: f32, r: f32| {
            c >= delta_rect.col - 0.15
                && c <= delta_rect.col + delta_rect.width + 0.15
                && r >= delta_rect.row - 0.15
                && r <= delta_rect.row + delta_rect.height + 0.15
        };

        if let MouseEventKind::Down(MouseButton::Left) = mouse_kind {
            if in_delta(local_col, local_row) {
                return MouseEventOutcome::Dispatch(WidgetEvent::Activate(modifiers));
            }
        }
        // Ignore drags that started inside the Delta button.
        if let Some((sc, sr)) = drag_start {
            if in_delta(sc, super::scroll::event_content_row(sr)) {
                return MouseEventOutcome::Ignore;
            }
        }
        match mouse_kind {
            MouseEventKind::Down(MouseButton::Left) | MouseEventKind::Drag(MouseButton::Left) => {
                let plot_top = node.rect.row + TOP_PAD;
                let plot_h = (node.rect.height - TOP_PAD - BOTTOM_PAD).max(0.1);
                let y_norm = ((local_row - plot_top) / plot_h).clamp(0.0, 1.0);
                MouseEventOutcome::Dispatch(WidgetEvent::SetNormalized(y_norm))
            }
            _ => MouseEventOutcome::Ignore,
        }
    }

    fn handle_event(&self, node: &LayoutNode, event: WidgetEvent) -> Option<EventOutput> {
        match event {
            WidgetEvent::Activate(_) => {
                let callback = node.props.get("on-delta")?.clone();
                Some(EventOutput {
                    callback,
                    args: vec![],
                })
            }
            WidgetEvent::SetNormalized(y_norm) => {
                let callback = node.props.get("on-change")?.clone();
                let db = (y_norm_to_ceiling_db(y_norm) * 10.0).round() / 10.0;
                Some(EventOutput {
                    callback,
                    args: vec![Value::Number(db as f64)],
                })
            }
            _ => None,
        }
    }

    fn tui_render(&self, props: &HashMap<String, Value>, rect_area: Rect, buf: &mut CellBuffer) {
        let request = request_from_props(props);
        let frame = crate::live_audio::clipper_meter_frame(&request.data_key);
        let w = rect_area.width.floor().max(4.0) as usize;
        let h = rect_area.height.floor().max(2.0) as usize;
        let window = prop_num(props, "window", DEFAULT_WINDOW_SECONDS);
        let values = column_values(frame.as_deref(), w, window);
        let out_color = resolve_named_color(props, "output-color", Color::rgba(0.96, 0.69, 0.08, 1.0));
        let clip_color = resolve_named_color(props, "clipped-color", Color::rgba(0.10, 0.62, 0.68, 1.0));
        for (col, value) in values.into_iter().enumerate() {
            let in_row = (axis_norm(value[0]) * (h - 1) as f32).round() as usize;
            let out_row = (axis_norm(value[1]) * (h - 1) as f32).round() as usize;
            for r in in_row..out_row.min(h) {
                buf.set(
                    rect_area.row.floor() as u16 + r as u16,
                    rect_area.col.floor() as u16 + col as u16,
                    styled_cell('▒', clip_color, None),
                );
            }
            for r in out_row..h {
                buf.set(
                    rect_area.row.floor() as u16 + r as u16,
                    rect_area.col.floor() as u16 + col as u16,
                    styled_cell('█', out_color, None),
                );
            }
        }
    }

    fn build_primitives(
        &self,
        _widget_type: &str,
        node: &LayoutNode,
        viewport: WidgetViewport,
    ) -> Vec<GpuPrimitive> {
        let request = request_from_props(&node.props);
        let frame = crate::live_audio::clipper_meter_frame(&request.data_key);
        let area = node.rect;
        let (cell_w, cell_h) = (viewport.cell_w.max(1.0), viewport.cell_h.max(1.0));
        let ceiling = prop_num(&node.props, "ceiling", -0.3).clamp(CEILING_MIN_DB, CEILING_MAX_DB);
        let delta_on = prop_num(&node.props, "delta", 0.0) > 0.5;
        let window = prop_num(&node.props, "window", DEFAULT_WINDOW_SECONDS);

        let bg_color = resolve_named_color(
            &node.props,
            "background-color",
            Color::rgba(0.035, 0.04, 0.05, 1.0),
        );
        let clipped_color = resolve_named_color(
            &node.props,
            "clipped-color",
            Color::rgba(0.08, 0.54, 0.60, 0.95),
        );
        let output_color = resolve_named_color(
            &node.props,
            "output-color",
            Color::rgba(0.96, 0.68, 0.06, 1.0),
        );
        let ceiling_color = resolve_named_color(
            &node.props,
            "ceiling-color",
            Color::rgba(0.18, 0.90, 0.96, 1.0),
        );
        let scale_color = Color::rgba(0.68, 0.70, 0.75, 1.0);
        let tick_color = Color::rgba(0.42, 0.44, 0.48, 0.9);

        let plot_col = area.col + AXIS_GUTTER_W;
        let plot_w = (area.width - AXIS_GUTTER_W - 0.18).max(2.0);
        let plot_top = area.row + TOP_PAD;
        let plot_h = (area.height - TOP_PAD - BOTTOM_PAD).max(1.0);
        let plot_bottom = plot_top + plot_h;

        let columns = (plot_w * cell_w / 2.2).round().clamp(96.0, 384.0) as usize;
        let values = column_values(frame.as_deref(), columns, window);

        let mut prims = Vec::with_capacity(columns * 4 + 48);
        // 1. Pure black canvas background.
        prims.push(rect(area.col, area.row, area.width, area.height, bg_color));

        // 2. Left dB scale labels (`+6`, `0`, `-6`, `-12`, `-18`) and ticks.
        let tick_h = (1.1 / cell_h).max(0.045);
        let tick_w = 0.45;
        let tick_x = plot_col - tick_w - 0.25;
        for &(db, label) in &[
            (6.0f32, "+6"),
            (0.0, "0"),
            (-6.0, "-6"),
            (-12.0, "-12"),
            (-18.0, "-18"),
        ] {
            let y = plot_top + axis_norm(db) * plot_h;
            prims.push(text(
                y - 0.42,
                area.col + 0.1,
                AXIS_GUTTER_W - tick_w - 0.55,
                1.0,
                label.to_string(),
                8.2,
                scale_color,
            ));
            prims.push(rect(tick_x, y - tick_h * 0.5, tick_w, tick_h, tick_color));
        }

        // 3. Scrolling envelopes: teal pre-clip silhouette behind golden-amber post-clip fill.
        let col_step = plot_w / (values.len() - 1) as f32;
        let pt = |c: usize, db: f32| -> [f32; 2] {
            [
                plot_col + c as f32 * col_step,
                plot_top + axis_norm(db) * plot_h,
            ]
        };
        for c in 1..values.len() {
            let in0 = pt(c - 1, values[c - 1][0]);
            let in1 = pt(c, values[c][0]);
            if in0[1] < plot_bottom - 0.01 || in1[1] < plot_bottom - 0.01 {
                prims.push(GpuPrimitive::Triangle(GpuTrianglePrimitive {
                    points: [in0, in1, [in1[0], plot_bottom]],
                    color: clipped_color,
                }));
                prims.push(GpuPrimitive::Triangle(GpuTrianglePrimitive {
                    points: [in0, [in1[0], plot_bottom], [in0[0], plot_bottom]],
                    color: clipped_color,
                }));
            }
            let out0 = pt(c - 1, values[c - 1][1]);
            let out1 = pt(c, values[c][1]);
            if out0[1] < plot_bottom - 0.01 || out1[1] < plot_bottom - 0.01 {
                prims.push(GpuPrimitive::Triangle(GpuTrianglePrimitive {
                    points: [out0, out1, [out1[0], plot_bottom]],
                    color: output_color,
                }));
                prims.push(GpuPrimitive::Triangle(GpuTrianglePrimitive {
                    points: [out0, [out1[0], plot_bottom], [out0[0], plot_bottom]],
                    color: output_color,
                }));
            }
        }

        // 4. Horizontal cyan Ceiling line across the plot.
        let ceil_y = plot_top + axis_norm(ceiling) * plot_h;
        let line_h = (1.7 / cell_h).max(0.075);
        prims.push(rect(plot_col, ceil_y - line_h * 0.5, plot_w, line_h, ceiling_color));

        // 5. Top-right clip amount readout (`3.41 dB` in amber) + Delta (`Δ`) button.
        let clip_db = frame.as_deref().map_or(0.0, |f| f.clip_db.max(0.0));
        let delta_r = delta_button_rect(area);
        let readout_w = 5.4;
        prims.push(text(
            delta_r.row + 0.06,
            delta_r.col - readout_w - 0.45,
            readout_w,
            1.0,
            format!("{clip_db:.2} dB"),
            9.5,
            output_color,
        ));

        // Delta button frame + triangle glyph (`Δ`).
        let bw = (1.4 / cell_w).max(0.09);
        let bh = (1.4 / cell_h).max(0.065);
        if delta_on {
            prims.push(rect(delta_r.col, delta_r.row, delta_r.width, delta_r.height, ceiling_color));
        } else {
            prims.push(rect(
                delta_r.col,
                delta_r.row,
                delta_r.width,
                delta_r.height,
                Color::rgba(0.05, 0.08, 0.10, 0.92),
            ));
            // 4-sided crisp cyan border
            prims.push(rect(delta_r.col, delta_r.row, delta_r.width, bh, ceiling_color));
            prims.push(rect(
                delta_r.col,
                delta_r.row + delta_r.height - bh,
                delta_r.width,
                bh,
                ceiling_color,
            ));
            prims.push(rect(delta_r.col, delta_r.row, bw, delta_r.height, ceiling_color));
            prims.push(rect(
                delta_r.col + delta_r.width - bw,
                delta_r.row,
                bw,
                delta_r.height,
                ceiling_color,
            ));
        }
        // Hollow triangle (`Δ`) centered inside the Delta button.
        let tri_cx = delta_r.col + delta_r.width * 0.5;
        let tri_top = delta_r.row + delta_r.height * 0.20;
        let tri_bot = delta_r.row + delta_r.height * 0.80;
        let tri_half_w = delta_r.width * 0.30;
        let glyph_fg = if delta_on { bg_color } else { ceiling_color };
        let glyph_bg = if delta_on {
            ceiling_color
        } else {
            Color::rgba(0.05, 0.08, 0.10, 1.0)
        };
        prims.push(GpuPrimitive::Triangle(GpuTrianglePrimitive {
            points: [
                [tri_cx, tri_top],
                [tri_cx + tri_half_w, tri_bot],
                [tri_cx - tri_half_w, tri_bot],
            ],
            color: glyph_fg,
        }));
        prims.push(GpuPrimitive::Triangle(GpuTrianglePrimitive {
            points: [
                [tri_cx, tri_top + delta_r.height * 0.20],
                [tri_cx + tri_half_w * 0.52, tri_bot - delta_r.height * 0.11],
                [tri_cx - tri_half_w * 0.52, tri_bot - delta_r.height * 0.11],
            ],
            color: glyph_bg,
        }));

        prims
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::live_audio::publish_clipper_meter_frame;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn viewport() -> WidgetViewport {
        WidgetViewport::window(10.0, 20.0, 800.0, 480.0, 0.0)
    }

    fn make_node(rect: Rect, props: HashMap<String, Value>) -> LayoutNode {
        LayoutNode {
            widget_id: 1,
            stable_widget_id: None,
            subtree_root_id: None,
            parent_subtree_root_id: None,
            stable_key: None,
            widget_type: "clipper-display".to_string(),
            rect,
            props,
            children: Vec::new(),
            focusable: false,
            animation: Default::default(),
        }
    }

    #[test]
    fn reactive_ceiling_and_delta_props_are_bindable() {
        assert!(CLIPPER_DISPLAY_WIDGET.bindable_props().contains(&"ceiling"));
        assert!(CLIPPER_DISPLAY_WIDGET.bindable_props().contains(&"delta"));

        let ceil_slot = Arc::new(AtomicU64::new((-0.3_f64).to_bits()));
        let delta_slot = Arc::new(AtomicU64::new(0.0_f64.to_bits()));
        let mut props = HashMap::new();
        props.insert(
            "ceiling".to_string(),
            Value::ReactiveRef {
                namespace: "SEQ".to_string(),
                field: "clipper-ceiling".to_string(),
                index: None,
                kind: crate::vm::BindingKind::Float,
                slot: Arc::clone(&ceil_slot),
            },
        );
        props.insert(
            "delta".to_string(),
            Value::ReactiveRef {
                namespace: "SEQ".to_string(),
                field: "clipper-delta".to_string(),
                index: None,
                kind: crate::vm::BindingKind::Float,
                slot: Arc::clone(&delta_slot),
            },
        );
        let node = make_node(
            Rect {
                row: 0.0,
                col: 0.0,
                width: 28.0,
                height: 4.8,
            },
            props,
        );
        let key = request_from_props(&node.props).data_key;
        publish_clipper_meter_frame(
            key,
            ClipperMeterFrame {
                revision: 1,
                clip_db: 3.41,
                sample_rate: 48_000.0,
                stride: 128,
                history: Arc::new(vec![[2.5, -0.3]; 64]),
            },
        );
        let prims_before = CLIPPER_DISPLAY_WIDGET.build_primitives("clipper-display", &node, viewport());
        assert!(prims_before.iter().any(|p| matches!(
            p,
            GpuPrimitive::ProportionalText(t) if t.text == "3.41 dB"
        )));
        ceil_slot.store((-6.0_f64).to_bits(), Ordering::Release);
        delta_slot.store(1.0_f64.to_bits(), Ordering::Release);
        let prims_after = CLIPPER_DISPLAY_WIDGET.build_primitives("clipper-display", &node, viewport());
        assert_ne!(prims_before.len(), prims_after.len());
    }

    #[test]
    fn clicking_delta_button_and_dragging_ceiling_dispatch_expected_callbacks() {
        let mut props = HashMap::new();
        props.insert("on-change".to_string(), Value::Symbol("on-ceil".to_string()));
        props.insert("on-delta".to_string(), Value::Symbol("on-delta".to_string()));
        let area = Rect {
            row: 0.0,
            col: 0.0,
            width: 28.0,
            height: 4.8,
        };
        let node = make_node(area, props);
        let dr = delta_button_rect(area);

        // Click inside Delta button -> fires :on-delta.
        let outcome = CLIPPER_DISPLAY_WIDGET.mouse_event(
            &node,
            MouseEventKind::Down(MouseButton::Left),
            dr.col + dr.width * 0.5,
            dr.row + dr.height * 0.5,
            None,
            None,
            KeyModifiers::NONE,
            10.0,
            20.0,
        );
        let MouseEventOutcome::Dispatch(ev) = outcome else {
            panic!("expected delta click dispatch");
        };
        let out = CLIPPER_DISPLAY_WIDGET.handle_event(&node, ev).unwrap();
        assert_eq!(out.callback, Value::Symbol("on-delta".to_string()));

        // Drag at midpoint of +6..-18 dB plot -> -6.0 dB via :on-change.
        let mid_y = area.row + TOP_PAD + (area.height - TOP_PAD - BOTTOM_PAD) * 0.5;
        let outcome = CLIPPER_DISPLAY_WIDGET.mouse_event(
            &node,
            MouseEventKind::Drag(MouseButton::Left),
            10.0,
            mid_y,
            Some((10.0, mid_y)),
            None,
            KeyModifiers::NONE,
            10.0,
            20.0,
        );
        let MouseEventOutcome::Dispatch(ev) = outcome else {
            panic!("expected ceiling drag dispatch");
        };
        let out = CLIPPER_DISPLAY_WIDGET.handle_event(&node, ev).unwrap();
        assert_eq!(out.callback, Value::Symbol("on-ceil".to_string()));
        assert_eq!(out.args, vec![Value::Number(-6.0)]);
    }
}
