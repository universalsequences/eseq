use std::collections::HashMap;

use super::live_audio::{
    LiveAudioSourceSelector, TapPoint, source_from_props, tap_point_from_props,
};
use super::stroke::ShadedMesh;
use super::{CellBuffer, WidgetDefinition, get_bool_prop, get_f32_prop, resolve_named_color, styled_cell};
use super::{GpuPrimitive, GpuRectPrimitive, WidgetViewport};
use crate::backend::Color;
use crate::layout::{Constraints, LayoutNode, MeasureCtx, Rect, Size, f64_to_f32, get_prop_num};
use crate::theme;
use crate::vm::Value;

pub struct ScopeWidget;

pub static SCOPE_WIDGET: ScopeWidget = ScopeWidget;

/// Half-width of the trace ribbon in design pixels. A hair over one pixel wide
/// once the anti-aliasing fringe is added: crisp, but never dotted.
const TRACE_HALF_WIDTH_PX: f32 = 0.7;

/// Half-width of the faint reference grid, in design pixels.
const GRID_HALF_WIDTH_PX: f32 = 0.5;

/// Upper bound on trace points per widget; beyond this the ribbon is already
/// resolving finer than the screen can show.
const MAX_TRACE_POINTS: usize = 1024;

fn default_grid_color(trace: Color) -> Color {
    Color::rgba(trace.r, trace.g, trace.b, 0.10)
}

/// Widest sampling step that still keeps roughly one trace point per design
/// pixel of plot width; finer only adds vertices.
fn trace_points_for_width(width_cells: f32, viewport: WidgetViewport) -> usize {
    points_for_plot_width(width_cells, viewport, 0.8, 32, MAX_TRACE_POINTS)
}

/// Points to plot across `width_cells` of plot: `per_px` per design pixel,
/// clamped to `min..=max`. Shared by every trace drawer (this widget, the
/// patcher's probe scope) so they resolve the same at a given width.
pub(crate) fn points_for_plot_width(
    width_cells: f32,
    viewport: WidgetViewport,
    per_px: f32,
    min: usize,
    max: usize,
) -> usize {
    let width_px = width_cells * viewport.cell_w.max(1.0) / super::ui_px_scale().max(0.1);
    (width_px * per_px).round().clamp(min as f32, max as f32) as usize
}

/// Past this many cells a max constraint is a parent's "unbounded" sentinel
/// (an h-stack without `:width :fill` passes `f32::MAX`), not room to fill.
const MAX_FILL_CELLS: f32 = 4096.0;

