//! Live view of a DGen `(probe …)` tap inside custom instrument and effect UIs.
//!
//! Displays a named probe from the live DGen instance identified by `:source`
//! (`LiveAudioSourceSelector`), so multiple instances of the same `dsp.lisp`
//! on different tracks, buses, or rack slots render independently. Reads flow
//! through `crate::live_audio::PaintResourceStore`, so probe updates repaint
//! this widget without re-running Lisp or layout.

use std::cell::RefCell;
use std::collections::HashMap;
use std::time::Instant;

use super::live_audio::{LiveAudioSourceSelector, optional_source_from_props, prop_keyword};
use super::scope::{fill_extent, points_for_plot_width};
use super::stroke::ShadedMesh;
use super::{
    CellBuffer, GpuLiveSpectrogramPrimitive, GpuPrimitive, GpuProportionalTextPrimitive,
    GpuRectPrimitive, WidgetDefinition, WidgetViewport, get_bool_prop, get_f32_prop,
    resolve_named_color, styled_cell,
};
use crate::backend::Color;
use crate::layout::{Constraints, LayoutNode, MeasureCtx, Rect, Size};
use crate::live_audio::{
    ProbeFrame, probe_frame_for, probe_spectrogram_key, source_probe_instance, spectrogram_frame,
};
use crate::theme;
use crate::ui::glyph_atlas::TextFace;
use crate::vm::Value;

pub struct ProbeViewWidget;

pub static PROBE_VIEW_WIDGET: ProbeViewWidget = ProbeViewWidget;

