use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use super::menu_style::rounded_rect_primitive;
use super::{
    CellBuffer, GpuPrimitive, GpuProportionalTextPrimitive, GpuRectPrimitive,
    GpuShadedMeshPrimitive, GpuShadedVertex, WidgetDefinition, get_f32_prop, resolve_named_color,
    styled_cell, ui_design_px,
};
use crate::backend::Color;
use crate::layout::{
    Constraints, DEFAULT_FONT_SIZE, LayoutNode, MeasureCtx, Rect, Size, f64_to_f32, get_prop_num,
    prop_is_keyword,
};
use crate::theme;
use crate::vm::Value;

pub struct MixerMeterWidget;

pub static MIXER_METER_WIDGET: MixerMeterWidget = MixerMeterWidget;

/// Unified dB range matching `sequencer::mixer_volume` (-60 dB .. +6 dB).
const DB_TOP: f32 = 6.0;
const DB_BOTTOM: f32 = -60.0;
const DB_SPAN: f32 = DB_TOP - DB_BOTTOM;
/// Level threshold (in 0..1 corresponding to -60..0 dBFS) where the green bar
/// transitions to Ableton amber-yellow (-6 dBFS).
const YELLOW_LEVEL: f32 = 0.90;
/// Level threshold at/above 0 dBFS that lights the red headroom clip cap.
const CLIP_LEVEL: f32 = 0.995;
/// Minimum peak level before drawing a floating peak-hold marker (~ -58.5 dBFS),
/// preventing near-silent noise floor ticks from leaving a sliver at -60 dB.
const PEAK_HOLD_MIN_LEVEL: f32 = 0.025;

/// Sparse Ableton-style dB labels (0 / 24 / 48) when the meter is shrunk compact.
const TINY_LABELS: [(f32, &str); 3] = [
    (0.0, "0"),
    (-24.0, "24"),
    (-48.0, "48"),
];

/// Compact dB labels (every 12 dB) when the meter is short.
const COMPACT_LABELS: [(f32, &str); 6] = [
    (0.0, "0"),
    (-12.0, "12"),
    (-24.0, "24"),
    (-36.0, "36"),
    (-48.0, "48"),
    (-60.0, "60"),
];

/// Expanded Ableton-style dB labels (every 6 dB, including +6) when the meter
/// has vertical room.
const TALL_LABELS: [(f32, &str); 12] = [
    (6.0, "6"),
    (0.0, "0"),
    (-6.0, "6"),
    (-12.0, "12"),
    (-18.0, "18"),
    (-24.0, "24"),
    (-30.0, "30"),
    (-36.0, "36"),
    (-42.0, "42"),
    (-48.0, "48"),
    (-54.0, "54"),
    (-60.0, "60"),
];

/// Tick marks on the left of the trough: `(db, is_major)`. Every 12 dB mark
/// (`0, -12, -24, -36, -48, -60`) is brighter; intermediate 6 dB marks are
/// slightly dimmer, matching Ableton Live's alternating tick contrast.
const TICKS_DB: [(f32, bool); 12] = [
    (6.0, false),
    (0.0, true),
    (-6.0, false),
    (-12.0, true),
    (-18.0, false),
    (-24.0, true),
    (-30.0, false),
    (-36.0, true),
    (-42.0, false),
    (-48.0, true),
    (-54.0, false),
    (-60.0, true),
];

const TROUGH_BORDER_COLOR: Color = Color::rgba(0.04, 0.045, 0.05, 1.0);
const TROUGH_BG_COLOR: Color = Color::rgba(0.095, 0.10, 0.11, 1.0);
const STEREO_DIVIDER_COLOR: Color = Color::rgba(0.32, 0.33, 0.36, 0.90);
const ZERO_DB_LINE_COLOR: Color = Color::rgba(0.68, 0.70, 0.73, 0.94);
const TICK_MAJOR_COLOR: Color = Color::rgba(0.72, 0.74, 0.77, 0.95);
const TICK_MINOR_COLOR: Color = Color::rgba(0.45, 0.47, 0.50, 0.62);
const GREEN_COLOR: Color = Color::rgba(0.08, 0.92, 0.34, 1.0);
const YELLOW_COLOR: Color = Color::rgba(0.95, 0.87, 0.15, 1.0);
const CLIP_COLOR: Color = Color::rgba(0.96, 0.21, 0.18, 1.0);
const PEAK_HOLD_COLOR: Color = Color::rgba(0.94, 0.92, 0.16, 1.0);

const PEAK_HOLD_SECONDS: f32 = 1.25;
const PEAK_FALL_RATE: f32 = 0.42;

#[derive(Clone, Copy, Default)]
struct ChannelPeakHold {
    level: f32,
    hold_until: f32,
}

