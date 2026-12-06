//! `(clip-overview ...)` — Ableton-style zoomed-out MIDI/audio clip minimap
//! with a scrubbable and zoomable viewport frame.
//!
//! Renders either:
//! - MIDI notes (`:items` list of `(dict :start s :duration d :pitch p)`), or
//! - an audio waveform (`:sample-key` registered audio sample, with optional
//!   `:region-start` / `:region-end` active window).
//!
//! Overlays a viewport box with thick left/right handles:
//! - Dragging inside the box horizontally scrubs `:view-start`; dragging
//!   vertically zooms `:view-duration` around the grab anchor.
//! - Dragging the left or right handle resizes the corresponding edge directly.
//! - Clicking outside the box centers the viewport at the clicked position.
//!
//! `:view-start`, `:view-duration`, `:total-duration`, `:region-start`, and
//! `:region-end` accept reactive `#'` float bindings so scrolling or zooming the
//! piano roll / audio clip repaints the indicator at 120fps without Lisp
//! re-evaluation.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use crossterm::event::{KeyModifiers, MouseButton, MouseEventKind};

use crate::audio::sample::get_registered_sample;
use crate::backend::{Cell, CellStyle, Color};
use crate::layout::{
    Constraints, LayoutNode, MeasureCtx, Rect, Size, f64_to_f32, get_prop_num, prop_is_keyword,
};
use crate::theme;
use crate::vm::Value;

use super::{
    CellBuffer, EventOutput, GpuPrimitive, GpuRectPrimitive, GpuWaveformPrimitive,
    MouseEventOutcome, WidgetDefinition, WidgetEvent, WidgetViewport,
};

pub struct ClipOverviewWidget;

pub static CLIP_OVERVIEW_WIDGET: ClipOverviewWidget = ClipOverviewWidget;

#[derive(Clone, Copy, Debug, PartialEq)]
enum DragMode {
    PanAndZoom {
        anchor_local_col: f32,
        anchor_local_row: f32,
        initial_start: f32,
        initial_duration: f32,
        anchor_time: f32,
        anchor_ratio: f32,
    },
    ResizeLeft {
        fixed_end: f32,
    },
    ResizeRight {
        fixed_start: f32,
    },
}

thread_local! {
    static CLIP_DRAGS: RefCell<HashMap<u64, DragMode>> = RefCell::new(HashMap::new());
}

#[derive(Clone, Copy)]
struct NoteItem {
    start: f32,
    duration: f32,
    pitch: f32,
}

fn parse_note_items(props: &HashMap<String, Value>) -> Vec<NoteItem> {
    let Some(Value::List(items)) = props.get("items") else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(items.len());
    for entry in items {
        let borrowed = entry.borrow();
        let Value::Map(map) = &*borrowed else {
            continue;
        };
        let get_num = |k: &str| match map.get(k).map(|v| v.borrow().clone()) {
            Some(Value::Number(n)) if n.is_finite() => Some(n as f32),
            _ => None,
        };
        let Some(start) = get_num("start") else {
            continue;
        };
        let duration = get_num("duration").unwrap_or(0.25).max(0.05);
        let pitch = get_num("pitch").or_else(|| get_num("lane")).unwrap_or(60.0);
        out.push(NoteItem {
            start,
            duration,
            pitch,
        });
    }
    out
}

fn sample_key_prop<'a>(props: &'a HashMap<String, Value>) -> Option<&'a str> {
    match props.get("sample-key") {
        Some(Value::String(s)) if !s.is_empty() => Some(s.as_str()),
        _ => None,
    }
}

fn resolve_color(props: &HashMap<String, Value>, key: &str, fallback: Color) -> Color {
    props
        .get(key)
        .and_then(|v| match v {
            Value::Nil => None,
            _ => theme::parse_color_value(v),
        })
        .unwrap_or(fallback)
}