/// A live view's `:width` or `:height` (`key`): a number of cells, or
/// `:fill` for the `max` on offer when the parent bounds it (a cell of a
/// stack that has a size). `None` leaves the widget's default.
pub(crate) fn fill_extent(node: &Value, key: &str, max: f32) -> Option<f32> {
    if let Some(extent) = get_prop_num(node, key) {
        return Some(f64_to_f32(extent));
    }
    (crate::layout::prop_is_keyword(node, key, "fill") && max.is_finite() && max < MAX_FILL_CELLS)
        .then_some(max)
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct ScopeRequest {
    pub data_key: String,
    pub source: LiveAudioSourceSelector,
    pub tap_point: TapPoint,
    pub frame_count: usize,
    /// 1 = mono mix (the `scope` widget); 2 = interleaved L/R (`xy-scope`).
    pub channels: usize,
}

fn prop_string(props: &HashMap<String, Value>, key: &str) -> Option<String> {
    props.get(key).and_then(|value| match value {
        Value::Keyword(value) | Value::String(value) => Some(value.clone()),
        _ => None,
    })
}

pub fn request_from_props(props: &HashMap<String, Value>) -> ScopeRequest {
    request_from_props_with_channels(props, 1)
}

pub fn request_from_props_with_channels(
    props: &HashMap<String, Value>,
    channels: usize,
) -> ScopeRequest {
    let source = source_from_props(props);
    let tap_point = tap_point_from_props(props);
    let frame_count = props
        .get("frames")
        .and_then(|value| match value {
            Value::Number(value) if value.is_finite() && *value > 0.0 => Some(*value as usize),
            _ => None,
        })
        .unwrap_or(1024)
        .clamp(64, 16_384);
    let data_key = prop_string(props, "data-key").unwrap_or_else(|| {
        let suffix = if channels == 2 { ":stereo" } else { "" };
        format!(
            "scope:{}:{}:{frame_count}{suffix}",
            source.key_fragment(),
            tap_point.key_fragment()
        )
    });
    ScopeRequest {
        data_key,
        source,
        tap_point,
        frame_count,
        channels,
    }
}

pub fn collect_scope_requests(layout: &LayoutNode) -> Vec<ScopeRequest> {
    // `fed`: some shader widget feeds an array state from a scope
    // (widget_render/sdf_arrays.rs).
    fn collect(node: &LayoutNode, fed: bool, requests: &mut Vec<ScopeRequest>) {
        if node.widget_type == "scope" {
            requests.push(request_from_props(&node.props));
        } else if node.widget_type == "xy-scope" {
            requests.push(request_from_props_with_channels(&node.props, 2));
        } else if fed && let Some(feeds) = super::sdf_arrays::feed_requests(node) {
            requests.extend(feeds.scopes);
        }
        for child in &node.children {
            collect(child, fed, requests);
        }
    }
    let mut requests = Vec::new();
    collect(layout, super::sdf_arrays::any_feeds(), &mut requests);
    requests
}

/// The trace of `props`' scope at `columns` across: the window `:trigger`
/// and `:window` pick out of the latest frame, scaled by `:gain`, as
/// `(t, value)` points (see [`trace_points`]). A flat line with no frame.
fn scope_trace(props: &HashMap<String, Value>, request: &ScopeRequest, columns: usize) -> Vec<(f32, f32)> {
    let trigger = get_bool_prop(props, "trigger", false);
    let window = get_f32_prop(props, "window", request.frame_count as f32).max(2.0) as usize;
    let gain = get_f32_prop(props, "gain", 1.0).clamp(0.0, 64.0);
    match crate::live_audio::scope_frame(&request.data_key) {
        Some(frame) => {
            let samples = display_window(&frame.samples, window, trigger);
            let smooth = get_f32_prop(props, "smooth", 0.0).clamp(0.0, 32.0);
            if smooth > 0.0 {
                smooth_trace_points(samples, columns, gain, smooth.round().max(1.0) as usize)
            } else {
                trace_points(samples, columns, gain)
            }
        }
        None => vec![(0.0, 0.0), (1.0, 0.0)],
    }
}

/// How far below zero (as a fraction of the frame's peak) the signal must dip
/// before the next upward zero crossing counts as a trigger: keeps noise
/// riding on the crossing from re-triggering.
const TRIGGER_HYSTERESIS: f32 = 0.08;

/// The `window` samples of `samples` to draw. Untriggered, the newest ones.
/// Triggered, the stretch starting at the latest upward zero crossing that
/// still leaves a full window after it, so a periodic signal stands still
/// instead of sliding with the capture clock; the newest ones when the frame
/// has no such crossing (silence, DC, a period longer than the slack).
fn display_window(samples: &[f32], window: usize, trigger: bool) -> &[f32] {
    let window = window.clamp(2, samples.len().max(2)).min(samples.len());
    let slack = samples.len() - window;
    if !trigger || slack == 0 {
        return &samples[slack..];
    }
    let peak = samples.iter().fold(0.0_f32, |peak, sample| peak.max(sample.abs()));
    let threshold = -peak * TRIGGER_HYSTERESIS;
    let mut armed = false;
    let mut start = None;
    for index in 0..=slack {
        let sample = samples[index];
        if sample < threshold {
            armed = true;
        } else if armed && sample >= 0.0 {
            armed = false;
            start = Some(index);
        }
    }
    let start = start.unwrap_or(slack);
    &samples[start..start + window]
}

/// `samples` as at most about `2 * columns` trace points, each `(t, value)`
/// with `t` in 0..=1 across the window. With no more samples than columns
/// every sample is a point. With more, each column contributes its minimum
/// and maximum in the order they occur, so a peak narrower than a column is
/// still drawn at full height: picking every n-th sample instead drops peaks
/// and makes a dense waveform shimmer as the window moves.
fn trace_points(samples: &[f32], columns: usize, gain: f32) -> Vec<(f32, f32)> {
    let count = samples.len();
    if count < 2 {
        return Vec::new();
    }
    let last = (count - 1) as f32;
    let value = |index: usize| (samples[index] * gain).clamp(-1.0, 1.0);
    let columns = columns.max(2);
    if count <= columns + columns / 2 {
        return (0..count).map(|index| (index as f32 / last, value(index))).collect();
    }
    let mut points = Vec::with_capacity(columns * 2);
    for column in 0..columns {
        let from = column * count / columns;
        let to = ((column + 1) * count / columns).max(from + 1).min(count);
        let (mut lo, mut hi) = (from, from);
        for index in from..to {
            if samples[index] < samples[lo] {
                lo = index;
            }
            if samples[index] > samples[hi] {
                hi = index;
            }
        }
        let (first, second) = if lo <= hi { (lo, hi) } else { (hi, lo) };
        points.push((first as f32 / last, value(first)));
        if second != first {
            points.push((second as f32 / last, value(second)));
        }
    }
    points
}

/// `samples` as one clean line: each of `columns` points is the mean of the
/// samples under it, then the points are averaged twice over `radius`
/// neighbours each side. Content finer than a few pixels (hiss, a dense
/// high partial) is drawn as its local average instead of the fuzzy band
/// [`trace_points`] makes of it, so the trace stays one thin stroke.
fn smooth_trace_points(samples: &[f32], columns: usize, gain: f32, radius: usize) -> Vec<(f32, f32)> {
    let count = samples.len();
    if count < 2 {
        return Vec::new();
    }
    let columns = columns.max(2).min(count);
    let mut values: Vec<f32> = (0..columns)
        .map(|column| {
            let from = column * count / columns;
            let to = ((column + 1) * count / columns).max(from + 1).min(count);
            samples[from..to].iter().sum::<f32>() / (to - from) as f32
        })
        .collect();
    for _ in 0..2 {
        let source = values.clone();
        for (index, value) in values.iter_mut().enumerate() {
            let from = index.saturating_sub(radius);
            let to = (index + radius + 1).min(columns);
            *value = source[from..to].iter().sum::<f32>() / (to - from) as f32;
        }
    }
    let last = (columns - 1) as f32;
    values
        .into_iter()
        .enumerate()
        .map(|(index, value)| (index as f32 / last, (value * gain).clamp(-1.0, 1.0)))
        .collect()
}

impl WidgetDefinition for ScopeWidget {
    fn names(&self) -> &'static [&'static str] {
        &["scope"]
    }

    fn doc(&self) -> &'static str {
        "A live oscilloscope: the recent audio of one point in the mix drawn as a mono \
waveform trace over a faint grid. Display only, no callbacks. :source picks what to \
watch: :master (default) or a selector dict such as (dict :kind :track :index 0); also :track-effect (:index :slot), :bus, \
:bus-effect, :rack-slot, :rack-effect. :tap-point :pre-fx or :post-fx (default) picks \
before or after the track's effects. :frames is the window length in samples \
(1024, 64..16384). :trigger true holds a periodic signal still: the trace starts at \
the latest upward zero crossing, and :window (samples, default all of :frames) is how \
much is drawn after it, so give :frames a few times :window. :gain scales the trace \
(1). :line-width is the trace width in pixels (1.4); :glow 0..1 adds a soft halo \
under it (0). :smooth N draws one clean line by averaging the trace over N points each \
side (0, off: every peak is kept, so hiss draws as a fuzzy band). The host only captures audio for visible scopes. \
Colours: :waveform-color, :background-color, :grid-color. Defaults to full width, 6 \
cells tall; :height :fill takes the height its parent offers. For a stereo phase/Lissajous view use xy-scope. \
Example: (scope :source (dict :kind :track :index 0) :frames 4096 :window 1024 :trigger true :height 5)"
    }

    fn completion_props(&self) -> &'static [&'static str] {
        &[
            "source", "tap-point", "frames", "window", "trigger", "gain", "line-width", "glow", "smooth",
            "data-key", "waveform-color", "background-color", "grid-color", "width", "height",
        ]
    }

    fn size_affecting_props(&self) -> &'static [&'static str] {
        &["width", "height"]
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
                .unwrap_or(constraints.max_width)
                .min(constraints.max_width),
            height: fill_extent(node, "height", constraints.max_height).unwrap_or(6.0).max(2.0),
        })
    }

    fn tui_render(&self, props: &HashMap<String, Value>, rect: Rect, buf: &mut CellBuffer) {
        let request = request_from_props(props);
        let width = rect.width.floor().max(2.0) as usize;
        let height = rect.height.floor().max(2.0) as usize;
        let fg = resolve_named_color(props, "waveform-color", theme::WIDGET_SLIDER_FILLED());
        let mid = (height - 1) as f32 * 0.5;
        for (t, sample) in scope_trace(props, &request, width) {
            let column = (t * (width - 1) as f32).round() as u16;
            let row = (mid - sample * mid).round().clamp(0.0, (height - 1) as f32) as u16;
            buf.set(
                rect.row.floor() as u16 + row,
                rect.col.floor() as u16 + column,
                styled_cell('•', fg, None),
            );
        }
    }

    fn build_primitives(
        &self,
        _widget_type: &str,
        node: &LayoutNode,
        viewport: WidgetViewport,
    ) -> Vec<GpuPrimitive> {
        let request = request_from_props(&node.props);
        let columns = trace_points_for_width(node.rect.width, viewport);
        let half_width = (get_f32_prop(&node.props, "line-width", TRACE_HALF_WIDTH_PX * 2.0) * 0.5)
            .clamp(0.25, 6.0);
        let glow = get_f32_prop(&node.props, "glow", 0.0).clamp(0.0, 1.0);
        let trace = scope_trace(&node.props, &request, columns);
        let background = resolve_named_color(
            &node.props,
            "background-color",
            Color::rgba(0.025, 0.03, 0.035, 0.92),
        );
        let waveform = resolve_named_color(
            &node.props,
            "waveform-color",
            Color::rgba(0.25, 0.9, 0.72, 1.0),
        );
        let grid = resolve_named_color(&node.props, "grid-color", default_grid_color(waveform));
        let mut primitives = vec![GpuPrimitive::Rect(GpuRectPrimitive {
            rect: node.rect,
            color: background,
        })];
        let plot_height = (node.rect.height - 0.8).max(0.2);
        let top = node.rect.row + 0.4;
        let mut mesh = ShadedMesh::new();
        // Faint zero line under the trace, so a quiet signal still reads as a
        // scope rather than an empty box.
        let zero_y = top + plot_height * 0.5;
        mesh.push_polyline(
            &[
                [node.rect.col, zero_y],
                [node.rect.col + node.rect.width, zero_y],
            ],
            grid,
            viewport,
            GRID_HALF_WIDTH_PX,
        );
        let points: Vec<[f32; 2]> = trace
            .iter()
            .map(|(t, sample)| {
                let x = node.rect.col + node.rect.width * t;
                let y = top + (1.0 - (sample + 1.0) * 0.5) * plot_height;
                [x, y]
            })
            .collect();
        if glow > 0.0 {
            // Halo first, so the crisp trace paints over it.
            mesh.push_polyline(
                &points,
                waveform.with_alpha(glow * 0.22),
                viewport,
                half_width * 3.5,
            );
        }
        mesh.push_polyline(&points, waveform, viewport, half_width);
        mesh.push_into(&mut primitives);
        primitives
    }
}