#[derive(Clone, Copy, Default)]
struct MeterPeakHold {
    left: ChannelPeakHold,
    right: ChannelPeakHold,
    last_time: f32,
}

fn peak_hold_store() -> &'static Mutex<HashMap<u64, MeterPeakHold>> {
    static STORE: OnceLock<Mutex<HashMap<u64, MeterPeakHold>>> = OnceLock::new();
    STORE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn step_channel_peak(state: &mut ChannelPeakHold, level: f32, now: f32, dt: f32) -> f32 {
    if level >= state.level {
        state.level = level;
        state.hold_until = now + PEAK_HOLD_SECONDS;
    } else if now >= state.hold_until {
        state.level = (state.level - PEAK_FALL_RATE * dt).max(level);
    }
    state.level
}

fn update_peak_hold(widget_id: u64, level_l: f32, level_r: f32, time_seconds: f32) -> (f32, f32) {
    if time_seconds <= 0.0 {
        return (level_l, level_r);
    }
    let Ok(mut store) = peak_hold_store().lock() else {
        return (level_l, level_r);
    };
    let entry = store.entry(widget_id).or_insert_with(|| MeterPeakHold {
        left: ChannelPeakHold {
            level: level_l,
            hold_until: time_seconds + PEAK_HOLD_SECONDS,
        },
        right: ChannelPeakHold {
            level: level_r,
            hold_until: time_seconds + PEAK_HOLD_SECONDS,
        },
        last_time: time_seconds,
    });
    let dt = (time_seconds - entry.last_time).clamp(0.0, 0.25);
    entry.last_time = time_seconds;
    let peak_l = step_channel_peak(&mut entry.left, level_l, time_seconds, dt);
    let peak_r = step_channel_peak(&mut entry.right, level_r, time_seconds, dt);
    if peak_l <= 0.001 && peak_r <= 0.001 && level_l <= 0.001 && level_r <= 0.001 {
        store.remove(&widget_id);
        return (0.0, 0.0);
    }
    (peak_l, peak_r)
}

/// Normalized vertical position along the meter scale: 0.0 at +6 dB (top), 1.0 at -60 dB (bottom).
fn db_to_pos(db: f32) -> f32 {
    ((DB_TOP - db) / DB_SPAN).clamp(0.0, 1.0)
}

/// Maps a 0..1 meter level (-60..0 dBFS) into the -60..+6 dB scale position (1.0 at -60, 6/66 at 0).
fn level_to_pos(level: f32) -> f32 {
    let db = DB_BOTTOM + level.clamp(0.0, 1.0) * (0.0 - DB_BOTTOM);
    db_to_pos(db)
}

/// Maps a 0..1 fader value (-60..+6 dB, matching `mixer_volume`) into scale position (0.0 at +6, 1.0 at -60).
fn fader_to_pos(value: f32) -> f32 {
    1.0 - value.clamp(0.0, 1.0)
}

/// The text row that puts a scale label's digits on its tick. The text
/// renderer centres a run's cap band in the one-cell row starting at `row`,
/// whatever the font size, so the digits' centre is `row + 0.5`;
/// `font_height` is the digits' own height, which keeps the first and last
/// labels wholly inside the meter.
fn label_row(scale_top: f32, scale_bottom: f32, position: f32, font_height: f32) -> f32 {
    let scale_height = (scale_bottom - scale_top).max(0.0);
    let half = font_height * 0.5;
    let tick = scale_top + position.clamp(0.0, 1.0) * scale_height;
    let center = tick.min(scale_bottom - half).max(scale_top + half);
    center - 0.5
}

fn push_channel_fill(
    prims: &mut Vec<GpuPrimitive>,
    col: f32,
    width: f32,
    inner_top: f32,
    inner_bottom: f32,
    scale_top: f32,
    scale_bottom: f32,
    level: f32,
) {
    if level <= 0.001 || width <= 0.0 {
        return;
    }
    let scale_h = (scale_bottom - scale_top).max(0.0);
    let y_at = |lvl: f32| scale_top + level_to_pos(lvl) * scale_h;

    let green_top_lvl = level.min(YELLOW_LEVEL);
    if green_top_lvl > 0.001 {
        let y_top = y_at(green_top_lvl);
        let h = (inner_bottom - y_top).max(0.0);
        if h > 0.0 {
            prims.push(GpuPrimitive::Rect(GpuRectPrimitive {
                rect: Rect {
                    row: y_top,
                    col,
                    width,
                    height: h,
                },
                color: GREEN_COLOR,
            }));
        }
    }

    if level > YELLOW_LEVEL {
        let yellow_bot = y_at(YELLOW_LEVEL);
        let yellow_top = y_at(level.min(1.0));
        let h = (yellow_bot - yellow_top).max(0.0);
        if h > 0.0 {
            prims.push(GpuPrimitive::Rect(GpuRectPrimitive {
                rect: Rect {
                    row: yellow_top,
                    col,
                    width,
                    height: h,
                },
                color: YELLOW_COLOR,
            }));
        }
    }

    if level >= CLIP_LEVEL {
        let zero_y = scale_top + db_to_pos(0.0) * scale_h;
        let clip_h = (zero_y - inner_top).max(0.0);
        if clip_h > 0.0 {
            prims.push(GpuPrimitive::Rect(GpuRectPrimitive {
                rect: Rect {
                    row: inner_top,
                    col,
                    width,
                    height: clip_h,
                },
                color: CLIP_COLOR,
            }));
        }
    }
}