fn viewport_params(props: &HashMap<String, Value>) -> (f32, f32, f32, f32, f32) {
    let total = super::get_f32_prop(props, "total-duration", 16.0).max(0.001);
    let min_dur = super::get_f32_prop(props, "min-duration", (total * 0.05).min(4.0)).max(0.001);
    let max_dur = super::get_f32_prop(props, "max-duration", total).max(min_dur);
    let raw_dur = super::get_f32_prop(props, "view-duration", total);
    let view_dur = if raw_dur <= 0.0 {
        total
    } else {
        raw_dur.clamp(min_dur, max_dur)
    };
    let max_start = (total - view_dur).max(0.0);
    let view_start = super::get_f32_prop(props, "view-start", 0.0).clamp(0.0, max_start);
    (total, view_start, view_dur, min_dur, max_dur)
}

fn make_view_change_payload(kind: &str, start: f32, duration: f32) -> Value {
    let mut map = HashMap::new();
    map.insert(
        "type".to_string(),
        Rc::new(RefCell::new(Value::Keyword(kind.to_string()))),
    );
    map.insert(
        "start".to_string(),
        Rc::new(RefCell::new(Value::Number(start as f64))),
    );
    map.insert(
        "duration".to_string(),
        Rc::new(RefCell::new(Value::Number(duration as f64))),
    );
    Value::Map(map)
}