/// Stereo X/Y (vectorscope / Lissajous) view of a live tap: left drives x,
/// right drives y, consecutive samples joined into one anti-aliased trace
/// whose older stretches are dimmer, the way a phosphor scope trails. Reads
/// the same tap the `scope` widget does but asks the host for interleaved
/// L/R (`channels: 2`).
pub struct XyScopeWidget;

pub static XY_SCOPE_WIDGET: XyScopeWidget = XyScopeWidget;

/// Grid cells across each axis of the X/Y plot.
const XY_GRID_DIVISIONS: usize = 6;

/// How many brightness steps the phosphor trail is split into.
const XY_TRAIL_RUNS: usize = 24;

fn stereo_pairs(data_key: &str, max_points: usize) -> Vec<(f32, f32)> {
    let Some(frame) = crate::live_audio::scope_frame(data_key) else {
        return Vec::new();
    };
    let pairs = frame.samples.len() / 2;
    if pairs == 0 {
        return Vec::new();
    }
    let step = (pairs / max_points.max(1)).max(1);
    (0..pairs)
        .step_by(step)
        .map(|index| {
            (
                frame.samples[index * 2].clamp(-1.0, 1.0),
                frame.samples[index * 2 + 1].clamp(-1.0, 1.0),
            )
        })
        .collect()
}