/// Emits a filled triangle with a 1.25-pixel alpha-feathered fringe along all
/// three edges (computed in pixel space so diagonal edges stay smooth despite
/// non-square cells).
fn push_aa_triangle(
    prims: &mut Vec<GpuPrimitive>,
    pts: [[f32; 2]; 3],
    color: Color,
    cell_w: f32,
    cell_h: f32,
) {
    let feather_px = 1.25_f32;
    let zero = Color::rgba(color.r, color.g, color.b, 0.0);
    let mut offsets = [[0.0_f32; 2]; 3];
    for edge in 0..3 {
        let a = pts[edge];
        let b = pts[(edge + 1) % 3];
        let c = pts[(edge + 2) % 3];
        let dx = (b[0] - a[0]) * cell_w;
        let dy = (b[1] - a[1]) * cell_h;
        let len = (dx * dx + dy * dy).sqrt().max(1e-5);
        let mut nx = dy / len;
        let mut ny = -dx / len;
        let cx = (c[0] - a[0]) * cell_w;
        let cy = (c[1] - a[1]) * cell_h;
        if nx * cx + ny * cy > 0.0 {
            nx = -nx;
            ny = -ny;
        }
        offsets[edge] = [nx * feather_px / cell_w, ny * feather_px / cell_h];
    }

    let mut vertices = Vec::with_capacity(36);
    // Solid core triangle.
    for p in pts {
        vertices.push(GpuShadedVertex { point: p, color });
    }
    // Feathered edge quads.
    for edge in 0..3 {
        let a = pts[edge];
        let b = pts[(edge + 1) % 3];
        let off = offsets[edge];
        let ao = [a[0] + off[0], a[1] + off[1]];
        let bo = [b[0] + off[0], b[1] + off[1]];
        vertices.push(GpuShadedVertex { point: a, color });
        vertices.push(GpuShadedVertex { point: b, color });
        vertices.push(GpuShadedVertex { point: bo, color: zero });
        vertices.push(GpuShadedVertex { point: a, color });
        vertices.push(GpuShadedVertex { point: bo, color: zero });
        vertices.push(GpuShadedVertex { point: ao, color: zero });
    }
    // Feathered corner fans so tips/corners never leave a 1px gap.
    for corner in 0..3 {
        let v = pts[corner];
        let prev = offsets[(corner + 2) % 3];
        let next = offsets[corner];
        vertices.push(GpuShadedVertex { point: v, color });
        vertices.push(GpuShadedVertex {
            point: [v[0] + prev[0], v[1] + prev[1]],
            color: zero,
        });
        vertices.push(GpuShadedVertex {
            point: [v[0] + next[0], v[1] + next[1]],
            color: zero,
        });
    }

    prims.push(GpuPrimitive::ForegroundMesh(GpuShadedMeshPrimitive {
        vertices,
    }));
}

fn push_peak_hold_line(
    prims: &mut Vec<GpuPrimitive>,
    col: f32,
    width: f32,
    scale_top: f32,
    scale_bottom: f32,
    level: f32,
    peak: f32,
    line_h: f32,
) {
    if peak <= PEAK_HOLD_MIN_LEVEL || peak <= level + 0.015 || width <= 0.0 {
        return;
    }
    let scale_h = (scale_bottom - scale_top).max(0.0);
    let y = (scale_top + level_to_pos(peak) * scale_h - line_h * 0.5)
        .clamp(scale_top, (scale_bottom - line_h).max(scale_top));
    let color = if peak >= CLIP_LEVEL {
        CLIP_COLOR
    } else {
        PEAK_HOLD_COLOR
    };
    prims.push(GpuPrimitive::Rect(GpuRectPrimitive {
        rect: Rect {
            row: y,
            col,
            width,
            height: line_h,
        },
        color,
    }));
}

