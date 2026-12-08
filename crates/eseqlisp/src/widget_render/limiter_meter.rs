//! Dual stereo Ceiling + Gain Reduction meter for the built-in Limiter
//! (Ableton Live 12 Limiter style).
//!
//! Left pair: stereo level bars (green with bright peak-hold lines) and a
//! draggable cyan left-pointing Ceiling / Threshold triangle on a shared
//! warped 0 / 3 / 6 / 12 / 24 dB scale.
//! Center: dB scale numbers (`0`, `3`, `6`, `12`, `24`) with major and minor
//! tick marks facing both meter pairs.
//! Right pair: stereo Gain Reduction bars hanging down from 0 dB (amber/orange
//! with peak-hold lines).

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
use crate::live_audio::LimiterMeterFrame;
use crate::theme;
use crate::vm::Value;

pub struct LimiterMeterWidget;

pub static LIMITER_METER_WIDGET: LimiterMeterWidget = LimiterMeterWidget;

const METER_FLOOR_DB: f32 = -24.0;
const METER_TOP_DB: f32 = 0.0;
const VERT_PAD: f32 = 0.28;

#[derive(Clone, Debug, PartialEq)]
pub struct LimiterMeterRequest {
    pub data_key: String,
    pub source: LiveAudioSourceSelector,
}

pub fn request_from_props(props: &HashMap<String, Value>) -> LimiterMeterRequest {
    let source = source_from_props(props);
    let data_key = format!("limiter-meter:{}", source.key_fragment());
    LimiterMeterRequest { data_key, source }
}

/// Collects live meter requests for every visible `limiter-meter` widget so
/// the host polls their Limiter DSP nodes.
pub fn collect_limiter_meter_requests(layout: &LayoutNode) -> Vec<LimiterMeterRequest> {
    fn collect(node: &LayoutNode, requests: &mut Vec<LimiterMeterRequest>) {
        if node.widget_type == "limiter-meter"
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
        Value::ReactiveRef { slot, .. } => Some(crate::reactive::read_float_slot(slot) as f32),
        _ => None,
    }
}

fn prop_num(props: &HashMap<String, Value>, key: &str, default: f32) -> f32 {
    props.get(key).and_then(value_num).unwrap_or(default)
}

/// Warped vertical dB axis matching Ableton Live 12 Limiter:
/// `0 dB` -> `0.00`, `-3 dB` -> `0.25`, `-6 dB` -> `0.50`,
/// `-12 dB` -> `0.80`, `-24 dB` -> `1.00`.
pub fn db_to_y(db: f32) -> f32 {
    let atten = (-db).clamp(0.0, 24.0);
    if atten <= 6.0 {
        atten / 12.0
    } else if atten <= 12.0 {
        0.50 + (atten - 6.0) * (0.30 / 6.0)
    } else {
        0.80 + (atten - 12.0) * (0.20 / 12.0)
    }
}

/// Exact inverse of [`db_to_y`] for dragging the Ceiling / Threshold marker.
pub fn y_to_db(y: f32) -> f32 {
    let y = y.clamp(0.0, 1.0);
    let atten = if y <= 0.50 {
        y * 12.0
    } else if y <= 0.80 {
        6.0 + (y - 0.50) * (6.0 / 0.30)
    } else {
        12.0 + (y - 0.80) * (12.0 / 0.20)
    };
    (-atten).clamp(METER_FLOOR_DB, METER_TOP_DB)
}