impl WidgetDefinition for XyScopeWidget {
    fn names(&self) -> &'static [&'static str] {
        &["xy-scope"]
    }

    fn doc(&self) -> &'static str {
        "A live stereo XY (Lissajous / goniometer) scope: plots left against right of \
the recent audio as a trace in a square plot, so mono shows as a line and wide \
stereo as a cloud. Display only, no callbacks. :source picks what to watch: :master \
(default) or a selector dict such as (dict :kind :track :index 0); also :track-effect (:index :slot), :bus, \
:bus-effect, :rack-slot, :rack-effect. :tap-point :pre-fx or :post-fx (default) picks \
before or after the track's effects. :frames is the window length in samples \
(1024, 64..16384). The host only captures audio for visible scopes. \
Colours: :waveform-color, :background-color, :grid-color. Defaults to full width, 8 \
cells tall. For a time-domain waveform use scope. \
Example: (xy-scope :source :master :width 8 :height 8)"
    }

    fn completion_props(&self) -> &'static [&'static str] {
        &[
            "source", "tap-point", "frames", "data-key", "waveform-color", "background-color",
            "grid-color", "width", "height",
        ]
    }

    fn size_affecting_props(&self) -> &'static [&'static str] {
        &["width", "height"]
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
                .unwrap_or(constraints.max_width)
                .min(constraints.max_width),
            height: fill_extent(node, "height", constraints.max_height).unwrap_or(8.0).max(2.0),
        })
    }

    fn tui_render(&self, props: &HashMap<String, Value>, rect: Rect, buf: &mut CellBuffer) {
        let request = request_from_props_with_channels(props, 2);
        let width = rect.width.floor().max(2.0) as usize;
        let height = rect.height.floor().max(2.0) as usize;
        let fg = resolve_named_color(props, "waveform-color", theme::WIDGET_SLIDER_FILLED());
        for (left, right) in stereo_pairs(&request.data_key, 256) {
            let column = ((left + 1.0) * 0.5 * (width - 1) as f32).round() as u16;
            let row = ((1.0 - (right + 1.0) * 0.5) * (height - 1) as f32).round() as u16;
            buf.set(
                rect.row.floor() as u16 + row,
                rect.col.floor() as u16 + column,
                styled_cell('•', fg, None),
            );
        }
    }

    fn build_primitives(
        &self,
        _widget_type: &str,
        node: &LayoutNode,
        viewport: WidgetViewport,
    ) -> Vec<GpuPrimitive> {
        let request = request_from_props_with_channels(&node.props, 2);
        let background = resolve_named_color(
            &node.props,
            "background-color",
            Color::rgba(0.025, 0.03, 0.035, 0.92),
        );
        let trace = resolve_named_color(
            &node.props,
            "waveform-color",
            Color::rgba(0.25, 0.9, 0.72, 1.0),
        );
        let mut primitives = vec![GpuPrimitive::Rect(GpuRectPrimitive {
            rect: node.rect,
            color: background,
        })];
        // Square plot centred in the widget; cells are not square on screen
        // (`aspect` = cell width / cell height in layout units), so the plot
        // width in columns is the height scaled by it.
        let aspect = if viewport.cell_h > 0.0 {
            viewport.cell_w / viewport.cell_h
        } else {
            0.5
        };
        let plot_h = (node.rect.height - 0.6).max(0.4);
        let plot_w = (plot_h / aspect.max(0.05))
            .min(node.rect.width - 0.6)
            .max(0.4);
        let cx = node.rect.col + node.rect.width * 0.5;
        let cy = node.rect.row + node.rect.height * 0.5;
        let grid = resolve_named_color(&node.props, "grid-color", default_grid_color(trace));

        let mut mesh = ShadedMesh::new();
        // Reference grid: GRID_DIVISIONS cells each way across the square
        // plot, drawn first so the trace paints over it.
        let left = cx - plot_w * 0.5;
        let top = cy - plot_h * 0.5;
        for division in 0..=XY_GRID_DIVISIONS {
            let fraction = division as f32 / XY_GRID_DIVISIONS as f32;
            let x = left + plot_w * fraction;
            let y = top + plot_h * fraction;
            mesh.push_polyline(
                &[[x, top], [x, top + plot_h]],
                grid,
                viewport,
                GRID_HALF_WIDTH_PX,
            );
            mesh.push_polyline(
                &[[left, y], [left + plot_w, y]],
                grid,
                viewport,
                GRID_HALF_WIDTH_PX,
            );
        }

        let points: Vec<[f32; 2]> = stereo_pairs(&request.data_key, MAX_TRACE_POINTS)
            .into_iter()
            .map(|(left, right)| [cx + left * plot_w * 0.5, cy - right * plot_h * 0.5])
            .collect();
        // Phosphor trail: the trace is one continuous path, but it is pushed
        // as consecutive runs that share their endpoints so each run can
        // carry its own brightness. Newest run is fully lit; older runs fade.
        if points.len() >= 2 {
            let last = points.len() - 1;
            let run = (points.len() / XY_TRAIL_RUNS).max(2);
            let mut start = 0;
            while start < last {
                let end = (start + run).min(last);
                let age = end as f32 / last as f32; // 0 = oldest, 1 = newest
                let alpha = 0.12 + 0.88 * age * age;
                mesh.push_polyline(
                    &points[start..=end],
                    Color::rgba(trace.r, trace.g, trace.b, trace.a * alpha),
                    viewport,
                    TRACE_HALF_WIDTH_PX,
                );
                start = end;
            }
        }
        mesh.push_into(&mut primitives);
        primitives
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_identity_includes_source_tap_and_frame_count() {
        let props = HashMap::from([
            ("source".to_string(), Value::Keyword("master".to_string())),
            (
                "tap-point".to_string(),
                Value::Keyword("pre-fx".to_string()),
            ),
            ("frames".to_string(), Value::Number(512.0)),
        ]);
        let request = request_from_props(&props);
        assert_eq!(request.data_key, "scope:master:pre-fx:512");
        assert_eq!(request.frame_count, 512);
    }

    use std::sync::Arc;

    use crate::live_audio::{ScopeFrame, publish_scope_frame};

    fn viewport() -> WidgetViewport {
        WidgetViewport {
            cell_w: 10.0,
            cell_h: 20.0,
            vp_w: 800.0,
            vp_h: 600.0,
            time_seconds: 0.0,
            focused_widget_id: None,
            focused_branch: false,
            overlay_viewport_bottom: 24.0,
            scroll_top: 0.0,
            scroll_left: 0.0,
            inherited_hover: false,
        }
    }

    fn layout_node(widget_type: &str, data_key: &str) -> LayoutNode {
        LayoutNode {
            widget_id: 7,
            stable_widget_id: None,
            subtree_root_id: None,
            parent_subtree_root_id: None,
            stable_key: None,
            widget_type: widget_type.to_string(),
            rect: Rect {
                row: 2.0,
                col: 3.0,
                width: 40.0,
                height: 10.0,
            },
            props: HashMap::from([("data-key".to_string(), Value::String(data_key.to_string()))]),
            children: Vec::new(),
            focusable: false,
            animation: Default::default(),
        }
    }

    /// Every primitive after the background is exactly one shaded mesh, and
    /// every vertex of it lies inside the widget rect.
    fn assert_single_mesh_inside(primitives: &[GpuPrimitive], rect: Rect) -> usize {
        assert!(matches!(primitives.first(), Some(GpuPrimitive::Rect(_))));
        assert_eq!(primitives.len(), 2, "background rect plus one mesh");
        let GpuPrimitive::ForegroundMesh(mesh) = &primitives[1] else {
            panic!("trace should be one anti-aliased mesh, not stacked rects");
        };
        // Allow the fringe to overhang by a fraction of a cell.
        let slack = 0.25;
        for vertex in &mesh.vertices {
            let [x, y] = vertex.point;
            assert!(
                x >= rect.col - slack
                    && x <= rect.col + rect.width + slack
                    && y >= rect.row - slack
                    && y <= rect.row + rect.height + slack,
                "vertex {:?} escapes {:?}",
                vertex.point,
                rect
            );
        }
        mesh.vertices.len()
    }

    #[test]
    fn scope_draws_one_anti_aliased_ribbon_through_the_frame() {
        let key = "test:scope:ribbon";
        let samples: Vec<f32> = (0..1024).map(|index| (index as f32 * 0.05).sin()).collect();
        publish_scope_frame(
            key,
            ScopeFrame {
                revision: 1,
                sample_rate: 48_000.0,
                samples: Arc::new(samples),
            },
        );
        let node = layout_node("scope", key);
        let primitives = SCOPE_WIDGET.build_primitives("scope", &node, viewport());
        let vertices = assert_single_mesh_inside(&primitives, node.rect);
        // 18 vertices per segment; at least the zero line plus a few hundred
        // trace segments for a 40-column widget.
        assert!(vertices > 18 * 200, "only {vertices} vertices");
    }

    /// `:z-index` on any widget lifts its own primitives into that layer,
    /// so a control floating over a plot paints above it.
    #[test]
    fn z_index_prop_layers_a_widgets_primitives() {
        let mut node = layout_node("scope", "test:scope:z");
        let flat = crate::widget_render::widget_primitives_for_node(&node, viewport());
        assert!(flat.iter().all(|primitive| crate::widget_render::effective_z_index(primitive) == 0));
        node.widget_id = 8;
        node.props.insert("z-index".to_string(), Value::Number(2.0));
        let lifted = crate::widget_render::widget_primitives_for_node(&node, viewport());
        assert_eq!(lifted.len(), flat.len());
        assert!(lifted.iter().all(|primitive| crate::widget_render::effective_z_index(primitive) == 2));
    }

    /// A triggered window starts on an upward zero crossing wherever the
    /// capture happened to end, so successive frames of one tone overlay.
    #[test]
    fn triggered_window_starts_at_an_upward_zero_crossing() {
        for offset in [0.0_f32, 0.9, 2.3, 4.1] {
            let samples: Vec<f32> =
                (0..4096).map(|index| (index as f32 * 0.031 + offset).sin()).collect();
            let window = display_window(&samples, 1024, true);
            assert_eq!(window.len(), 1024);
            assert!(window[0] >= 0.0 && window[0] < 0.04, "starts at {}", window[0]);
            assert!(window[8] > window[0], "rising");
        }
        // Nothing to trigger on: the newest samples.
        let flat = vec![0.25_f32; 512];
        assert_eq!(display_window(&flat, 128, true).len(), 128);
        let ramp: Vec<f32> = (0..512).map(|index| index as f32).collect();
        assert_eq!(display_window(&ramp, 128, false)[0], 384.0);
        assert_eq!(display_window(&ramp, 4096, true).len(), 512, "window longer than the frame");
    }

    /// More samples than columns: a one-sample spike still reaches its full
    /// height, and points stay in time order.
    #[test]
    fn smooth_traces_average_out_hiss_and_keep_the_slow_wave() {
        // One slow cycle with sample-rate hiss riding on it.
        let samples: Vec<f32> = (0..4000)
            .map(|index| {
                let slow = (index as f32 / 4000.0 * std::f32::consts::TAU).sin() * 0.5;
                slow + if index % 2 == 0 { 0.2 } else { -0.2 }
            })
            .collect();
        let points = smooth_trace_points(&samples, 200, 1.0, 2);
        assert_eq!(points.len(), 200);
        assert_eq!((points[0].0, points[199].0), (0.0, 1.0));
        let roughest = points.windows(2).map(|pair| (pair[1].1 - pair[0].1).abs()).fold(0.0, f32::max);
        assert!(roughest < 0.03, "hiss survived: {roughest}");
        let peak = points.iter().map(|point| point.1).fold(f32::MIN, f32::max);
        assert!((peak - 0.5).abs() < 0.03, "slow wave lost: {peak}");
    }

    #[test]
    fn dense_traces_keep_their_peaks() {
        let mut samples = vec![0.0_f32; 8000];
        samples[4321] = 0.9;
        samples[6000] = -0.7;
        let points = trace_points(&samples, 200, 1.0);
        assert!(points.len() <= 400);
        let max = points.iter().map(|point| point.1).fold(f32::MIN, f32::max);
        let min = points.iter().map(|point| point.1).fold(f32::MAX, f32::min);
        assert_eq!((max, min), (0.9, -0.7));
        assert!(points.windows(2).all(|pair| pair[0].0 < pair[1].0), "time order");
        assert_eq!(points[0].0, 0.0);

        // Few samples: one point each, spanning the whole width, gain applied
        // and clamped.
        let sparse = trace_points(&[0.1, 0.2, 0.9], 200, 2.0);
        assert_eq!(sparse, vec![(0.0, 0.2), (0.5, 0.4), (1.0, 1.0)]);
    }

    #[test]
    fn xy_scope_joins_samples_into_a_fading_trace_over_a_grid() {
        let key = "test:xy-scope:trace";
        let samples: Vec<f32> = (0..1024)
            .flat_map(|index| {
                let phase = index as f32 * 0.03;
                [phase.sin() * 0.9, (phase * 1.5).cos() * 0.9]
            })
            .collect();
        publish_scope_frame(
            key,
            ScopeFrame {
                revision: 1,
                sample_rate: 48_000.0,
                samples: Arc::new(samples),
            },
        );
        let node = layout_node("xy-scope", key);
        let primitives = XY_SCOPE_WIDGET.build_primitives("xy-scope", &node, viewport());
        let vertices = assert_single_mesh_inside(&primitives, node.rect);
        let GpuPrimitive::ForegroundMesh(mesh) = &primitives[1] else {
            unreachable!()
        };
        let grid_vertices = 18 * 2 * (XY_GRID_DIVISIONS + 1);
        assert!(
            vertices > grid_vertices + 18 * 500,
            "only {vertices} vertices"
        );
        // Older runs are dimmer than the newest: the trail fades. Fringe
        // vertices sit at alpha 0, so probe the opaque core of the oldest
        // segment against the brightest core anywhere in the trace.
        let oldest_core_alpha = mesh.vertices[grid_vertices..grid_vertices + 6]
            .iter()
            .map(|vertex| vertex.color.a)
            .fold(0.0_f32, f32::max);
        let brightest_alpha = mesh.vertices[grid_vertices..]
            .iter()
            .map(|vertex| vertex.color.a)
            .fold(0.0_f32, f32::max);
        assert!(oldest_core_alpha > 0.0, "oldest run is invisible");
        assert!(
            oldest_core_alpha < brightest_alpha * 0.5,
            "trail does not fade: oldest {oldest_core_alpha} vs newest {brightest_alpha}"
        );
        assert!(
            (brightest_alpha - 1.0).abs() < 1e-3,
            "newest run is not fully lit"
        );
    }
}