const NO_VALUE_TEXT: &str = "—";
const TRACE_HALF_WIDTH_PX: f32 = 0.85;
const OVERLAY_HALF_WIDTH_PX: f32 = 0.7;
const GRID_HALF_WIDTH_PX: f32 = 0.45;
const GUIDE_HALF_WIDTH_PX: f32 = 0.65;
const DEFAULT_WINDOW_SECONDS: f32 = 3.0;
const PEAK_HOLD_SECONDS: f32 = 0.45;
const PEAK_DECAY_PER_SEC: f32 = 0.55;
const SPECTROGRAM_MIN_HZ: f32 = 20.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProbeViewMode {
    Number,
    Meter,
    Scope,
    Spectrogram,
    Bars,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProbeScopeTimebase {
    Scroll,
    Fast,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ScopeFillMode {
    None,
    Top,
    Bottom,
    Zero,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct ProbeViewRequest {
    pub source: LiveAudioSourceSelector,
    pub source_key: String,
    pub probe_id: String,
    pub occurrence: u32,
    pub needs_history: bool,
}

fn value_num(value: &Value) -> Option<f32> {
    match value {
        Value::Number(n) if n.is_finite() => Some(*n as f32),
        Value::ReactiveRef { slot, .. } => {
            let v = crate::reactive::read_float_slot(slot) as f32;
            v.is_finite().then_some(v)
        }
        _ => None,
    }
}

fn prop_optional_f32(props: &HashMap<String, Value>, key: &str) -> Option<f32> {
    props.get(key).and_then(value_num)
}

fn prop_u32(props: &HashMap<String, Value>, key: &str, default: u32) -> u32 {
    props
        .get(key)
        .and_then(value_num)
        .filter(|v| *v >= 0.0)
        .map(|v| v.round() as u32)
        .unwrap_or(default)
}

fn view_mode_from_props(props: &HashMap<String, Value>) -> ProbeViewMode {
    match prop_keyword(props, "view").as_deref() {
        Some("meter") => ProbeViewMode::Meter,
        Some("scope") => ProbeViewMode::Scope,
        Some("spectrogram") => ProbeViewMode::Spectrogram,
        Some("bars") => ProbeViewMode::Bars,
        _ => ProbeViewMode::Number,
    }
}

fn timebase_from_props(props: &HashMap<String, Value>) -> ProbeScopeTimebase {
    match prop_keyword(props, "timebase").as_deref() {
        Some("fast") => ProbeScopeTimebase::Fast,
        _ => ProbeScopeTimebase::Scroll,
    }
}

fn fill_mode_from_props(props: &HashMap<String, Value>) -> ScopeFillMode {
    match prop_keyword(props, "fill").as_deref() {
        Some("top") => ScopeFillMode::Top,
        Some("bottom") => ScopeFillMode::Bottom,
        Some("zero") => ScopeFillMode::Zero,
        _ => ScopeFillMode::None,
    }
}

/// Collect live probe watch requests from every visible `probe-view` widget.
pub fn collect_probe_view_requests(layout: &LayoutNode) -> Vec<ProbeViewRequest> {
    fn collect(node: &LayoutNode, out: &mut Vec<ProbeViewRequest>) {
        if node.widget_type == "probe-view" && node.rect.width > 0.0 && node.rect.height > 0.0 {
            if let Some(source) = optional_source_from_props(&node.props) {
                let source_key = source.key_fragment();
                let view = view_mode_from_props(&node.props);
                let needs_history =
                    view == ProbeViewMode::Scope && timebase_from_props(&node.props) == ProbeScopeTimebase::Scroll;
                if let Some(probe_id) = prop_keyword(&node.props, "probe").filter(|s| !s.is_empty()) {
                    out.push(ProbeViewRequest {
                        source: source.clone(),
                        source_key: source_key.clone(),
                        probe_id,
                        occurrence: prop_u32(&node.props, "occurrence", 0),
                        needs_history,
                    });
                }
                if matches!(view, ProbeViewMode::Scope | ProbeViewMode::Bars)
                    && let Some(overlay_id) =
                        prop_keyword(&node.props, "overlay-probe").filter(|s| !s.is_empty())
                {
                    out.push(ProbeViewRequest {
                        source,
                        source_key,
                        probe_id: overlay_id,
                        occurrence: prop_u32(&node.props, "overlay-occurrence", 0),
                        needs_history,
                    });
                }
            }
        } else if node.widget_type == "curve-editor"
            && node.rect.width > 0.0
            && node.rect.height > 0.0
            && let Some(source) = optional_source_from_props(&node.props)
            && let Some(probe_id) = prop_keyword(&node.props, "phase-probe").filter(|s| !s.is_empty())
        {
            let source_key = source.key_fragment();
            out.push(ProbeViewRequest {
                source,
                source_key,
                probe_id,
                occurrence: prop_u32(&node.props, "phase-occurrence", 0),
                needs_history: false,
            });
        }
        for child in &node.children {
            collect(child, out);
        }
    }
    let mut requests = Vec::new();
    collect(layout, &mut requests);
    requests
}

fn format_number(value: f32, decimals: Option<usize>, unit: Option<&str>) -> String {
    let base = if value.is_nan() {
        "NaN".to_string()
    } else if value.is_infinite() {
        if value > 0.0 { "inf" } else { "-inf" }.to_string()
    } else if let Some(d) = decimals {
        let rounded = if value.abs() < 0.5 * 10f32.powi(-(d as i32)) {
            0.0
        } else {
            value
        };
        format!("{rounded:.d$}")
    } else {
        format_sig4(value)
    };
    match unit {
        Some(suffix) if !suffix.is_empty() => format!("{base}{suffix}"),
        _ => base,
    }
}

fn format_range_label(value: f32) -> String {
    if value.is_finite() && value.abs() < 1e5 && (value - value.round()).abs() < 1e-3 {
        let rounded = if value.abs() < 1e-3 { 0.0 } else { value.round() };
        format!("{rounded:.0}")
    } else {
        format_sig4(value)
    }
}

fn format_sig4(value: f32) -> String {
    if value == 0.0 {
        return "0".to_string();
    }
    let value = f64::from(value);
    let mut exponent = value.abs().log10().floor() as i32;
    for _ in 0..2 {
        if !(-3..5).contains(&exponent) {
            break;
        }
        let decimals = (3 - exponent).max(0) as usize;
        let text = format!("{value:.decimals$}");
        let rounded = text.parse::<f64>().unwrap_or(value).abs();
        if rounded >= 10f64.powi(exponent + 1) {
            exponent += 1;
            continue;
        }
        return text;
    }
    format!("{value:.3e}")
}

#[derive(Clone, Copy)]
struct PeakHoldEntry {
    value: f32,
    held_at: Instant,
    updated_at: Instant,
}

thread_local! {
    static METER_PEAKS: RefCell<HashMap<String, PeakHoldEntry>> = RefCell::new(HashMap::new());
}

fn update_peak_hold(key: &str, current: f32, origin: f32, min_v: f32, max_v: f32) -> f32 {
    let span = (max_v - min_v).abs().max(1e-6);
    let now = Instant::now();
    METER_PEAKS.with(|peaks| {
        let mut map = peaks.borrow_mut();
        if map.len() > 256 {
            map.retain(|_, entry| now.duration_since(entry.updated_at).as_secs_f32() < 30.0);
        }
        let entry = map.entry(key.to_string()).or_insert(PeakHoldEntry {
            value: current,
            held_at: now,
            updated_at: now,
        });
        let cur_dist = (current - origin).abs();
        let held_dist = (entry.value - origin).abs();
        let same_side = (current - origin) * (entry.value - origin) >= 0.0;
        if !entry.value.is_finite() || !same_side || cur_dist >= held_dist {
            entry.value = current;
            entry.held_at = now;
            entry.updated_at = now;
        } else {
            let dt = now.duration_since(entry.updated_at).as_secs_f32().clamp(0.0, 0.25);
            entry.updated_at = now;
            if now.duration_since(entry.held_at).as_secs_f32() >= PEAK_HOLD_SECONDS {
                let step = span * PEAK_DECAY_PER_SEC * dt;
                let dir = (origin - entry.value).signum();
                let next = entry.value + dir * step;
                if (next - origin).abs() <= cur_dist || (next - origin) * (entry.value - origin) <= 0.0 {
                    entry.value = current;
                } else {
                    entry.value = next;
                }
            }
        }
        entry.value.clamp(min_v.min(max_v), min_v.max(max_v))
    })
}

fn resolve_y_range(
    props: &HashMap<String, Value>,
    frame: Option<&ProbeFrame>,
    pairs: Option<&[(f32, f32)]>,
) -> (f32, f32) {
    let fixed_min = prop_optional_f32(props, "min");
    let fixed_max = prop_optional_f32(props, "max");
    if let (Some(lo), Some(hi)) = (fixed_min, fixed_max)
        && lo < hi
    {
        return (lo, hi);
    }
    let auto = frame
        .and_then(|f| f.display_range)
        .or_else(|| pairs.and_then(finite_extent))
        .unwrap_or((-1.0, 1.0));
    let lo = fixed_min.unwrap_or(auto.0);
    let hi = fixed_max.unwrap_or(auto.1);
    if lo < hi {
        (lo, hi)
    } else {
        (lo - 1.0, lo + 1.0)
    }
}

fn finite_extent(pairs: &[(f32, f32)]) -> Option<(f32, f32)> {
    let mut lo = f32::INFINITY;
    let mut hi = f32::NEG_INFINITY;
    for &(a, b) in pairs {
        for v in [a, b] {
            if v.is_finite() {
                lo = lo.min(v);
                hi = hi.max(v);
            }
        }
    }
    if lo <= hi {
        let span = hi - lo;
        if span <= 1e-6 {
            let pad = (hi.abs() * 0.1).max(1e-3);
            Some((lo - pad, hi + pad))
        } else {
            let pad = span * 0.08;
            Some((lo - pad, hi + pad))
        }
    } else {
        None
    }
}

/// Resample a rolling `(min, max)` history to `columns` points covering
/// `window_seconds`. Returns `(min_vals, max_vals, mid_vals)` oldest→newest.
fn resample_scroll_history(
    pairs: &[(f32, f32)],
    step_seconds: f32,
    window_seconds: f32,
    columns: usize,
) -> Vec<(f32, f32)> {
    let columns = columns.max(2);
    if pairs.is_empty() {
        return Vec::new();
    }
    let step = if step_seconds.is_finite() && step_seconds > 1e-4 {
        step_seconds
    } else {
        0.033
    };
    let entries_in_window = ((window_seconds.clamp(0.5, 10.0) / step).round() as usize).max(2);
    let available = pairs.len().min(entries_in_window);
    let slice = &pairs[pairs.len() - available..];

    // Right-align when fewer entries have accumulated than the full window so
    // the trace smoothly enters from the right edge rather than stretching.
    let fill_cols = ((available as f32 / entries_in_window as f32) * columns as f32)
        .round()
        .clamp(2.0, columns as f32) as usize;
    let pad_cols = columns.saturating_sub(fill_cols);
    let span = slice.len() as f32 / fill_cols as f32;
    let mut sampled = Vec::with_capacity(columns);
    let pad_pair = slice.first().copied().unwrap_or((0.0, 0.0));
    for _ in 0..pad_cols {
        sampled.push(pad_pair);
    }
    for col in 0..fill_cols {
        let f0 = col as f32 * span;
        let f1 = f0 + span;
        if span >= 1.0 {
            let lo = (f0 as usize).min(slice.len() - 1);
            let hi = ((f1.ceil() as usize).max(lo + 1)).min(slice.len());
            let mut mn = f32::INFINITY;
            let mut mx = f32::NEG_INFINITY;
            for &(a, b) in &slice[lo..hi] {
                if a.is_finite() {
                    mn = mn.min(a);
                }
                if b.is_finite() {
                    mx = mx.max(b);
                }
            }
            if mn <= mx {
                sampled.push((mn, mx));
            } else {
                sampled.push((f32::NAN, f32::NAN));
            }
        } else {
            let pos = ((f0 + f1) * 0.5).min((slice.len() - 1) as f32);
            let idx = pos as usize;
            let frac = pos - idx as f32;
            let a = slice[idx];
            let b = slice[(idx + 1).min(slice.len() - 1)];
            let mn = a.0 + (b.0 - a.0) * frac;
            let mx = a.1 + (b.1 - a.1) * frac;
            sampled.push((mn, mx));
        }
    }
    sampled
}

/// Resample fast audio-rate `(min, max)` pairs across `columns`, preserving
/// extremes in every bin so peaks never disappear.
fn resample_fast_pairs(pairs: &[(f32, f32)], columns: usize) -> Vec<(f32, f32)> {
    let columns = columns.max(2);
    if pairs.is_empty() {
        return Vec::new();
    }
    let span = pairs.len() as f32 / columns as f32;
    (0..columns)
        .map(|col| {
            let lo = ((col as f32 * span) as usize).min(pairs.len() - 1);
            let hi = ((((col + 1) as f32 * span).ceil() as usize).max(lo + 1)).min(pairs.len());
            let mut mn = f32::INFINITY;
            let mut mx = f32::NEG_INFINITY;
            for &(a, b) in &pairs[lo..hi] {
                if a.is_finite() {
                    mn = mn.min(a);
                }
                if b.is_finite() {
                    mx = mx.max(b);
                }
            }
            if mn <= mx {
                (mn, mx)
            } else {
                (f32::NAN, f32::NAN)
            }
        })
        .collect()
}

fn value_to_y(value: f32, rect: Rect, range: (f32, f32)) -> f32 {
    let norm = ((value - range.0) / (range.1 - range.0)).clamp(0.0, 1.0);
    rect.row + (1.0 - norm) * rect.height
}

fn push_scope_trace(
    mesh: &mut ShadedMesh,
    pairs: &[(f32, f32)],
    plot: Rect,
    range: (f32, f32),
    color: Color,
    fill_mode: ScopeFillMode,
    fill_alpha: f32,
    is_fast: bool,
    half_width_px: f32,
    viewport: WidgetViewport,
) {
    if pairs.len() < 2 {
        return;
    }
    let step_x = plot.width / (pairs.len() - 1) as f32;
    let anchor_y = match fill_mode {
        ScopeFillMode::None => None,
        ScopeFillMode::Top => Some(plot.row),
        ScopeFillMode::Bottom => Some(plot.row + plot.height),
        ScopeFillMode::Zero => Some(value_to_y(0.0, plot, range)),
    };
    let fill_color = Color::rgba(color.r, color.g, color.b, fill_alpha.clamp(0.0, 1.0));

    // Split on non-finite gaps so NaN/inf never bridges across the plot.
    let mut start = 0usize;
    while start < pairs.len() {
        while start < pairs.len() && !(pairs[start].0.is_finite() && pairs[start].1.is_finite()) {
            start += 1;
        }
        let mut end = start;
        while end < pairs.len() && pairs[end].0.is_finite() && pairs[end].1.is_finite() {
            end += 1;
        }
        if end - start >= 2 {
            if is_fast {
                let mut tops = Vec::with_capacity(end - start);
                let mut bottoms = Vec::with_capacity(end - start);
                for (offset, &(mn, mx)) in pairs[start..end].iter().enumerate() {
                    let x = plot.col + (start + offset) as f32 * step_x;
                    tops.push([x, value_to_y(mx, plot, range)]);
                    bottoms.push([x, value_to_y(mn, plot, range)]);
                }
                let band_color = Color::rgba(color.r, color.g, color.b, 0.25);
                mesh.push_band(&tops, &bottoms, band_color);
                mesh.push_polyline(&tops, color, viewport, half_width_px);
                mesh.push_polyline(&bottoms, color, viewport, half_width_px);
            } else {
                // For scrolling meters/envelopes (e.g. GR hanging from top),
                // plot the extreme furthest from the fill anchor (or midpoint
                // when unfilled) so brief dips stay crisp and never wash out.
                let mut line = Vec::with_capacity(end - start);
                let mut anchors = Vec::with_capacity(end - start);
                for (offset, &(mn, mx)) in pairs[start..end].iter().enumerate() {
                    let x = plot.col + (start + offset) as f32 * step_x;
                    let v = match fill_mode {
                        ScopeFillMode::Top => mn,
                        ScopeFillMode::Bottom => mx,
                        ScopeFillMode::Zero => {
                            if mn.abs() >= mx.abs() { mn } else { mx }
                        }
                        ScopeFillMode::None => (mn + mx) * 0.5,
                    };
                    line.push([x, value_to_y(v, plot, range)]);
                    if let Some(ay) = anchor_y {
                        anchors.push([x, ay]);
                    }
                }
                if anchor_y.is_some() {
                    mesh.push_band(&anchors, &line, fill_color);
                }
                mesh.push_polyline(&line, color, viewport, half_width_px);
            }
        }
        start = end;
    }
}

fn push_frame_chrome(
    prims: &mut Vec<GpuPrimitive>,
    rect: Rect,
    props: &HashMap<String, Value>,
    default_bg: Color,
    viewport: WidgetViewport,
) {
    let bg = if props.contains_key("background-color") {
        resolve_named_color(props, "background-color", default_bg)
    } else if props.contains_key("bg-color") {
        resolve_named_color(props, "bg-color", default_bg)
    } else {
        default_bg
    };
    if bg.a > 0.0 {
        prims.push(GpuPrimitive::Rect(GpuRectPrimitive { rect, color: bg }));
    }
    let border_w = get_f32_prop(props, "border-width", 0.0);
    if border_w > 0.0 {
        let border = resolve_named_color(props, "border-color", theme::BORDER_INACTIVE());
        let mut mesh = ShadedMesh::new();
        let x0 = rect.col;
        let y0 = rect.row;
        let x1 = rect.col + rect.width;
        let y1 = rect.row + rect.height;
        mesh.push_polyline(
            &[[x0, y0], [x1, y0], [x1, y1], [x0, y1], [x0, y0]],
            border,
            viewport,
            (border_w * 0.5).max(0.45),
        );
        mesh.push_into(prims);
    }
}

fn read_probe_for_props(
    props: &HashMap<String, Value>,
    probe_key: &str,
    occ_key: &str,
) -> (Option<String>, Option<Arc<ProbeFrame>>) {
    let Some(source) = optional_source_from_props(props) else {
        return (None, None);
    };
    let Some(probe_id) = prop_keyword(props, probe_key).filter(|s| !s.is_empty()) else {
        return (None, None);
    };
    let source_key = source.key_fragment();
    let occurrence = prop_u32(props, occ_key, 0);
    let Some(instance) = source_probe_instance(&source_key) else {
        return (None, None);
    };
    let frame = probe_frame_for(&instance, &probe_id, occurrence);
    (Some(instance.to_string()), frame)
}

use std::sync::Arc;

impl WidgetDefinition for ProbeViewWidget {
    fn names(&self) -> &'static [&'static str] {
        &["probe-view"]
    }

    fn doc(&self) -> &'static str {
        "Live view of a DGen `(probe …)` tap from a custom instrument or effect. \
:source is the device selector dict (use `(custom-ui-current-source)` inside custom UIs); \
:probe names the `@id` declared in `dsp.lisp` (optional :occurrence, default 0). \
:view picks :number (default), :meter, :scope, :spectrogram, or :bars (for tensor probes). \
For :meter: :orientation (:vertical|:horizontal), :min, :max, :origin (e.g. 0 for downward GR), :peak-hold. \
For :scope: :timebase (:scroll|:fast), :window-seconds (3.0), :min, :max, :fill (:none|:top|:bottom|:zero), \
:fill-alpha, :grid, :show-range, :guide (bindable ReactiveRef), :guide-color, :overlay-probe, :overlay-color. \
For :bars: :split-at, :split-color, :split-label, :tail-label, :show-split-percent, :min-max, :max, \
:placeholder-bins, :overlay-probe, :overlay-color. \
For :number: :decimals, :unit, :font-size, :align. \
Example: (probe-view :source (custom-ui-current-source) :probe \"gr\" :view :scope :min -18 :max 0 :fill :top :width 16 :height 4.5)"
    }

    fn completion_props(&self) -> &'static [&'static str] {
        &[
            "source",
            "probe",
            "occurrence",
            "view",
            "timebase",
            "window-seconds",
            "min",
            "max",
            "min-max",
            "origin",
            "orientation",
            "peak-hold",
            "fill",
            "fill-alpha",
            "grid",
            "show-range",
            "guide",
            "guide-color",
            "overlay-probe",
            "overlay-occurrence",
            "overlay-color",
            "split-at",
            "split-color",
            "split-label",
            "tail-label",
            "show-split-percent",
            "placeholder-bins",
            "decimals",
            "unit",
            "font-size",
            "align",
            "color",
            "dim-color",
            "background-color",
            "bg-color",
            "border-color",
            "border-width",
            "width",
            "height",
        ]
    }

    fn size_affecting_props(&self) -> &'static [&'static str] {
        &["width", "height", "view", "orientation"]
    }

    fn bindable_props(&self) -> &'static [&'static str] {
        &["guide"]
    }

    fn measure(
        &self,
        node: &Value,
        _children: &[&Value],
        constraints: Constraints,
        _ctx: &MeasureCtx<'_>,
        _measure_child: &mut dyn FnMut(&Value, Constraints) -> Option<Size>,
    ) -> Option<Size> {
        let (default_w, default_h) = if crate::layout::prop_is_keyword(node, "view", "meter") {
            if crate::layout::prop_is_keyword(node, "orientation", "horizontal") {
                (12.0, 1.0)
            } else {
                (1.2, 5.0)
            }
        } else if crate::layout::prop_is_keyword(node, "view", "scope")
            || crate::layout::prop_is_keyword(node, "view", "spectrogram")
            || crate::layout::prop_is_keyword(node, "view", "bars")
        {
            (16.0, 4.5)
        } else {
            (7.0, 1.0)
        };
        let width = fill_extent(node, "width", constraints.max_width)
            .unwrap_or(default_w)
            .min(constraints.max_width)
            .max(0.2);
        let height = fill_extent(node, "height", constraints.max_height)
            .unwrap_or(default_h)
            .min(constraints.max_height)
            .max(0.2);
        Some(Size { width, height })
    }

    fn tui_render(&self, props: &HashMap<String, Value>, rect: Rect, buf: &mut CellBuffer) {
        let (_, frame) = read_probe_for_props(props, "probe", "occurrence");
        let color = resolve_named_color(props, "color", theme::WIDGET_SLIDER_FILLED());
        let dim = resolve_named_color(props, "dim-color", theme::FG_MUTED());
        let decimals = prop_optional_f32(props, "decimals").map(|d| d.max(0.0).round() as usize);
        let unit = prop_keyword(props, "unit");
        let text = match frame.as_deref() {
            Some(f) => format_number(f.last, decimals, unit.as_deref()),
            None => NO_VALUE_TEXT.to_string(),
        };
        let fg = if frame.as_deref().is_some_and(|f| !f.stale) {
            color
        } else {
            dim
        };
        let row = rect.row.floor() as u16;
        let col = rect.col.floor() as u16;
        let max_cols = rect.width.floor().max(1.0) as usize;
        for (i, ch) in text.chars().take(max_cols).enumerate() {
            buf.set(row, col + i as u16, styled_cell(ch, fg, None));
        }
    }

    fn build_primitives(
        &self,
        _widget_type: &str,
        node: &LayoutNode,
        viewport: WidgetViewport,
    ) -> Vec<GpuPrimitive> {
        let rect = node.rect;
        if rect.width <= 0.0 || rect.height <= 0.0 {
            return Vec::new();
        }
        let view = view_mode_from_props(&node.props);
        let color = resolve_named_color(&node.props, "color", theme::WIDGET_SLIDER_FILLED());
        let dim = resolve_named_color(&node.props, "dim-color", theme::FG_MUTED());
        let (instance, frame) = read_probe_for_props(&node.props, "probe", "occurrence");
        let mut prims = Vec::new();

        match view {
            ProbeViewMode::Number => {
                push_frame_chrome(
                    &mut prims,
                    rect,
                    &node.props,
                    Color::rgba(0.0, 0.0, 0.0, 0.0),
                    viewport,
                );
                let decimals = prop_optional_f32(&node.props, "decimals")
                    .map(|d| d.max(0.0).round() as usize);
                let unit = prop_keyword(&node.props, "unit");
                let font_size = get_f32_prop(&node.props, "font-size", 10.0).max(6.0);
                let h_align = match prop_keyword(&node.props, "align").as_deref() {
                    Some("left") | Some("start") => 0.0,
                    Some("center") => 0.5,
                    _ => 1.0,
                };
                let (text, fg) = match frame.as_deref() {
                    Some(f) => (
                        format_number(f.last, decimals, unit.as_deref()),
                        if f.stale { dim } else { color },
                    ),
                    None => (NO_VALUE_TEXT.to_string(), dim),
                };
                prims.push(GpuPrimitive::ProportionalText(GpuProportionalTextPrimitive {
                    row: rect.row + (rect.height - 1.0).max(0.0) * 0.5,
                    col: rect.col,
                    align_width: rect.width,
                    h_align,
                    text,
                    font_size,
                    scale: 1.0,
                    fg,
                    bg: Color::rgba(0.0, 0.0, 0.0, 0.0),
                    face: TextFace::Regular,
                    fade_width: 0.0,
                }));
            }

            ProbeViewMode::Meter => {
                push_frame_chrome(&mut prims, rect, &node.props, theme::COMPRESSOR_BG(), viewport);
                let range = resolve_y_range(&node.props, frame.as_deref(), None);
                let origin = prop_optional_f32(&node.props, "origin")
                    .unwrap_or(range.0)
                    .clamp(range.0, range.1);
                let horizontal =
                    prop_keyword(&node.props, "orientation").as_deref() == Some("horizontal");
                let peak_hold = get_bool_prop(&node.props, "peak-hold", true);
                let pad_x = (rect.width * 0.08).min(0.12);
                let pad_y = (rect.height * 0.04).min(0.12);
                let inner = Rect {
                    row: rect.row + pad_y,
                    col: rect.col + pad_x,
                    width: (rect.width - pad_x * 2.0).max(0.05),
                    height: (rect.height - pad_y * 2.0).max(0.05),
                };

                if let Some(f) = frame.as_deref()
                    && f.last.is_finite()
                {
                    let bar_color = if f.stale { dim } else { color };
                    let val = f.last.clamp(range.0, range.1);
                    let norm = |v: f32| ((v - range.0) / (range.1 - range.0)).clamp(0.0, 1.0);
                    let n_origin = norm(origin);
                    let n_val = norm(val);
                    let (n_lo, n_hi) = if n_val >= n_origin {
                        (n_origin, n_val)
                    } else {
                        (n_val, n_origin)
                    };
                    if n_hi - n_lo > 1e-4 {
                        let bar_rect = if horizontal {
                            Rect {
                                row: inner.row,
                                col: inner.col + n_lo * inner.width,
                                width: (n_hi - n_lo) * inner.width,
                                height: inner.height,
                            }
                        } else {
                            let top = inner.row + (1.0 - n_hi) * inner.height;
                            let bot = inner.row + (1.0 - n_lo) * inner.height;
                            Rect {
                                row: top,
                                col: inner.col,
                                width: inner.width,
                                height: (bot - top).max(0.02),
                            }
                        };
                        prims.push(GpuPrimitive::Rect(GpuRectPrimitive {
                            rect: bar_rect,
                            color: bar_color,
                        }));
                    }

                    if peak_hold
                        && let Some(source) = optional_source_from_props(&node.props)
                        && let Some(probe_id) = prop_keyword(&node.props, "probe")
                    {
                        let occ = prop_u32(&node.props, "occurrence", 0);
                        let peak_key = format!("{}:{probe_id}#{occ}", source.key_fragment());
                        let peak = update_peak_hold(&peak_key, val, origin, range.0, range.1);
                        if (peak - origin).abs() > (range.1 - range.0) * 0.005 {
                            let n_peak = norm(peak);
                            let tick = if horizontal {
                                Rect {
                                    row: inner.row,
                                    col: inner.col + n_peak * inner.width,
                                    width: 0.08,
                                    height: inner.height,
                                }
                            } else {
                                Rect {
                                    row: inner.row + (1.0 - n_peak) * inner.height,
                                    col: inner.col,
                                    width: inner.width,
                                    height: 0.08,
                                }
                            };
                            prims.push(GpuPrimitive::Rect(GpuRectPrimitive {
                                rect: tick,
                                color: Color::rgba(1.0, 1.0, 1.0, 0.85),
                            }));
                        }
                    }
                }
            }

            ProbeViewMode::Scope => {
                push_frame_chrome(&mut prims, rect, &node.props, theme::COMPRESSOR_BG(), viewport);
                let pad_x = (rect.width * 0.015).min(0.15);
                let pad_y = (rect.height * 0.04).min(0.15);
                let plot = Rect {
                    row: rect.row + pad_y,
                    col: rect.col + pad_x,
                    width: (rect.width - pad_x * 2.0).max(0.1),
                    height: (rect.height - pad_y * 2.0).max(0.1),
                };
                let timebase = timebase_from_props(&node.props);
                let is_fast = timebase == ProbeScopeTimebase::Fast;
                let window_seconds =
                    get_f32_prop(&node.props, "window-seconds", DEFAULT_WINDOW_SECONDS)
                        .clamp(0.5, 10.0);
                let columns = points_for_plot_width(plot.width, viewport, 0.6, 24, 384);

                let primary_raw: Option<&[(f32, f32)]> = frame.as_deref().and_then(|f| {
                    if is_fast {
                        f.scope.as_deref().map(Vec::as_slice)
                    } else {
                        f.history
                            .as_deref()
                            .map(Vec::as_slice)
                            .or_else(|| f.scope.as_deref().map(Vec::as_slice))
                    }
                });
                let range = resolve_y_range(&node.props, frame.as_deref(), primary_raw);
                let mut mesh = ShadedMesh::new();

                if get_bool_prop(&node.props, "grid", true) {
                    let grid_color = Color::rgba(color.r, color.g, color.b, 0.10);
                    for frac in [0.25f32, 0.5, 0.75] {
                        let y = plot.row + frac * plot.height;
                        mesh.push_polyline(
                            &[[plot.col, y], [plot.col + plot.width, y]],
                            grid_color,
                            viewport,
                            GRID_HALF_WIDTH_PX,
                        );
                    }
                    if range.0 < 0.0 && range.1 > 0.0 {
                        let y0 = value_to_y(0.0, plot, range);
                        mesh.push_polyline(
                            &[[plot.col, y0], [plot.col + plot.width, y0]],
                            Color::rgba(color.r, color.g, color.b, 0.22),
                            viewport,
                            GRID_HALF_WIDTH_PX,
                        );
                    }
                }

                // Optional secondary overlay probe on the same y-axis (e.g.
                // slow auto-release cap riding beneath total gain reduction).
                if node.props.contains_key("overlay-probe") {
                    let (_, overlay_frame) =
                        read_probe_for_props(&node.props, "overlay-probe", "overlay-occurrence");
                    if let Some(ov) = overlay_frame.as_deref() {
                        let ov_color =
                            resolve_named_color(&node.props, "overlay-color", theme::FG_MUTED());
                        let ov_color = if ov.stale { dim } else { ov_color };
                        let ov_pairs = if is_fast {
                            ov.scope
                                .as_deref()
                                .map(|p| resample_fast_pairs(p, columns))
                                .unwrap_or_default()
                        } else {
                            ov.history
                                .as_deref()
                                .map(|p| {
                                    resample_scroll_history(
                                        p,
                                        ov.history_step_seconds,
                                        window_seconds,
                                        columns,
                                    )
                                })
                                .unwrap_or_default()
                        };
                        push_scope_trace(
                            &mut mesh,
                            &ov_pairs,
                            plot,
                            range,
                            ov_color,
                            ScopeFillMode::None,
                            0.0,
                            is_fast,
                            OVERLAY_HALF_WIDTH_PX,
                            viewport,
                        );
                    }
                }

                if let Some(f) = frame.as_deref() {
                    let trace_color = if f.stale { dim } else { color };
                    let fill_mode = fill_mode_from_props(&node.props);
                    let fill_alpha = get_f32_prop(&node.props, "fill-alpha", 0.22);
                    let sampled = if is_fast {
                        f.scope
                            .as_deref()
                            .map(|p| resample_fast_pairs(p, columns))
                            .unwrap_or_default()
                    } else if let Some(hist) = f.history.as_deref() {
                        resample_scroll_history(
                            hist,
                            f.history_step_seconds,
                            window_seconds,
                            columns,
                        )
                    } else if let Some(fast) = f.scope.as_deref() {
                        resample_fast_pairs(fast, columns)
                    } else {
                        Vec::new()
                    };
                    push_scope_trace(
                        &mut mesh,
                        &sampled,
                        plot,
                        range,
                        trace_color,
                        fill_mode,
                        fill_alpha,
                        is_fast,
                        TRACE_HALF_WIDTH_PX,
                        viewport,
                    );
                }

                if let Some(guide) = prop_optional_f32(&node.props, "guide")
                    && guide >= range.0
                    && guide <= range.1
                {
                    let guide_color = resolve_named_color(
                        &node.props,
                        "guide-color",
                        theme::COMPRESSOR_THRESHOLD(),
                    );
                    let gy = value_to_y(guide, plot, range);
                    mesh.push_polyline(
                        &[[plot.col, gy], [plot.col + plot.width, gy]],
                        guide_color,
                        viewport,
                        GUIDE_HALF_WIDTH_PX,
                    );
                }

                mesh.push_into(&mut prims);

                if get_bool_prop(&node.props, "show-range", false) {
                    let label_fg = Color::rgba(dim.r, dim.g, dim.b, 0.75);
                    prims.push(GpuPrimitive::ProportionalText(GpuProportionalTextPrimitive {
                        row: plot.row + 0.05,
                        col: plot.col + 0.15,
                        align_width: plot.width - 0.3,
                        h_align: 0.0,
                        text: format_range_label(range.1),
                        font_size: 7.5,
                        scale: 1.0,
                        fg: label_fg,
                        bg: Color::rgba(0.0, 0.0, 0.0, 0.0),
                        face: TextFace::Regular,
                        fade_width: 0.0,
                    }));
                    prims.push(GpuPrimitive::ProportionalText(GpuProportionalTextPrimitive {
                        row: (plot.row + plot.height - 0.85).max(plot.row),
                        col: plot.col + 0.15,
                        align_width: plot.width - 0.3,
                        h_align: 0.0,
                        text: format_range_label(range.0),
                        font_size: 7.5,
                        scale: 1.0,
                        fg: label_fg,
                        bg: Color::rgba(0.0, 0.0, 0.0, 0.0),
                        face: TextFace::Regular,
                        fade_width: 0.0,
                    }));
                }
            }

            ProbeViewMode::Spectrogram => {
                push_frame_chrome(&mut prims, rect, &node.props, theme::COMPRESSOR_BG(), viewport);
                let data_key = instance.as_deref().and_then(|inst| {
                    let id = prop_keyword(&node.props, "probe")?;
                    let occ = prop_u32(&node.props, "occurrence", 0);
                    Some(probe_spectrogram_key(inst, &id, occ))
                });
                let spec_frame = data_key
                    .as_deref()
                    .and_then(|key| Some((key, spectrogram_frame(key)?)));
                if let Some((key, spec)) = spec_frame {
                    let bg = theme::COMPRESSOR_BG();
                    let mix = |a: Color, b: Color, t: f32| {
                        Color::rgba(
                            a.r + (b.r - a.r) * t,
                            a.g + (b.g - a.g) * t,
                            a.b + (b.b - a.b) * t,
                            1.0,
                        )
                    };
                    let white = Color::rgba(1.0, 1.0, 1.0, 1.0);
                    prims.push(GpuPrimitive::LiveSpectrogram(GpuLiveSpectrogramPrimitive {
                        rect,
                        data_key: key.to_string(),
                        mode: 0,
                        freq_scale: 0,
                        min_hz: SPECTROGRAM_MIN_HZ,
                        max_hz: spec.sample_rate * 0.5,
                        min_color: mix(bg, color, 0.15),
                        mid_color: color,
                        max_color: mix(color, white, 0.75),
                        eq_line_color: color,
                        eq_fill_color: color,
                        background_color: Color::rgba(bg.r, bg.g, bg.b, 0.0),
                    }));
                } else {
                    prims.push(GpuPrimitive::ProportionalText(GpuProportionalTextPrimitive {
                        row: rect.row + (rect.height - 1.0).max(0.0) * 0.5,
                        col: rect.col,
                        align_width: rect.width,
                        h_align: 0.5,
                        text: NO_VALUE_TEXT.to_string(),
                        font_size: 9.0,
                        scale: 1.0,
                        fg: dim,
                        bg: Color::rgba(0.0, 0.0, 0.0, 0.0),
                        face: TextFace::Regular,
                        fade_width: 0.0,
                    }));
                }
            }

            ProbeViewMode::Bars => {
                push_frame_chrome(&mut prims, rect, &node.props, theme::COMPRESSOR_BG(), viewport);
                let split_at = prop_u32(&node.props, "split-at", 0) as usize;
                let split_color = resolve_named_color(&node.props, "split-color", color);
                let split_label = prop_keyword(&node.props, "split-label");
                let tail_label = prop_keyword(&node.props, "tail-label");
                let show_split_pct = get_bool_prop(&node.props, "show-split-percent", false);
                let has_top_labels = split_label.is_some() || tail_label.is_some();

                let pad_x = (rect.width * 0.02).clamp(0.14, 0.30);
                let pad_top = if has_top_labels { 0.85 } else { 0.22 };
                let pad_bottom = 0.22;
                let plot = Rect {
                    row: rect.row + pad_top,
                    col: rect.col + pad_x,
                    width: (rect.width - pad_x * 2.0).max(0.5),
                    height: (rect.height - pad_top - pad_bottom).max(0.5),
                };

                let bars_slice = frame.as_deref().and_then(|f| f.bars.as_deref());
                let stale = frame.as_deref().is_none_or(|f| f.stale);
                let placeholder_bins = prop_u32(&node.props, "placeholder-bins", 0) as usize;
                let n_bins = bars_slice
                    .map(|b| b.len())
                    .filter(|&n| n > 0)
                    .unwrap_or(placeholder_bins);

                let mut mesh = ShadedMesh::default();
                let grid_color = Color::rgba(dim.r, dim.g, dim.b, 0.24);
                let base_y = plot.row + plot.height;

                // Baseline hairline.
                mesh.push_polyline(
                    &[[plot.col, base_y], [plot.col + plot.width, base_y]],
                    grid_color,
                    viewport,
                    GRID_HALF_WIDTH_PX,
                );

                let mut split_pct_text: Option<String> = None;

                if n_bins > 0 {
                    let slot_w = plot.width / n_bins as f32;
                    let gap = (slot_w * 0.22).min(0.10);

                    // Highlight the first `split_at` bins (e.g. pinned Attack Sinks).
                    if split_at > 0 && split_at < n_bins {
                        let split_w = slot_w * split_at as f32;
                        prims.push(GpuPrimitive::Rect(GpuRectPrimitive {
                            rect: Rect {
                                row: plot.row,
                                col: plot.col,
                                width: split_w,
                                height: plot.height,
                            },
                            color: Color::rgba(split_color.r, split_color.g, split_color.b, 0.11),
                        }));
                        let div_x = plot.col + split_w;
                        let div_color = Color::rgba(split_color.r, split_color.g, split_color.b, 0.42);
                        let dashes = 8usize;
                        let step = plot.height / dashes as f32;
                        for d in 0..dashes {
                            let y0 = plot.row + d as f32 * step;
                            let y1 = (y0 + step * 0.55).min(base_y);
                            mesh.push_polyline(
                                &[[div_x, y0], [div_x, y1]],
                                div_color,
                                viewport,
                                GRID_HALF_WIDTH_PX,
                            );
                        }
                    }

                    if let Some(bars) = bars_slice {
                        let min_max_floor = get_f32_prop(&node.props, "min-max", 0.32).max(1e-4);
                        let explicit_max = prop_optional_f32(&node.props, "max").filter(|&m| m > 0.0);
                        let mut observed_max = 0.0f32;
                        let mut total_sum = 0.0f32;
                        let mut split_sum = 0.0f32;
                        for (i, &raw) in bars.iter().enumerate() {
                            let v = if raw.is_finite() { raw.max(0.0) } else { 0.0 };
                            observed_max = observed_max.max(v);
                            total_sum += v;
                            if i < split_at {
                                split_sum += v;
                            }
                        }
                        if show_split_pct && split_at > 0 && total_sum > 1e-4 {
                            let pct = ((split_sum / total_sum) * 100.0).round().clamp(0.0, 100.0) as u32;
                            split_pct_text = Some(format!("{pct}%"));
                        }

                        let y_scale = explicit_max
                            .unwrap_or_else(|| (observed_max * 1.08).max(min_max_floor));
                        let stale_mul = if stale { 0.40 } else { 1.0 };

                        for (i, &raw) in bars.iter().enumerate() {
                            let v = if raw.is_finite() { raw.max(0.0) } else { 0.0 };
                            let norm = (v / y_scale).clamp(0.0, 1.0);
                            let bar_h = if v > 1e-4 {
                                (norm * plot.height).max(0.07)
                            } else {
                                0.0
                            };
                            if bar_h <= 0.0 {
                                continue;
                            }
                            let is_split = split_at > 0 && i < split_at;
                            let base_c = if is_split { split_color } else { color };
                            let alpha = if is_split {
                                0.92 * stale_mul
                            } else {
                                (0.48 + 0.52 * (norm * 1.35).min(1.0)) * stale_mul
                            };
                            prims.push(GpuPrimitive::Rect(GpuRectPrimitive {
                                rect: Rect {
                                    row: base_y - bar_h,
                                    col: plot.col + i as f32 * slot_w + gap * 0.5,
                                    width: (slot_w - gap).max(0.07),
                                    height: bar_h,
                                },
                                color: Color::rgba(base_c.r, base_c.g, base_c.b, alpha),
                            }));
                        }
                    }

                    // Optional secondary vector overlay (e.g. Recall bias spotlight curve).
                    if node.props.contains_key("overlay-probe") {
                        let (_, ov_frame) =
                            read_probe_for_props(&node.props, "overlay-probe", "overlay-occurrence");
                        if let Some(ov) = ov_frame.as_deref()
                            && let Some(ov_bars) = ov.bars.as_deref()
                            && ov_bars.len() >= 2
                        {
                            let mut b_min = f32::INFINITY;
                            let mut b_max = f32::NEG_INFINITY;
                            for &v in ov_bars.iter() {
                                if v.is_finite() {
                                    b_min = b_min.min(v);
                                    b_max = b_max.max(v);
                                }
                            }
                            let span = b_max - b_min;
                            if b_min.is_finite() && b_max.is_finite() && span > 0.05 {
                                let ov_color = resolve_named_color(
                                    &node.props,
                                    "overlay-color",
                                    theme::COMPRESSOR_THRESHOLD(),
                                );
                                let ov_alpha = if ov.stale || stale { 0.42 } else { 0.92 };
                                let ov_stroke =
                                    Color::rgba(ov_color.r, ov_color.g, ov_color.b, ov_alpha);
                                let ov_slot_w = plot.width / ov_bars.len() as f32;
                                let pts: Vec<[f32; 2]> = ov_bars
                                    .iter()
                                    .enumerate()
                                    .map(|(i, &v)| {
                                        let norm = if v.is_finite() {
                                            ((v - b_min) / span).clamp(0.0, 1.0)
                                        } else {
                                            0.0
                                        };
                                        let x = plot.col + (i as f32 + 0.5) * ov_slot_w;
                                        let y = base_y - (0.08 + 0.84 * norm) * plot.height;
                                        [x, y]
                                    })
                                    .collect();
                                // Dashed polyline across bin centers so bars remain crisp underneath.
                                for pair in pts.windows(2).step_by(2) {
                                    mesh.push_polyline(
                                        pair,
                                        ov_stroke,
                                        viewport,
                                        TRACE_HALF_WIDTH_PX,
                                    );
                                }
                            }
                        }
                    }
                }

                mesh.push_into(&mut prims);

                if let Some(lbl) = split_label {
                    let text = match split_pct_text {
                        Some(pct) => format!("{lbl} {pct}"),
                        None => lbl,
                    };
                    let fg = if stale {
                        Color::rgba(dim.r, dim.g, dim.b, 0.78)
                    } else {
                        split_color
                    };
                    prims.push(GpuPrimitive::ProportionalText(GpuProportionalTextPrimitive {
                        row: rect.row + 0.08,
                        col: plot.col,
                        align_width: plot.width * 0.65,
                        h_align: 0.0,
                        text,
                        font_size: 7.4,
                        scale: 1.0,
                        fg,
                        bg: Color::rgba(0.0, 0.0, 0.0, 0.0),
                        face: TextFace::Regular,
                        fade_width: 0.0,
                    }));
                }
                if let Some(lbl) = tail_label {
                    prims.push(GpuPrimitive::ProportionalText(GpuProportionalTextPrimitive {
                        row: rect.row + 0.08,
                        col: plot.col,
                        align_width: plot.width,
                        h_align: 1.0,
                        text: lbl,
                        font_size: 7.4,
                        scale: 1.0,
                        fg: Color::rgba(dim.r, dim.g, dim.b, 0.75),
                        bg: Color::rgba(0.0, 0.0, 0.0, 0.0),
                        face: TextFace::Regular,
                        fade_width: 0.0,
                    }));
                }
            }
        }

        prims
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::live_audio::{
        clear_probe_frames, probe_frame_key, publish_probe_frame, publish_source_probe_instance,
        retain_source_probe_instances,
    };
    use crate::widget_render::widget_definition;
    use crate::widgets::build_widget;
    use std::cell::RefCell;
    use std::collections::HashSet;
    use std::rc::Rc;

    fn test_viewport() -> WidgetViewport {
        WidgetViewport {
            cell_w: 10.0,
            cell_h: 20.0,
            vp_w: 1200.0,
            vp_h: 800.0,
            time_seconds: 0.0,
            focused_widget_id: None,
            focused_branch: false,
            overlay_viewport_bottom: 0.0,
            scroll_top: 0.0,
            scroll_left: 0.0,
            inherited_hover: false,
        }
    }

    fn track_fx_source_value(track: usize, slot: usize) -> Value {
        let mut map = HashMap::new();
        map.insert("kind".to_string(), Rc::new(RefCell::new(Value::Keyword("track-effect".to_string()))));
        map.insert("index".to_string(), Rc::new(RefCell::new(Value::Number(track as f64))));
        map.insert("slot".to_string(), Rc::new(RefCell::new(Value::Number(slot as f64))));
        Value::Map(map)
    }

    fn make_layout_node(props: HashMap<String, Value>, width: f32, height: f32) -> LayoutNode {
        LayoutNode {
            widget_id: 42,
            stable_widget_id: None,
            subtree_root_id: None,
            parent_subtree_root_id: None,
            stable_key: None,
            widget_type: "probe-view".to_string(),
            rect: Rect { row: 1.0, col: 2.0, width, height },
            props,
            children: Vec::new(),
            focusable: false,
            animation: Default::default(),
        }
    }

    #[test]
    fn collect_probe_view_requests_includes_primary_and_overlay() {
        let mut props = HashMap::new();
        props.insert("source".to_string(), track_fx_source_value(1, 2));
        props.insert("probe".to_string(), Value::String("gr".to_string()));
        props.insert("overlay-probe".to_string(), Value::String("s2".to_string()));
        props.insert("view".to_string(), Value::Keyword("scope".to_string()));
        let layout = make_layout_node(props, 16.0, 5.0);

        let requests = collect_probe_view_requests(&layout);
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0].source_key, "track-effect:1:2");
        assert_eq!(requests[0].probe_id, "gr");
        assert!(requests[0].needs_history);
        assert_eq!(requests[1].probe_id, "s2");
        assert!(requests[1].needs_history);
    }

    #[test]
    fn probe_view_meter_origin_zero_hangs_downward_for_gain_reduction() {
        clear_probe_frames();
        publish_source_probe_instance("track-effect:0:1", Some("fx401"));
        publish_probe_frame(
            probe_frame_key("fx401", "gr", 0),
            ProbeFrame {
                revision: 1,
                last: -9.0,
                min: -9.0,
                max: -9.0,
                seq: 1,
                stale: false,
                ..ProbeFrame::default()
            },
        );

        let mut props = HashMap::new();
        props.insert("source".to_string(), track_fx_source_value(0, 1));
        props.insert("probe".to_string(), Value::String("gr".to_string()));
        props.insert("view".to_string(), Value::Keyword("meter".to_string()));
        props.insert("min".to_string(), Value::Number(-18.0));
        props.insert("max".to_string(), Value::Number(0.0));
        props.insert("origin".to_string(), Value::Number(0.0));
        props.insert("peak-hold".to_string(), Value::Bool(false));
        let node = make_layout_node(props, 1.5, 6.0);

        let prims = PROBE_VIEW_WIDGET.build_primitives("probe-view", &node, test_viewport());
        let rects: Vec<Rect> = prims
            .into_iter()
            .filter_map(|p| match p {
                GpuPrimitive::Rect(r) => Some(r.rect),
                _ => None,
            })
            .collect();
        // Background + active downward GR bar filling top half (-9 dB of -18..0).
        assert_eq!(rects.len(), 2, "expected bg + bar rect: {rects:?}");
        let bar = rects[1];
        assert!((bar.row - (node.rect.row + 0.12)).abs() < 0.05, "bar should start at top: {bar:?}");
        assert!(
            (bar.height - (node.rect.height - 0.24) * 0.5).abs() < 0.05,
            "bar should cover top half for -9 dB in -18..0: {bar:?}"
        );
        retain_source_probe_instances(&HashSet::new());
        clear_probe_frames();
    }

    #[test]
    fn probe_view_scope_accepts_reactive_guide_and_renders_fill_and_overlay() {
        clear_probe_frames();
        publish_source_probe_instance("track-effect:2:0", Some("fx502"));
        publish_probe_frame(
            probe_frame_key("fx502", "gr", 0),
            ProbeFrame {
                revision: 2,
                last: -6.0,
                min: -6.0,
                max: 0.0,
                seq: 5,
                stale: false,
                history: Some(Arc::new(vec![(0.0, 0.0), (-6.0, -2.0), (-4.0, -1.0), (-2.0, 0.0)])),
                history_step_seconds: 0.033,
                ..ProbeFrame::default()
            },
        );
        publish_probe_frame(
            probe_frame_key("fx502", "s2", 0),
            ProbeFrame {
                revision: 2,
                last: -2.0,
                min: -2.0,
                max: 0.0,
                seq: 5,
                stale: false,
                history: Some(Arc::new(vec![(0.0, 0.0), (-1.5, -1.0), (-2.0, -1.8), (-1.8, -1.5)])),
                history_step_seconds: 0.033,
                ..ProbeFrame::default()
            },
        );

        let slots = crate::reactive::ReactiveBindingStore::default();
        let slot = slots.slot("PROBE_VIEW_TEST", "guide");
        slots.write_float("PROBE_VIEW_TEST", "guide", -10.0);
        let reactive_guide = Value::ReactiveRef {
            namespace: "PROBE_VIEW_TEST".to_string(),
            field: "guide".to_string(),
            index: None,
            kind: crate::vm::BindingKind::Float,
            slot,
        };
        let built = build_widget(
            "probe-view",
            vec![
                Value::Keyword("source".to_string()),
                track_fx_source_value(2, 0),
                Value::Keyword("probe".to_string()),
                Value::String("gr".to_string()),
                Value::Keyword("overlay-probe".to_string()),
                Value::String("s2".to_string()),
                Value::Keyword("view".to_string()),
                Value::Keyword("scope".to_string()),
                Value::Keyword("min".to_string()),
                Value::Number(-18.0),
                Value::Keyword("max".to_string()),
                Value::Number(0.0),
                Value::Keyword("fill".to_string()),
                Value::Keyword("top".to_string()),
                Value::Keyword("guide".to_string()),
                reactive_guide.clone(),
            ],
        );
        assert!(
            matches!(built, Value::Map(_)),
            "build_widget must accept ReactiveRef on :guide, got {built:?}"
        );
        assert!(widget_definition("probe-view").is_some());

        let mut props = HashMap::new();
        props.insert("source".to_string(), track_fx_source_value(2, 0));
        props.insert("probe".to_string(), Value::String("gr".to_string()));
        props.insert("overlay-probe".to_string(), Value::String("s2".to_string()));
        props.insert("view".to_string(), Value::Keyword("scope".to_string()));
        props.insert("min".to_string(), Value::Number(-18.0));
        props.insert("max".to_string(), Value::Number(0.0));
        props.insert("fill".to_string(), Value::Keyword("top".to_string()));
        props.insert("guide".to_string(), reactive_guide);
        let node = make_layout_node(props, 18.0, 5.0);

        let prims = PROBE_VIEW_WIDGET.build_primitives("probe-view", &node, test_viewport());
        let has_mesh = prims
            .iter()
            .any(|p| matches!(p, GpuPrimitive::ForegroundMesh(m) if !m.vertices.is_empty()));
        assert!(has_mesh, "scope should emit shaded mesh geometry for trace, fill, and guide");
        retain_source_probe_instances(&HashSet::new());
        clear_probe_frames();
    }

    #[test]
    fn probe_view_bars_renders_split_bars_percent_and_overlay() {
        clear_probe_frames();
        publish_source_probe_instance("track:0", Some("eng9"));
        publish_probe_frame(
            probe_frame_key("eng9", "kv_attn", 0),
            ProbeFrame {
                revision: 1,
                seq: 1,
                stale: false,
                bars: Some(Arc::new(vec![0.25, 0.15, 0.05, 0.05, 0.10, 0.10, 0.15, 0.15])),
                ..ProbeFrame::default()
            },
        );
        publish_probe_frame(
            probe_frame_key("eng9", "kv_bias", 0),
            ProbeFrame {
                revision: 1,
                seq: 1,
                stale: false,
                bars: Some(Arc::new(vec![4.0, 4.0, 3.0, 2.0, -1.0, -3.0, -2.0, 0.0])),
                ..ProbeFrame::default()
            },
        );

        let mut source_map = HashMap::new();
        source_map.insert("kind".to_string(), Rc::new(RefCell::new(Value::Keyword("track".to_string()))));
        source_map.insert("index".to_string(), Rc::new(RefCell::new(Value::Number(0.0))));

        let mut props = HashMap::new();
        props.insert("source".to_string(), Value::Map(source_map));
        props.insert("probe".to_string(), Value::String("kv_attn".to_string()));
        props.insert("overlay-probe".to_string(), Value::String("kv_bias".to_string()));
        props.insert("view".to_string(), Value::Keyword("bars".to_string()));
        props.insert("split-at".to_string(), Value::Number(4.0));
        props.insert("split-label".to_string(), Value::String("Sinks".to_string()));
        props.insert("show-split-percent".to_string(), Value::Bool(true));
        let node = make_layout_node(props, 22.0, 7.0);

        let requests = collect_probe_view_requests(&node);
        assert_eq!(requests.len(), 2, "bars view should collect primary and overlay probes");
        assert!(!requests[0].needs_history);
        assert!(!requests[1].needs_history);

        let prims = PROBE_VIEW_WIDGET.build_primitives("probe-view", &node, test_viewport());
        let rect_count = prims.iter().filter(|p| matches!(p, GpuPrimitive::Rect(_))).count();
        // Background + split backdrop + 8 bars = 10 rects.
        assert_eq!(rect_count, 10, "expected bg + split zone + 8 bars");
        let has_mesh = prims
            .iter()
            .any(|p| matches!(p, GpuPrimitive::ForegroundMesh(m) if !m.vertices.is_empty()));
        assert!(has_mesh, "bars view should emit divider/baseline and dashed overlay mesh");
        let has_pct = prims.iter().any(|p| {
            matches!(p, GpuPrimitive::ProportionalText(t) if t.text == "Sinks 50%")
        });
        assert!(has_pct, "expected live split percent text 'Sinks 50%'");

        retain_source_probe_instances(&HashSet::new());
        clear_probe_frames();
    }
}