fn silent_frame() -> LimiterMeterFrame {
    LimiterMeterFrame {
        revision: 0,
        level_db: [-60.0, -60.0],
        peak_db: [-60.0, -60.0],
        gr_db: [0.0, 0.0],
        gr_peak_db: [0.0, 0.0],
        clip_activity: 0.0,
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

/// Horizontal regions inside the widget's rect:
/// `[left_l, left_r] [pointer+left_ticks | numbers | right_ticks] [gr_l, gr_r]`
struct MeterColumns {
    track_top: f32,
    track_height: f32,
    left_bar_col: f32,
    left_bar_w: f32,
    bar_gap: f32,
    left_edge_right: f32,
    scale_col: f32,
    scale_w: f32,
    gr_bar_col: f32,
    gr_bar_w: f32,
}

fn compute_columns(area: Rect, cell_w: f32) -> MeterColumns {
    let track_top = area.row + VERT_PAD;
    let track_height = (area.height - 2.0 * VERT_PAD).max(1.0);
    // Stereo pair width (~32% each), center scale + ticks (~36%).
    let pair_w = (area.width * 0.31).max(1.6);
    let bar_gap = (1.5 / cell_w.max(1.0)).clamp(0.06, 0.16);
    let single_w = ((pair_w - bar_gap) * 0.5).max(0.5);
    let left_bar_col = area.col + 0.15;
    let left_edge_right = left_bar_col + single_w * 2.0 + bar_gap;
    let gr_bar_col = area.col + area.width - 0.15 - (single_w * 2.0 + bar_gap);
    let scale_col = left_edge_right;
    let scale_w = (gr_bar_col - left_edge_right).max(1.0);
    MeterColumns {
        track_top,
        track_height,
        left_bar_col,
        left_bar_w: single_w,
        bar_gap,
        left_edge_right,
        scale_col,
        scale_w,
        gr_bar_col,
        gr_bar_w: single_w,
    }
}

impl WidgetDefinition for LimiterMeterWidget {
    fn names(&self) -> &'static [&'static str] {
        &["limiter-meter"]
    }

    fn doc(&self) -> &'static str {
        "Ableton Live 12-style stereo Ceiling + Gain Reduction meter for the built-in Limiter. \
Left stereo bars show level and peak hold with a draggable cyan Ceiling/Threshold triangle; \
center shows the warped 0/3/6/12/24 dB scale; right stereo bars show Gain Reduction hanging \
from 0 dB. :source is (dict :kind :track-effect :index track :slot slot) or :bus-effect. \
:ceiling (dB, -24..0, bindable) positions the cyan pointer; dragging the left meter/pointer \
calls :on-change with the new dB value."
    }

    fn completion_props(&self) -> &'static [&'static str] {
        &[
            "source",
            "ceiling",
            "on-change",
            "background-color",
            "track-color",
            "level-color",
            "peak-color",
            "gr-color",
            "pointer-color",
            "scale-color",
            "width",
            "height",
        ]
    }

    fn size_affecting_props(&self) -> &'static [&'static str] {
        &["width", "height"]
    }

    fn bindable_props(&self) -> &'static [&'static str] {
        &["ceiling"]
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
                .unwrap_or(14.5)
                .min(constraints.max_width)
                .max(6.0),
            height: get_prop_num(node, "height")
                .map(f64_to_f32)
                .unwrap_or(6.4)
                .max(3.0),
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
        _modifiers: KeyModifiers,
        _cell_w: f32,
        _cell_h: f32,
    ) -> MouseEventOutcome {
        let local_row = super::scroll::event_content_row(local_row);
        let active_col = drag_start.map(|(c, _)| c).unwrap_or(local_col);
        // Only the left stereo bar + cyan triangle + left scale margin drag Ceiling.
        let drag_right_limit = node.rect.col + node.rect.width * 0.62;
        if active_col > drag_right_limit {
            return MouseEventOutcome::Ignore;
        }
        match mouse_kind {
            MouseEventKind::Down(MouseButton::Left) | MouseEventKind::Drag(MouseButton::Left) => {
                let track_top = node.rect.row + VERT_PAD;
                let track_h = (node.rect.height - 2.0 * VERT_PAD).max(0.1);
                let y_norm = ((local_row - track_top) / track_h).clamp(0.0, 1.0);
                MouseEventOutcome::Dispatch(WidgetEvent::SetNormalized(y_norm))
            }
            _ => MouseEventOutcome::Ignore,
        }
    }

    fn handle_event(&self, node: &LayoutNode, event: WidgetEvent) -> Option<EventOutput> {
        let WidgetEvent::SetNormalized(y_norm) = event else {
            return None;
        };
        let callback = node.props.get("on-change")?.clone();
        // Quantize gently to 0.1 dB steps for crisp, clean Ableton feel.
        let db = (y_to_db(y_norm) * 10.0).round() / 10.0;
        Some(EventOutput {
            callback,
            args: vec![Value::Number(db as f64)],
        })
    }

    fn tui_render(&self, props: &HashMap<String, Value>, rect_area: Rect, buf: &mut CellBuffer) {
        let request = request_from_props(props);
        let frame = crate::live_audio::limiter_meter_frame(&request.data_key)
            .unwrap_or_else(silent_frame);
        let ceiling = prop_num(props, "ceiling", -0.3).clamp(METER_FLOOR_DB, METER_TOP_DB);
        let h = rect_area.height.floor().max(2.0) as usize;
        let w = rect_area.width.floor().max(6.0) as usize;
        let level_color = resolve_named_color(props, "level-color", Color::rgba(0.07, 0.84, 0.32, 1.0));
        let gr_color = resolve_named_color(props, "gr-color", theme::COMPRESSOR_GR());
        let ptr_color = resolve_named_color(props, "pointer-color", theme::COMPRESSOR_THRESHOLD());
        let row0 = rect_area.row.floor() as u16;
        let col0 = rect_area.col.floor() as u16;
        let ceil_row = (db_to_y(ceiling) * (h - 1) as f32).round() as usize;
        for ch in 0..2 {
            let lvl_top = (db_to_y(frame.level_db[ch]) * (h - 1) as f32).round() as usize;
            for r in lvl_top..h {
                buf.set(row0 + r as u16, col0 + ch as u16, styled_cell('█', level_color, None));
            }
            let gr_bot = (db_to_y(frame.gr_db[ch]) * (h - 1) as f32).round() as usize;
            let gr_col = col0 + (w.saturating_sub(2) + ch) as u16;
            for r in 0..gr_bot.min(h) {
                buf.set(row0 + r as u16, gr_col, styled_cell('█', gr_color, None));
            }
        }
        buf.set(row0 + ceil_row.min(h - 1) as u16, col0 + 2, styled_cell('◀', ptr_color, None));
    }

    fn build_primitives(
        &self,
        _widget_type: &str,
        node: &LayoutNode,
        viewport: WidgetViewport,
    ) -> Vec<GpuPrimitive> {
        let request = request_from_props(&node.props);
        let frame = crate::live_audio::limiter_meter_frame(&request.data_key)
            .unwrap_or_else(silent_frame);
        let ceiling = prop_num(&node.props, "ceiling", -0.3).clamp(METER_FLOOR_DB, METER_TOP_DB);
        let area = node.rect;
        let (cell_w, cell_h) = (viewport.cell_w.max(1.0), viewport.cell_h.max(1.0));
        let cols = compute_columns(area, cell_w);

        let track_color = resolve_named_color(
            &node.props,
            "track-color",
            Color::rgba(0.145, 0.155, 0.175, 1.0),
        );
        let level_color = resolve_named_color(
            &node.props,
            "level-color",
            Color::rgba(0.06, 0.80, 0.30, 1.0),
        );
        let peak_color = resolve_named_color(
            &node.props,
            "peak-color",
            Color::rgba(0.20, 0.96, 0.42, 1.0),
        );
        let clip_color = Color::rgba(0.98, 0.72, 0.18, 1.0);
        let gr_color =
            resolve_named_color(&node.props, "gr-color", Color::rgba(0.95, 0.60, 0.16, 1.0));
        let gr_peak_color = Color::rgba(1.0, 0.78, 0.36, 1.0);
        let pointer_color = resolve_named_color(
            &node.props,
            "pointer-color",
            Color::rgba(0.26, 0.85, 0.96, 1.0),
        );
        let scale_color = resolve_named_color(
            &node.props,
            "scale-color",
            Color::rgba(0.68, 0.70, 0.74, 1.0),
        );
        let tick_major_color = Color::rgba(0.45, 0.47, 0.52, 0.95);
        let tick_minor_color = Color::rgba(0.32, 0.34, 0.38, 0.85);

        let mut prims = Vec::with_capacity(64);
        let track_bottom = cols.track_top + cols.track_height;
        let peak_line_h = (2.0 / cell_h).max(0.07);
        let tick_h = (1.1 / cell_h).max(0.045);

        // 1. Left stereo tracks + green level bars + peak hold lines.
        let active_bar_color = if frame.clip_activity > 0.25 {
            Color::rgba(
                level_color.r + (clip_color.r - level_color.r) * (frame.clip_activity * 0.35),
                level_color.g + (clip_color.g - level_color.g) * (frame.clip_activity * 0.35),
                level_color.b + (clip_color.b - level_color.b) * (frame.clip_activity * 0.35),
                1.0,
            )
        } else {
            level_color
        };
        for ch in 0..2 {
            let x = cols.left_bar_col + ch as f32 * (cols.left_bar_w + cols.bar_gap);
            prims.push(rect(x, cols.track_top, cols.left_bar_w, cols.track_height, track_color));

            let lvl = frame.level_db[ch];
            if lvl > METER_FLOOR_DB + 0.05 {
                let top_y = cols.track_top + db_to_y(lvl) * cols.track_height;
                let fill_h = (track_bottom - top_y).max(0.0);
                if fill_h > 0.01 {
                    prims.push(rect(x, top_y, cols.left_bar_w, fill_h, active_bar_color));
                }
            }
            let peak = frame.peak_db[ch];
            if peak > METER_FLOOR_DB + 0.05 {
                let peak_y = (cols.track_top + db_to_y(peak) * cols.track_height)
                    .clamp(cols.track_top, track_bottom - peak_line_h);
                prims.push(rect(x, peak_y, cols.left_bar_w, peak_line_h, peak_color));
            }
        }

        // 2. Right stereo GR tracks + orange GR bars hanging from 0 dB + peak hold.
        for ch in 0..2 {
            let x = cols.gr_bar_col + ch as f32 * (cols.gr_bar_w + cols.bar_gap);
            prims.push(rect(x, cols.track_top, cols.gr_bar_w, cols.track_height, track_color));

            let gr = frame.gr_db[ch];
            if gr < -0.05 {
                let gr_h = (db_to_y(gr) * cols.track_height).clamp(0.0, cols.track_height);
                if gr_h > 0.01 {
                    prims.push(rect(x, cols.track_top, cols.gr_bar_w, gr_h, gr_color));
                }
            }
            let gr_peak = frame.gr_peak_db[ch];
            if gr_peak < -0.05 {
                let pk_y = (cols.track_top + db_to_y(gr_peak) * cols.track_height - peak_line_h)
                    .clamp(cols.track_top, track_bottom - peak_line_h);
                prims.push(rect(x, pk_y, cols.gr_bar_w, peak_line_h, gr_peak_color));
            }
        }

        // 3. Center scale ticks (both left & right sides) and dB labels.
        let tick_margin = 0.22;
        let major_tick_w = (cols.scale_w * 0.14).clamp(0.32, 0.60);
        let minor_tick_w = major_tick_w * 0.62;
        for &(db, major) in &[
            (0.0f32, true),
            (-1.0, false),
            (-2.0, false),
            (-3.0, true),
            (-4.0, false),
            (-5.0, false),
            (-6.0, true),
            (-8.0, false),
            (-10.0, false),
            (-12.0, true),
            (-24.0, true),
        ] {
            let y = cols.track_top + db_to_y(db) * cols.track_height - tick_h * 0.5;
            let tw = if major { major_tick_w } else { minor_tick_w };
            let tc = if major { tick_major_color } else { tick_minor_color };
            // Left tick (facing Ceiling meter)
            prims.push(rect(cols.left_edge_right + tick_margin, y, tw, tick_h, tc));
            // Right tick (facing GR meter)
            prims.push(rect(cols.gr_bar_col - tick_margin - tw, y, tw, tick_h, tc));
        }

        let font_size = 8.2f32;
        let text_col = cols.scale_col + major_tick_w + tick_margin;
        let text_w = (cols.scale_w - 2.0 * (major_tick_w + tick_margin)).max(1.0);
        for &(db, label) in &[
            (0.0f32, "0"),
            (-3.0, "3"),
            (-6.0, "6"),
            (-12.0, "12"),
            (-24.0, "24"),
        ] {
            let y_center = cols.track_top + db_to_y(db) * cols.track_height;
            // Center glyph vertically around tick y.
            let text_row = y_center - 0.42;
            prims.push(text(
                text_row,
                text_col,
                text_w,
                0.5,
                label.to_string(),
                font_size,
                scale_color,
            ));
        }

        // 4. Draggable cyan left-pointing Ceiling / Threshold triangle (◀).
        let ceil_y = cols.track_top + db_to_y(ceiling) * cols.track_height;
        let tri_w = (major_tick_w * 1.45).clamp(0.55, 0.95);
        let tri_half_h = (tri_w * cell_w / cell_h) * 0.55;
        let tip_x = cols.left_edge_right + 0.08;
        let base_x = tip_x + tri_w;
        prims.push(GpuPrimitive::Triangle(GpuTrianglePrimitive {
            points: [
                [tip_x, ceil_y],
                [base_x, ceil_y - tri_half_h],
                [base_x, ceil_y + tri_half_h],
            ],
            color: pointer_color,
        }));

        prims
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::live_audio::publish_limiter_meter_frame;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn viewport() -> WidgetViewport {
        WidgetViewport::window(10.0, 20.0, 800.0, 480.0, 0.0)
    }

    fn make_node(widget_id: u64, rect: Rect, props: HashMap<String, Value>) -> LayoutNode {
        LayoutNode {
            widget_id,
            stable_widget_id: None,
            subtree_root_id: None,
            parent_subtree_root_id: None,
            stable_key: None,
            widget_type: "limiter-meter".to_string(),
            rect,
            props,
            children: Vec::new(),
            focusable: false,
            animation: Default::default(),
        }
    }

    #[test]
    fn warped_db_scale_round_trips_accurately() {
        for db in [0.0f32, -0.3, -1.5, -3.0, -4.5, -6.0, -9.0, -12.0, -18.0, -24.0] {
            let y = db_to_y(db);
            let back = y_to_db(y);
            assert!(
                (back - db).abs() < 1.0e-4,
                "db={db} -> y={y} -> back={back}"
            );
        }
    }

    #[test]
    fn reactive_ceiling_prop_is_bindable_and_moves_triangle() {
        assert!(LIMITER_METER_WIDGET.bindable_props().contains(&"ceiling"));
        let slot = Arc::new(AtomicU64::new((-0.3_f64).to_bits()));
        let mut props = HashMap::new();
        props.insert(
            "ceiling".to_string(),
            Value::ReactiveRef {
                namespace: "SEQ".to_string(),
                field: "limiter-ceiling".to_string(),
                index: None,
                kind: crate::vm::BindingKind::Float,
                slot: Arc::clone(&slot),
            },
        );
        let layout = make_node(
            1,
            Rect {
                row: 0.0,
                col: 0.0,
                width: 14.5,
                height: 6.4,
            },
            props,
        );
        let key = request_from_props(&layout.props).data_key;
        publish_limiter_meter_frame(
            key,
            LimiterMeterFrame {
                revision: 1,
                level_db: [-6.0, -4.0],
                peak_db: [-2.0, -1.5],
                gr_db: [-3.0, -3.0],
                gr_peak_db: [-5.0, -5.0],
                clip_activity: 0.0,
            },
        );
        let tri_y = |prims: &[GpuPrimitive]| -> f32 {
            prims
                .iter()
                .find_map(|p| match p {
                    GpuPrimitive::Triangle(t) => Some(t.points[0][1]),
                    _ => None,
                })
                .expect("ceiling triangle")
        };
        let y_top = tri_y(&LIMITER_METER_WIDGET.build_primitives("limiter-meter", &layout, viewport()));
        slot.store((-12.0_f64).to_bits(), Ordering::Release);
        let y_low = tri_y(&LIMITER_METER_WIDGET.build_primitives("limiter-meter", &layout, viewport()));
        assert!(
            y_low > y_top + 2.0,
            "lowering reactive ceiling should move triangle down: top={y_top}, low={y_low}"
        );
    }

    #[test]
    fn dragging_left_meter_invokes_on_change_with_db_value() {
        let mut props = HashMap::new();
        props.insert("on-change".to_string(), Value::Symbol("cb".to_string()));
        let layout = make_node(
            2,
            Rect {
                row: 2.0,
                col: 1.0,
                width: 14.0,
                height: 6.56,
            },
            props,
        );
        let mid_row = layout.rect.row + VERT_PAD + (layout.rect.height - 2.0 * VERT_PAD) * 0.5;
        let outcome = LIMITER_METER_WIDGET.mouse_event(
            &layout,
            MouseEventKind::Drag(MouseButton::Left),
            layout.rect.col + 2.0,
            mid_row,
            Some((layout.rect.col + 2.0, mid_row)),
            None,
            KeyModifiers::NONE,
            10.0,
            20.0,
        );
        let MouseEventOutcome::Dispatch(ev) = outcome else {
            panic!("expected drag dispatch");
        };
        let output = LIMITER_METER_WIDGET
            .handle_event(&layout, ev)
            .expect("handle_event output");
        assert_eq!(output.args, vec![Value::Number(-6.0)]);
    }
}