impl WidgetDefinition for MixerMeterWidget {
    fn names(&self) -> &'static [&'static str] {
        &["mixer-meter"]
    }

    fn doc(&self) -> &'static str {
        "Ableton-style stereo mixer level meter and optional volume fader handle: a rounded dark \
trough with continuous stereo L/R bars (green up to -6 dB, amber up to 0 dB, red clip cap \
above 0 dB), vertical stereo divider, 0 dB reference line, floating peak-hold markers, \
alternating-brightness 6 dB tick marks on the left, and an adaptive dB scale on the right \
(0..60 by 12 dB when compact, 6..60 by 6 dB when tall). :level-l and :level-r are 0..1 \
bar heights (-60..0 dBFS); pass live bindings (e.g. #'t.peak-l) so the meter follows audio \
without rebuilding the tree. Pass optional :value (0..1 matching -60..+6 dB, e.g. \
#'t.volume) to draw the right-pointing fader triangle aligned to the dB scale. Supports \
:height :fill to grow with a resizable mixer panel. \
Example: (mixer-meter :value #'t.volume :level-l #'t.peak-l :level-r #'t.peak-r :height :fill)"
    }

    fn completion_props(&self) -> &'static [&'static str] {
        &[
            "level-l",
            "level-r",
            "peak-l",
            "peak-r",
            "value",
            "handle-color",
            "segments",
            "segment-gap",
            "bar-width",
            "bar-gap",
            "label-gap",
            "label-color",
            "font-size",
            "label-height",
            "label-top-inset",
            "width",
            "height",
        ]
    }

    fn size_affecting_props(&self) -> &'static [&'static str] {
        &["width", "height", "font-size"]
    }

    fn bindable_props(&self) -> &'static [&'static str] {
        &["level-l", "level-r", "peak-l", "peak-r", "value"]
    }

    fn measure(
        &self,
        node: &Value,
        _children: &[&Value],
        constraints: Constraints,
        _ctx: &MeasureCtx<'_>,
        _measure_child: &mut dyn FnMut(&Value, Constraints) -> Option<Size>,
    ) -> Option<Size> {
        let has_value = matches!(node, Value::Map(map) if map.contains_key("value"));
        let default_width = if has_value { 5.10 } else { 2.60 };
        let width = if prop_is_keyword(node, "width", "fill") && constraints.max_width.is_finite() {
            constraints.max_width
        } else {
            get_prop_num(node, "width")
                .map(f64_to_f32)
                .unwrap_or(default_width)
        };
        let height =
            if prop_is_keyword(node, "height", "fill") && constraints.max_height.is_finite() {
                constraints.max_height
            } else {
                get_prop_num(node, "height").map(f64_to_f32).unwrap_or(4.24)
            };
        Some(Size { width, height })
    }

    fn tui_render(&self, props: &HashMap<String, Value>, rect: Rect, buf: &mut CellBuffer) {
        let color = resolve_named_color(props, "label-color", theme::WIDGET_LABEL_FG());
        let row = rect.row.round() as u16;
        let col = rect.col.round() as u16;
        for (idx, (_, text)) in COMPACT_LABELS.iter().enumerate() {
            for (ch_idx, ch) in text.chars().enumerate() {
                buf.set(
                    row + idx as u16,
                    col + ch_idx as u16,
                    styled_cell(ch, color, None),
                );
            }
        }
    }

    fn build_primitives(
        &self,
        _widget_type: &str,
        node: &LayoutNode,
        viewport: super::WidgetViewport,
    ) -> Vec<GpuPrimitive> {
        let level_l = get_f32_prop(&node.props, "level-l", 0.0).clamp(0.0, 1.0);
        let level_r = get_f32_prop(&node.props, "level-r", 0.0).clamp(0.0, 1.0);
        let has_handle = node.props.contains_key("value");
        let fader_value = if has_handle {
            Some(get_f32_prop(&node.props, "value", 60.0 / 66.0).clamp(0.0, 1.0))
        } else {
            None
        };

        let (auto_peak_l, auto_peak_r) =
            update_peak_hold(node.widget_id, level_l, level_r, viewport.time_seconds);
        let peak_l = if node.props.contains_key("peak-l") {
            get_f32_prop(&node.props, "peak-l", auto_peak_l).clamp(0.0, 1.0)
        } else {
            auto_peak_l
        };
        let peak_r = if node.props.contains_key("peak-r") {
            get_f32_prop(&node.props, "peak-r", auto_peak_r).clamp(0.0, 1.0)
        } else {
            auto_peak_r
        };

        let label_color = resolve_named_color(&node.props, "label-color", theme::WIDGET_LABEL_FG());
        let handle_color =
            resolve_named_color(&node.props, "handle-color", theme::MIXER_VOLUME_HANDLE());

        let cell_w = viewport.cell_w.max(1.0);
        let cell_h = viewport.cell_h.max(1.0);
        let px_w = |design_px: f32| ui_design_px(design_px) / cell_w;
        let px_h = |design_px: f32| ui_design_px(design_px) / cell_h;

        // Compact font sizing matching Ableton's crisp dB scale.
        let tall_scale = node.rect.height >= 9.5;
        let auto_font_size = if tall_scale { 8.0 } else { 7.2 };
        let font_size = if node.props.contains_key("font-size") {
            get_f32_prop(&node.props, "font-size", DEFAULT_FONT_SIZE * 0.5)
        } else {
            auto_font_size
        };
        let font_height = get_f32_prop(&node.props, "label-height", if tall_scale { 0.40 } else { 0.34 });

        let border_x = px_w(1.5);
        let border_y = px_h(1.5);
        let divider_w = px_w(1.5);
        let line_h = px_h(2.0);
        let tick_w = px_w(6.0);
        let tick_h = px_h(2.0);
        let tick_gap = px_w(4.0);

        // Reserve space for the two-digit right-side dB labels + right breathing
        // margin so numbers stay cleanly inside the mixer strip at every width.
        let right_pad = px_w(4.5);
        let label_reserve = if tall_scale { 1.32 } else { 1.18 };
        let label_gap = get_f32_prop(&node.props, "label-gap", 0.24);
        let right_side = label_gap + label_reserve + right_pad;

        let desired_handle_w = if has_handle {
            get_f32_prop(&node.props, "handle-width", 1.85)
        } else {
            0.0
        };
        // Generous Ableton-width stereo trough (~5px wider than the thin prototype).
        let desired_bar_w = get_f32_prop(&node.props, "bar-width", 0.64);
        let desired_trough_w = border_x * 2.0 + desired_bar_w * 2.0 + divider_w;

        let left_avail = (node.rect.width - right_side).max(0.8);
        let (handle_zone_w, trough_w) = if desired_handle_w + desired_trough_w <= left_avail {
            // Right-anchor the handle + trough + labels inside `node.rect` so any
            // extra width sits gracefully to the left without pushing labels out.
            (left_avail - desired_trough_w, desired_trough_w)
        } else if has_handle {
            let scale = left_avail / (desired_handle_w + desired_trough_w).max(0.001);
            (desired_handle_w * scale, desired_trough_w * scale)
        } else {
            (0.0, left_avail.min(desired_trough_w))
        };
        let bar_w = ((trough_w - border_x * 2.0 - divider_w) * 0.5).max(0.12);

        let trough_col = node.rect.col + handle_zone_w;
        let outer_trough = Rect {
            row: node.rect.row,
            col: trough_col,
            width: trough_w,
            height: node.rect.height,
        };
        let inner_trough = Rect {
            row: outer_trough.row + border_y,
            col: outer_trough.col + border_x,
            width: (outer_trough.width - border_x * 2.0).max(0.0),
            height: (outer_trough.height - border_y * 2.0).max(0.0),
        };

        // Leave a subtle Ableton-style top/bottom breathing inset inside the trough
        // so +6 and 60 sit cleanly inside the ends (with a small -inf foot at bottom).
        let pad_top = px_h(6.0).min(inner_trough.height * 0.045);
        let pad_bottom = px_h(10.0).min(inner_trough.height * 0.065);
        let scale_top = inner_trough.row + pad_top;
        let scale_bottom = (inner_trough.row + inner_trough.height - pad_bottom).max(scale_top);
        let scale_h = (scale_bottom - scale_top).max(0.0);

        let mut prims = Vec::with_capacity(40);

        // 1. Rounded dark trough (crisp thin border + recessed charcoal fill).
        prims.push(rounded_rect_primitive(
            outer_trough,
            TROUGH_BORDER_COLOR,
            3.5,
            viewport,
        ));
        prims.push(rounded_rect_primitive(
            inner_trough,
            TROUGH_BG_COLOR,
            2.5,
            viewport,
        ));

        // 2. Left 6 dB tick marks with alternating major/minor brightness
        // (major 12 dB ticks only when compact so ticks never crowd into a blur).
        if has_handle {
            let major_only = node.rect.height < 3.2;
            let tick_col = (outer_trough.col - tick_gap - tick_w).max(node.rect.col);
            for (db, is_major) in TICKS_DB {
                if major_only && !is_major {
                    continue;
                }
                let tick_y = scale_top + db_to_pos(db) * scale_h - tick_h * 0.5;
                prims.push(GpuPrimitive::Rect(GpuRectPrimitive {
                    rect: Rect {
                        row: tick_y,
                        col: tick_col,
                        width: tick_w,
                        height: tick_h,
                    },
                    color: if is_major {
                        TICK_MAJOR_COLOR
                    } else {
                        TICK_MINOR_COLOR
                    },
                }));
            }
        }

        // 3. Stereo L/R continuous bar fills inside the trough.
        let left_bar_col = inner_trough.col;
        let divider_col = left_bar_col + bar_w;
        let right_bar_col = divider_col + divider_w;
        let inner_bottom = inner_trough.row + inner_trough.height;
        push_channel_fill(
            &mut prims,
            left_bar_col,
            bar_w,
            inner_trough.row,
            inner_bottom,
            scale_top,
            scale_bottom,
            level_l,
        );
        push_channel_fill(
            &mut prims,
            right_bar_col,
            bar_w,
            inner_trough.row,
            inner_bottom,
            scale_top,
            scale_bottom,
            level_r,
        );

        // 4. Center vertical stereo divider running top to bottom of the inner trough.
        prims.push(GpuPrimitive::Rect(GpuRectPrimitive {
            rect: Rect {
                row: inner_trough.row,
                col: divider_col,
                width: divider_w,
                height: inner_trough.height,
            },
            color: STEREO_DIVIDER_COLOR,
        }));

        // 5. 0 dB horizontal reference line across the trough.
        let zero_y = scale_top + db_to_pos(0.0) * scale_h - line_h * 0.5;
        prims.push(GpuPrimitive::Rect(GpuRectPrimitive {
            rect: Rect {
                row: zero_y,
                col: inner_trough.col,
                width: inner_trough.width,
                height: line_h,
            },
            color: ZERO_DB_LINE_COLOR,
        }));

        // 6. Peak-hold horizontal markers per channel.
        let peak_h = px_h(2.5);
        push_peak_hold_line(
            &mut prims,
            left_bar_col,
            bar_w,
            scale_top,
            scale_bottom,
            level_l,
            peak_l,
            peak_h,
        );
        push_peak_hold_line(
            &mut prims,
            right_bar_col,
            bar_w,
            scale_top,
            scale_bottom,
            level_r,
            peak_r,
            peak_h,
        );

        // 7. Bold, anti-aliased right-pointing Ableton fader handle triangle.
        if let Some(value) = fader_value {
            let tip_y = scale_top + fader_to_pos(value) * scale_h;
            let tri_gap = px_w(2.5);
            let tri_w = px_w(22.4).min((handle_zone_w - tri_gap).max(0.2));
            let tri_half_h = if node.rect.height < 3.5 {
                px_h(12.4)
                    .min(inner_trough.height * 0.18)
                    .max(px_h(6.0))
            } else {
                px_h(12.4)
            };
            let tip_x = (outer_trough.col - tri_gap).max(node.rect.col + tri_w);
            let base_x = (tip_x - tri_w).max(node.rect.col);
            push_aa_triangle(
                &mut prims,
                [
                    [base_x, tip_y - tri_half_h],
                    [base_x, tip_y + tri_half_h],
                    [tip_x, tip_y],
                ],
                handle_color,
                cell_w,
                cell_h,
            );
        }

        // 8. Right-side dB scale labels (6 dB when tall, 12 dB when compact,
        // 0/24/48 when tiny, omitted when ultra-short).
        let label_col = outer_trough.col + outer_trough.width + label_gap;
        let labels: &[(f32, &str)] = if tall_scale {
            &TALL_LABELS
        } else if node.rect.height >= 3.8 {
            &COMPACT_LABELS
        } else if node.rect.height >= 1.7 {
            &TINY_LABELS
        } else {
            &[]
        };
        for &(db, text) in labels {
            prims.push(GpuPrimitive::ProportionalText(
                GpuProportionalTextPrimitive {
                    row: label_row(scale_top, scale_bottom, db_to_pos(db), font_height),
                    col: label_col,
                    align_width: 0.0,
                    h_align: 0.0,
                    text: text.to_string(),
                    font_size,
                    scale: 1.0,
                    fg: label_color,
                    bg: theme::BG(),
                    face: crate::ui::glyph_atlas::TextFace::Regular,
                    fade_width: 0.0,
                },
            ));
        }

        prims
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use crate::widget_render::WidgetViewport;

    fn test_viewport(time_seconds: f32) -> WidgetViewport {
        WidgetViewport {
            cell_w: 16.0,
            cell_h: 32.0,
            vp_w: 1600.0,
            vp_h: 1000.0,
            time_seconds,
            focused_widget_id: None,
            focused_branch: false,
            overlay_viewport_bottom: 50.0,
            scroll_top: 0.0,
            scroll_left: 0.0,
            inherited_hover: false,
        }
    }

    fn test_node(rect: Rect, props: HashMap<String, Value>) -> LayoutNode {
        LayoutNode {
            widget_id: 1,
            stable_widget_id: None,
            subtree_root_id: None,
            parent_subtree_root_id: None,
            stable_key: None,
            widget_type: "mixer-meter".to_string(),
            rect,
            props,
            children: Vec::new(),
            focusable: false,
            animation: Default::default(),
        }
    }

    #[test]
    fn scale_aligns_fader_and_meter_at_zero_db() {
        let unity_fader = 60.0 / 66.0;
        assert!((fader_to_pos(unity_fader) - db_to_pos(0.0)).abs() < 0.0001);
        assert!((level_to_pos(1.0) - db_to_pos(0.0)).abs() < 0.0001);
        assert!((level_to_pos(0.0) - db_to_pos(-60.0)).abs() < 0.0001);
        assert!((fader_to_pos(1.0) - db_to_pos(6.0)).abs() < 0.0001);
    }

    #[test]
    fn labels_stay_within_meter_scale_extents() {
        let scale_top = 10.1;
        let scale_bottom = 14.1;
        let digits = |db| {
            let center = label_row(scale_top, scale_bottom, db_to_pos(db), 0.36) + 0.5;
            (center - 0.18, center + 0.18)
        };
        assert!(digits(0.0).0 >= scale_top - 0.0001);
        assert!(
            (digits(-60.0).1 - scale_bottom).abs() < 0.0001,
            "the 60 label ends at the meter's bottom edge, not below it"
        );
        let (top, bottom) = digits(-24.0);
        let tick = scale_top + db_to_pos(-24.0) * (scale_bottom - scale_top);
        assert!(
            ((top + bottom) * 0.5 - tick).abs() < 0.0001,
            "inner labels sit on their dB tick"
        );
    }

    #[test]
    fn metal_primitives_render_trough_handle_ticks_zero_line_and_adaptive_labels() {
        let tall_rect = Rect {
            row: 10.0,
            col: 3.0,
            width: 4.95,
            height: 12.0,
        };
        let mut props = HashMap::new();
        props.insert("value".to_string(), Value::Number(60.0 / 66.0));
        props.insert("level-l".to_string(), Value::Number(0.5));
        props.insert("level-r".to_string(), Value::Number(0.5));
        props.insert("peak-l".to_string(), Value::Number(0.8));
        props.insert("peak-r".to_string(), Value::Number(0.8));
        let node = test_node(tall_rect, props.clone());
        let prims = MIXER_METER_WIDGET.build_primitives("mixer-meter", &node, test_viewport(0.0));

        let triangle_tip_y = prims
            .iter()
            .find_map(|prim| match prim {
                GpuPrimitive::ForegroundMesh(mesh) if mesh.vertices.len() >= 3 => {
                    Some(mesh.vertices[2].point[1])
                }
                _ => None,
            })
            .expect("anti-aliased fader triangle handle");
        let zero_line_row = prims
            .iter()
            .find_map(|prim| match prim {
                GpuPrimitive::Rect(r) if r.color == ZERO_DB_LINE_COLOR => {
                    Some(r.rect.row + r.rect.height * 0.5)
                }
                _ => None,
            })
            .expect("0 dB reference line");
        assert!(
            (triangle_tip_y - zero_line_row).abs() < 0.01,
            "unity fader triangle tip should align with the 0 dB reference line: tip={}, zero={}",
            triangle_tip_y,
            zero_line_row
        );

        let major_ticks = prims
            .iter()
            .filter(|prim| matches!(prim, GpuPrimitive::Rect(r) if r.color == TICK_MAJOR_COLOR))
            .count();
        let minor_ticks = prims
            .iter()
            .filter(|prim| matches!(prim, GpuPrimitive::Rect(r) if r.color == TICK_MINOR_COLOR))
            .count();
        assert_eq!(major_ticks, 6, "major 12 dB ticks are brighter");
        assert_eq!(minor_ticks, 6, "minor 6 dB ticks are dimmer");

        let green_bars = prims
            .iter()
            .filter(|prim| matches!(prim, GpuPrimitive::Rect(r) if r.color == GREEN_COLOR))
            .count();
        assert_eq!(green_bars, 2, "stereo L/R green bars");

        let peak_lines = prims
            .iter()
            .filter(|prim| matches!(prim, GpuPrimitive::Rect(r) if r.color == PEAK_HOLD_COLOR))
            .count();
        assert_eq!(peak_lines, 2, "stereo L/R peak hold lines");

        let tall_labels: Vec<&str> = prims
            .iter()
            .filter_map(|prim| match prim {
                GpuPrimitive::ProportionalText(text) => Some(text.text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(
            tall_labels,
            vec!["6", "0", "6", "12", "18", "24", "30", "36", "42", "48", "54", "60"]
        );

        // Labels stay inside node.rect with right padding.
        for prim in &prims {
            if let GpuPrimitive::ProportionalText(text) = prim {
                assert!(
                    text.col + 1.0 <= tall_rect.col + tall_rect.width,
                    "label '{}' at col {} should stay inside rect right {}",
                    text.text,
                    text.col,
                    tall_rect.col + tall_rect.width
                );
            }
        }

        // Compact height switches back to 12 dB label steps.
        let compact_rect = Rect {
            row: 10.0,
            col: 3.0,
            width: 4.95,
            height: 4.24,
        };
        let compact_node = test_node(compact_rect, props);
        let compact_prims =
            MIXER_METER_WIDGET.build_primitives("mixer-meter", &compact_node, test_viewport(0.0));
        let compact_labels: Vec<&str> = compact_prims
            .iter()
            .filter_map(|prim| match prim {
                GpuPrimitive::ProportionalText(text) => Some(text.text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(compact_labels, vec!["0", "12", "24", "36", "48", "60"]);
    }

    #[test]
    fn metal_primitives_resolve_reactive_ref_levels_at_draw_time() {
        let slots = crate::reactive::ReactiveBindingStore::default();
        let mut registry = crate::reactive::ReactiveRegistry::with_float_slots(slots.clone());
        registry.register("APP", vec![("peak", Value::Number(0.0))], true);

        let rect = Rect {
            row: 10.0,
            col: 3.0,
            width: 2.60,
            height: 4.24,
        };
        let mut props = HashMap::new();
        props.insert(
            "level-l".to_string(),
            Value::ReactiveRef {
                namespace: "APP".to_string(),
                field: "peak".to_string(),
                index: None,
                kind: crate::vm::BindingKind::Float,
                slot: slots.slot("APP", "peak"),
            },
        );
        let node = test_node(rect, props);
        let viewport = test_viewport(0.0);

        let has_color = |prims: Vec<GpuPrimitive>, target: Color| {
            prims
                .into_iter()
                .any(|prim| matches!(prim, GpuPrimitive::Rect(r) if r.color == target))
        };

        assert!(!has_color(
            MIXER_METER_WIDGET.build_primitives("mixer-meter", &node, viewport),
            GREEN_COLOR
        ));

        registry.set("APP", "peak", Value::Number(1.0), false);
        let prims = MIXER_METER_WIDGET.build_primitives("mixer-meter", &node, viewport);
        assert!(has_color(prims.clone(), GREEN_COLOR));
        assert!(has_color(prims.clone(), YELLOW_COLOR));
        assert!(has_color(prims, CLIP_COLOR));
    }

    #[test]
    fn measure_fills_available_height_when_fill_requested() {
        let mut props = HashMap::new();
        props.insert(
            "height".to_string(),
            std::rc::Rc::new(std::cell::RefCell::new(Value::Keyword("fill".to_string()))),
        );
        props.insert(
            "value".to_string(),
            std::rc::Rc::new(std::cell::RefCell::new(Value::Number(0.5))),
        );
        let node = Value::Map(props);
        let constraints = Constraints {
            min_width: 0.0,
            max_width: 20.0,
            min_height: 0.0,
            max_height: 18.5,
            aspect: 1.0,
        };
        let ctx = MeasureCtx {
            text_measurer: None,
            cell_w: 16.0,
            cell_h: 32.0,
            inherited_font_size: DEFAULT_FONT_SIZE,
        };
        let size = MIXER_METER_WIDGET
            .measure(&node, &[], constraints, &ctx, &mut |_, _| None)
            .expect("measured size");
        assert!((size.width - 5.10).abs() < 0.001);
        assert!((size.height - 18.5).abs() < 0.001);
    }

    #[test]
    fn tiny_meter_renders_sparse_ableton_db_labels_and_hides_when_ultra_short() {
        let mut props = HashMap::new();
        props.insert("value".to_string(), Value::Number(60.0 / 66.0));
        props.insert("level-l".to_string(), Value::Number(0.5));
        props.insert("level-r".to_string(), Value::Number(0.5));

        let labels_at = |height: f32| -> Vec<String> {
            let rect = Rect {
                row: 10.0,
                col: 3.0,
                width: 4.95,
                height,
            };
            let node = test_node(rect, props.clone());
            MIXER_METER_WIDGET
                .build_primitives("mixer-meter", &node, test_viewport(0.0))
                .into_iter()
                .filter_map(|p| match p {
                    GpuPrimitive::ProportionalText(t) => Some(t.text),
                    _ => None,
                })
                .collect()
        };

        assert_eq!(labels_at(2.4), vec!["0", "24", "48"]);
        assert!(labels_at(1.2).is_empty());
        assert_eq!(labels_at(4.5), vec!["0", "12", "24", "36", "48", "60"]);
    }
}