impl WidgetDefinition for ClipOverviewWidget {
    fn names(&self) -> &'static [&'static str] {
        &["clip-overview"]
    }

    fn bindable_props(&self) -> &'static [&'static str] {
        &[
            "view-start",
            "view-duration",
            "total-duration",
            "region-start",
            "region-end",
        ]
    }

    fn doc(&self) -> &'static str {
        "Ableton-style zoomed-out MIDI/audio clip overview with a scrubbable and \
zoomable viewport frame. Pass :items (list of (dict :start :duration :pitch)) for \
MIDI clips or :sample-key for audio clips, along with :total-duration, :view-start, \
and :view-duration (all bindable via #' refs). Dragging horizontally scrubs \
:view-start; dragging vertically or dragging the left/right handles zooms \
:view-duration, firing :on-change with {:type :set-view :start s :duration d}."
    }

    fn completion_props(&self) -> &'static [&'static str] {
        &[
            "items",
            "sample-key",
            "total-duration",
            "view-start",
            "view-duration",
            "min-duration",
            "max-duration",
            "region-start",
            "region-end",
            "disabled",
            "show-viewport",
            "width",
            "height",
            "bg",
            "background-color",
            "note-color",
            "waveform-color",
            "viewport-color",
            "on-mouse-down",
            "on-change",
        ]
    }

    fn size_affecting_props(&self) -> &'static [&'static str] {
        &["width", "height"]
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
        _ctx: &MeasureCtx<'_>,
        _measure_child: &mut dyn FnMut(&Value, Constraints) -> Option<Size>,
    ) -> Option<Size> {
        let width = if prop_is_keyword(node, "width", "fill") && constraints.max_width.is_finite() {
            constraints.max_width
        } else {
            get_prop_num(node, "width").map(f64_to_f32).unwrap_or(28.0)
        };
        let height = if prop_is_keyword(node, "height", "fill") && constraints.max_height.is_finite()
        {
            constraints.max_height
        } else {
            get_prop_num(node, "height").map(f64_to_f32).unwrap_or(1.8)
        };
        Some(Size {
            width: width.max(0.0),
            height: height.max(0.0),
        })
    }

    fn tui_render(&self, _props: &HashMap<String, Value>, rect: Rect, buf: &mut CellBuffer) {
        let fg = Color::rgba(0.6, 0.64, 0.7, 1.0);
        for (i, ch) in "[clip]".chars().take(rect.width.max(0.0) as usize).enumerate() {
            buf.set(
                rect.row.round() as u16,
                rect.col.round() as u16 + i as u16,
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
        if node.rect.width <= 0.0 || node.rect.height <= 0.0 {
            return Vec::new();
        }
        let disabled = super::get_bool_prop(&node.props, "disabled", false);
        let bg = resolve_color(
            &node.props,
            "bg",
            resolve_color(
                &node.props,
                "background-color",
                Color::rgba(0.36, 0.36, 0.37, 1.0),
            ),
        );
        let note_color = resolve_color(
            &node.props,
            "note-color",
            Color::rgba(0.08, 0.08, 0.10, 0.92),
        );
        let waveform_color = resolve_color(
            &node.props,
            "waveform-color",
            Color::rgba(0.10, 0.10, 0.12, 0.90),
        );
        let vp_color = resolve_color(
            &node.props,
            "viewport-color",
            Color::rgba(0.07, 0.07, 0.08, 0.95),
        );

        let mut prims = Vec::new();
        prims.push(GpuPrimitive::Rect(GpuRectPrimitive {
            rect: node.rect,
            color: bg,
        }));

        if disabled {
            return prims;
        }

        let (total, view_start, view_dur, _, _) = viewport_params(&node.props);
        let cell_w = viewport.cell_w.max(1.0);
        let cell_h = viewport.cell_h.max(1.0);
        let pad_x = (2.0 / cell_w).min(node.rect.width * 0.1);
        let pad_y = (3.0 / cell_h).min(node.rect.height * 0.18);
        let inner = Rect {
            col: node.rect.col + pad_x,
            row: node.rect.row + pad_y,
            width: (node.rect.width - 2.0 * pad_x).max(0.01),
            height: (node.rect.height - 2.0 * pad_y).max(0.01),
        };

        // Content: either registered audio waveform or MIDI note bars.
        if let Some(sample_key) = sample_key_prop(&node.props)
            && let Some(sample) = get_registered_sample(sample_key)
        {
            let target_px = (inner.width * cell_w).max(16.0);
            let desired_spb = (sample.frames as f32 / target_px).max(1.0);
            let level = sample
                .levels()
                .iter()
                .min_by_key(|lvl| ((lvl.samples_per_bucket as f32) - desired_spb).abs() as u64)
                .or_else(|| sample.levels().first());
            if let Some(level) = level {
                let dur = sample.duration_seconds.max(0.001) as f32;
                let reg_start = (super::get_f32_prop(&node.props, "region-start", 0.0) / dur)
                    .clamp(0.0, 1.0);
                let reg_end_raw = super::get_f32_prop(&node.props, "region-end", dur);
                let reg_end = if reg_end_raw <= 0.0 {
                    1.0
                } else {
                    (reg_end_raw / dur).clamp(reg_start, 1.0)
                };
                prims.push(GpuPrimitive::Waveform(GpuWaveformPrimitive {
                    rect: inner,
                    sample_key: sample.cache_key(),
                    sample_start: 0.0,
                    sample_end: 1.0,
                    samples_per_bucket: level.samples_per_bucket as u32,
                    bucket_count: level.buckets.len() as u32,
                    selection_start: reg_start,
                    selection_end: reg_end,
                    show_selection_start: false,
                    show_selection_end: false,
                    playhead_position: 0.0,
                    show_playhead: false,
                    waveform_color,
                    inactive_waveform_color: Color::rgba(
                        waveform_color.r,
                        waveform_color.g,
                        waveform_color.b,
                        waveform_color.a * 0.35,
                    ),
                    marker_color: vp_color,
                    active_marker_color: vp_color,
                    active_selection_start: false,
                    active_selection_end: false,
                    selection_color: Color::rgba(0.0, 0.0, 0.0, 0.0),
                    gain: 1.0,
                    open_edges: 0,
                }));
            }
        } else {
            let notes = parse_note_items(&node.props);
            if !notes.is_empty() {
                let mut min_p = f32::INFINITY;
                let mut max_p = f32::NEG_INFINITY;
                for n in &notes {
                    min_p = min_p.min(n.pitch);
                    max_p = max_p.max(n.pitch);
                }
                let span_p = (max_p - min_p).max(12.0);
                let center_p = (min_p + max_p) * 0.5;
                let low_p = center_p - span_p * 0.5;
                let note_h = (2.5 / cell_h).clamp(inner.height * 0.08, inner.height * 0.22);
                let min_w = 2.0 / cell_w;

                for n in &notes {
                    let x0 = (n.start / total).clamp(0.0, 1.0);
                    let x1 = ((n.start + n.duration) / total).clamp(x0, 1.0);
                    let y_norm = 1.0 - ((n.pitch - low_p) / span_p).clamp(0.0, 1.0);
                    let col = inner.col + x0 * inner.width;
                    let w = ((x1 - x0) * inner.width).max(min_w).min(inner.col + inner.width - col);
                    let row = inner.row + y_norm * (inner.height - note_h).max(0.0);
                    if w > 0.0 {
                        prims.push(GpuPrimitive::Rect(GpuRectPrimitive {
                            rect: Rect {
                                col,
                                row,
                                width: w,
                                height: note_h,
                            },
                            color: note_color,
                        }));
                    }
                }
            }
        }

        if !super::get_bool_prop(&node.props, "show-viewport", true) {
            return prims;
        }

        // Ableton-style viewport frame with thick left & right vertical handles.
        let vx0 = (view_start / total).clamp(0.0, 1.0);
        let vx1 = ((view_start + view_dur) / total).clamp(vx0, 1.0);
        let min_box_w = 10.0 / cell_w;
        let box_w = ((vx1 - vx0) * node.rect.width)
            .max(min_box_w)
            .min(node.rect.width);
        let box_col = (node.rect.col + vx0 * node.rect.width)
            .min(node.rect.col + node.rect.width - box_w);
        let vr = Rect {
            col: box_col,
            row: node.rect.row,
            width: box_w,
            height: node.rect.height,
        };

        let horiz_px = super::ui_design_px(2.5);
        let handle_px = super::ui_design_px(4.0);
        let by = (horiz_px / cell_h).min(vr.height * 0.3);
        let bx = (handle_px / cell_w).min(vr.width * 0.35);

        // Top & bottom bars
        prims.push(GpuPrimitive::ForegroundRect(GpuRectPrimitive {
            rect: Rect { col: vr.col, row: vr.row, width: vr.width, height: by },
            color: vp_color,
        }));
        prims.push(GpuPrimitive::ForegroundRect(GpuRectPrimitive {
            rect: Rect {
                col: vr.col,
                row: vr.row + vr.height - by,
                width: vr.width,
                height: by,
            },
            color: vp_color,
        }));
        // Thick left & right grab handles
        prims.push(GpuPrimitive::ForegroundRect(GpuRectPrimitive {
            rect: Rect {
                col: vr.col,
                row: vr.row + by,
                width: bx,
                height: (vr.height - 2.0 * by).max(0.0),
            },
            color: vp_color,
        }));
        prims.push(GpuPrimitive::ForegroundRect(GpuRectPrimitive {
            rect: Rect {
                col: vr.col + vr.width - bx,
                row: vr.row + by,
                width: bx,
                height: (vr.height - 2.0 * by).max(0.0),
            },
            color: vp_color,
        }));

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
        _modifiers: KeyModifiers,
        cell_w: f32,
        cell_h: f32,
    ) -> MouseEventOutcome {
        let disabled = super::get_bool_prop(&node.props, "disabled", false);
        let width = node.rect.width.max(0.01);
        let (total, view_start, view_dur, min_dur, max_dur) = viewport_params(&node.props);
        let cell_w = cell_w.max(1.0);
        let cell_h = cell_h.max(1.0);
        let rel_col = local_col - node.rect.col;
        let rel_row = super::scroll::event_content_row(local_row) - node.rect.row;

        match mouse_kind {
            MouseEventKind::Down(MouseButton::Left) => {
                if !disabled {
                    let vx0 = (view_start / total).clamp(0.0, 1.0) * width;
                    let vx1 = ((view_start + view_dur) / total).clamp(0.0, 1.0) * width;
                    let handle_hit = (7.0 / cell_w).max(0.4);
                    let click_time = ((rel_col / width).clamp(0.0, 1.0)) * total;

                    let (mode, next_start, next_dur) =
                        if (rel_col - vx0).abs() <= handle_hit && (vx1 - vx0) > handle_hit * 1.5 {
                            (
                                DragMode::ResizeLeft {
                                    fixed_end: (view_start + view_dur).min(total),
                                },
                                view_start,
                                view_dur,
                            )
                        } else if (rel_col - vx1).abs() <= handle_hit
                            && (vx1 - vx0) > handle_hit * 1.5
                        {
                            (
                                DragMode::ResizeRight {
                                    fixed_start: view_start,
                                },
                                view_start,
                                view_dur,
                            )
                        } else if rel_col >= vx0 && rel_col <= vx1 {
                            let ratio = ((click_time - view_start) / view_dur.max(0.001))
                                .clamp(0.0, 1.0);
                            (
                                DragMode::PanAndZoom {
                                    anchor_local_col: rel_col,
                                    anchor_local_row: rel_row,
                                    initial_start: view_start,
                                    initial_duration: view_dur,
                                    anchor_time: click_time,
                                    anchor_ratio: ratio,
                                },
                                view_start,
                                view_dur,
                            )
                        } else {
                            let centered =
                                (click_time - view_dur * 0.5).clamp(0.0, (total - view_dur).max(0.0));
                            (
                                DragMode::PanAndZoom {
                                    anchor_local_col: rel_col,
                                    anchor_local_row: rel_row,
                                    initial_start: centered,
                                    initial_duration: view_dur,
                                    anchor_time: click_time,
                                    anchor_ratio: 0.5,
                                },
                                centered,
                                view_dur,
                            )
                        };
                    CLIP_DRAGS.with(|m| m.borrow_mut().insert(node.widget_id, mode));
                    if node.props.contains_key("on-mouse-down") {
                        return MouseEventOutcome::Dispatch(WidgetEvent::Custom(
                            make_view_change_payload("down", next_start, next_dur),
                        ));
                    }
                    if node.props.contains_key("on-change") {
                        return MouseEventOutcome::Dispatch(WidgetEvent::Custom(
                            make_view_change_payload("set-view", next_start, next_dur),
                        ));
                    }
                    return MouseEventOutcome::Consume;
                }
                if node.props.contains_key("on-mouse-down") {
                    return MouseEventOutcome::Dispatch(WidgetEvent::Custom(
                        make_view_change_payload("down", view_start, view_dur),
                    ));
                }
                MouseEventOutcome::Ignore
            }
            MouseEventKind::Drag(MouseButton::Left) if !disabled => {
                let Some(mode) = CLIP_DRAGS.with(|m| m.borrow().get(&node.widget_id).copied())
                else {
                    return MouseEventOutcome::Ignore;
                };
                let drag_time = ((rel_col / width).clamp(0.0, 1.0)) * total;
                let (next_start, next_dur) = match mode {
                    DragMode::ResizeLeft { fixed_end } => {
                        let new_dur = (fixed_end - drag_time).clamp(min_dur, max_dur);
                        let new_start = (fixed_end - new_dur).clamp(0.0, (total - new_dur).max(0.0));
                        (new_start, new_dur)
                    }
                    DragMode::ResizeRight { fixed_start } => {
                        let new_dur = (drag_time - fixed_start).clamp(min_dur, max_dur);
                        let new_start = fixed_start.clamp(0.0, (total - new_dur).max(0.0));
                        (new_start, new_dur)
                    }
                    DragMode::PanAndZoom {
                        anchor_local_col,
                        anchor_local_row,
                        initial_start,
                        initial_duration,
                        anchor_time,
                        anchor_ratio,
                    } => {
                        // Vertical drag zooms (drag down = zoom in, drag up = zoom out),
                        // matching Ableton's overview bar zoom gesture.
                        let dy_px = (rel_row - anchor_local_row) * cell_h;
                        let zoom_factor = 2.0_f32.powf(-dy_px / 90.0);
                        let new_dur = (initial_duration * zoom_factor).clamp(min_dur, max_dur);
                        let dx_time = ((rel_col - anchor_local_col) / width) * total;
                        let zoomed_start = if (new_dur - initial_duration).abs() > 1e-4 {
                            anchor_time - anchor_ratio * new_dur + dx_time
                        } else {
                            initial_start + dx_time
                        };
                        let new_start = zoomed_start.clamp(0.0, (total - new_dur).max(0.0));
                        (new_start, new_dur)
                    }
                };
                if node.props.contains_key("on-change") {
                    MouseEventOutcome::Dispatch(WidgetEvent::Custom(make_view_change_payload(
                        "set-view",
                        next_start,
                        next_dur,
                    )))
                } else {
                    MouseEventOutcome::Consume
                }
            }
            MouseEventKind::Up(MouseButton::Left) => {
                CLIP_DRAGS.with(|m| m.borrow_mut().remove(&node.widget_id));
                MouseEventOutcome::Consume
            }
            _ => MouseEventOutcome::Ignore,
        }
    }

    fn handle_event(&self, node: &LayoutNode, event: WidgetEvent) -> Option<EventOutput> {
        let WidgetEvent::Custom(payload) = event else {
            return None;
        };
        let kind = match &payload {
            Value::Map(map) => match map.get("type").map(|v| v.borrow().clone()) {
                Some(Value::Keyword(k)) | Some(Value::String(k)) => k,
                _ => return None,
            },
            _ => return None,
        };
        let prop_name = match kind.as_str() {
            "down" => "on-mouse-down",
            "set-view" => "on-change",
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
    use crate::vm::BindingKind;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    #[test]
    fn clip_overview_accepts_reactive_ref_props_and_moves_viewport_without_relayout() {
        let start_slot = Arc::new(AtomicU64::new(0.0_f64.to_bits()));
        let dur_slot = Arc::new(AtomicU64::new(8.0_f64.to_bits()));

        // Verify build_widget accepts ReactiveRef for :view-start and :view-duration
        // (regression against bindable_props contract).
        let widget = crate::widgets::build_widget(
            "clip-overview",
            vec![
                Value::Keyword("total-duration".to_string()),
                Value::Number(32.0),
                Value::Keyword("view-start".to_string()),
                Value::ReactiveRef {
                    namespace: "piano-roll-view".to_string(),
                    field: "start".to_string(),
                    index: None,
                    kind: BindingKind::Float,
                    slot: start_slot.clone(),
                },
                Value::Keyword("view-duration".to_string()),
                Value::ReactiveRef {
                    namespace: "piano-roll-view".to_string(),
                    field: "duration".to_string(),
                    index: None,
                    kind: BindingKind::Float,
                    slot: dur_slot.clone(),
                },
                Value::Keyword("width".to_string()),
                Value::Number(32.0),
                Value::Keyword("height".to_string()),
                Value::Number(2.0),
            ],
        );
        let Value::Map(map) = &widget else {
            panic!("expected widget map, got diagnostic");
        };
        assert!(
            !map.contains_key("__widget-diagnostic"),
            "clip-overview rejected ReactiveRef binding"
        );

        let mut props = HashMap::new();
        for (k, v) in map {
            props.insert(k.clone(), v.borrow().clone());
        }
        let node = LayoutNode {
            widget_id: 77,
            stable_widget_id: None,
            subtree_root_id: None,
            parent_subtree_root_id: None,
            stable_key: None,
            widget_type: "clip-overview".to_string(),
            rect: Rect { col: 0.0, row: 0.0, width: 32.0, height: 2.0 },
            props,
            children: Vec::new(),
            focusable: false,
            animation: Default::default(),
        };
        let viewport = WidgetViewport {
            cell_w: 10.0,
            cell_h: 20.0,
            vp_w: 1000.0,
            vp_h: 400.0,
            time_seconds: 0.0,
            focused_widget_id: None,
            focused_branch: false,
            overlay_viewport_bottom: 20.0,
            scroll_top: 0.0,
            scroll_left: 0.0,
            inherited_hover: false,
        };

        let prims_a = CLIP_OVERVIEW_WIDGET.build_primitives("clip-overview", &node, viewport);
        let top_bar_a = prims_a
            .iter()
            .find_map(|p| match p {
                GpuPrimitive::ForegroundRect(r) => Some(r.rect),
                _ => None,
            })
            .expect("viewport top bar");
        assert!((top_bar_a.col - 0.0).abs() < 1e-3);
        assert!((top_bar_a.width - 8.0).abs() < 1e-3);

        // Mutate the bound slots directly (no relayout / no Lisp re-eval) and repaint.
        start_slot.store(16.0_f64.to_bits(), Ordering::Relaxed);
        dur_slot.store(12.0_f64.to_bits(), Ordering::Relaxed);
        let prims_b = CLIP_OVERVIEW_WIDGET.build_primitives("clip-overview", &node, viewport);
        let top_bar_b = prims_b
            .iter()
            .find_map(|p| match p {
                GpuPrimitive::ForegroundRect(r) => Some(r.rect),
                _ => None,
            })
            .expect("viewport top bar after slot update");
        assert!((top_bar_b.col - 16.0).abs() < 1e-3);
        assert!((top_bar_b.width - 12.0).abs() < 1e-3);

        // With :show-viewport false, the viewport indicator bars are omitted.
        let mut hidden_node = node.clone();
        hidden_node
            .props
            .insert("show-viewport".to_string(), Value::Bool(false));
        let prims_hidden =
            CLIP_OVERVIEW_WIDGET.build_primitives("clip-overview", &hidden_node, viewport);
        assert!(
            !prims_hidden
                .iter()
                .any(|p| matches!(p, GpuPrimitive::ForegroundRect(_))),
            "show-viewport false must omit viewport indicator bars"
        );
    }

    #[test]
    fn clip_overview_mouse_uses_node_rect_offset_for_click_and_drag() {
        let mut props = HashMap::new();
        props.insert("total-duration".to_string(), Value::Number(32.0));
        props.insert("view-start".to_string(), Value::Number(0.0));
        props.insert("view-duration".to_string(), Value::Number(8.0));
        props.insert("on-change".to_string(), Value::Bool(true));

        let node = LayoutNode {
            widget_id: 99,
            stable_widget_id: None,
            subtree_root_id: None,
            parent_subtree_root_id: None,
            stable_key: None,
            widget_type: "clip-overview".to_string(),
            rect: Rect { col: 110.0, row: 42.0, width: 32.0, height: 2.0 },
            props,
            children: Vec::new(),
            focusable: false,
            animation: Default::default(),
        };

        // Click at midpoint of the offset widget (col = 110 + 16 = 126 -> time = 16).
        // Viewport duration is 8, so centered start should be 12 (not clamped to 24!).
        let down = CLIP_OVERVIEW_WIDGET.mouse_event(
            &node,
            MouseEventKind::Down(MouseButton::Left),
            126.0,
            43.0,
            None,
            None,
            KeyModifiers::NONE,
            10.0,
            20.0,
        );
        let MouseEventOutcome::Dispatch(WidgetEvent::Custom(Value::Map(m))) = down else {
            panic!("expected set-view dispatch on click");
        };
        let start = match *m["start"].borrow() {
            Value::Number(v) => v,
            _ => panic!("expected numeric start"),
        };
        assert!((start - 12.0).abs() < 1e-3, "expected start=12, got {start}");

        // Drag right by 4 cells (col = 130 -> +4 steps) -> start should move to 16.
        let drag = CLIP_OVERVIEW_WIDGET.mouse_event(
            &node,
            MouseEventKind::Drag(MouseButton::Left),
            130.0,
            43.0,
            None,
            None,
            KeyModifiers::NONE,
            10.0,
            20.0,
        );
        let MouseEventOutcome::Dispatch(WidgetEvent::Custom(Value::Map(m2))) = drag else {
            panic!("expected set-view dispatch on drag");
        };
        let start2 = match *m2["start"].borrow() {
            Value::Number(v) => v,
            _ => panic!("expected numeric start"),
        };
        assert!((start2 - 16.0).abs() < 1e-3, "expected start=16, got {start2}");
    }
}
