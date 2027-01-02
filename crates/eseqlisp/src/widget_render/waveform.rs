use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use crossterm::event::{KeyCode, KeyModifiers, MouseButton, MouseEventKind};

use super::{
    CellBuffer, EventOutput, MouseEventOutcome, WidgetDefinition, WidgetEvent, WidgetKeyEvent,
    resolve_named_color, styled_cell,
    time_view::{TimeRuler, TimeRulerMode, TimeViewport},
};
use super::{
    GpuPrimitive, GpuProportionalTextPrimitive, GpuQuadPrimitive, GpuRectPrimitive,
    GpuTrianglePrimitive, GpuWaveformPrimitive, WidgetViewport, stroke::ShadedMesh,
};
use crate::audio::sample::{
    MinMaxPair as WaveformBucket, SampleBuffer, WaveformMipLevel as WaveformLevel,
    get_registered_sample,
};
use crate::layout::{Constraints, LayoutNode, MeasureCtx, Rect, Size, f64_to_f32, get_prop_num};
use crate::theme;
use crate::vm::Value;

pub struct WaveformWidget;

pub static WAVEFORM_WIDGET: WaveformWidget = WaveformWidget;

const WAVEFORM_BODY_TOP_INSET: f32 = 0.45;
/// Height of the start/end bar strip `:marker-style :bar` draws between the
/// ruler and the waveform, in cells.
const MARKER_BAR_STRIP_HEIGHT: f32 = 0.7;
/// Width of a bar's end handle, in cells: how far its triangle points into
/// the bar, and the grab zone for one marker.
const MARKER_BAR_HANDLE_WIDTH: f32 = 0.9;
/// Height of the transient strip `:transients` reserves under the ruler (and
/// the bar strip), where each onset is a small downward triangle.
const TRANSIENT_STRIP_HEIGHT: f32 = 0.45;
/// Height of the `:flag-row` (between the bar strip and the transient strip)
/// holding the clip's start and end flags.
const FLAG_ROW_HEIGHT: f32 = 0.6;
/// How far either side of a start/end flag a click grabs it, in columns.
const FLAG_REACH: f32 = 0.9;
/// A ruler tick's height as a share of the ruler, from its bottom edge:
/// tall at a labelled mark, short between (Ableton's clip view ruler).
const RULER_TALL_TICK: f32 = 0.3;
const RULER_SHORT_TICK: f32 = 0.1;
/// The strip's height once it also holds warp marker handles.
const WARP_STRIP_HEIGHT: f32 = 0.95;
/// How far either side of a warp marker a click grabs it, in columns.
const WARP_HANDLE_HALF_WIDTH: f32 = 1.2;
/// Half a warp marker handle's drawn width, in columns: narrower than its
/// grab reach.
const WARP_HANDLE_DRAWN_HALF_WIDTH: f32 = 0.72;
/// Transient ticks closer than this (cells) to the last one drawn are
/// skipped, so a zoomed-out stem stays a row of ticks, not a smear.
const TRANSIENT_MIN_SPACING: f32 = 0.4;
/// A marker line's width in cells: constant at any widget size.
const MARKER_LINE_WIDTH: f32 = 0.125;
const WAVEFORM_BODY_BOTTOM_INSET: f32 = 0.25;
/// Pinch zoom: doublings of zoom per unit of trackpad magnification.
const WAVEFORM_PINCH_ZOOM_RATE: f64 = 3.0;
const MARKER_FLAG_HEIGHT_NORM: f32 = 0.1575;
const MARKER_LINE_SLOP_PX: f32 = 2.0;
/// A slice flag is the grab handle for a slice division, so it is drawn as a
/// downward triangle that is deliberately larger than the start/end squares —
/// and hit-tested over that whole triangle, not just the hairline below it.
const SLICE_FLAG_HALF_WIDTH: f32 = 0.45;
const SLICE_FLAG_HEIGHT: f32 = 0.6;
/// Below this mean spacing (in cells) between visible active slices, flags
/// overlap into a solid bar: draw ticks instead.
const SLICE_FLAG_MIN_SPACING: f32 = 1.5;
/// Below this mean spacing between *all* visible markers, inactive markers are
/// hidden (and not hit-tested): zoom in to edit them.
const SLICE_INACTIVE_MIN_SPACING: f32 = 1.0;

/// How much slice-marker detail the current zoom can carry.
#[derive(Clone, Copy, Debug, PartialEq)]
struct SliceLod {
    active_flags: bool,
    show_inactive: bool,
    active_line_alpha: f32,
    band_alpha: f32,
}

fn waveform_color(props: &HashMap<String, Value>) -> crate::backend::Color {
    resolve_named_color(props, "waveform-color", theme::WHITE())
}

fn inactive_waveform_color(props: &HashMap<String, Value>) -> crate::backend::Color {
    resolve_named_color(
        props,
        "inactive-waveform-color",
        crate::backend::Color::from_hex(0x72, 0x72, 0x78),
    )
}

/// Prop `key`'s colour, when it is given and not fully transparent.
fn optional_color(props: &HashMap<String, Value>, key: &str) -> Option<crate::backend::Color> {
    props
        .get(key)
        .and_then(theme::parse_color_value)
        .filter(|color| color.a > 0.0)
}

fn marker_color(props: &HashMap<String, Value>) -> crate::backend::Color {
    resolve_named_color(
        props,
        "marker-color",
        crate::backend::Color::from_hex(0x8a, 0x8a, 0x90),
    )
}

fn active_marker_color(props: &HashMap<String, Value>) -> crate::backend::Color {
    resolve_named_color(
        props,
        "active-marker-color",
        crate::backend::Color::from_hex(0x22, 0x9c, 0xff),
    )
}

fn selection_color(props: &HashMap<String, Value>) -> crate::backend::Color {
    resolve_named_color(props, "selection-color", theme::YELLOW())
}

fn cursor_color(props: &HashMap<String, Value>) -> crate::backend::Color {
    resolve_named_color(props, "cursor-color", theme::YELLOW())
}

fn playhead_color(props: &HashMap<String, Value>) -> crate::backend::Color {
    resolve_named_color(props, "playhead-color", theme::GREEN())
}

fn slice_playhead_color(props: &HashMap<String, Value>) -> crate::backend::Color {
    resolve_named_color(
        props,
        "slice-playhead-color",
        crate::backend::Color::rgba(1.0, 0.68, 0.16, 1.0),
    )
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct SlicePlayhead {
    position: f64,
    start: f64,
    end: f64,
    forward: bool,
}

fn parse_slice_playheads(value: &Value) -> Vec<SlicePlayhead> {
    let nums = parse_number_list(value);
    nums.chunks_exact(4)
        .filter_map(|chunk| {
            let (pos, a, b, dir) = (chunk[0], chunk[1], chunk[2], chunk[3]);
            if !pos.is_finite() || !a.is_finite() || !b.is_finite() || !dir.is_finite() {
                return None;
            }
            let (start, end) = if a <= b { (a, b) } else { (b, a) };
            Some(SlicePlayhead {
                position: pos,
                start,
                end,
                forward: dir >= 0.0,
            })
        })
        .collect()
}

fn background_color(props: &HashMap<String, Value>) -> crate::backend::Color {
    resolve_named_color(props, "background-color", theme::BLACK())
}

#[derive(Clone)]
struct WaveformBuffer {
    sample: Arc<SampleBuffer>,
}

impl WaveformBuffer {
    fn from_key(key: &str) -> Option<Self> {
        Some(Self { sample: get_registered_sample(key)? })
    }

    /// The buffers to draw, top to bottom: with `stereo`, the left and
    /// right waveforms registered beside the sample
    /// ([`crate::audio::sample::channel_key`]) as two lanes (Ableton's clip
    /// view), else (or with none registered) the mix alone.
    fn lanes(&self, stereo: bool) -> Vec<WaveformBuffer> {
        let channels = stereo.then(|| crate::audio::sample::get_registered_channels(&self.sample.cache_key())).flatten();
        match channels {
            Some(channels) => channels.into_iter().map(|sample| WaveformBuffer { sample }).collect(),
            None => vec![WaveformBuffer { sample: Arc::clone(&self.sample) }],
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SnapMode {
    Grid,
    Transients,
    Free,
}

#[derive(Clone)]
struct StampOverlay {
    start: f64,
    end: f64,
    buffer: Option<WaveformBuffer>,
    gain: f32,
    gain_l: f32,
    gain_r: f32,
    reversed: bool,
    trim_start: f64,
    trim_end: f64,
    cut_range: Option<(f64, f64)>,
    overwrite: bool,
    live_preview: bool,
}

/// The gap between a stereo waveform's two lanes, in cells.
const WAVEFORM_LANE_GAP: f32 = 0.15;

/// Snap radius in columns when `:snap-mode :transients` pulls a cursor, range
/// or stamp onto a nearby onset.
const TRANSIENT_SNAP_REACH: f32 = 1.6;

#[derive(Clone)]
struct WaveformView {
    rect: Rect,
    header_height: f32,
    sidebar_width: f32,
    view_start: f64,
    view_duration: f64,
    zoom_min_duration: f64,
    zoom_max_duration: f64,
    time_ruler: Option<TimeRuler>,
    playhead_time: Option<f64>,
    slice_playheads: Vec<SlicePlayhead>,
    cursor_time: Option<f64>,
    selection_start: Option<f64>,
    selection_end: Option<f64>,
    marker_selection: bool,
    /// `:marker-style :bar`: Ableton's start/end bar in a strip under the
    /// ruler with thin lines through the body, instead of the flags.
    bar_markers: bool,
    /// A time range highlighted over the body, separate from the markers
    /// (`:range-start`/`:range-end`): in bar mode a body drag sets it.
    range_start: Option<f64>,
    range_end: Option<f64>,
    active_marker: Option<String>,
    slices: Vec<f64>,
    /// `:transients`: onset times (seconds) drawn as ticks in their own
    /// strip; `None` reserves no strip.
    transients: Option<Vec<f64>>,
    /// Parallel to `slices`: whether sensitivity keeps that marker as a real
    /// slice boundary. Inactive markers stay visible and editable, and playback
    /// runs straight through them.
    slice_active: Vec<bool>,
    slice_colors: Vec<crate::backend::Color>,
    slice_labels: Vec<String>,
    slice_end: Option<f64>,
    active_slice: Option<usize>,
    /// The explicitly picked slice, with no playhead fallback. `active_slice`
    /// is a *display* value and resolves to whatever chop the playhead is in;
    /// destructive actions must not fire on that, or Delete would remove a
    /// marker chosen by wherever the transport happened to be.
    selected_slice: Option<usize>,
    slice_select: bool,
    slices_editable: bool,
    /// `:grid-subdivide N`: draw the grid N times finer than the stock
    /// ladder (a tempo grid stops at sixteenths divided by N).
    grid_subdivide: f64,
    /// `:snap-to-grid true`: marker, bar, slice, range and cursor drags
    /// land on the drawn grid (a tempo ruler's counts from its origin).
    snap_to_grid: bool,
    /// `:snap-mode` (`:grid` | `:transients` | `:free`); falls back to
    /// `snap_to_grid` when absent.
    snap_mode: SnapMode,
    /// `:stamp-overlay`: transient Wet-Stamp Paste-Mix band + optional ghost
    /// slice buffer (`docs/audio-clip-sculpting-spec.md` §6.3).
    stamp: Option<StampOverlay>,
    /// `:edit-highlight`: subtle region tint while hovering an op in the
    /// Clip View `Edits` drawer.
    edit_highlight: Option<(f64, f64)>,
    gain: f32,
    buffer: Option<WaveformBuffer>,
    /// `:warp-markers`, as `(source seconds, axis time)` points (two or
    /// more, else empty): the axis is then the clip's beats, evenly spaced
    /// like the ruler's grid, and the audio is drawn stretched between the
    /// markers (Ableton's warped clip view). Every other time field here
    /// is axis time; [`Self::source_action`] maps actions back.
    warp: Vec<(f64, f64)>,
    /// `:warp-markers` given at all (on a tempo ruler): the transient strip
    /// grows and holds a handle per marker at these axis times, editable.
    warp_handles: Option<Vec<f64>>,
    /// `:selected-warp-marker`: the handle Delete removes.
    selected_warp_marker: Option<usize>,
    /// `:flag-row true`: a row under the bar strip for the clip's start
    /// flag (`:start-flag`, seconds) and end flag (`:end-flag`), Ableton's
    /// Start/End markers: a ▷ and a ◁ with a line down through the body.
    flag_row: bool,
    start_flag: Option<f64>,
    end_flag: Option<f64>,
}

#[derive(Clone)]
enum HitRegion {
    Header,
    StartMarker,
    EndMarker,
    /// The bar between the markers (`:marker-style :bar`): dragging it
    /// slides the whole selection.
    SelectionBar,
    SliceMarker { index: usize, time: f64 },
    /// The start flag in the `:flag-row` (dragged like the one slice).
    StartFlag {
        time: f64,
    },
    /// A warp marker's handle in the transient strip.
    WarpMarker { index: usize },
    /// The transient strip away from any handle (where a double-click adds
    /// a warp marker).
    WarpStrip { time: f64 },
    /// Inside the active `:stamp-overlay` band (drags horizontally to slip
    /// the Wet-Stamp Paste-Mix timing).
    /// Wet-Stamp Paste-Mix edges (left/right trim handles) and body (slide).
    StampStart,
    StampEnd,
    StampOverlay { time: f64 },
    Content { time: f64 },
}

impl WidgetDefinition for WaveformWidget {
    fn names(&self) -> &'static [&'static str] {
        &["waveform"]
    }

    fn doc(&self) -> &'static str {
        "An interactive sample waveform with a time ruler, zoom/scroll, a start/end \
selection, slice markers, a cursor and a playhead, as in the sampler and resample \
panels. :buffer is a sample-buffer map from the host (e.g. d.sample-buffer, the \
browser's p.buffer; it names a registered sample via :registry-key/:path/:id, or \
carries :sample-rate :duration :peaks itself). All times are in seconds. The view is \
controlled: :view-start and :view-duration pick the visible window and the widget \
never changes them itself; :zoom-min-duration/:zoom-max-duration bound zoom requests. \
:selection-start/:selection-end draw the selection (with :marker-selection true as \
grabbable start/end handles — flags, or with :marker-style :bar a draggable bar in a \
strip under the ruler, as in Ableton's clip view, where a body drag instead \
sets :range-start/:range-end via :set-range then :end-range — :active-marker :start or :end highlighting one); \
:playhead-time and :cursor-time draw lines (or :playhead-beat bound to the song position \
with :playhead-map {:start :end :offset :span [:loop-start :loop-end]} maps an \
arrangement region's beats to source seconds; bind the playhead live, e.g. \
#'browser.preview-position; -1 hides it). :transients, a list of onset times, reserves \
a strip under the ruler (and the bar strip) with a small tick per onset; an empty list \
keeps the strip, so the body does not move when onsets arrive. :slices is a list of slice times, \
:slice-active a parallel list of 0/1, :active-slice the selected index (the playhead's \
chop when none, unless :playhead-slice false), and \
:stereo-lanes true draws a stereo sample's registered channel waveforms as two lanes; \
:slice-select true turns clicks into slice picking (shift-click adds a slice, \
alt-click deletes one). Every interaction calls :on-action with one map (event) \
whose :type is :set-cursor (:time), :set-selection (:start :end), :clear-selection, \
:begin-marker-drag (:marker), :end-marker-drag, :select-slice / :add-slice / \
:move-slice / :delete-slice (:index and/or :time), :end-slice-drag, :scroll-view \
(:delta-time) or :zoom-view (:anchor-time :factor); the caller updates its state. \
:header-height sets the ruler strip (0.5; 0 hides it), :time-ruler (dict :mode \
:seconds), or a beat grid (dict :mode :tempo :bpm b :origin t) with bar 1 at \
t seconds. :grid-subdivide N draws the grid N times finer (a tempo grid stops at \
sixteenths, or N times finer than them), and :snap-to-grid true lands drags, clicks and marker moves on the drawn \
grid. :warp-markers ((seconds beat) ...) with a tempo ruler draws a yellow handle per \
marker in the transient strip: a double-click there adds one (:add-warp-marker :time \
:beat, on a nearby transient) or deletes one (:delete-warp-marker :index, also Alt-click \
or Delete with :selected-warp-marker), a click selects (:select-warp-marker), a drag \
moves its beat (:move-warp-marker :index :beat, snapped unless Cmd; Shift slides the \
audio instead with :source seconds) and the release sends :end-warp-marker-drag. Two or \
more markers make the \
axis the clip's beats (Ableton's warped clip view): the grid stays even and the audio \
is drawn stretched between the markers. Then :view-start/:view-duration and the \
:scroll-view/:zoom-view times are beat-axis seconds (source 0 at 0, a beat per ruler \
beat; the ruler's :origin is replaced), while every other time in and out stays in \
source seconds. Set :focusable true for keyboard zoom, scroll, Esc and Delete. \
Example: (waveform :buffer buf :view-start v.start :view-duration v.dur \
:selection-start v.a :selection-end v.b :marker-selection true :height 5 \
:on-action (lambda (event) (handle-wave-event event)))"
    }

    fn completion_props(&self) -> &'static [&'static str] {
        &[
            "buffer", "on-action", "view-start", "view-duration", "zoom-min-duration",
            "zoom-max-duration", "selection-start", "selection-end", "marker-selection", "marker-style", "range-start",
            "range-end", "playhead-beat", "playhead-map",
            "active-marker", "playhead-time", "slice-playhead-time", "slice-playhead-start", "slice-playhead-end", "slice-playhead-rate", "slice-playheads", "slice-playhead-color", "cursor-time", "slices", "slice-active", "slice-colors", "slice-labels", "slice-end", "playhead-slice", "stereo-lanes",
            "active-slice", "slice-select", "slices-editable", "transients", "warp-markers", "selected-warp-marker", "grid-subdivide", "snap-to-grid", "snap-mode", "stamp-overlay", "edit-highlight", "header-height", "sidebar-width", "time-ruler",
            "ruler-font-size", "ruler-color", "ruler-bg", "grid-major-color",
            "grid-minor-color", "bg", "background-color", "waveform-color",
            "inactive-waveform-color", "marker-color", "active-marker-color",
            "selection-color", "cursor-color", "playhead-color", "gain", "focusable", "width",
            "height",
        ]
    }

    fn size_affecting_props(&self) -> &'static [&'static str] {
        &["width", "height", "header-height", "sidebar-width"]
    }

    fn bindable_props(&self) -> &'static [&'static str] {
        &[
            "playhead-time",
            "playhead-beat",
            "selection-start",
            "selection-end",
            "active-slice",
            "slice-playhead-time",
            "slice-playhead-start",
            "slice-playhead-end",
            "slice-playhead-rate",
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
        let width = get_prop_num(node, "width")
            .map(f64_to_f32)
            .unwrap_or(constraints.max_width)
            .clamp(1.0, constraints.max_width.max(1.0));
        let height = get_prop_num(node, "height")
            .map(f64_to_f32)
            .unwrap_or(6.0)
            .max(1.0);
        Some(Size { width, height })
    }

    fn tui_render(&self, props: &HashMap<String, Value>, rect: Rect, buf: &mut CellBuffer) {
        let view = WaveformView::from_props(props, rect);
        let content = view.content_rect();
        if content.width == 0.0 || content.height == 0.0 {
            return;
        }

        for row_offset in 0..(rect.height.round() as u16) {
            let row = rect.row.round() as u16 + row_offset;
            for col_offset in 0..(rect.width.round() as u16) {
                let col = rect.col.round() as u16 + col_offset;
                buf.set(row, col, styled_cell(' ', theme::FG(), Some(theme::BG())));
            }
        }

        if view.header_height > 0.0 {
            let header_row = rect.row.round() as u16;
            for col_offset in 0..(rect.width.round() as u16) {
                let col = rect.col.round() as u16 + col_offset;
                buf.set(
                    header_row,
                    col,
                    styled_cell(' ', theme::FG(), Some(theme::STATUS_BG())),
                );
            }
            for (absolute_col, is_major) in view.grid_columns() {
                buf.set(
                    header_row,
                    absolute_col,
                    styled_cell(
                        '|',
                        if is_major {
                            theme::PURPLE()
                        } else {
                            theme::BRIGHT_BLACK()
                        },
                        Some(theme::STATUS_BG()),
                    ),
                );
            }
            for (absolute_col, label) in view.time_ruler_labels() {
                for (offset, ch) in label.chars().enumerate() {
                    let col = absolute_col + 1 + offset as u16;
                    if col >= (rect.col + rect.width).round() as u16 {
                        break;
                    }
                    buf.set(
                        header_row,
                        col,
                        styled_cell(ch, theme::FG(), Some(theme::STATUS_BG())),
                    );
                }
            }
        }

        for row_offset in 0..(content.height.round() as u16) {
            let row = content.row.round() as u16 + row_offset;
            for col_offset in 0..(content.width.round() as u16) {
                let col = content.col.round() as u16 + col_offset;
                buf.set(
                    row,
                    col,
                    styled_cell(' ', theme::FG(), Some(background_color(props))),
                );
            }
        }

        for (col, is_major) in view.grid_columns() {
            for row_offset in 0..(content.height.round() as u16) {
                let row = content.row.round() as u16 + row_offset;
                buf.set(
                    row,
                    col,
                    styled_cell(
                        ':',
                        if is_major {
                            theme::FG_MUTED()
                        } else {
                            crate::backend::Color::from_hex(0x4a, 0x4a, 0x50)
                        },
                        None,
                    ),
                );
            }
        }

        let content_left = content.col.round() as u16;
        let content_right = (content.col + content.width - 1.0).max(content.col).round() as u16;
        let content_top = content.row.round() as u16;
        let content_bottom = (content.row + content.height - 1.0)
            .max(content.row)
            .round() as u16;
        for col in content_left..=content_right {
            buf.set(content_top, col, styled_cell('-', theme::FG_MUTED(), None));
            buf.set(
                content_bottom,
                col,
                styled_cell('-', theme::FG_MUTED(), None),
            );
        }
        for row in content_top..=content_bottom {
            buf.set(row, content_left, styled_cell('|', theme::FG_MUTED(), None));
            buf.set(
                row,
                content_right,
                styled_cell('|', theme::FG_MUTED(), None),
            );
        }

        let zero_row =
            content.row.round() as u16 + ((content.height - 1.0).max(0.0) / 2.0).round() as u16;
        for col_offset in 0..(content.width.round() as u16) {
            let col = content.col.round() as u16 + col_offset;
            buf.set(
                zero_row,
                col,
                styled_cell('-', waveform_color(props), Some(background_color(props))),
            );
        }

        if let Some((selection_start, selection_end)) = view.selection_range() {
            let start_col = view.col_for_time(selection_start);
            let end_col = view.col_for_time(selection_end);
            if !view.marker_selection {
                for row_offset in 0..(content.height.round() as u16) {
                    let row = content.row.round() as u16 + row_offset;
                    for col in start_col.min(end_col)..=start_col.max(end_col) {
                        buf.set(
                            row,
                            col,
                            styled_cell(' ', theme::FG(), Some(selection_color(props))),
                        );
                    }
                }
            }
        }

        if let Some(buffer) = &view.buffer {
            let level = view.best_level(buffer);
            let col_count = content.width.max(1.0).round() as usize;
            for offset in 0..col_count {
                let Some((top, bottom)) =
                    view.sample_column_range(buffer, level, offset, col_count)
                else {
                    continue;
                };
                let col = content.col.round() as u16 + offset as u16;
                let selected = view
                    .selection_range()
                    .map(|(start, end)| {
                        let time = view.time_at_col(col as f32);
                        time >= start.min(end) && time <= start.max(end)
                    })
                    .unwrap_or(true);
                let color = if selected {
                    waveform_color(props)
                } else {
                    inactive_waveform_color(props)
                };
                for row in top..=bottom {
                    buf.set(row, col, styled_cell('|', color, None));
                }
            }
        }

        if let Some((selection_start, selection_end)) = view.selection_range() {
            let inactive_marker_color = marker_color(props);
            let active_marker_color = active_marker_color(props);
            for (time, col, ch) in [
                (selection_start, view.col_for_time(selection_start), '<'),
                (selection_end, view.col_for_time(selection_end), '>'),
            ] {
                if !view.time_visible(time) {
                    continue;
                }
                let color = if (ch == '<' && view.active_marker_is("start"))
                    || (ch == '>' && view.active_marker_is("end"))
                {
                    active_marker_color
                } else {
                    inactive_marker_color
                };
                for row_offset in 0..(content.height.round() as u16) {
                    let row = content.row.round() as u16 + row_offset;
                    buf.set(row, col, styled_cell('|', color, None));
                }
                buf.set(content_top, col, styled_cell(ch, color, None));
            }
        }

        // Same LOD filter as the GPU path and the hit test: draw only what
        // can be grabbed.
        let lod = view.slice_lod();
        for (index, time) in view.drawn_slices(&lod) {
            let col = view.col_for_time(time);
            let color = if view.slice_is_active(index) {
                active_marker_color(props)
            } else {
                marker_color(props)
            };
            for row_offset in 0..(content.height.round() as u16) {
                let row = content.row.round() as u16 + row_offset;
                buf.set(row, col, styled_cell('|', color, None));
            }
            buf.set(content_top, col, styled_cell('v', color, None));
        }

        if let Some(cursor_col) = view.playhead_col(view.cursor_time) {
            for row_offset in 0..(content.height.round() as u16) {
                let row = content.row.round() as u16 + row_offset;
                buf.set(row, cursor_col, styled_cell('|', cursor_color(props), None));
            }
        }
        if let Some(playhead_col) = view.playhead_col(view.playhead_time) {
            for row_offset in 0..(content.height.round() as u16) {
                let row = content.row.round() as u16 + row_offset;
                buf.set(
                    row,
                    playhead_col,
                    styled_cell('|', playhead_color(props), None),
                );
            }
        }
    }

    fn begin_gesture(
        &self,
        node: &LayoutNode,
        local_col: f32,
        local_row: f32,
        modifiers: KeyModifiers,
    ) -> Option<Value> {
        let local_row = super::scroll::event_content_row(local_row);
        let view = WaveformView::from_props(&node.props, node.rect);
        view.begin_gesture(local_col, local_row, modifiers)
    }

    fn cursor(&self, node: &LayoutNode, local_col: f32, local_row: f32) -> super::WidgetCursor {
        let local_row = super::scroll::event_content_row(local_row);
        let view = WaveformView::from_props(&node.props, node.rect);
        match view.hit_test(local_col, local_row) {
            Some(
                HitRegion::StartMarker
                | HitRegion::EndMarker
                | HitRegion::SliceMarker { .. }
                | HitRegion::StartFlag { .. }
                | HitRegion::WarpMarker { .. }
                | HitRegion::StampStart
                | HitRegion::StampEnd,
            ) => {
                super::WidgetCursor::EwResize
            }
            Some(HitRegion::StampOverlay { .. }) => super::WidgetCursor::Grab,
            _ => super::WidgetCursor::Default,
        }
    }

    fn mouse_event(
        &self,
        node: &LayoutNode,
        mouse_kind: MouseEventKind,
        local_col: f32,
        local_row: f32,
        _drag_start: Option<(f32, f32)>,
        gesture: Option<&Value>,
        modifiers: KeyModifiers,
        _cell_w: f32,
        _cell_h: f32,
    ) -> MouseEventOutcome {
        let local_row = super::scroll::event_content_row(local_row);
        let view = WaveformView::from_props(&node.props, node.rect);
        let action = match mouse_kind {
            MouseEventKind::Down(MouseButton::Left) => view.handle_pointer_down(local_col, local_row, modifiers),
            MouseEventKind::Drag(MouseButton::Left) => view.handle_pointer_drag_mod(local_col, local_row, gesture, modifiers),
            MouseEventKind::Up(MouseButton::Left) => view.handle_pointer_up_mod(local_col, local_row, gesture, modifiers),
            MouseEventKind::Down(MouseButton::Right) => view.handle_right_click(local_col, local_row),
            MouseEventKind::ScrollUp
            | MouseEventKind::ScrollDown
            | MouseEventKind::ScrollLeft
            | MouseEventKind::ScrollRight => view.handle_scroll(mouse_kind, local_col, local_row),
            _ => None,
        };
        action
            .map(|action| MouseEventOutcome::Dispatch(WidgetEvent::Custom(view.source_action(action))))
            .unwrap_or(MouseEventOutcome::Consume)
    }

    fn captures_drag(&self) -> bool {
        true
    }

    /// In the warp marker strip: a double-click adds a marker (on a nearby
    /// transient, at the beat the warp puts it on, so nothing moves) or, on
    /// a handle, deletes it (Ableton).
    fn double_click_event(
        &self,
        node: &LayoutNode,
        local_col: f32,
        local_row: f32,
        _modifiers: KeyModifiers,
    ) -> Option<WidgetEvent> {
        let local_row = super::scroll::event_content_row(local_row);
        let view = WaveformView::from_props(&node.props, node.rect);
        let action = match view.hit_test(local_col, local_row)? {
            HitRegion::WarpMarker { index } => action_map(vec![
                ("type", keyword(":delete-warp-marker")),
                ("index", Value::Number(index as f64)),
            ]),
            HitRegion::WarpStrip { .. } => {
                let axis = view.warp_insert_time(local_col);
                action_map(vec![
                    ("type", keyword(":add-warp-marker")),
                    ("time", Value::Number(axis)),
                    ("beat", Value::Number(view.beat_at_axis(axis)?)),
                ])
            }
            _ => return None,
        };
        Some(WidgetEvent::Custom(view.source_action(action)))
    }

    fn key_event(&self, node: &LayoutNode, key: WidgetKeyEvent) -> Option<WidgetEvent> {
        let view = WaveformView::from_props(&node.props, node.rect);
        view.handle_key(key).map(|action| view.source_action(action)).map(WidgetEvent::Custom)
    }

    fn magnify_event(
        &self,
        node: &LayoutNode,
        local_col: f32,
        local_row: f32,
        delta: f64,
    ) -> Option<WidgetEvent> {
        let local_row = super::scroll::event_content_row(local_row);
        let view = WaveformView::from_props(&node.props, node.rect);
        view.handle_magnify(local_col, local_row, delta)
            .map(|action| view.source_action(action))
            .map(WidgetEvent::Custom)
    }

    fn scroll_gesture_event(
        &self,
        node: &LayoutNode,
        local_col: f32,
        local_row: f32,
        delta_x: f32,
        delta_y: f32,
    ) -> Option<WidgetEvent> {
        let local_row = super::scroll::event_content_row(local_row);
        let view = WaveformView::from_props(&node.props, node.rect);
        view.handle_touchpad_scroll(local_col, local_row, delta_x, delta_y)
            .map(|action| view.source_action(action))
            .map(WidgetEvent::Custom)
    }

    fn captures_scroll_gesture(&self, _node: &LayoutNode) -> bool {
        true
    }

    fn handle_event(&self, node: &LayoutNode, event: WidgetEvent) -> Option<EventOutput> {
        let callback = node.props.get("on-action")?.clone();
        let action = match event {
            WidgetEvent::Custom(action) => Some(action),
            _ => None,
        };
        Some(EventOutput {
            callback,
            args: vec![action?],
        })
    }

    fn build_primitives(
        &self,
        _widget_type: &str,
        node: &LayoutNode,
        viewport: super::WidgetViewport,
    ) -> Vec<GpuPrimitive> {
        build_primitives(node, viewport)
    }
}

/// `:marker-style :bar` (Ableton's clip view): a strip under the ruler with a
/// bar from start to end, a handle at each end, and one constant-width line
/// per marker down through the body.
#[allow(clippy::too_many_arguments)]
fn push_marker_bar(
    primitives: &mut Vec<GpuPrimitive>,
    mesh: &mut ShadedMesh,
    viewport: WidgetViewport,
    view: &WaveformView,
    props: &HashMap<String, Value>,
    strip: Rect,
    body: Rect,
    start: f64,
    end: f64,
) {
    let bar_color = marker_color(props);
    let active = active_marker_color(props);
    let mut strip_bg = bar_color;
    strip_bg.a *= 0.12;
    primitives.push(GpuPrimitive::Quad(GpuQuadPrimitive {
        x: strip.col,
        y: strip.row,
        width: strip.width,
        height: strip.height,
        color: strip_bg,
    }));
    let view_end = view.view_start + view.view_duration;
    if end <= view.view_start || start >= view_end {
        return;
    }
    let (start_x, end_x) = (view.x_for_time(start), view.x_for_time(end));
    let inset = strip.height * 0.18;
    primitives.push(GpuPrimitive::Quad(GpuQuadPrimitive {
        x: start_x,
        y: strip.row + inset,
        width: (end_x - start_x).max(MARKER_LINE_WIDTH),
        height: strip.height - inset * 2.0,
        color: bar_color,
    }));
    // Ableton's handles: a triangle at each end of the bar, pointing in.
    let (top, bottom) = (strip.row + inset, strip.row + strip.height - inset);
    let handle = MARKER_BAR_HANDLE_WIDTH.min(((end_x - start_x) / 2.0).max(0.2));
    for (time, x, marker, tip_x) in [
        (start, start_x, "start", start_x + handle),
        (end, end_x, "end", end_x - handle),
    ] {
        if !view.time_visible(time) {
            continue;
        }
        let color = if view.active_marker_is(marker) || view.active_marker_is("window") {
            active
        } else {
            let mut darker = bar_color;
            darker.r *= 0.35;
            darker.g *= 0.35;
            darker.b *= 0.35;
            darker
        };
        mesh.push_convex_polygon(
            &[[x, top], [x, bottom], [tip_x, (top + bottom) / 2.0]],
            color,
            viewport,
        );
        let line = if view.active_marker_is(marker) {
            active
        } else {
            bar_color
        };
        push_marker_line(mesh, viewport, x, strip.row, body.row + body.height, line);
    }
}

/// The `:flag-row`'s start ▷ and end ◁ (Ableton's Start/End markers) in
/// `:flag-color`, each with a line from the row down through the body.
fn push_start_end_flags(
    mesh: &mut ShadedMesh,
    viewport: WidgetViewport,
    view: &WaveformView,
    props: &HashMap<String, Value>,
    strip: Rect,
    body: Rect,
) {
    let color = super::resolve_named_color(props, "flag-color", marker_color(props));
    let inset = strip.height * 0.18;
    let (top, bottom) = (strip.row + inset, strip.row + strip.height - inset);
    // Near equilateral on screen: rows are taller than columns are wide.
    let depth = (bottom - top) * 0.85 * viewport.cell_h / viewport.cell_w.max(1.0);
    for (time, toward) in [(view.start_flag, 1.0), (view.end_flag, -1.0)] {
        let Some(time) = time.filter(|time| view.time_visible(*time)) else {
            continue;
        };
        let x = view.x_for_time(time);
        let tip = [x + depth * toward, (top + bottom) / 2.0];
        mesh.push_convex_polygon(&[[x, top], tip, [x, bottom]], color, viewport);
        push_marker_line(mesh, viewport, x, top, body.row + body.height, color);
    }
}

/// `:transients`: a small downward triangle per visible onset, in a faded
/// waveform color (Ableton's transient markers), thinned where they crowd.
fn push_transient_ticks(
    mesh: &mut ShadedMesh,
    viewport: WidgetViewport,
    view: &WaveformView,
    props: &HashMap<String, Value>,
    strip: Rect,
) {
    let Some(transients) = view.transients.as_ref() else {
        return;
    };
    let mut color = waveform_color(props);
    color.a *= 0.55;
    // A fixed size at the strip's foot, under any warp marker handles.
    let tick = TRANSIENT_STRIP_HEIGHT.min(strip.height);
    let half = tick * 0.4;
    let mut last_x = f32::NEG_INFINITY;
    for &time in transients {
        if !time.is_finite() || !view.time_visible(time) {
            continue;
        }
        let x = view.x_for_time(time);
        if x - last_x < TRANSIENT_MIN_SPACING {
            continue;
        }
        last_x = x;
        let top = strip.row + strip.height - tick * 0.85;
        mesh.push_convex_polygon(
            &[[x - half, top], [x + half, top], [x, top + tick * 0.7]],
            color,
            viewport,
        );
    }
}

/// Warp marker handles: Ableton's yellow pentagons in the strip, with a
/// thin line down through the body; the selected one lighter.
fn push_warp_handles(
    mesh: &mut ShadedMesh,
    viewport: WidgetViewport,
    view: &WaveformView,
    strip: Rect,
    body: Rect,
) {
    let Some(handles) = view.warp_handles.as_ref() else {
        return;
    };
    let yellow = crate::backend::Color::rgba(0.96, 0.70, 0.22, 1.0);
    let selected = crate::backend::Color::rgba(1.0, 0.86, 0.52, 1.0);
    let height = strip.height * 0.82;
    let top = strip.row + strip.height * 0.06;
    let shoulder = top + height * 0.62;
    let half = WARP_HANDLE_DRAWN_HALF_WIDTH;
    for (index, &axis) in handles.iter().enumerate() {
        if !view.time_visible(axis) {
            continue;
        }
        let x = view.x_for_time(axis);
        let color = if view.selected_warp_marker == Some(index) { selected } else { yellow };
        // One convex pentagon, so the anti-aliased edge runs unbroken round it.
        let pentagon = [
            [x - half, top],
            [x + half, top],
            [x + half, shoulder],
            [x, top + height],
            [x - half, shoulder],
        ];
        mesh.push_convex_polygon(&pentagon, color, viewport);
        let mut line = color;
        line.a *= 0.55;
        push_marker_line(
            mesh,
            viewport,
            x,
            top + height,
            body.row + body.height,
            line,
        );
    }
}

/// A `MARKER_LINE_WIDTH` vertical line from `top` to `bottom` with
/// anti-aliased sides, so it keeps one weight at any fractional x.
fn push_marker_line(
    mesh: &mut ShadedMesh,
    viewport: WidgetViewport,
    x: f32,
    top: f32,
    bottom: f32,
    color: crate::backend::Color,
) {
    if bottom <= top {
        return;
    }
    let (left, right) = (x - MARKER_LINE_WIDTH / 2.0, x + MARKER_LINE_WIDTH / 2.0);
    mesh.push_convex_polygon(
        &[[left, top], [right, top], [right, bottom], [left, bottom]],
        color,
        viewport,
    );
}

/// Bar mode's range highlight, drawn under the waveform.
fn push_bar_mode_range(
    primitives: &mut Vec<GpuPrimitive>,
    view: &WaveformView,
    props: &HashMap<String, Value>,
    body: Rect,
) {
    let view_end = view.view_start + view.view_duration;
    if let (Some(a), Some(b)) = (view.range_start, view.range_end) {
        let (start, end) = (a.min(b).max(view.view_start), a.max(b).min(view_end));
        if end > start {
            let mut color = marker_color(props);
            color.a *= 0.2;
            primitives.push(GpuPrimitive::Quad(GpuQuadPrimitive {
                x: view.x_for_time(start),
                y: body.row,
                width: view.x_for_time(end) - view.x_for_time(start),
                height: body.height,
                color,
            }));
        }
    }
}

/// Bar mode's constant-width cursor and playhead, over the markers.
fn push_bar_mode_lines(
    mesh: &mut ShadedMesh,
    viewport: WidgetViewport,
    view: &WaveformView,
    props: &HashMap<String, Value>,
    body: Rect,
) {
    for (time, color) in [
        (view.cursor_time, cursor_color(props)),
        (view.playhead_time, playhead_color(props)),
    ] {
        let Some(time) = time.filter(|time| view.time_visible(*time)) else {
            continue;
        };
        push_marker_line(
            mesh,
            viewport,
            view.x_for_time(time),
            body.row,
            body.row + body.height,
            color,
        );
    }
}

/// Distinct slice-voice playheads: each active slice renders a translucent
/// span wash + top accent across `[start, end]`, a glowing amber beam, a
/// directional cap (`▸` forward / `◂` reverse) at the top edge, and a small
/// diamond foot at the bottom edge so slice voices read unmistakably apart
/// from the thin green linear clip playhead.
fn push_slice_playheads(
    primitives: &mut Vec<GpuPrimitive>,
    mesh: &mut ShadedMesh,
    viewport: WidgetViewport,
    view: &WaveformView,
    props: &HashMap<String, Value>,
    body: Rect,
) {
    if view.slice_playheads.is_empty() || body.height <= 0.0 {
        return;
    }
    let base = slice_playhead_color(props);
    let view_end = view.view_start + view.view_duration;
    let body_top = body.row;
    let body_bottom = body.row + body.height;
    let cap_h = 0.46f32.min(body.height * 0.24);
    let cap_w = 0.58f32;
    let foot_h = 0.26f32.min(body.height * 0.16);
    let foot_w = 0.34f32;
    let accent_h = 0.11f32.min(body.height * 0.08);
    let beam_half = MARKER_LINE_WIDTH * 0.72;
    let halo_w = 0.36f32;

    // Draw oldest voices first so the newest slice head sits crisply on top.
    for (idx, head) in view.slice_playheads.iter().enumerate().rev() {
        let voice_alpha = if idx == 0 { 1.0 } else { 0.68 };

        // 1. Slice span highlight across [start, end].
        if head.end > head.start {
            let lo = head.start.max(view.view_start);
            let hi = head.end.min(view_end);
            if hi > lo {
                let x0 = view.x_for_time(lo);
                let x1 = view.x_for_time(hi);
                let w = (x1 - x0).max(0.0);
                if w > 0.0 {
                    let mut wash = base;
                    wash.a *= 0.13 * voice_alpha;
                    primitives.push(GpuPrimitive::Quad(GpuQuadPrimitive {
                        x: x0,
                        y: body_top,
                        width: w,
                        height: body.height,
                        color: wash,
                    }));
                    let mut bar = base;
                    bar.a *= 0.85 * voice_alpha;
                    primitives.push(GpuPrimitive::Quad(GpuQuadPrimitive {
                        x: x0,
                        y: body_top,
                        width: w,
                        height: accent_h,
                        color: bar,
                    }));
                }
            }
        }

        // 2. Directional glowing slice playhead needle at `head.position`.
        if !view.time_visible(head.position) {
            continue;
        }
        let x = view.x_for_time(head.position);
        let mut halo = base;
        halo.a *= 0.18 * voice_alpha;
        primitives.push(GpuPrimitive::Quad(GpuQuadPrimitive {
            x: (x - halo_w * 0.5).max(body.col),
            y: body_top,
            width: halo_w.min((body.col + body.width - (x - halo_w * 0.5).max(body.col)).max(0.0)),
            height: body.height,
            color: halo,
        }));

        let mut line = base;
        line.a *= voice_alpha;
        mesh.push_convex_polygon(
            &[
                [x - beam_half, body_top],
                [x + beam_half, body_top],
                [x + beam_half, body_bottom],
                [x - beam_half, body_bottom],
            ],
            line,
            viewport,
        );

        // Directional top triangle cap: ▸ forward, ◂ reverse.
        if head.forward {
            let tip = (x + cap_w).min(body.col + body.width);
            mesh.push_convex_polygon(
                &[
                    [x - beam_half, body_top],
                    [tip, body_top + cap_h * 0.5],
                    [x - beam_half, body_top + cap_h],
                ],
                line,
                viewport,
            );
        } else {
            let tip = (x - cap_w).max(body.col);
            mesh.push_convex_polygon(
                &[
                    [x + beam_half, body_top],
                    [x + beam_half, body_top + cap_h],
                    [tip, body_top + cap_h * 0.5],
                ],
                line,
                viewport,
            );
        }

        // Bottom diamond anchor foot.
        mesh.push_convex_polygon(
            &[
                [x, (body_bottom - foot_h).max(body_top)],
                [(x + foot_w * 0.5).min(body.col + body.width), body_bottom - foot_h * 0.5],
                [x, body_bottom],
                [(x - foot_w * 0.5).max(body.col), body_bottom - foot_h * 0.5],
            ],
            line,
            viewport,
        );
    }
}

fn build_primitives(node: &LayoutNode, viewport: WidgetViewport) -> Vec<GpuPrimitive> {
    if node.widget_type != "waveform" {
        return Vec::new();
    }

    let rect = node.rect;
    let view = WaveformView::from_props(&node.props, rect);
    let content = view.content_rect();
    let waveform_rect = view.waveform_body_rect();
    if content.width == 0.0 || content.height == 0.0 {
        return Vec::new();
    }

    let mut primitives = Vec::new();
    primitives.push(GpuPrimitive::Rect(GpuRectPrimitive {
        rect,
        color: theme::BG(),
    }));

    // Resolve optional styling props
    let ruler_font_size = get_num(&node.props, "ruler-font-size", 10.0) as f32;
    let ruler_fg = super::resolve_named_color(&node.props, "ruler-color", theme::FG());
    let ruler_bg = super::resolve_named_color(&node.props, "ruler-bg", theme::STATUS_BG());
    let grid_major_color =
        super::resolve_named_color(&node.props, "grid-major-color", theme::FG_MUTED());
    let grid_minor_color = super::resolve_named_color(
        &node.props,
        "grid-minor-color",
        crate::backend::Color::from_hex(0x4a, 0x4a, 0x50),
    );
    let bg_color = super::resolve_named_color(&node.props, "bg", theme::BG());

    primitives[0] = GpuPrimitive::Rect(GpuRectPrimitive {
        rect,
        color: bg_color,
    });

    // `:beat-shade`: every other labelled interval tinted, in the ruler and
    // the body only (Ableton's clip view; the strips between stay flat).
    let beat_shade = optional_color(&node.props, "beat-shade");
    let shade_bands = match beat_shade {
        Some(_) => view.time_viewport().shade_bands(view.time_ruler.as_ref()),
        None => Vec::new(),
    };
    let beat_shade = beat_shade.unwrap_or(crate::backend::Color::rgba(0.0, 0.0, 0.0, 0.0));
    let header_height = view.header_height.min(rect.height);
    if view.header_height > 0.0 {
        primitives.push(GpuPrimitive::Rect(GpuRectPrimitive {
            rect: Rect {
                row: rect.row,
                col: rect.col,
                width: rect.width,
                height: header_height,
            },
            color: ruler_bg,
        }));
        for &(x0, x1) in &shade_bands {
            primitives.push(GpuPrimitive::Quad(GpuQuadPrimitive {
                x: x0,
                y: rect.row,
                width: x1 - x0,
                height: header_height,
                color: beat_shade,
            }));
        }
        // Ticks rise from the ruler's foot: tall at a labelled mark, short
        // between, in the ruler's own (faded) ink.
        let foot = rect.row + header_height;
        let tick_color = |alpha: f32| crate::backend::Color {
            a: ruler_fg.a * alpha,
            ..ruler_fg
        };
        for (x, tall) in view.time_viewport().ruler_ticks(view.time_ruler.as_ref()) {
            let height = header_height
                * if tall {
                    RULER_TALL_TICK
                } else {
                    RULER_SHORT_TICK
                };
            let (tx, tw) = viewport.snap_vline(x, 1.0);
            primitives.push(GpuPrimitive::Quad(GpuQuadPrimitive {
                x: tx,
                y: foot - height,
                width: tw,
                height,
                color: tick_color(if tall { 0.55 } else { 0.35 }),
            }));
        }
        for (absolute_col, label) in view.time_ruler_labels() {
            primitives.push(GpuPrimitive::ProportionalText(
                GpuProportionalTextPrimitive {
                    row: metal_header_text_row(rect, view.header_height),
                    col: absolute_col as f32 + 0.5,
                    align_width: 0.0,
                    h_align: 0.0,
                    text: label,
                    font_size: ruler_font_size,
                    scale: 1.0,
                    fg: ruler_fg,
                    bg: ruler_bg,
                    face: crate::ui::glyph_atlas::TextFace::Regular,
                    fade_width: 0.0,
                },
            ));
        }
    }

    let body_bottom = content.row + content.height;
    for &(x0, x1) in &shade_bands {
        primitives.push(GpuPrimitive::Quad(GpuQuadPrimitive {
            x: x0,
            y: waveform_rect.row,
            width: x1 - x0,
            height: (body_bottom - waveform_rect.row).max(0.0),
            color: beat_shade,
        }));
    }
    // `:strip-bg`: the transient / warp marker strip's own shade, with a
    // `:strip-border` line along its top and bottom.
    if let Some(strip) = view.transient_strip() {
        if let Some(strip_bg) = optional_color(&node.props, "strip-bg") {
            primitives.push(GpuPrimitive::Quad(GpuQuadPrimitive {
                x: strip.col,
                y: strip.row,
                width: strip.width,
                height: strip.height,
                color: strip_bg,
            }));
        }
        if let Some(border) = optional_color(&node.props, "strip-border") {
            let (_, bh) = viewport.snap_hline(strip.row, 1.0);
            for y in [strip.row, strip.row + strip.height - bh] {
                let (by, bh) = viewport.snap_hline(y, 1.0);
                primitives.push(GpuPrimitive::Quad(GpuQuadPrimitive {
                    x: strip.col,
                    y: by,
                    width: strip.width,
                    height: bh,
                    color: border,
                }));
            }
        }
    }

    // The body's grid starts under the bar strip: the loop bar's row has
    // none (Ableton).
    let grid_top = view
        .marker_bar_strip()
        .map_or(content.row, |strip| strip.row + strip.height);
    for (x, is_major) in view
        .time_viewport()
        .metal_grid_lines(view.time_ruler.as_ref())
    {
        let (gx, gw) = viewport.snap_vline(x, 1.0);
        primitives.push(GpuPrimitive::Quad(GpuQuadPrimitive {
            x: gx,
            y: grid_top,
            width: gw,
            height: (body_bottom - grid_top).max(0.0),
            color: if is_major {
                grid_major_color
            } else {
                grid_minor_color
            },
        }));
    }

    if view.slice_colors.is_empty() {
        if let Some((start, end)) = view.active_slice_range() {
            let start = start.max(view.view_start);
            let end = end.min(view.view_start + view.view_duration);
            if end > start {
                let mut color = active_marker_color(&node.props);
                color.a *= 0.14;
                primitives.push(GpuPrimitive::Quad(GpuQuadPrimitive {
                    x: view.x_for_time(start),
                    y: content.row,
                    width: (view.x_for_time(end) - view.x_for_time(start)).max(0.0),
                    height: content.height,
                    color,
                }));
            }
        }
    } else {
        // Per-slice color-coded regions: subtle wash + top accent bar, brighter
        // when the slice is active (playing or picked).
        let view_end = view.view_start + view.view_duration;
        let last_end = view
            .slice_end
            .or_else(|| view.buffer.as_ref().map(|buffer| view.axis_end(buffer)))
            .unwrap_or(view_end);
        let top_bar_h = (0.16_f32).min(content.height);
        for (index, &start) in view.slices.iter().enumerate() {
            if !start.is_finite() || !view.slice_is_active(index) {
                continue;
            }
            let end = view
                .slices
                .iter()
                .enumerate()
                .skip(index + 1)
                .find(|(next_i, t)| t.is_finite() && view.slice_is_active(*next_i))
                .map(|(_, t)| *t)
                .unwrap_or(last_end);
            if end <= view.view_start || start >= view_end {
                continue;
            }
            let (from, to) = (start.max(view.view_start), end.min(view_end));
            let x0 = view.x_for_time(from);
            let width = (view.x_for_time(to) - x0).max(0.0);
            let is_active = view.active_slice == Some(index);
            let Some(base) = view.slice_color(index) else { continue };
            let mut wash = base;
            wash.a *= if is_active { 0.24 } else { 0.08 };
            primitives.push(GpuPrimitive::Quad(GpuQuadPrimitive {
                x: x0,
                y: content.row,
                width,
                height: content.height,
                color: wash,
            }));
            let mut bar = base;
            bar.a *= if is_active { 1.0 } else { 0.65 };
            primitives.push(GpuPrimitive::Quad(GpuQuadPrimitive {
                x: x0 + 0.06,
                y: content.row,
                width: (width - 0.12).max(0.0),
                height: top_bar_h,
                color: bar,
            }));
        }
    }

    if view.bar_markers {
        push_bar_mode_range(&mut primitives, &view, &node.props, waveform_rect);
    }

    if let Some((start, end)) = view.edit_highlight {
        let view_end = view.view_start + view.view_duration;
        let lo = start.max(view.view_start);
        let hi = end.min(view_end);
        if hi > lo {
            primitives.push(GpuPrimitive::Quad(GpuQuadPrimitive {
                x: view.x_for_time(lo),
                y: waveform_rect.row,
                width: (view.x_for_time(hi) - view.x_for_time(lo)).max(0.0),
                height: waveform_rect.height,
                color: crate::backend::Color::rgba(0.95, 0.72, 0.25, 0.12),
            }));
        }
    }

    // Wet-Stamp Paste-Mix translucent band sits behind the live summed waveform;
    // the faint ghost silhouette of just the stamped slice draws over the
    // summed waveform below so its contour stays legible while dragging.
    if let Some(stamp) = &view.stamp {
        let view_end = view.view_start + view.view_duration;
        let lo = stamp.start.max(view.view_start);
        let hi = stamp.end.min(view_end);
        if hi > lo && stamp.end > stamp.start {
            let x0 = view.x_for_time(lo);
            let x1 = view.x_for_time(hi);
            let stamp_tint = crate::backend::Color::rgba(0.18, 0.80, 0.92, 0.16);
            primitives.push(GpuPrimitive::Quad(GpuQuadPrimitive {
                x: x0,
                y: waveform_rect.row,
                width: (x1 - x0).max(0.0),
                height: waveform_rect.height,
                color: stamp_tint,
            }));
        }
    }

    let stereo = get_bool(&node.props, "stereo-lanes", false);
    let lanes = view.buffer.as_ref().map(|buffer| buffer.lanes(stereo)).unwrap_or_default();
    let selection = view.normalized_selection();
    // No selection props at all (slice mode drops them) means nothing is
    // excluded, so the whole sample is active. Only an existing selection
    // that has scrolled out of view greys everything out.
    let has_selection = view.selection_range().is_some();
    let playhead = view.normalized_playhead();
    let lane_count = lanes.len().max(1) as f32;
    let lane_height = ((waveform_rect.height - WAVEFORM_LANE_GAP * (lane_count - 1.0)) / lane_count).max(0.0);
    let mask_range = view.stamp.as_ref().filter(|s| s.live_preview).and_then(|s| {
        if let Some((lo, hi)) = s.cut_range {
            Some((lo, hi))
        } else if s.overwrite {
            Some((s.start, s.end))
        } else {
            None
        }
    });
    for (lane, buffer) in lanes.iter().enumerate() {
        let waveform_rect = Rect {
            row: waveform_rect.row + lane as f32 * (lane_height + WAVEFORM_LANE_GAP),
            height: lane_height,
            ..waveform_rect
        };
        let mut pieces = if view.warp.is_empty() {
            if mask_range.is_some() {
                vec![(0.0, 1.0, view.view_start, view.view_start + view.view_duration)]
            } else {
                Vec::new()
            }
        } else {
            view.waveform_pieces(buffer)
        };
        if let Some((mlo, mhi)) = mask_range {
            pieces = exclude_source_range(pieces, mlo, mhi);
        }
        let use_pieces = !view.warp.is_empty() || mask_range.is_some();
        let Some(level) = view.best_level_for_px(
            buffer,
            view.view_duration,
            waveform_rect.width * viewport.cell_w,
        ) else {
            continue;
        };
        let whole = GpuWaveformPrimitive {
            rect: waveform_rect,
            sample_key: buffer.sample.cache_key(),
            sample_start: (view.view_start / buffer.sample.duration_seconds).clamp(0.0, 1.0) as f32,
            sample_end: ((view.view_start + view.view_duration) / buffer.sample.duration_seconds)
                .clamp(0.0, 1.0) as f32,
            samples_per_bucket: level.samples_per_bucket as u32,
            bucket_count: level.buckets.len() as u32,
            selection_start: selection.map(|(start, _)| start).unwrap_or(0.0),
            selection_end: selection
                .map(|(_, end)| end)
                .unwrap_or(if has_selection { 0.0 } else { 1.0 }),
            // The bar style draws its own thin markers below.
            show_selection_start: view.selection_start_visible() && !view.bar_markers,
            show_selection_end: view.selection_end_visible() && !view.bar_markers,
            playhead_position: playhead.unwrap_or(0.0),
            // The shader's line widens with the widget; bar mode draws its
            // own thin cursor and playhead below.
            show_playhead: playhead.is_some() && !view.bar_markers,
            waveform_color: waveform_color(&node.props),
            inactive_waveform_color: inactive_waveform_color(&node.props),
            marker_color: marker_color(&node.props),
            active_marker_color: active_marker_color(&node.props),
            active_selection_start: view.active_marker_is("start"),
            active_selection_end: view.active_marker_is("end"),
            selection_color: selection_color(&node.props),
            gain: view.gain,
            open_edges: 0,
        };
        // Warped (or live-masked), each contiguous segment draws with its own
        // linear stretch of audio, with selection and playhead mapped into the
        // segment's own 0..1.
        let duration = buffer.sample.duration_seconds.max(1e-9);
        for (index, &(x0, x1, source_start, source_end)) in pieces.iter().enumerate() {
            let touches_prev = index > 0 && (x0 - pieces[index - 1].1).abs() < 1e-5;
            let touches_next = index + 1 < pieces.len() && (pieces[index + 1].0 - x1).abs() < 1e-5;
            let open_left = if touches_prev { super::WAVEFORM_OPEN_LEFT } else { 0 };
            let open_right = if touches_next { super::WAVEFORM_OPEN_RIGHT } else { 0 };
            let span = (x1 - x0) as f32;
            if !(span > 1e-6) {
                continue;
            }
            let local = |n: f32| (n - x0 as f32) / span;
            let holds = |n: f32| n >= x0 as f32 && n <= x1 as f32;
            // Each piece reads the peaks its own stretch needs: one shared
            // level would draw a stretched piece from a squeezed one's
            // coarse buckets (blocky).
            let Some(level) = view.best_level_for_px(
                buffer,
                (source_end - source_start).max(1e-9),
                waveform_rect.width * span * viewport.cell_w,
            ) else {
                continue;
            };
            primitives.push(GpuPrimitive::Waveform(GpuWaveformPrimitive {
                rect: Rect {
                    col: waveform_rect.col + waveform_rect.width * x0 as f32,
                    width: waveform_rect.width * span,
                    ..waveform_rect
                },
                sample_start: (source_start / duration).clamp(0.0, 1.0) as f32,
                sample_end: (source_end / duration).clamp(0.0, 1.0) as f32,
                samples_per_bucket: level.samples_per_bucket as u32,
                bucket_count: level.buckets.len() as u32,
                selection_start: local(whole.selection_start),
                selection_end: local(whole.selection_end),
                show_selection_start: whole.show_selection_start && holds(whole.selection_start),
                show_selection_end: whole.show_selection_end && holds(whole.selection_end),
                playhead_position: local(whole.playhead_position),
                show_playhead: whole.show_playhead && holds(whole.playhead_position),
                open_edges: open_left | open_right,
                ..whole.clone()
            }));
        }
        if !use_pieces {
            primitives.push(GpuPrimitive::Waveform(whole));
        }
    }

    // Live cyan waveform of the staged Edit Selection / Paste-Mix slice drawn
    // directly on the GPU so Gain/Pan/Position/Trim drags stay 120 FPS with
    // zero full-clip PCM cloning or peak pyramid rebuilds.
    if let Some(stamp) = &view.stamp {
        if let Some(ghost_buf) = &stamp.buffer {
            let view_end = view.view_start + view.view_duration;
            let lo = stamp.start.max(view.view_start);
            let hi = stamp.end.min(view_end);
            if hi > lo && stamp.end > stamp.start {
                let x0 = view.x_for_time(lo);
                let x1 = view.x_for_time(hi);
                let stamp_span = (stamp.end - stamp.start).max(1e-9);
                let u0 = ((lo - stamp.start) / stamp_span).clamp(0.0, 1.0);
                let u1 = ((hi - stamp.start) / stamp_span).clamp(0.0, 1.0);
                let trim_span = (stamp.trim_end - stamp.trim_start).clamp(1e-4, 1.0);
                let t0 = (stamp.trim_start + u0 * trim_span).clamp(0.0, 1.0);
                let t1 = (stamp.trim_start + u1 * trim_span).clamp(0.0, 1.0);
                let (s0, s1) = if stamp.reversed { (1.0 - t1, 1.0 - t0) } else { (t0, t1) };
                let ghost_color = if stamp.live_preview {
                    crate::backend::Color::rgba(0.45, 0.92, 1.0, 0.92)
                } else {
                    crate::backend::Color::rgba(0.24, 0.88, 1.0, 0.36)
                };
                let ghost_lanes = ghost_buf.lanes(stereo);
                let g_lane_count = ghost_lanes.len().max(1) as f32;
                let g_lane_height = ((waveform_rect.height - WAVEFORM_LANE_GAP * (g_lane_count - 1.0)) / g_lane_count).max(0.0);
                let clip_dur = (hi - lo).max(1e-9);
                for (lane, gb) in ghost_lanes.iter().enumerate() {
                    let Some(level) = view.best_level_for_px(
                        gb,
                        clip_dur,
                        ((x1 - x0) * viewport.cell_w).max(1.0),
                    ) else {
                        continue;
                    };
                    let lane_gain = if ghost_lanes.len() == 2 {
                        if lane == 0 { stamp.gain_l } else { stamp.gain_r }
                    } else {
                        stamp.gain
                    };
                    primitives.push(GpuPrimitive::Waveform(GpuWaveformPrimitive {
                        rect: Rect {
                            col: x0,
                            row: waveform_rect.row + lane as f32 * (g_lane_height + WAVEFORM_LANE_GAP),
                            width: (x1 - x0).max(0.0),
                            height: g_lane_height,
                        },
                        sample_key: gb.sample.cache_key(),
                        sample_start: s0.min(s1) as f32,
                        sample_end: s0.max(s1) as f32,
                        samples_per_bucket: level.samples_per_bucket as u32,
                        bucket_count: level.buckets.len() as u32,
                        selection_start: 0.0,
                        selection_end: 1.0,
                        show_selection_start: false,
                        show_selection_end: false,
                        playhead_position: 0.0,
                        show_playhead: false,
                        waveform_color: ghost_color,
                        inactive_waveform_color: ghost_color,
                        marker_color: ghost_color,
                        active_marker_color: ghost_color,
                        active_selection_start: false,
                        active_selection_end: false,
                        selection_color: ghost_color,
                        gain: (view.gain * lane_gain).max(0.0),
                        open_edges: 0,
                    }));
                }
            }
        }
    }

    // Markers, their lines and the transient ticks: one anti-aliased mesh,
    // which draws in the late pass over the rest of the widget.
    let mut mesh = ShadedMesh::new();
    if let (Some(strip), Some((start, end))) = (view.marker_bar_strip(), view.selection_range()) {
        push_marker_bar(
            &mut primitives,
            &mut mesh,
            viewport,
            &view,
            &node.props,
            strip,
            waveform_rect,
            start,
            end,
        );
    }
    if let Some(strip) = view.flag_strip() {
        push_start_end_flags(
            &mut mesh,
            viewport,
            &view,
            &node.props,
            strip,
            waveform_rect,
        );
    }
    if let Some(strip) = view.transient_strip() {
        push_transient_ticks(&mut mesh, viewport, &view, &node.props, strip);
        push_warp_handles(&mut mesh, viewport, &view, strip, waveform_rect);
    }
    if view.bar_markers {
        push_bar_mode_lines(&mut mesh, viewport, &view, &node.props, waveform_rect);
    }
    push_slice_playheads(
        &mut primitives,
        &mut mesh,
        viewport,
        &view,
        &node.props,
        waveform_rect,
    );
    if let Some(stamp) = &view.stamp {
        let edge_color = crate::backend::Color::rgba(0.24, 0.88, 1.0, 0.92);
        let handle_h = 0.55f32.min(waveform_rect.height * 0.25);
        let handle_w = 0.42f32;
        if view.time_visible(stamp.start) {
            let x = view.x_for_time(stamp.start);
            push_marker_line(
                &mut mesh,
                viewport,
                x,
                waveform_rect.row,
                waveform_rect.row + waveform_rect.height,
                edge_color,
            );
            primitives.push(GpuPrimitive::Quad(GpuQuadPrimitive {
                x,
                y: waveform_rect.row,
                width: handle_w,
                height: handle_h,
                color: edge_color,
            }));
        }
        if view.time_visible(stamp.end) {
            let x = view.x_for_time(stamp.end);
            push_marker_line(
                &mut mesh,
                viewport,
                x,
                waveform_rect.row,
                waveform_rect.row + waveform_rect.height,
                edge_color,
            );
            primitives.push(GpuPrimitive::Quad(GpuQuadPrimitive {
                x: (x - handle_w).max(waveform_rect.col),
                y: waveform_rect.row,
                width: handle_w,
                height: handle_h,
                color: edge_color,
            }));
        }
    }

    let lod = view.slice_lod();
    let active_color = active_marker_color(&node.props);
    // Faint alternating bands make dense chops readable as regions once the
    // individual lines blur together.
    if lod.band_alpha > 0.0 {
        let mut band = active_color;
        band.a *= lod.band_alpha;
        let view_end = view.view_start + view.view_duration;
        let mut active_times = view
            .slices
            .iter()
            .enumerate()
            .filter(|(index, time)| time.is_finite() && view.slice_is_active(*index))
            .map(|(_, time)| *time)
            .peekable();
        let mut ordinal = 0usize;
        while let Some(start) = active_times.next() {
            let end = active_times
                .peek()
                .copied()
                .or_else(|| view.buffer.as_ref().map(|buffer| view.axis_end(buffer)))
                .unwrap_or(view_end);
            ordinal += 1;
            if ordinal % 2 == 1 || end <= view.view_start || start >= view_end {
                continue;
            }
            let (from, to) = (start.max(view.view_start), end.min(view_end));
            primitives.push(GpuPrimitive::Quad(GpuQuadPrimitive {
                x: view.x_for_time(from),
                y: waveform_rect.row,
                width: (view.x_for_time(to) - view.x_for_time(from)).max(0.0),
                height: waveform_rect.height,
                color: band,
            }));
        }
    }
    let band_height = (waveform_rect.row - content.row).max(0.0);
    for (index, time) in view.drawn_slices(&lod) {
        let x = view.x_for_time(time);
        let (sx, sw) = viewport.snap_vline(x, 1.0);
        if !view.slice_is_active(index) {
            // Sensitivity-deactivated markers are a tick in the flag band
            // only: present and grabbable, never competing with real cuts.
            let mut color = marker_color(&node.props);
            color.a *= 0.7;
            primitives.push(GpuPrimitive::Quad(GpuQuadPrimitive {
                x: sx,
                y: content.row,
                width: sw,
                height: band_height,
                color,
            }));
            continue;
        }
        let color_for_slice = view.slice_color(index).unwrap_or(active_color);
        let mut line = color_for_slice;
        line.a *= if view.slice_colors.is_empty() { lod.active_line_alpha } else { 0.45 };
        primitives.push(GpuPrimitive::Quad(GpuQuadPrimitive {
            x: sx,
            y: content.row,
            width: sw,
            height: content.height,
            color: line,
        }));
        if view.slice_colors.is_empty() {
            if lod.active_flags {
                let flag_height = SLICE_FLAG_HEIGHT.min(content.height);
                primitives.push(GpuPrimitive::Triangle(GpuTrianglePrimitive {
                    points: [
                        [x - SLICE_FLAG_HALF_WIDTH, content.row],
                        [x + SLICE_FLAG_HALF_WIDTH, content.row],
                        [x, content.row + flag_height],
                    ],
                    color: active_color,
                }));
            } else {
                // Too dense for flags: a full-strength tick in the band keeps the
                // grab point visible without the flags fusing into one bar.
                primitives.push(GpuPrimitive::Quad(GpuQuadPrimitive {
                    x: sx,
                    y: content.row,
                    width: sw,
                    height: band_height,
                    color: active_color,
                }));
            }
        }
    }
    if !view.slice_labels.is_empty() {
        let view_end = view.view_start + view.view_duration;
        let last_end = view
            .slice_end
            .or_else(|| view.buffer.as_ref().map(|buffer| view.axis_end(buffer)))
            .unwrap_or(view_end);
        let transparent_bg = crate::backend::Color::rgba(0.0, 0.0, 0.0, 0.0);
        for (index, &start) in view.slices.iter().enumerate() {
            if !start.is_finite() || !view.slice_is_active(index) {
                continue;
            }
            let Some(label) = view.slice_labels.get(index).filter(|s| !s.is_empty()) else {
                continue;
            };
            let end = view
                .slices
                .iter()
                .enumerate()
                .skip(index + 1)
                .find(|(next_i, t)| t.is_finite() && view.slice_is_active(*next_i))
                .map(|(_, t)| *t)
                .unwrap_or(last_end);
            if end <= view.view_start || start >= view_end {
                continue;
            }
            let x0 = view.x_for_time(start.max(view.view_start));
            let x1 = view.x_for_time(end.min(view_end));
            if x1 - x0 < 1.2 {
                continue;
            }
            let fg = view.slice_color(index).unwrap_or(active_color);
            primitives.push(GpuPrimitive::ProportionalText(
                GpuProportionalTextPrimitive {
                    row: content.row + 0.22,
                    col: x0 + 0.35,
                    align_width: 0.0,
                    h_align: 0.0,
                    text: label.clone(),
                    font_size: 9.5,
                    scale: 1.0,
                    fg,
                    bg: transparent_bg,
                    face: crate::ui::glyph_atlas::TextFace::Bold,
                    fade_width: 0.0,
                },
            ));
        }
    }

    mesh.push_into(&mut primitives);
    primitives
}

/// `:playhead-beat` (bind the song position) through `:playhead-map`
/// `{:start :end beats, :offset :span seconds, [:loop-start :loop-end]}`: the
/// source second an arrangement region is playing, for a clip view whose
/// playhead must follow the song without its host re-rendering every frame.
/// `None` while the song is outside the region. With `warp` (the source to
/// axis points and the axis length of a beat) the answer is an axis time:
/// there the song moves evenly, whatever the markers do to the audio.
fn mapped_playhead(props: &HashMap<String, Value>, warp: Option<(&[(f64, f64)], f64)>) -> Option<f64> {
    let beat = props.get("playhead-beat").and_then(as_number)?;
    let map = props.get("playhead-map").and_then(get_map)?;
    let number = |key: &str| map.get(key).and_then(as_number).filter(|n| n.is_finite());
    let (start, end) = (number("start")?, number("end")?);
    let place = |second: f64| warp.map_or(second, |(points, _)| piecewise(points, second, false));
    let offset = place(number("offset")?);
    let span = match warp {
        Some((_, beat_len)) => (end - start) * beat_len,
        None => number("span")?,
    };
    if !(beat >= start && beat < end) || end <= start {
        return None;
    }
    let reversed = matches!(map.get("reversed"), Some(Value::Bool(true)));
    let elapsed = (beat - start) / (end - start) * span;
    let loop_window = match (number("loop-start"), number("loop-end")) {
        (Some(loop_start), Some(loop_end)) if loop_end > loop_start => Some((place(loop_start), place(loop_end))),
        _ => None,
    };
    let second = if reversed {
        match loop_window {
            Some((loop_start, loop_end)) => {
                let len = loop_end - loop_start;
                let into = (offset - loop_start).rem_euclid(len);
                let pos = loop_end - into - elapsed;
                loop_start + (pos - loop_start).rem_euclid(len)
            }
            None => (offset + span - elapsed).max(0.0),
        }
    } else {
        let mut s = offset + elapsed;
        if let Some((loop_start, loop_end)) = loop_window {
            if s >= loop_end {
                s = loop_start + (s - loop_end).rem_euclid(loop_end - loop_start);
            }
        }
        s
    };
    Some(second)
}

fn metal_header_text_row(rect: Rect, header_height: f32) -> f32 {
    let usable_header_height = header_height.min(rect.height).max(0.0);
    rect.row + ((usable_header_height - 1.0) / 2.0).max(0.0)
}

impl WaveformView {
    fn from_props(props: &HashMap<String, Value>, rect: Rect) -> Self {
        let slices = props.get("slices").map(parse_number_list).unwrap_or_default();
        let playhead_time = props
            .get("playhead-time")
            .and_then(as_number)
            .filter(|t| t.is_finite() && *t >= 0.0)
            .or_else(|| mapped_playhead(props, None));
        let selected_slice = props
            .get("active-slice")
            .and_then(as_number)
            .filter(|index| index.is_finite() && *index >= 0.0)
            .map(|index| index.round() as usize);
        // `:playhead-slice false` keeps the playhead from lighting the
        // chop it is in (a clip view's one start marker is not a chop).
        let follow_playhead = get_bool(props, "playhead-slice", true);
        let active_slice = selected_slice.or_else(|| {
            let playhead = playhead_time.filter(|_| follow_playhead)?;
            slices.iter().rposition(|time| time.is_finite() && *time <= playhead)
        });
        let mut view = Self {
            rect,
            header_height: get_num(props, "header-height", 0.5).max(0.0) as f32,
            sidebar_width: get_num(props, "sidebar-width", 0.0).max(0.0) as f32,
            view_start: get_num(props, "view-start", 0.0).max(0.0),
            view_duration: get_num(props, "view-duration", 1.0).max(0.0001),
            zoom_min_duration: get_num(props, "zoom-min-duration", 0.001).max(0.0001),
            zoom_max_duration: get_num(props, "zoom-max-duration", 128.0).max(0.0001),
            time_ruler: props
                .get("time-ruler")
                .and_then(get_map)
                .and_then(|map| TimeRuler::from_map(&map))
                .or(Some(TimeRuler {
                    mode: TimeRulerMode::Seconds,
                })),
            playhead_time,
            slice_playheads: {
                let mut heads = props
                    .get("slice-playheads")
                    .map(parse_slice_playheads)
                    .unwrap_or_default();
                if let Some(pos) = props
                    .get("slice-playhead-time")
                    .and_then(as_number)
                    .filter(|t| t.is_finite() && *t >= 0.0)
                {
                    let a = props
                        .get("slice-playhead-start")
                        .and_then(as_number)
                        .filter(|t| t.is_finite() && *t >= 0.0)
                        .unwrap_or(pos);
                    let b = props
                        .get("slice-playhead-end")
                        .and_then(as_number)
                        .filter(|t| t.is_finite() && *t >= 0.0)
                        .unwrap_or(pos);
                    let dir = props
                        .get("slice-playhead-rate")
                        .and_then(as_number)
                        .filter(|d| d.is_finite())
                        .unwrap_or(1.0);
                    let (start, end) = if a <= b { (a, b) } else { (b, a) };
                    heads.insert(
                        0,
                        SlicePlayhead {
                            position: pos,
                            start,
                            end,
                            forward: dir >= 0.0,
                        },
                    );
                }
                heads
            },
            cursor_time: props.get("cursor-time").and_then(as_number),
            selection_start: props.get("selection-start").and_then(as_number),
            selection_end: props.get("selection-end").and_then(as_number),
            marker_selection: get_bool(props, "marker-selection", false),
            bar_markers: props.get("marker-style").and_then(as_name).as_deref() == Some("bar"),
            range_start: props.get("range-start").and_then(as_number),
            range_end: props.get("range-end").and_then(as_number),
            active_marker: props.get("active-marker").and_then(as_name),
            slices,
            transients: props.get("transients").map(parse_number_list),
            slice_active: props
                .get("slice-active")
                .map(parse_number_list)
                .unwrap_or_default()
                .into_iter()
                .map(|value| value != 0.0)
                .collect(),
            slice_colors: props
                .get("slice-colors")
                .map(|value| match value {
                    Value::List(items) => items
                        .iter()
                        .filter_map(|item| theme::parse_color_value(&item.borrow()))
                        .collect(),
                    _ => Vec::new(),
                })
                .unwrap_or_default(),
            slice_labels: props
                .get("slice-labels")
                .map(|value| match value {
                    Value::List(items) => items
                        .iter()
                        .map(|item| match &*item.borrow() {
                            Value::String(s) => s.clone(),
                            _ => String::new(),
                        })
                        .collect(),
                    _ => Vec::new(),
                })
                .unwrap_or_default(),
            slice_end: props
                .get("slice-end")
                .and_then(as_number)
                .filter(|t| t.is_finite()),
            active_slice,
            selected_slice,
            slice_select: get_bool(props, "slice-select", false),
            slices_editable: get_bool(props, "slices-editable", true),
            grid_subdivide: get_num(props, "grid-subdivide", 1.0),
            snap_to_grid: get_bool(props, "snap-to-grid", false),
            snap_mode: match props.get("snap-mode").and_then(as_name).as_deref() {
                Some("grid") => SnapMode::Grid,
                Some("transients") => SnapMode::Transients,
                Some("free") => SnapMode::Free,
                _ => {
                    if get_bool(props, "snap-to-grid", false) {
                        SnapMode::Grid
                    } else {
                        SnapMode::Free
                    }
                }
            },
            stamp: props.get("stamp-overlay").and_then(parse_stamp_overlay),
            edit_highlight: props.get("edit-highlight").and_then(parse_time_span),
            gain: (get_num(props, "gain", 1.0) as f32).max(0.0),
            buffer: props.get("buffer").and_then(parse_waveform_buffer),
            warp: Vec::new(),
            warp_handles: None,
            selected_warp_marker: props
                .get("selected-warp-marker")
                .and_then(as_number)
                .filter(|index| *index >= 0.0)
                .map(|index| index.round() as usize),
            flag_row: get_bool(props, "flag-row", false),
            start_flag: props.get("start-flag").and_then(as_number),
            end_flag: props.get("end-flag").and_then(as_number),
        };
        view.apply_warp(props);
        // Warped, source 0 can sit left of axis 0; the view may reach it.
        view.view_start = get_num(props, "view-start", 0.0).max(view.to_axis(0.0).min(0.0));
        view
    }

    /// `:warp-markers ((seconds beat) ...)` on a tempo ruler: handles for
    /// each, and with two or more the axis becomes the clip's beats, beat b
    /// at the ruler's `origin + b * beat` (so the grid stays put however the
    /// markers move), with every source time the props gave moved onto it.
    /// With fewer the axis stays source seconds (the caller's origin is then
    /// already the line through the one marker).
    fn apply_warp(&mut self, props: &HashMap<String, Value>) {
        let Some((origin, beat_len)) = self.beat_grid() else {
            return;
        };
        let Some(markers) = props.get("warp-markers").filter(|value| matches!(value, Value::List(_))) else {
            return;
        };
        let markers = parse_rising_pairs(markers);
        self.warp_handles = Some(markers.iter().map(|&(_, beat)| origin + beat * beat_len).collect());
        if markers.len() < 2 {
            return;
        }
        self.warp = markers.iter().map(|&(seconds, beat)| (seconds, origin + beat * beat_len)).collect();
        if props.get("playhead-map").and_then(get_map).is_some() {
            self.playhead_time = mapped_playhead(props, Some((&self.warp, beat_len)))
                .map(|axis| piecewise(&self.warp, axis, true));
        }
        for time in [
            &mut self.playhead_time,
            &mut self.cursor_time,
            &mut self.selection_start,
            &mut self.selection_end,
            &mut self.range_start,
            &mut self.range_end,
            &mut self.start_flag,
            &mut self.end_flag,
        ] {
            *time = time.map(|seconds| piecewise(&self.warp, seconds, false));
        }
        for time in self.slices.iter_mut().chain(self.transients.iter_mut().flatten()) {
            *time = piecewise(&self.warp, *time, false);
        }
        for head in &mut self.slice_playheads {
            head.position = piecewise(&self.warp, head.position, false);
            head.start = piecewise(&self.warp, head.start, false);
            head.end = piecewise(&self.warp, head.end, false);
            if head.start > head.end {
                std::mem::swap(&mut head.start, &mut head.end);
            }
        }
        if let Some(stamp) = &mut self.stamp {
            stamp.start = piecewise(&self.warp, stamp.start, false);
            stamp.end = piecewise(&self.warp, stamp.end, false);
        }
        if let Some((start, end)) = &mut self.edit_highlight {
            *start = piecewise(&self.warp, *start, false);
            *end = piecewise(&self.warp, *end, false);
        }
    }

    /// A tempo ruler's beat 0 on the axis and its beat length.
    fn beat_grid(&self) -> Option<(f64, f64)> {
        match self.time_ruler.as_ref()?.mode {
            TimeRulerMode::Tempo { origin, beat, .. } if beat > 0.0 => Some((origin, beat)),
            _ => None,
        }
    }

    /// The clip beat at axis time `axis` (a tempo ruler's).
    fn beat_at_axis(&self, axis: f64) -> Option<f64> {
        self.beat_grid().map(|(origin, beat)| (axis - origin) / beat)
    }

    /// The warp handle under column `local_col`, the nearest when two
    /// overlap.
    fn warp_handle_at(&self, local_col: f32) -> Option<usize> {
        let handles = self.warp_handles.as_ref()?.iter().copied().enumerate();
        let visible = handles.filter(|(_, axis)| self.time_visible(*axis));
        self.nearest_time(visible, local_col, WARP_HANDLE_HALF_WIDTH).map(|(index, _)| index)
    }

    /// Where a double-click at column `local_col` puts a new warp marker:
    /// on a transient within a handle's reach, else under the pointer.
    fn warp_insert_time(&self, local_col: f32) -> f64 {
        let transients = self.transients.iter().flatten().copied().enumerate();
        self.nearest_time(transients, local_col, WARP_HANDLE_HALF_WIDTH)
            .map_or_else(|| self.time_at_col(local_col), |(_, time)| time)
    }

    /// Source second `seconds` on the axis (the same unless warped).
    fn to_axis(&self, seconds: f64) -> f64 {
        if self.warp.is_empty() { seconds } else { piecewise(&self.warp, seconds, false) }
    }

    /// The source second at axis time `axis`.
    fn to_source(&self, axis: f64) -> f64 {
        if self.warp.is_empty() { axis } else { piecewise(&self.warp, axis, true) }
    }

    /// Where the sample ends on the axis.
    fn axis_end(&self, buffer: &WaveformBuffer) -> f64 {
        self.to_axis(buffer.sample.duration_seconds)
    }

    /// An action's times (`:start`, `:end`, `:time`) back in source seconds,
    /// so callers never see the warped axis. View scroll/zoom stay axis time.
    fn source_action(&self, action: Value) -> Value {
        if let (false, Value::Map(map)) = (self.warp.is_empty(), &action) {
            for key in ["start", "end", "time"] {
                if let Some(cell) = map.get(key) {
                    let axis = as_number(&cell.borrow());
                    if let Some(axis) = axis {
                        *cell.borrow_mut() = Value::Number(self.to_source(axis));
                    }
                }
            }
        }
        action
    }

    /// A warped body as pieces the shader can draw with one linear map
    /// each, one per marker segment in view, clipped to the sample:
    /// `(start, end)` fractions of the body's width and the source seconds
    /// at each.
    fn waveform_pieces(&self, buffer: &WaveformBuffer) -> Vec<(f64, f64, f64, f64)> {
        let view_end = self.view_start + self.view_duration;
        let lo = self.view_start.max(self.to_axis(0.0));
        let hi = view_end.min(self.axis_end(buffer));
        // Segments narrower than a column merge into their neighbour (one
        // linear map is off by under a column there), so the draws stay
        // bounded by the width however many markers are in view.
        let min_gap = self.view_duration / f64::from(self.waveform_body_rect().width.max(1.0));
        let mut cuts = vec![lo];
        for &(_, axis) in &self.warp {
            if axis > lo && axis < hi - min_gap && axis - cuts[cuts.len() - 1] >= min_gap {
                cuts.push(axis);
            }
        }
        cuts.push(hi);
        let fraction = |axis: f64| (axis - self.view_start) / self.view_duration;
        cuts.windows(2)
            .filter(|cut| cut[1] > cut[0])
            .map(|cut| (fraction(cut[0]), fraction(cut[1]), self.to_source(cut[0]), self.to_source(cut[1])))
            .collect()
    }

    fn time_viewport(&self) -> TimeViewport {
        TimeViewport {
            rect: self.rect,
            header_height: self.header_height,
            sidebar_width: self.sidebar_width,
            view_start: self.view_start,
            view_duration: self.view_duration,
            zoom_min_duration: self.zoom_min_duration,
            zoom_max_duration: self.zoom_max_duration,
            // The waveform keeps the stock grid ladder, subdivided on request.
            grid_density: 1.0,
            fine_grid: false,
            grid_subdivide: self.grid_subdivide,
        }
    }

    /// `time` snapped according to `:snap-mode` (bypassed when `free` is true).
    fn snap_with_free(&self, time: f64, free: bool) -> f64 {
        if free {
            return time;
        }
        match self.snap_mode {
            SnapMode::Free => time,
            SnapMode::Grid => self.time_viewport().snap_to_grid(time, self.time_ruler.as_ref()),
            SnapMode::Transients => {
                let col = self.x_for_time(time);
                let transients = self.transients.iter().flatten().copied().enumerate();
                self.nearest_time(transients, col, TRANSIENT_SNAP_REACH)
                    .map_or(time, |(_, t)| t)
            }
        }
    }

    /// `time` on the drawn grid (or nearest transient) when snapping is on,
    /// else as is.
    fn snap(&self, time: f64) -> f64 {
        self.snap_with_free(time, false)
    }

    /// The shortest start-to-end span a marker drag leaves: one grid step
    /// when snapping, so a snapped end never lands on the start.
    fn min_span(&self) -> f64 {
        if self.snap_to_grid {
            self.time_viewport().grid_step(self.time_ruler.as_ref())
        } else {
            0.0
        }
    }

    /// The (snapped) time under column `local_col`.
    fn snapped_time_at_col(&self, local_col: f32) -> f64 {
        self.snap(self.time_at_col(local_col))
    }

    fn content_rect(&self) -> Rect {
        self.time_viewport().content_rect()
    }

    fn grid_columns(&self) -> Vec<(u16, bool)> {
        self.time_viewport().grid_columns(self.time_ruler.as_ref())
    }

    fn time_ruler_labels(&self) -> Vec<(u16, String)> {
        self.time_viewport()
            .time_ruler_labels(self.time_ruler.as_ref())
    }

    fn col_for_time(&self, time: f64) -> u16 {
        self.time_viewport().col_for_time(time)
    }

    fn playhead_col(&self, time: Option<f64>) -> Option<u16> {
        self.time_viewport().playhead_col(time)
    }

    fn x_for_time(&self, time: f64) -> f32 {
        self.time_viewport().x_for_time(time)
    }

    fn time_visible(&self, time: f64) -> bool {
        time >= self.view_start && time <= self.view_start + self.view_duration
    }

    fn time_at_col(&self, local_col: f32) -> f64 {
        self.time_viewport().time_at_col(local_col)
    }

    fn best_level<'a>(&self, buffer: &'a WaveformBuffer) -> &'a WaveformLevel {
        self.best_level_for_px(buffer, self.view_duration, self.content_rect().width)
            .unwrap_or(&buffer.sample.levels()[0])
    }

    /// The peak level for `seconds` of source drawn across `pixel_width`
    /// physical pixels (or terminal columns when called from TUI rendering).
    fn best_level_for_px<'a>(
        &self,
        buffer: &'a WaveformBuffer,
        seconds: f64,
        pixel_width: f32,
    ) -> Option<&'a WaveformLevel> {
        let visible_frames = seconds * buffer.sample.sample_rate as f64;
        buffer.sample.best_peak_level(visible_frames, pixel_width)
    }

    fn waveform_rows(&self, min: f32, max: f32) -> (u16, u16) {
        let content = self.content_rect();
        let top = content.row.round() as u16;
        let bottom = (content.row + content.height - 1.0)
            .max(content.row)
            .round() as u16;
        let half_height = (content.height - 1.0).max(1.0) / 2.0;
        let center = content.row + half_height;
        let max_row = (center - max.clamp(-1.0, 1.0) * half_height).round() as u16;
        let min_row = (center - min.clamp(-1.0, 1.0) * half_height).round() as u16;
        let mut row_a = max_row.clamp(top, bottom);
        let mut row_b = min_row.clamp(top, bottom);
        if row_a > row_b {
            std::mem::swap(&mut row_a, &mut row_b);
        }
        if row_a == row_b && row_b < bottom {
            row_b += 1;
        }
        (row_a, row_b)
    }

    fn selection_range(&self) -> Option<(f64, f64)> {
        Some((self.selection_start?, self.selection_end?))
    }

    fn selection_start_visible(&self) -> bool {
        self.selection_start
            .map(|time| self.time_visible(time))
            .unwrap_or(false)
    }

    fn selection_end_visible(&self) -> bool {
        self.selection_end
            .map(|time| self.time_visible(time))
            .unwrap_or(false)
    }

    fn active_marker_is(&self, marker: &str) -> bool {
        self.active_marker.as_deref() == Some(marker)
    }

    fn visible_slices(&self) -> impl Iterator<Item = (usize, f64)> + '_ {
        self.slices
            .iter()
            .copied()
            .enumerate()
            .filter(|(_, time)| time.is_finite() && self.time_visible(*time))
    }

    /// Level of detail for slice markers, from their mean on-screen spacing.
    fn slice_lod(&self) -> SliceLod {
        let width = self.content_rect().width.max(1.0);
        let (mut active, mut total) = (0usize, 0usize);
        for (index, _) in self.visible_slices() {
            total += 1;
            if self.slice_is_active(index) {
                active += 1;
            }
        }
        let active_spacing = width / active.max(1) as f32;
        let total_spacing = width / total.max(1) as f32;
        // Fade active lines as they crowd, so a 200-slice break reads as a
        // texture rather than a wall; never below a still-visible floor.
        let crowding = (active_spacing / SLICE_FLAG_MIN_SPACING).clamp(0.0, 1.0);
        SliceLod {
            active_flags: active_spacing >= SLICE_FLAG_MIN_SPACING,
            show_inactive: total_spacing >= SLICE_INACTIVE_MIN_SPACING,
            active_line_alpha: 0.35 + 0.65 * crowding,
            band_alpha: if active >= 2 { 0.07 } else { 0.0 },
        }
    }

    /// The markers drawn — and therefore grabbable — at this level of detail.
    fn drawn_slices<'a>(&'a self, lod: &SliceLod) -> impl Iterator<Item = (usize, f64)> + 'a {
        let show_inactive = lod.show_inactive;
        self.visible_slices()
            .filter(move |(index, _)| show_inactive || self.slice_is_active(*index))
    }

    /// Markers default to active when no flag list is supplied.
    fn slice_is_active(&self, index: usize) -> bool {
        self.slice_active.get(index).copied().unwrap_or(true)
    }

    fn slice_color(&self, index: usize) -> Option<crate::backend::Color> {
        if self.slice_colors.is_empty() {
            return None;
        }
        Some(self.slice_colors[index % self.slice_colors.len()])
    }

    /// The slice a click lands in: the last division at or before `time`.
    fn slice_index_at_time(&self, time: f64) -> Option<usize> {
        self.slices
            .iter()
            .rposition(|slice| slice.is_finite() && *slice <= time)
    }

    fn select_slice_action(&self, index: usize) -> Option<Value> {
        let time = self.slices.get(index).copied()?;
        Some(action_map(vec![
            ("type", keyword(":select-slice")),
            ("index", Value::Number(index as f64)),
            ("time", Value::Number(time)),
        ]))
    }

    /// The audible chop around the selected marker: it runs between *active*
    /// boundaries, playing through any deactivated markers in between.
    fn active_slice_range(&self) -> Option<(f64, f64)> {
        let index = self.active_slice?;
        let selected = *self.slices.get(index)?;
        let start = self
            .slices
            .iter()
            .enumerate()
            .filter(|(i, time)| self.slice_is_active(*i) && time.is_finite() && **time <= selected)
            .map(|(_, time)| *time)
            .next_back()
            .unwrap_or(0.0);
        let end = self
            .slices
            .iter()
            .enumerate()
            .filter(|(i, time)| self.slice_is_active(*i) && time.is_finite() && **time > start)
            .map(|(_, time)| *time)
            .next()
            .or_else(|| self.buffer.as_ref().map(|buffer| self.axis_end(buffer)))
            .unwrap_or(self.view_start + self.view_duration);
        (start.is_finite() && end.is_finite() && end > start).then_some((start, end))
    }

    /// The `:marker-style :bar` strip between the ruler and the body.
    fn marker_bar_strip(&self) -> Option<Rect> {
        if !self.bar_markers || !self.marker_selection {
            return None;
        }
        let content = self.content_rect();
        Some(Rect {
            row: content.row,
            col: content.col,
            width: content.width,
            height: MARKER_BAR_STRIP_HEIGHT.min(content.height.max(0.0)),
        })
    }

    /// The `:flag-row`, under the bar strip (or the ruler).
    fn flag_strip(&self) -> Option<Rect> {
        if !self.flag_row {
            return None;
        }
        let content = self.content_rect();
        let row = self
            .marker_bar_strip()
            .map_or(content.row, |strip| strip.row + strip.height);
        Some(Rect {
            row,
            col: content.col,
            width: content.width,
            height: FLAG_ROW_HEIGHT.min((content.row + content.height - row).max(0.0)),
        })
    }

    /// The `:transients` strip, under the flag row, the bar strip or the
    /// ruler.
    fn transient_strip(&self) -> Option<Rect> {
        self.transients.as_ref()?;
        let content = self.content_rect();
        let row = self
            .flag_strip()
            .or_else(|| self.marker_bar_strip())
            .map_or(content.row, |strip| strip.row + strip.height);
        Some(Rect {
            row,
            col: content.col,
            width: content.width,
            height: if self.warp_handles.is_some() { WARP_STRIP_HEIGHT } else { TRANSIENT_STRIP_HEIGHT }
                .min((content.row + content.height - row).max(0.0)),
        })
    }

    fn waveform_body_rect(&self) -> Rect {
        let content = self.content_rect();
        // Under the lowest strip: the transient strip, else the flag row or
        // the bar strip.
        let top_inset = match (
            self.flag_strip().or_else(|| self.marker_bar_strip()),
            self.transient_strip(),
        ) {
            (_, Some(transients)) => transients.row + transients.height - content.row + 0.1,
            (Some(lowest), None) => lowest.row + lowest.height - content.row + 0.15,
            (None, None) => WAVEFORM_BODY_TOP_INSET,
        }
        .min(content.height.max(0.0));
        let bottom_inset = WAVEFORM_BODY_BOTTOM_INSET.min((content.height - top_inset).max(0.0));
        Rect {
            row: content.row + top_inset,
            col: content.col,
            width: content.width,
            height: (content.height - top_inset - bottom_inset).max(0.0),
        }
    }

    fn hit_test(&self, local_col: f32, local_row: f32) -> Option<HitRegion> {
        if local_col < self.rect.col || local_row < self.rect.row {
            return None;
        }
        if local_row >= self.rect.row + self.rect.height
            || local_col >= self.rect.col + self.rect.width
        {
            return None;
        }
        if local_row < self.rect.row + self.header_height {
            return Some(HitRegion::Header);
        }
        let waveform = self.waveform_body_rect();
        if let Some(strip) = self.marker_bar_strip()
            && local_row >= strip.row
            // The bar strip ends where the next strip starts.
            && local_row < self.flag_strip().or_else(|| self.transient_strip()).map_or(waveform.row, |next| next.row)
        {
            return Some(self.marker_bar_hit(local_col).unwrap_or(HitRegion::Content {
                time: self.time_at_col(local_col),
            }));
        }
        if let Some(strip) = self.flag_strip()
            && local_row >= strip.row
            && local_row < strip.row + strip.height
        {
            return Some(self.flag_hit(local_col).unwrap_or(HitRegion::Content {
                time: self.time_at_col(local_col),
            }));
        }
        // Slice flags are drawn from `content_rect().row`, which is
        // WAVEFORM_BODY_TOP_INSET above the waveform body, so the triangle head
        // — the obvious thing to grab — lands in a band the body hit test
        // rejects. Claim slice markers there first.
        let content = self.content_rect();
        if local_row >= content.row && local_row < waveform.row {
            if self.slices_editable
                && let Some((index, time)) = self.slice_marker_hit_test(local_col)
            {
                return Some(HitRegion::SliceMarker { index, time });
            }
            if !self.slices_editable && self.slice_select {
                return Some(HitRegion::Content {
                    time: self.time_at_col(local_col),
                });
            }
        }
        // With warp markers the transient strip is theirs; else it acts like
        // the body.
        if let Some(strip) = self.transient_strip()
            && local_row >= strip.row
            && local_row < waveform.row
        {
            let time = self.time_at_col(local_col);
            if self.warp_handles.is_none() {
                return Some(HitRegion::Content { time });
            }
            return Some(match self.warp_handle_at(local_col) {
                Some(index) => HitRegion::WarpMarker { index },
                None => HitRegion::WarpStrip { time },
            });
        }
        if local_row < waveform.row || local_row >= waveform.row + waveform.height {
            return None;
        }
        if self.marker_selection && !self.bar_markers {
            if let Some(marker) = self.marker_hit_test(local_col, local_row, waveform) {
                return Some(marker);
            }
        }
        if self.slices_editable {
            if let Some((index, time)) = self.slice_marker_hit_test(local_col) {
                return Some(HitRegion::SliceMarker { index, time });
            }
        }
        let time = self.time_at_col(local_col);
        if let Some(stamp) = &self.stamp {
            let x_start = self.x_for_time(stamp.start);
            let x_end = self.x_for_time(stamp.end);
            let reach = 0.65f32.min(((x_end - x_start).abs() * 0.33).max(0.25));
            if self.time_visible(stamp.end) && (local_col - x_end).abs() <= reach {
                return Some(HitRegion::StampEnd);
            }
            if self.time_visible(stamp.start) && (local_col - x_start).abs() <= reach {
                return Some(HitRegion::StampStart);
            }
            if time >= stamp.start && time <= stamp.end {
                return Some(HitRegion::StampOverlay { time });
            }
        }
        Some(HitRegion::Content { time })
    }

    /// The start or end flag under column `local_col`: each grabs on the
    /// side its triangle points to, the end flag as the bar's end marker.
    fn flag_hit(&self, local_col: f32) -> Option<HitRegion> {
        let near = |time: Option<f64>, toward: f32| {
            let time = time.filter(|time| self.time_visible(*time))?;
            let offset = (local_col - self.x_for_time(time)) * toward;
            (-0.3..=FLAG_REACH).contains(&offset).then_some(time)
        };
        if let Some(time) = near(self.start_flag, 1.0) {
            return Some(HitRegion::StartFlag { time });
        }
        near(self.end_flag, -1.0).map(|_| HitRegion::EndMarker)
    }

    fn slice_marker_hit_test(&self, local_col: f32) -> Option<(usize, f64)> {
        let lod = self.slice_lod();
        self.nearest_time(self.drawn_slices(&lod), local_col, MARKER_LINE_SLOP_PX)
    }

    /// Of `(index, axis time)` items, the one drawn nearest column
    /// `local_col` within `reach` columns.
    fn nearest_time(
        &self,
        times: impl Iterator<Item = (usize, f64)>,
        local_col: f32,
        reach: f32,
    ) -> Option<(usize, f64)> {
        times
            .filter_map(|(index, time)| {
                let distance = (local_col - self.x_for_time(time)).abs();
                (distance <= reach).then_some((index, time, distance))
            })
            .min_by(|a, b| a.2.total_cmp(&b.2))
            .map(|(index, time, _)| (index, time))
    }

    fn marker_hit_test(&self, local_col: f32, local_row: f32, waveform: Rect) -> Option<HitRegion> {
        let (start, end) = self.selection_range()?;
        let mut start_hit = None;
        let mut end_hit = None;
        if self.time_visible(start) {
            let x = self.x_for_time(start);
            if self.marker_hit(local_col, local_row, waveform, x, true) {
                start_hit = Some((HitRegion::StartMarker, (local_col - x).abs()));
            }
        }
        if self.time_visible(end) {
            let x = self.x_for_time(end);
            if self.marker_hit(local_col, local_row, waveform, x, false) {
                end_hit = Some((HitRegion::EndMarker, (local_col - x).abs()));
            }
        }
        match (start_hit, end_hit) {
            (Some(start), Some(end)) => {
                if start.1 <= end.1 {
                    Some(start.0)
                } else {
                    Some(end.0)
                }
            }
            (Some(start), None) => Some(start.0),
            (None, Some(end)) => Some(end.0),
            (None, None) => None,
        }
    }

    /// In the bar strip: an end handle grabs that marker, the bar between
    /// them slides the selection.
    fn marker_bar_hit(&self, local_col: f32) -> Option<HitRegion> {
        let (start, end) = self.selection_range()?;
        let (start_x, end_x) = (self.x_for_time(start), self.x_for_time(end));
        let start_visible = self.time_visible(start);
        let end_visible = self.time_visible(end);
        // Handles sit inside the bar, so a narrow bar still has both.
        let handle = MARKER_BAR_HANDLE_WIDTH.min(((end_x - start_x) / 2.0).max(0.2));
        if start_visible && local_col >= start_x - 0.2 && local_col <= start_x + handle {
            return Some(HitRegion::StartMarker);
        }
        if end_visible && local_col <= end_x + 0.2 && local_col >= end_x - handle {
            return Some(HitRegion::EndMarker);
        }
        (local_col > start_x && local_col < end_x).then_some(HitRegion::SelectionBar)
    }

    fn marker_hit(
        &self,
        local_col: f32,
        local_row: f32,
        waveform: Rect,
        marker_x: f32,
        points_right: bool,
    ) -> bool {
        if self.bar_markers {
            // A thin line gets a narrow grab: the strip is the handle.
            return (local_col - marker_x).abs() <= MARKER_BAR_HANDLE_WIDTH;
        }
        let line_hit = (local_col - marker_x).abs() <= MARKER_LINE_SLOP_PX;
        let flag_height = (waveform.height * MARKER_FLAG_HEIGHT_NORM).max(1.0);
        let flag_width = flag_height;
        let flag_y = local_row - waveform.row;
        let flag_hit = if flag_y >= 0.0 && flag_y <= flag_height {
            let taper = 1.0 - (flag_y / flag_height).clamp(0.0, 1.0);
            let width_at_y = flag_width * taper;
            if points_right {
                local_col >= marker_x && local_col <= marker_x + width_at_y
            } else {
                local_col <= marker_x && local_col >= marker_x - width_at_y
            }
        } else {
            false
        };
        line_hit || flag_hit
    }

    fn begin_gesture(
        &self,
        local_col: f32,
        local_row: f32,
        modifiers: KeyModifiers,
    ) -> Option<Value> {
        match self.hit_test(local_col, local_row)? {
            HitRegion::Header => Some(map_value(vec![("kind", keyword(":scrub"))])),
            HitRegion::StartMarker => {
                let (start, _) = self.selection_range()?;
                Some(map_value(vec![
                    ("kind", keyword(":drag-start-marker")),
                    ("offset", Value::Number(self.time_at_col(local_col) - start)),
                ]))
            }
            HitRegion::EndMarker => {
                let (_, end) = self.selection_range()?;
                Some(map_value(vec![
                    ("kind", keyword(":drag-end-marker")),
                    ("offset", Value::Number(self.time_at_col(local_col) - end)),
                ]))
            }
            HitRegion::SelectionBar => {
                let (start, end) = self.selection_range()?;
                Some(map_value(vec![
                    ("kind", keyword(":drag-bar")),
                    ("offset", Value::Number(self.time_at_col(local_col) - start)),
                    ("length", Value::Number(end - start)),
                ]))
            }
            // A drag moves the marker's beat (snapped unless Cmd is held);
            // Shift-drag slides the audio under it instead.
            HitRegion::WarpMarker { index } if !modifiers.contains(KeyModifiers::ALT) => {
                let axis = *self.warp_handles.as_ref()?.get(index)?;
                let press = self.time_at_col(local_col);
                let beat = self.beat_at_axis(axis)?;
                // Source seconds per axis second around the marker at the
                // press: a slide moves the audio by the pointer's travel.
                let reach = self.view_duration * 1e-3;
                let slope = (self.to_source(axis + reach) - self.to_source(axis - reach)) / (2.0 * reach);
                Some(map_value(vec![
                    ("kind", keyword(":drag-warp-marker")),
                    ("index", Value::Number(index as f64)),
                    ("press", Value::Number(press)),
                    ("source", Value::Number(self.to_source(axis))),
                    ("slope", Value::Number(slope)),
                    ("beat", Value::Number(beat)),
                    // Sliding needs a warped axis (two or more markers):
                    // under a lone marker the axis is the audio itself.
                    ("slide", Value::Bool(modifiers.contains(KeyModifiers::SHIFT) && !self.warp.is_empty())),
                    ("free", Value::Bool(modifiers.contains(KeyModifiers::SUPER))),
                ]))
            }
            HitRegion::WarpMarker { .. } | HitRegion::WarpStrip { .. } => None,
            HitRegion::SliceMarker { index, time } => Some(map_value(vec![
                ("kind", keyword(":drag-slice")),
                ("index", Value::Number(index as f64)),
                ("offset", Value::Number(self.time_at_col(local_col) - time)),
            ])),
            // The start flag drags as the one slice (`:move-slice` index 0).
            HitRegion::StartFlag { time } => Some(map_value(vec![
                ("kind", keyword(":drag-slice")),
                ("index", Value::Number(0.0)),
                ("offset", Value::Number(self.time_at_col(local_col) - time)),
            ])),
            // Shift adds a marker only where markers exist. In classic mode a
            // shift-press is still a range selection, and the host drops an
            // `add` it never asked for — so gating this arm is what keeps
            // shift-drag working on a non-sliced sampler.
            HitRegion::Content { time }
                if self.slice_select && modifiers.contains(KeyModifiers::SHIFT) =>
            {
                Some(map_value(vec![
                    ("kind", keyword(":add-slice")),
                    ("time", Value::Number(self.snap(time))),
                ]))
            }
            HitRegion::StampStart => Some(map_value(vec![
                ("kind", keyword(":drag-stamp-start")),
                ("free", Value::Bool(modifiers.contains(KeyModifiers::SUPER))),
            ])),
            HitRegion::StampEnd => Some(map_value(vec![
                ("kind", keyword(":drag-stamp-end")),
                ("free", Value::Bool(modifiers.contains(KeyModifiers::SUPER))),
            ])),
            HitRegion::StampOverlay { time } => {
                let stamp = self.stamp.as_ref()?;
                Some(map_value(vec![
                    ("kind", keyword(":drag-stamp")),
                    ("offset", Value::Number(time - stamp.start)),
                    ("free", Value::Bool(modifiers.contains(KeyModifiers::SUPER))),
                ]))
            }
            // Clicking outside an active stamp commits it rather than starting a range drag.
            HitRegion::Content { .. } if self.stamp.is_some() => None,
            // In slice mode the body is a slice picker, not a range selector,
            // so a press on it starts no drag at all.
            HitRegion::Content { .. } if self.slice_select => None,
            HitRegion::Content { time } => Some(map_value(vec![
                ("kind", keyword(":select-range")),
                ("time", Value::Number(time)),
                ("free", Value::Bool(modifiers.contains(KeyModifiers::SUPER))),
            ])),
        }
    }

    fn handle_pointer_down(
        &self,
        local_col: f32,
        local_row: f32,
        modifiers: KeyModifiers,
    ) -> Option<Value> {
        match self.hit_test(local_col, local_row)? {
            HitRegion::Content { time }
                if self.slice_select
                    && self.slices_editable
                    && modifiers.contains(KeyModifiers::SHIFT) =>
            {
                Some(action_map(vec![
                    ("type", keyword(":add-slice")),
                    ("time", Value::Number(self.snap(time))),
                ]))
            }
            HitRegion::Content { time } if self.slice_select => self
                .slice_index_at_time(time)
                .and_then(|index| self.select_slice_action(index))
                .or_else(|| {
                    Some(action_map(vec![
                        ("type", keyword(":set-cursor")),
                        ("time", Value::Number(self.snap(time))),
                    ]))
                }),
            HitRegion::StartFlag { .. }
            | HitRegion::StampStart
            | HitRegion::StampEnd
            | HitRegion::StampOverlay { .. } => None,
            HitRegion::Content { .. } if self.stamp.is_some() => {
                Some(action_map(vec![("type", keyword(":commit-stamp"))]))
            }
            HitRegion::Header | HitRegion::Content { .. } => Some(action_map(vec![
                ("type", keyword(":set-cursor")),
                ("time", Value::Number(self.snap_with_free(self.time_at_col(local_col), modifiers.contains(KeyModifiers::SUPER)))),
            ])),
            HitRegion::StartMarker => Some(action_map(vec![
                ("type", keyword(":begin-marker-drag")),
                ("marker", keyword(":start")),
            ])),
            HitRegion::EndMarker => Some(action_map(vec![
                ("type", keyword(":begin-marker-drag")),
                ("marker", keyword(":end")),
            ])),
            HitRegion::SelectionBar => Some(action_map(vec![
                ("type", keyword(":begin-marker-drag")),
                ("marker", keyword(":window")),
            ])),
            // Alt-click (or right-click) deletes a marker; a click selects it.
            HitRegion::WarpMarker { index } if modifiers.contains(KeyModifiers::ALT) => Some(action_map(vec![
                ("type", keyword(":delete-warp-marker")),
                ("index", Value::Number(index as f64)),
            ])),
            HitRegion::WarpMarker { index } => Some(action_map(vec![
                ("type", keyword(":select-warp-marker")),
                ("index", Value::Number(index as f64)),
            ])),
            HitRegion::WarpStrip { .. } => Some(action_map(vec![
                ("type", keyword(":select-warp-marker")),
                ("index", Value::Number(-1.0)),
            ])),
            HitRegion::SliceMarker { index, time } if modifiers.contains(KeyModifiers::ALT) => {
                Some(action_map(vec![
                    ("type", keyword(":delete-slice")),
                    ("index", Value::Number(index as f64)),
                    ("time", Value::Number(time)),
                ]))
            }
            HitRegion::SliceMarker { index, time } => {
                if self.slice_select {
                    self.select_slice_action(index)
                } else {
                    Some(action_map(vec![
                        ("type", keyword(":set-cursor")),
                        ("time", Value::Number(time)),
                    ]))
                }
            }
        }
    }

    fn handle_right_click(&self, local_col: f32, local_row: f32) -> Option<Value> {
        match self.hit_test(local_col, local_row)? {
            HitRegion::WarpMarker { .. } | HitRegion::SliceMarker { .. } => {
                self.handle_pointer_down(local_col, local_row, KeyModifiers::ALT)
            }
            HitRegion::Content { time } | HitRegion::StampOverlay { time } => {
                let in_range = self
                    .range_start
                    .zip(self.range_end)
                    .is_some_and(|(s, e)| e > s && time >= s && time <= e);
                let menu_time = if in_range { time } else { self.snap_with_free(time, false) };
                let at = map_value(vec![
                    ("col", Value::Number(f64::from(local_col))),
                    ("row", Value::Number(f64::from(local_row))),
                ]);
                Some(action_map(vec![
                    ("type", keyword(":context-menu")),
                    ("time", Value::Number(menu_time)),
                    ("in-range", Value::Bool(in_range)),
                    ("at", at),
                ]))
            }
            _ => None,
        }
    }

    fn handle_pointer_drag(
        &self,
        local_col: f32,
        local_row: f32,
        gesture: Option<&Value>,
    ) -> Option<Value> {
        self.handle_pointer_drag_mod(local_col, local_row, gesture, KeyModifiers::empty())
    }

    fn handle_pointer_drag_mod(
        &self,
        local_col: f32,
        local_row: f32,
        gesture: Option<&Value>,
        modifiers: KeyModifiers,
    ) -> Option<Value> {
        let gesture = get_map(gesture?)?;
        let free = modifiers.contains(KeyModifiers::SUPER)
            || matches!(gesture.get("free"), Some(Value::Bool(true)));
        if matches!(gesture.get("kind"), Some(Value::Keyword(kind)) if kind == "drag-stamp-start") {
            let time = self.snap_with_free(self.time_at_col(local_col), free).max(0.0);
            return Some(action_map(vec![
                ("type", keyword(":trim-stamp-start")),
                ("time", Value::Number(time)),
            ]));
        }
        if matches!(gesture.get("kind"), Some(Value::Keyword(kind)) if kind == "drag-stamp-end") {
            let time = self.snap_with_free(self.time_at_col(local_col), free).max(0.0);
            return Some(action_map(vec![
                ("type", keyword(":trim-stamp-end")),
                ("time", Value::Number(time)),
            ]));
        }
        if matches!(gesture.get("kind"), Some(Value::Keyword(kind)) if kind == "drag-stamp") {
            let offset = gesture.get("offset").and_then(as_number).unwrap_or(0.0);
            let time = self.snap_with_free(self.time_at_col(local_col) - offset, free).max(0.0);
            return Some(action_map(vec![
                ("type", keyword(":move-stamp")),
                ("time", Value::Number(time)),
            ]));
        }
        self.hit_test(local_col, local_row)?;
        match gesture.get("kind") {
            Some(Value::Keyword(kind)) if kind == "select-range" => {
                let start = self.snap_with_free(as_number(gesture.get("time")?)?, free);
                let end = self.snap_with_free(self.time_at_col(local_col), free);
                // Bar mode: the body selects a range; only the bar moves the
                // markers.
                let action = if self.bar_markers { ":set-range" } else { ":set-selection" };
                Some(action_map(vec![
                    ("type", keyword(action)),
                    ("start", Value::Number(start.min(end))),
                    ("end", Value::Number(start.max(end))),
                ]))
            }
            Some(Value::Keyword(kind)) if kind == "drag-start-marker" => {
                let (_, end) = self.selection_range()?;
                let offset = gesture.get("offset").and_then(as_number).unwrap_or(0.0);
                let start = self.snap(self.time_at_col(local_col) - offset)
                    .clamp(0.0, (end - self.min_span()).max(0.0));
                Some(action_map(vec![
                    ("type", keyword(":set-selection")),
                    ("start", Value::Number(start)),
                    ("end", Value::Number(end)),
                ]))
            }
            Some(Value::Keyword(kind)) if kind == "drag-end-marker" => {
                let (start, _) = self.selection_range()?;
                let offset = gesture.get("offset").and_then(as_number).unwrap_or(0.0);
                let end = self.snap(self.time_at_col(local_col) - offset).max(start + self.min_span());
                Some(action_map(vec![
                    ("type", keyword(":set-selection")),
                    ("start", Value::Number(start)),
                    ("end", Value::Number(end)),
                ]))
            }
            Some(Value::Keyword(kind)) if kind == "drag-bar" => {
                let offset = gesture.get("offset").and_then(as_number).unwrap_or(0.0);
                let length = gesture.get("length").and_then(as_number).unwrap_or(0.0);
                // Never slide the window off either end of the sample.
                let limit = self
                    .buffer
                    .as_ref()
                    .map(|buffer| self.axis_end(buffer))
                    .unwrap_or(f64::INFINITY);
                let start = self.snap(self.time_at_col(local_col) - offset).clamp(0.0, (limit - length).max(0.0));
                Some(action_map(vec![
                    ("type", keyword(":set-selection")),
                    ("start", Value::Number(start)),
                    ("end", Value::Number(start + length)),
                ]))
            }
            Some(Value::Keyword(kind)) if kind == "scrub" => Some(action_map(vec![
                ("type", keyword(":set-cursor")),
                ("time", Value::Number(self.snapped_time_at_col(local_col))),
            ])),
            Some(Value::Keyword(kind)) if kind == "drag-warp-marker" => {
                let index = as_number(gesture.get("index")?)?;
                let press = as_number(gesture.get("press")?)?;
                let travel = self.time_at_col(local_col) - press;
                if matches!(gesture.get("slide"), Some(Value::Bool(true))) {
                    // The audio slides under the marker with the pointer:
                    // dragging right brings earlier audio to it. `:source`
                    // is source seconds already (not an axis time).
                    let source = as_number(gesture.get("source")?)?;
                    let slope = gesture.get("slope").and_then(as_number).unwrap_or(1.0);
                    return Some(action_map(vec![
                        ("type", keyword(":move-warp-marker")),
                        ("index", Value::Number(index)),
                        ("source", Value::Number(source - travel * slope)),
                    ]));
                }
                // In beats from the press (a lone marker's drag moves the
                // grid's origin under the pointer), snapped to the grid's
                // step in beats unless Cmd was held.
                let (_, beat_len) = self.beat_grid()?;
                let beat = as_number(gesture.get("beat")?)? + travel / beat_len;
                let beat = if matches!(gesture.get("free"), Some(Value::Bool(true))) || !self.snap_to_grid {
                    beat
                } else {
                    let step = self.time_viewport().grid_step(self.time_ruler.as_ref()) / beat_len;
                    (beat / step).round() * step
                };
                Some(action_map(vec![
                    ("type", keyword(":move-warp-marker")),
                    ("index", Value::Number(index)),
                    ("beat", Value::Number(beat)),
                ]))
            }
            Some(Value::Keyword(kind)) if kind == "drag-slice" => {
                let index = as_number(gesture.get("index")?)?;
                let offset = gesture.get("offset").and_then(as_number).unwrap_or(0.0);
                Some(action_map(vec![
                    ("type", keyword(":move-slice")),
                    ("index", Value::Number(index)),
                    ("time", Value::Number(self.snap(self.time_at_col(local_col) - offset).max(0.0))),
                ]))
            }
            _ => None,
        }
    }

    fn handle_pointer_up(
        &self,
        local_col: f32,
        local_row: f32,
        gesture: Option<&Value>,
    ) -> Option<Value> {
        self.handle_pointer_up_mod(local_col, local_row, gesture, KeyModifiers::empty())
    }

    fn handle_pointer_up_mod(
        &self,
        local_col: f32,
        _local_row: f32,
        gesture: Option<&Value>,
        modifiers: KeyModifiers,
    ) -> Option<Value> {
        let gesture = get_map(gesture?)?;
        let free = modifiers.contains(KeyModifiers::SUPER)
            || matches!(gesture.get("free"), Some(Value::Bool(true)));
        match gesture.get("kind") {
            Some(Value::Keyword(kind))
                if kind == "drag-stamp" || kind == "drag-stamp-start" || kind == "drag-stamp-end" =>
            {
                Some(action_map(vec![("type", keyword(":end-stamp-drag"))]))
            }
            Some(Value::Keyword(kind)) if kind == "select-range" && self.bar_markers => {
                let start = self.snap_with_free(as_number(gesture.get("time")?)?, free);
                let end = self.snap_with_free(self.time_at_col(local_col), free);
                Some(action_map(vec![
                    ("type", keyword(":end-range")),
                    ("start", Value::Number(start.min(end))),
                    ("end", Value::Number(start.max(end))),
                ]))
            }
            Some(Value::Keyword(kind)) if kind == "drag-warp-marker" => {
                Some(action_map(vec![("type", keyword(":end-warp-marker-drag"))]))
            }
            Some(Value::Keyword(kind))
                if kind == "drag-start-marker" || kind == "drag-end-marker" || kind == "drag-bar" =>
            {
                Some(action_map(vec![("type", keyword(":end-marker-drag"))]))
            }
            Some(Value::Keyword(kind)) if kind == "drag-slice" => Some(action_map(vec![
                ("type", keyword(":end-slice-drag")),
            ])),
            _ => None,
        }
    }

    fn handle_scroll(
        &self,
        mouse_kind: MouseEventKind,
        local_col: f32,
        local_row: f32,
    ) -> Option<Value> {
        let hit = self.hit_test(local_col, local_row)?;
        if matches!(hit, HitRegion::Header) {
            let factor = match mouse_kind {
                MouseEventKind::ScrollUp | MouseEventKind::ScrollRight => 1.05,
                MouseEventKind::ScrollDown | MouseEventKind::ScrollLeft => 1.0 / 1.05,
                _ => return None,
            };
            return self.zoom_action(self.time_at_col(local_col), factor);
        }

        let delta_time = match mouse_kind {
            MouseEventKind::ScrollUp | MouseEventKind::ScrollLeft => -self.scroll_time_step(),
            MouseEventKind::ScrollDown | MouseEventKind::ScrollRight => self.scroll_time_step(),
            _ => return None,
        };
        let next_view_start = self.clamp_view_start(self.view_start + delta_time);
        let applied = next_view_start - self.view_start;
        if applied.abs() < f64::EPSILON {
            return None;
        }
        Some(action_map(vec![
            ("type", keyword(":scroll-view")),
            ("delta-time", Value::Number(applied)),
        ]))
    }

    fn handle_magnify(&self, local_col: f32, local_row: f32, delta: f64) -> Option<Value> {
        self.hit_test(local_col, local_row)?;
        if delta.abs() < f64::EPSILON {
            return None;
        }
        // 3x the timeline's pinch rate: a short gesture reaches sample-level
        // detail, as Ableton's clip view does.
        self.zoom_action(
            self.time_at_col(local_col),
            2.0_f64.powf((delta * WAVEFORM_PINCH_ZOOM_RATE).clamp(-3.0, 3.0)),
        )
    }

    fn handle_touchpad_scroll(
        &self,
        local_col: f32,
        local_row: f32,
        delta_x: f32,
        delta_y: f32,
    ) -> Option<Value> {
        let hit = self.hit_test(local_col, local_row)?;
        if matches!(hit, HitRegion::Header) {
            let zoom_delta = if delta_y.abs() >= delta_x.abs() {
                delta_y as f64
            } else {
                delta_x as f64
            };
            if zoom_delta.abs() < f64::EPSILON {
                return None;
            }
            return self.zoom_action(
                self.time_at_col(local_col),
                2.0_f64.powf((zoom_delta / 240.0).clamp(-1.0, 1.0)),
            );
        }

        let content = self.content_rect();
        if content.width == 0.0 {
            return None;
        }
        let pan_delta = if delta_x.abs() >= delta_y.abs() {
            delta_x as f64
        } else {
            delta_y as f64
        };
        let delta_time = -(pan_delta / content.width.max(1.0) as f64) * self.view_duration * 0.0625;
        let next_view_start = self.clamp_view_start(self.view_start + delta_time);
        let applied = next_view_start - self.view_start;
        if applied.abs() < f64::EPSILON {
            return None;
        }
        Some(action_map(vec![
            ("type", keyword(":scroll-view")),
            ("delta-time", Value::Number(applied)),
        ]))
    }

    fn handle_key(&self, key: WidgetKeyEvent) -> Option<Value> {
        if self.stamp.is_some() {
            match key.code {
                KeyCode::Enter => return Some(action_map(vec![("type", keyword(":commit-stamp"))])),
                KeyCode::Esc => return Some(action_map(vec![("type", keyword(":cancel-stamp"))])),
                KeyCode::Left => {
                    return Some(action_map(vec![
                        ("type", keyword(":nudge-stamp")),
                        ("dir", Value::Number(-1.0)),
                        ("fine", Value::Bool(key.modifiers.contains(KeyModifiers::SUPER))),
                    ]));
                }
                KeyCode::Right => {
                    return Some(action_map(vec![
                        ("type", keyword(":nudge-stamp")),
                        ("dir", Value::Number(1.0)),
                        ("fine", Value::Bool(key.modifiers.contains(KeyModifiers::SUPER))),
                    ]));
                }
                KeyCode::Up => {
                    return Some(action_map(vec![
                        ("type", keyword(":nudge-stamp-gain")),
                        ("dir", Value::Number(1.0)),
                    ]));
                }
                KeyCode::Down => {
                    return Some(action_map(vec![
                        ("type", keyword(":nudge-stamp-gain")),
                        ("dir", Value::Number(-1.0)),
                    ]));
                }
                _ => {}
            }
        }
        match key.code {
            KeyCode::Char('+') | KeyCode::Char('=') => {
                self.zoom_action(self.view_start + self.view_duration * 0.5, 1.1)
            }
            KeyCode::Char('-') => {
                self.zoom_action(self.view_start + self.view_duration * 0.5, 1.0 / 1.1)
            }
            KeyCode::Left => Some(action_map(vec![
                ("type", keyword(":scroll-view")),
                ("delta-time", Value::Number(-self.scroll_time_step())),
            ])),
            KeyCode::Right => Some(action_map(vec![
                ("type", keyword(":scroll-view")),
                ("delta-time", Value::Number(self.scroll_time_step())),
            ])),
            KeyCode::Esc if self.selection_range().is_some() => {
                Some(action_map(vec![("type", keyword(":clear-selection"))]))
            }
            KeyCode::Delete | KeyCode::Backspace
                if self
                    .selected_warp_marker
                    .is_some_and(|index| self.warp_handles.as_ref().is_some_and(|handles| index < handles.len())) =>
            {
                Some(action_map(vec![
                    ("type", keyword(":delete-warp-marker")),
                    ("index", Value::Number(self.selected_warp_marker? as f64)),
                ]))
            }
            KeyCode::Delete | KeyCode::Backspace => self.selected_slice.map(|index| {
                action_map(vec![
                    ("type", keyword(":delete-slice")),
                    ("index", Value::Number(index as f64)),
                    ("time", Value::Number(self.slices.get(index).copied().unwrap_or(0.0))),
                ])
            }),
            _ => None,
        }
    }

    fn zoom_action(&self, anchor_time: f64, factor: f64) -> Option<Value> {
        self.time_viewport().zoom_action(anchor_time, factor)?;
        Some(action_map(vec![
            ("type", keyword(":zoom-view")),
            ("anchor-time", Value::Number(anchor_time)),
            ("factor", Value::Number(factor)),
        ]))
    }

    fn scroll_time_step(&self) -> f64 {
        (self.view_duration * 0.1).clamp(0.001, 10.0)
    }

    fn clamp_view_start(&self, next_start: f64) -> f64 {
        let max_start = self
            .buffer
            .as_ref()
            .map(|buffer| (self.axis_end(buffer) - self.view_duration).max(0.0))
            .unwrap_or(f64::INFINITY);
        next_start.max(0.0).min(max_start)
    }

    fn sample_column_range(
        &self,
        buffer: &WaveformBuffer,
        level: &WaveformLevel,
        offset: usize,
        col_count: usize,
    ) -> Option<(u16, u16)> {
        if level.buckets.is_empty() {
            return None;
        }
        let width = col_count.max(1) as f64;
        let col_center = (offset as f64 + 0.5) / width;
        let sample_time = self.to_source(self.view_start + self.view_duration * col_center);
        if sample_time < 0.0 || sample_time > buffer.sample.duration_seconds {
            return None;
        }
        let bucket_seconds = level.samples_per_bucket as f64 / buffer.sample.sample_rate as f64;
        if bucket_seconds <= 0.0 {
            return None;
        }
        let exact_index =
            (sample_time / bucket_seconds).clamp(0.0, (level.buckets.len() - 1) as f64);
        let index_a = exact_index.floor() as usize;
        let index_b = (index_a + 1).min(level.buckets.len() - 1);
        let frac = (exact_index - index_a as f64) as f32;
        let bucket_a = level.buckets[index_a];
        let bucket_b = level.buckets[index_b];
        let mut min = lerp(bucket_a.min, bucket_b.min, frac);
        let mut max = lerp(bucket_a.max, bucket_b.max, frac);
        if min > max {
            std::mem::swap(&mut min, &mut max);
        }
        if (max - min).abs() < 0.05 {
            let center = (min + max) * 0.5;
            min = (center - 0.025).max(-1.0);
            max = (center + 0.025).min(1.0);
        }
        Some(self.waveform_rows(min, max))
    }

    fn normalized_selection(&self) -> Option<(f32, f32)> {
        let (start, end) = self.selection_range()?;
        let view_end = self.view_start + self.view_duration;
        if end < self.view_start || start > view_end {
            return None;
        }
        let norm =
            |time: f64| ((time - self.view_start) / self.view_duration).clamp(0.0, 1.0) as f32;
        Some((norm(start.min(end)), norm(start.max(end))))
    }

    fn normalized_playhead(&self) -> Option<f32> {
        let time = self.playhead_time.or(self.cursor_time)?;
        if time < self.view_start || time > self.view_start + self.view_duration {
            return None;
        }
        Some(((time - self.view_start) / self.view_duration).clamp(0.0, 1.0) as f32)
    }
}

fn get_num(props: &HashMap<String, Value>, key: &str, default: f64) -> f64 {
    match props.get(key) {
        Some(Value::Number(n)) => *n,
        _ => default,
    }
}

fn get_bool(props: &HashMap<String, Value>, key: &str, default: bool) -> bool {
    match props.get(key) {
        Some(Value::Bool(value)) => *value,
        _ => default,
    }
}

fn get_map(value: &Value) -> Option<HashMap<String, Value>> {
    match value {
        Value::Map(map) => Some(
            map.iter()
                .map(|(key, value)| (key.clone(), value.borrow().clone()))
                .collect(),
        ),
        _ => None,
    }
}

fn as_number(value: &Value) -> Option<f64> {
    match value {
        Value::Number(n) => Some(*n),
        Value::ReactiveRef { slot, .. } => Some(crate::reactive::read_float_slot(slot)),
        _ => None,
    }
}

fn as_name(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => Some(s.clone()),
        Value::Keyword(s) => Some(s.trim_start_matches(':').to_string()),
        _ => None,
    }
}

/// `((x y) ...)` as pairs, keeping a run rising in both.
fn parse_rising_pairs(value: &Value) -> Vec<(f64, f64)> {
    let Value::List(items) = value else { return Vec::new() };
    let mut pairs: Vec<(f64, f64)> = Vec::new();
    for item in items {
        let pair = parse_number_list(&item.borrow());
        let [x, y] = pair[..] else { continue };
        if x.is_finite() && y.is_finite() && pairs.last().is_none_or(|last| x > last.0 && y > last.1) {
            pairs.push((x, y));
        }
    }
    pairs
}

/// Piecewise-linear lookup in rising `(source second, axis)` points (two
/// or more): the axis at `at`, or (`inverse`) the second at axis `at`. Past
/// the ends the slope is 1: the ruler's beat is a beat of the sample's own
/// tempo, which the audio plays at again there. The sequencer's
/// `instruments::warp_map::WarpMap` plays what this draws.
fn piecewise(points: &[(f64, f64)], at: f64, inverse: bool) -> f64 {
    let flip = |&(x, y): &(f64, f64)| if inverse { (y, x) } else { (x, y) };
    let (first, last) = (flip(&points[0]), flip(&points[points.len() - 1]));
    if at < first.0 {
        return first.1 + (at - first.0);
    }
    if at > last.0 {
        return last.1 + (at - last.0);
    }
    let i = points.partition_point(|point| flip(point).0 <= at).clamp(1, points.len() - 1);
    let ((ax, ay), (bx, by)) = (flip(&points[i - 1]), flip(&points[i]));
    ay + (at - ax) * (by - ay) / (bx - ax)
}

fn parse_number_list(value: &Value) -> Vec<f64> {
    match value {
        Value::List(values) => values
            .iter()
            .filter_map(|value| as_number(&value.borrow()))
            .collect(),
        _ => Vec::new(),
    }
}

fn parse_time_span(value: &Value) -> Option<(f64, f64)> {
    let map = get_map(value)?;
    let start = map.get("start").and_then(as_number).filter(|n| n.is_finite())?;
    let end = map.get("end").and_then(as_number).filter(|n| n.is_finite())?;
    (end > start).then_some((start, end))
}

/// Remove the source-second interval `[mask_lo, mask_hi)` from a list of
/// `(x0, x1, source_start, source_end)` waveform pieces, preserving exact
/// beat-grid and shading visibility inside the cut hole.
fn exclude_source_range(
    pieces: Vec<(f64, f64, f64, f64)>,
    mask_lo: f64,
    mask_hi: f64,
) -> Vec<(f64, f64, f64, f64)> {
    if !(mask_hi > mask_lo) {
        return pieces;
    }
    let mut out = Vec::with_capacity(pieces.len() + 1);
    for (x0, x1, s0, s1) in pieces {
        let span_s = s1 - s0;
        if !(span_s > 1e-12) || s1 <= mask_lo || s0 >= mask_hi {
            out.push((x0, x1, s0, s1));
            continue;
        }
        if mask_lo > s0 {
            let frac = ((mask_lo - s0) / span_s).clamp(0.0, 1.0);
            let xm = x0 + (x1 - x0) * frac;
            if xm > x0 + 1e-6 {
                out.push((x0, xm, s0, mask_lo));
            }
        }
        if mask_hi < s1 {
            let frac = ((mask_hi - s0) / span_s).clamp(0.0, 1.0);
            let xm = x0 + (x1 - x0) * frac;
            if x1 > xm + 1e-6 {
                out.push((xm, x1, mask_hi, s1));
            }
        }
    }
    out
}

fn parse_stamp_overlay(value: &Value) -> Option<StampOverlay> {
    let map = get_map(value)?;
    let start = map.get("start").and_then(as_number).filter(|n| n.is_finite())?;
    let end = map.get("end").and_then(as_number).filter(|n| n.is_finite())?;
    if !(end > start) {
        return None;
    }
    let buffer = map.get("buffer").and_then(parse_waveform_buffer);
    let gain = map.get("gain").and_then(as_number).map(|n| n as f32).unwrap_or(1.0);
    let gain_l = map.get("gain-l").and_then(as_number).map(|n| n as f32).unwrap_or(gain);
    let gain_r = map.get("gain-r").and_then(as_number).map(|n| n as f32).unwrap_or(gain);
    let reversed = matches!(map.get("reversed"), Some(Value::Bool(true)));
    let trim_start = map
        .get("trim-start")
        .and_then(as_number)
        .filter(|n| n.is_finite())
        .unwrap_or(0.0)
        .clamp(0.0, 0.999);
    let trim_end = map
        .get("trim-end")
        .and_then(as_number)
        .filter(|n| n.is_finite())
        .unwrap_or(1.0)
        .clamp(trim_start + 1e-4, 1.0);
    let cut_range = match (
        map.get("cut-start").and_then(as_number).filter(|n| n.is_finite()),
        map.get("cut-end").and_then(as_number).filter(|n| n.is_finite()),
    ) {
        (Some(lo), Some(hi)) if hi > lo => Some((lo, hi)),
        _ => None,
    };
    let overwrite = matches!(map.get("overwrite"), Some(Value::Bool(true)));
    let live_preview = matches!(map.get("live-preview"), Some(Value::Bool(true)));
    Some(StampOverlay {
        start,
        end,
        buffer,
        gain,
        gain_l,
        gain_r,
        reversed,
        trim_start,
        trim_end,
        cut_range,
        overwrite,
        live_preview,
    })
}

fn parse_waveform_buffer(value: &Value) -> Option<WaveformBuffer> {
    if let Value::String(key) = value {
        return WaveformBuffer::from_key(key);
    }
    let map = get_map(value)?;
    for key_name in ["registry-key", "path", "id"] {
        if let Some(Value::String(key)) = map.get(key_name)
            && let Some(buffer) = WaveformBuffer::from_key(key)
        {
            return Some(buffer);
        }
    }
    let sample_rate = map.get("sample-rate").and_then(as_number)? as u32;
    let duration_seconds = map.get("duration").and_then(as_number)?;
    let levels = match map.get("peaks") {
        Some(Value::List(levels)) => levels
            .iter()
            .filter_map(|level| {
                let level = get_map(&level.borrow())?;
                let samples_per_bucket =
                    level.get("samples-per-bucket").and_then(as_number)? as usize;
                let buckets = match level.get("buckets") {
                    Some(Value::List(buckets)) => buckets
                        .iter()
                        .filter_map(|bucket| {
                            let bucket = get_map(&bucket.borrow())?;
                            Some(WaveformBucket {
                                min: bucket.get("min").and_then(as_number)? as f32,
                                max: bucket.get("max").and_then(as_number)? as f32,
                            })
                        })
                        .collect::<Vec<_>>(),
                    _ => Vec::new(),
                };
                Some(WaveformLevel {
                    samples_per_bucket,
                    buckets,
                })
            })
            .collect::<Vec<_>>(),
        _ => Vec::new(),
    };
    if levels.is_empty() {
        return None;
    }
    Some(WaveformBuffer {
        sample: Arc::new(SampleBuffer {
            id: map
                .get("id")
                .and_then(|value| match value {
                    Value::String(s) => Some(s.clone()),
                    _ => None,
                })
                .unwrap_or_else(|| "waveform".to_string()),
            path: map
                .get("path")
                .and_then(|value| match value {
                    Value::String(s) => Some(std::path::PathBuf::from(s)),
                    _ => None,
                })
                .unwrap_or_else(|| std::path::PathBuf::from("waveform")),
            sample_rate,
            channels: map.get("channels").and_then(as_number).unwrap_or(1.0) as u16,
            frames: map.get("frames").and_then(as_number).unwrap_or(0.0) as usize,
            duration_seconds,
            peaks: levels,
        }),
    })
}


fn keyword(name: &str) -> Value {
    Value::Keyword(name.trim_start_matches(':').to_string())
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

fn action_map(entries: Vec<(&str, Value)>) -> Value {
    map_value(entries)
}

fn map_value(entries: Vec<(&str, Value)>) -> Value {
    Value::Map(
        entries
            .into_iter()
            .map(|(key, value)| (key.to_string(), Rc::new(RefCell::new(value))))
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::widget_render::CellBuffer;

    fn number_value(value: f64) -> Value {
        Value::Number(value)
    }

    fn keyword_value(name: &str) -> Value {
        Value::Keyword(name.to_string())
    }

    #[test]
    fn marker_and_playhead_times_are_bindable() {
        assert_eq!(
            WAVEFORM_WIDGET.bindable_props(),
            &[
                "playhead-time",
                "playhead-beat",
                "selection-start",
                "selection-end",
                "active-slice",
                "slice-playhead-time",
                "slice-playhead-start",
                "slice-playhead-end",
                "slice-playhead-rate",
            ]
        );
    }

    #[test]
    fn slice_playheads_accept_reactive_binding_and_render_distinct_span_and_head() {
        use std::sync::atomic::AtomicU64;
        // Verify ReactiveRef contract via build_widget so passing #'t.shown-slice-*
        // never gets rejected into a string diagnostic.
        let slot = |v: f64| Arc::new(AtomicU64::new(v.to_bits()));
        let rref = |field: &str, v: f64| Value::ReactiveRef {
            namespace: "track".into(),
            field: field.into(),
            index: Some(0),
            kind: crate::vm::BindingKind::Float,
            slot: slot(v),
        };
        let widget = crate::widgets::build_widget(
            "waveform",
            vec![
                Value::Keyword("view-start".into()),
                Value::Number(0.0),
                Value::Keyword("view-duration".into()),
                Value::Number(4.0),
                Value::Keyword("slice-playhead-time".into()),
                rref("shown-slice-position", 1.25),
                Value::Keyword("slice-playhead-start".into()),
                rref("shown-slice-start", 1.0),
                Value::Keyword("slice-playhead-end".into()),
                rref("shown-slice-end", 1.5),
                Value::Keyword("slice-playhead-rate".into()),
                rref("shown-slice-rate", -1.0),
            ],
        );
        assert!(
            matches!(&widget, Value::Map(map) if !map.contains_key("__widget-diagnostic")),
            "waveform must accept ReactiveRef for :slice-playhead-*, got {widget:?}"
        );

        let mut props = HashMap::new();
        props.insert("view-start".into(), number_value(0.0));
        props.insert("view-duration".into(), number_value(4.0));
        props.insert("marker-style".into(), Value::Keyword("bar".into()));
        props.insert("slice-playhead-time".into(), rref("shown-slice-position", 1.25));
        props.insert("slice-playhead-start".into(), rref("shown-slice-start", 1.0));
        props.insert("slice-playhead-end".into(), rref("shown-slice-end", 1.5));
        props.insert("slice-playhead-rate".into(), rref("shown-slice-rate", -1.0));
        let node = LayoutNode {
            widget_id: 1,
            stable_widget_id: None,
            subtree_root_id: None,
            parent_subtree_root_id: None,
            stable_key: None,
            widget_type: "waveform".into(),
            rect: Rect { col: 0.0, row: 0.0, width: 80.0, height: 10.0 },
            props,
            children: Vec::new(),
            focusable: false,
            animation: Default::default(),
        };
        let viewport = WidgetViewport::window(8.0, 16.0, 800.0, 400.0, 0.0);
        let prims = build_primitives(&node, viewport);
        let amber_quads = prims
            .iter()
            .filter(|p| matches!(p, GpuPrimitive::Quad(q) if q.color.r > 0.9 && q.color.g > 0.5 && q.color.b < 0.3))
            .count();
        assert!(
            amber_quads >= 3,
            "bound slice head should emit wash, top accent, and halo quads (got {amber_quads})"
        );
        let has_mesh = prims.iter().any(|p| matches!(p, GpuPrimitive::ForegroundMesh(_)));
        assert!(has_mesh, "slice playhead needle and directional cap should render into mesh");
    }

    fn map_value_raw(entries: Vec<(&str, Value)>) -> Value {
        Value::Map(
            entries
                .into_iter()
                .map(|(key, value)| (key.to_string(), Rc::new(RefCell::new(value))))
                .collect(),
        )
    }

    fn list_value_raw(items: Vec<Value>) -> Value {
        Value::List(
            items
                .into_iter()
                .map(|value| Rc::new(RefCell::new(value)))
                .collect(),
        )
    }

    fn sample_buffer_value() -> Value {
        map_value_raw(vec![
            ("sample-rate", number_value(44_100.0)),
            ("duration", number_value(1.0)),
            (
                "peaks",
                list_value_raw(vec![map_value_raw(vec![
                    ("samples-per-bucket", number_value(64.0)),
                    (
                        "buckets",
                        list_value_raw(vec![
                            map_value_raw(vec![
                                ("min", number_value(-0.5)),
                                ("max", number_value(0.5)),
                            ]),
                            map_value_raw(vec![
                                ("min", number_value(-0.25)),
                                ("max", number_value(0.75)),
                            ]),
                        ]),
                    ),
                ])]),
            ),
        ])
    }

    #[test]
    fn header_scroll_emits_zoom_action() {
        let props = HashMap::from([
            ("buffer".to_string(), sample_buffer_value()),
            ("view-start".to_string(), number_value(0.0)),
            ("view-duration".to_string(), number_value(1.0)),
        ]);
        let view = WaveformView::from_props(
            &props,
            Rect {
                row: 0.0,
                col: 0.0,
                width: 32.0,
                height: 8.0,
            },
        );
        let Value::Map(map) = view
            .handle_scroll(MouseEventKind::ScrollUp, 10.0, 0.0)
            .expect("zoom action")
        else {
            panic!("expected action map");
        };
        assert_eq!(
            map.get("type").map(|value| value.borrow().clone()),
            Some(Value::Keyword("zoom-view".to_string()))
        );
    }

    #[test]
    fn drag_emits_selection_range() {
        let props = HashMap::from([
            ("buffer".to_string(), sample_buffer_value()),
            ("view-start".to_string(), number_value(0.0)),
            ("view-duration".to_string(), number_value(1.0)),
            (
                "time-ruler".to_string(),
                map_value_raw(vec![("mode", keyword_value("seconds"))]),
            ),
        ]);
        let view = WaveformView::from_props(
            &props,
            Rect {
                row: 0.0,
                col: 0.0,
                width: 32.0,
                height: 8.0,
            },
        );
        let gesture = view
            .begin_gesture(4.0, 2.0, KeyModifiers::NONE)
            .expect("gesture");
        let Value::Map(map) = view
            .handle_pointer_drag(20.0, 2.0, Some(&gesture))
            .expect("selection action")
        else {
            panic!("expected action map");
        };
        assert_eq!(
            map.get("type").map(|value| value.borrow().clone()),
            Some(Value::Keyword("set-selection".to_string()))
        );
    }

    /// `:warp-markers` make the axis the clip's beats: the grid stays even
    /// and the audio stretches between the markers, so source times move
    /// onto the axis and actions bring theirs back.
    #[test]
    fn warp_markers_stretch_the_audio_onto_an_even_beat_axis() {
        let pair = |a: f64, b: f64| list_value_raw(vec![number_value(a), number_value(b)]);
        let props = HashMap::from([
            ("buffer".to_string(), sample_buffer_value()),
            ("view-start".to_string(), number_value(0.0)),
            ("view-duration".to_string(), number_value(1.5)),
            ("selection-start".to_string(), number_value(0.5)),
            ("selection-end".to_string(), number_value(1.0)),
            ("transients".to_string(), list_value_raw(vec![number_value(0.75)])),
            (
                "time-ruler".to_string(),
                map_value_raw(vec![
                    ("mode", keyword_value("tempo")),
                    ("bpm", number_value(120.0)),
                    ("origin", number_value(0.0)),
                ]),
            ),
            // The first half second plays two beats, the second one.
            ("warp-markers".to_string(), list_value_raw(vec![pair(0.0, 0.0), pair(0.5, 2.0), pair(1.0, 3.0)])),
        ]);
        let view = WaveformView::from_props(&props, Rect { row: 0.0, col: 0.0, width: 64.0, height: 8.0 });
        // At 0.5 s a beat: source 0.5 s is axis 1 s, 1 s is 1.5 s.
        assert_eq!(view.selection_range(), Some((1.0, 1.5)));
        assert_eq!(view.transients.as_deref(), Some(&[1.25][..]));
        let buffer = view.buffer.as_ref().expect("buffer");
        assert_eq!(view.axis_end(buffer), 1.5);
        let pieces = view.waveform_pieces(buffer);
        assert_eq!(pieces.len(), 2, "{pieces:?}");
        assert!((pieces[0].1 - 2.0 / 3.0).abs() < 1e-12 && pieces[0].3 == 0.5 && pieces[1].3 == 1.0, "{pieces:?}");
        // The grid is the plain beat grid.
        assert_eq!(view.time_viewport().snap_to_grid(1.24, view.time_ruler.as_ref()), 1.25);
        // An action's time comes back in source seconds.
        let Value::Map(action) = view.source_action(action_map(vec![
            ("type", keyword(":set-cursor")),
            ("time", Value::Number(1.25)),
        ])) else {
            panic!("map")
        };
        assert_eq!(*action["time"].borrow(), Value::Number(0.75));
    }

    /// A sample registered with its channel waveforms draws one lane per
    /// channel, top half left and bottom half right (Ableton); a mono one
    /// draws its mix across the body.
    #[test]
    fn a_stereo_sample_draws_a_lane_per_channel() {
        let key = "waveform-test-stereo-lanes.wav";
        let path = std::path::Path::new(key);
        let stereo: Vec<f32> = (0..4_096).flat_map(|n| [(n as f32 * 0.01).sin(), 0.5 * (n as f32 * 0.02).sin()]).collect();
        SampleBuffer::register_coarse(path, 48_000, 2, &stereo, 1);
        SampleBuffer::register_channels_from(path, 48_000, 2, &stereo, 1);
        let rect = Rect { row: 0.0, col: 0.0, width: 64.0, height: 8.0 };
        let draws = |buffer: &str| {
            let node = LayoutNode {
                widget_id: 1,
                stable_widget_id: None,
                subtree_root_id: None,
                parent_subtree_root_id: None,
                stable_key: None,
                widget_type: "waveform".to_string(),
                rect,
                props: HashMap::from([
                    ("buffer".to_string(), Value::String(buffer.to_string())),
                    ("view-start".to_string(), number_value(0.0)),
                    ("view-duration".to_string(), number_value(4_096.0 / 48_000.0)),
                    ("stereo-lanes".to_string(), Value::Bool(true)),
                ]),
                children: Vec::new(),
                focusable: false,
                animation: Default::default(),
            };
            build_primitives(&node, WidgetViewport::window(8.0, 16.0, 800.0, 600.0, 0.0))
                .into_iter()
                .filter_map(|p| match p {
                    GpuPrimitive::Waveform(w) => Some((w.sample_key, w.rect)),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        let lanes = draws(key);
        let keys: Vec<&str> = lanes.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(keys, [crate::audio::sample::channel_key(key, 0), crate::audio::sample::channel_key(key, 1)]);
        let (top, bottom) = (lanes[0].1, lanes[1].1);
        assert!(top.height > 0.0 && (top.height - bottom.height).abs() < 1e-6, "{top:?} {bottom:?}");
        assert!((bottom.row - (top.row + top.height) - WAVEFORM_LANE_GAP).abs() < 1e-5, "the lanes stack: {top:?} {bottom:?}");
        SampleBuffer::unregister(key);

        let mono = "waveform-test-mono-lane.wav";
        SampleBuffer::register_coarse(std::path::Path::new(mono), 48_000, 1, &stereo[..4_096], 1);
        let lane = draws(mono);
        assert_eq!(lane.len(), 1);
        assert!((lane[0].1.height - (top.height * 2.0 + WAVEFORM_LANE_GAP)).abs() < 1e-5, "the mix fills the body");
        SampleBuffer::unregister(mono);
    }

    /// The strip edits warp markers: handles sit at their beats, a
    /// double-click adds one where the warp puts it (on a nearby transient)
    /// or deletes one, a handle drag moves its beat on the grid, a Shift
    /// drag slides the audio under it, and Delete removes the selected one.
    #[test]
    fn the_strip_adds_moves_slides_and_deletes_warp_markers() {
        let pair = |a: f64, b: f64| list_value_raw(vec![number_value(a), number_value(b)]);
        let props = |selected: f64| {
            HashMap::from([
                ("buffer".to_string(), sample_buffer_value()),
                ("view-start".to_string(), number_value(0.0)),
                ("view-duration".to_string(), number_value(1.5)),
                ("transients".to_string(), list_value_raw(vec![number_value(0.75)])),
                ("snap-to-grid".to_string(), Value::Bool(true)),
                (
                    "time-ruler".to_string(),
                    map_value_raw(vec![
                        ("mode", keyword_value("tempo")),
                        ("bpm", number_value(120.0)),
                        ("origin", number_value(0.0)),
                    ]),
                ),
                ("warp-markers".to_string(), list_value_raw(vec![pair(0.0, 0.0), pair(0.5, 2.0), pair(1.0, 3.0)])),
                ("selected-warp-marker".to_string(), number_value(selected)),
            ])
        };
        let rect = Rect { row: 0.0, col: 0.0, width: 64.0, height: 8.0 };
        let view = WaveformView::from_props(&props(-1.0), rect);
        let node = LayoutNode {
            widget_id: 1,
            stable_widget_id: None,
            subtree_root_id: None,
            parent_subtree_root_id: None,
            stable_key: None,
            widget_type: "waveform".to_string(),
            rect,
            props: props(-1.0),
            children: Vec::new(),
            focusable: true,
            animation: Default::default(),
        };
        let strip = view.transient_strip().expect("strip");
        let row = strip.row + strip.height * 0.3;
        // Handles at beats 0, 2 and 3: axis 0, 1 and 1.5 s.
        assert_eq!(view.warp_handles.as_deref(), Some(&[0.0, 1.0, 1.5][..]));
        let x = |axis: f64| view.x_for_time(axis);
        assert!(matches!(view.hit_test(x(1.0), row), Some(HitRegion::WarpMarker { index: 1 })));
        let fields = |event: Option<WidgetEvent>| {
            let Some(WidgetEvent::Custom(Value::Map(map))) = event else { panic!("custom event") };
            map.iter().map(|(k, v)| (k.clone(), v.borrow().clone())).collect::<HashMap<_, _>>()
        };
        // A double-click near the transient at source 0.75 s (axis 1.25 s,
        // beat 2.5) adds a marker there.
        let add = fields(WaveformWidget.double_click_event(&node, x(1.25) + 0.3, row, KeyModifiers::NONE));
        assert_eq!(add["type"], Value::Keyword("add-warp-marker".into()));
        assert_eq!((add["time"].clone(), add["beat"].clone()), (Value::Number(0.75), Value::Number(2.5)));
        // On a handle, it deletes it.
        let delete = fields(WaveformWidget.double_click_event(&node, x(1.0), row, KeyModifiers::NONE));
        assert_eq!((delete["type"].clone(), delete["index"].clone()), (Value::Keyword("delete-warp-marker".into()), Value::Number(1.0)));
        // Dragging handle 1 lands its beat on the grid (sixteenths here).
        let gesture = view.begin_gesture(x(1.0), row, KeyModifiers::NONE).expect("gesture");
        let Value::Map(moved) = view.handle_pointer_drag(x(1.13), row, Some(&gesture)).expect("move") else { panic!() };
        assert_eq!(*moved["beat"].borrow(), Value::Number(2.25));
        // Shift slides the audio: dragging right brings earlier audio under
        // it, at the stretch around it (0.5 and 1 s of source per axis
        // second either side: 0.75 on average).
        let gesture = view.begin_gesture(x(1.0) + 0.1, row, KeyModifiers::SHIFT).expect("gesture");
        let Value::Map(slid) = view.handle_pointer_drag(x(1.0) + 0.1 + (x(1.2) - x(1.0)), row, Some(&gesture)).expect("slide")
        else {
            panic!()
        };
        let Value::Number(source) = *slid["source"].borrow() else { panic!() };
        assert!((source - 0.35).abs() < 1e-3, "{source}");
        // Delete removes the selected marker.
        let selected = WaveformView::from_props(&props(2.0), rect);
        let Value::Map(key) = selected
            .handle_key(WidgetKeyEvent { code: KeyCode::Backspace, modifiers: KeyModifiers::NONE })
            .expect("delete")
        else {
            panic!()
        };
        assert_eq!(*key["index"].borrow(), Value::Number(2.0));
    }

    /// `:snap-to-grid` lands a range drag on the tempo grid, counted from
    /// the ruler's origin; without it the drag stays where the pointer is.
    #[test]
    fn snap_to_grid_lands_drags_on_the_tempo_grid() {
        let view = |snap: bool| {
            let props = HashMap::from([
                ("buffer".to_string(), sample_buffer_value()),
                ("view-start".to_string(), number_value(0.0)),
                ("view-duration".to_string(), number_value(0.5)),
                ("snap-to-grid".to_string(), Value::Bool(snap)),
                ("grid-subdivide".to_string(), number_value(2.0)),
                (
                    "time-ruler".to_string(),
                    map_value_raw(vec![
                        ("mode", keyword_value("tempo")),
                        ("bpm", number_value(120.0)),
                        ("origin", number_value(0.03)),
                    ]),
                ),
            ]);
            WaveformView::from_props(&props, Rect { row: 0.0, col: 0.0, width: 64.0, height: 8.0 })
        };
        let range = |view: &WaveformView| {
            let gesture = view.begin_gesture(7.3, 2.0, KeyModifiers::NONE).expect("gesture");
            let Value::Map(map) = view.handle_pointer_drag(41.7, 2.0, Some(&gesture)).expect("action")
            else {
                panic!("expected action map");
            };
            let num = |key: &str| match map.get(key).map(|v| v.borrow().clone()) {
                Some(Value::Number(n)) => n,
                other => panic!("{key}: {other:?}"),
            };
            (num("start"), num("end"))
        };
        let snapped = view(true);
        let step = snapped.time_viewport().grid_step(snapped.time_ruler.as_ref());
        // 128 cells a second: a tempo grid keeps halving with the zoom, to
        // the first power-of-two step at least 3 cells wide (1/64 note,
        // 0.03125 s at 120 BPM), halved by grid-subdivide 2.
        assert!((step - 0.015625).abs() < 1e-9, "the grid follows the zoom: {step}");
        let (start, end) = range(&snapped);
        for t in [start, end] {
            let steps = (t - 0.03) / step;
            assert!((steps - steps.round()).abs() < 1e-9, "{t} is off the grid {step}");
        }
        let (free_start, _) = range(&view(false));
        let steps = (free_start - 0.03) / step;
        assert!((steps - steps.round()).abs() > 1e-6, "unsnapped stays free");
    }

    /// A deactivated marker is still drawn and still editable, but the chop
    /// around it runs to the next *active* boundary — that is what "longer
    /// chops at low sensitivity" means.
    #[test]
    fn deactivated_markers_are_played_through_by_the_selected_chop() {
        let props = HashMap::from([
            ("view-start".to_string(), number_value(0.0)),
            ("view-duration".to_string(), number_value(1.0)),
            (
                "slices".to_string(),
                list_value_raw(vec![
                    number_value(0.0),
                    number_value(0.25),
                    number_value(0.5),
                    number_value(0.75),
                ]),
            ),
            // 0.25 and 0.75 are deactivated by sensitivity.
            (
                "slice-active".to_string(),
                list_value_raw(vec![
                    number_value(1.0),
                    number_value(0.0),
                    number_value(1.0),
                    number_value(0.0),
                ]),
            ),
            ("active-slice".to_string(), number_value(1.0)),
        ]);
        let view = WaveformView::from_props(
            &props,
            Rect {
                row: 0.0,
                col: 0.0,
                width: 32.0,
                height: 8.0,
            },
        );
        assert!(view.slice_is_active(0) && !view.slice_is_active(1));
        // Selecting the deactivated marker at 0.25 highlights the real chop,
        // which starts at the active 0.0 and runs to the active 0.5.
        let (start, end) = view.active_slice_range().expect("selected chop");
        assert!((start - 0.0).abs() < 1e-9, "start {start}");
        assert!((end - 0.5).abs() < 1e-9, "end {end}");
    }

    /// The flag head renders above the waveform body, in the top inset. It is
    /// the obvious grab handle, so it must hit-test as the marker.
    #[test]
    fn slice_flag_head_above_the_waveform_body_is_grabbable() {
        let props = HashMap::from([
            ("view-start".to_string(), number_value(0.0)),
            ("view-duration".to_string(), number_value(1.0)),
            ("slice-select".to_string(), Value::Bool(true)),
            (
                "slices".to_string(),
                list_value_raw(vec![number_value(0.25), number_value(0.5)]),
            ),
        ]);
        let view = WaveformView::from_props(
            &props,
            Rect {
                row: 0.0,
                col: 0.0,
                width: 32.0,
                height: 8.0,
            },
        );
        let content = view.content_rect();
        let body = view.waveform_body_rect();
        assert!(
            content.row < body.row,
            "this test is meaningless without a top inset"
        );
        // Right at the tip of the flag, above the waveform body.
        let gesture = view
            .begin_gesture(16.0, content.row, KeyModifiers::NONE)
            .expect("the flag head must start a slice drag");
        let Value::Map(gesture_map) = &gesture else {
            panic!("expected gesture map");
        };
        assert_eq!(
            gesture_map.get("kind").map(|value| value.borrow().clone()),
            Some(Value::Keyword("drag-slice".to_string()))
        );
    }

    /// Slice mode retargets a body press to slice selection, but the flags
    /// themselves must stay draggable — that is the only way to edit a
    /// division.
    #[test]
    fn slice_select_mode_still_drags_slice_flags() {
        let props = HashMap::from([
            ("view-start".to_string(), number_value(0.0)),
            ("view-duration".to_string(), number_value(1.0)),
            ("slice-select".to_string(), Value::Bool(true)),
            (
                "slices".to_string(),
                list_value_raw(vec![number_value(0.25), number_value(0.5)]),
            ),
        ]);
        let view = WaveformView::from_props(
            &props,
            Rect {
                row: 0.0,
                col: 0.0,
                width: 32.0,
                height: 8.0,
            },
        );
        // The second slice sits at 0.5 -> column 16.
        let gesture = view
            .begin_gesture(16.0, 2.0, KeyModifiers::NONE)
            .expect("pressing a slice flag must start a drag gesture");
        let Value::Map(action) = view
            .handle_pointer_drag(20.0, 2.0, Some(&gesture))
            .expect("dragging a slice flag must emit a move action")
        else {
            panic!("expected action map");
        };
        assert_eq!(
            action.get("type").map(|value| value.borrow().clone()),
            Some(Value::Keyword("move-slice".to_string()))
        );

        // A press away from any flag selects instead, and starts no drag.
        assert!(
            view.begin_gesture(28.0, 2.0, KeyModifiers::NONE).is_none(),
            "the waveform body must not start a range drag in slice mode"
        );
        let Value::Map(action) = view
            .handle_pointer_down(28.0, 2.0, KeyModifiers::NONE)
            .expect("body press action")
        else {
            panic!("expected action map");
        };
        assert_eq!(
            action.get("type").map(|value| value.borrow().clone()),
            Some(Value::Keyword("select-slice".to_string()))
        );
    }

    #[test]
    fn shift_on_the_body_still_selects_a_range_outside_slice_mode() {
        let props = HashMap::from([
            ("view-start".to_string(), number_value(0.0)),
            ("view-duration".to_string(), number_value(1.0)),
            (
                "slices".to_string(),
                list_value_raw(vec![number_value(0.25), number_value(0.5)]),
            ),
        ]);
        let view = WaveformView::from_props(
            &props,
            Rect {
                row: 0.0,
                col: 0.0,
                width: 32.0,
                height: 8.0,
            },
        );

        // Classic mode has no markers to add to, and the host drops an `add`
        // it never asked for — so a shift-press here must stay a range gesture
        // rather than silently doing nothing.
        let Value::Map(gesture) = view
            .begin_gesture(24.0, 2.0, KeyModifiers::SHIFT)
            .expect("shift-press must start a range gesture in classic mode")
        else {
            panic!("expected gesture map");
        };
        assert_eq!(
            gesture.get("kind").map(|value| value.borrow().clone()),
            Some(Value::Keyword("select-range".to_string()))
        );

        let Value::Map(action) = view
            .handle_pointer_down(24.0, 2.0, KeyModifiers::SHIFT)
            .expect("shift-press action")
        else {
            panic!("expected action map");
        };
        assert_eq!(
            action.get("type").map(|value| value.borrow().clone()),
            Some(Value::Keyword("set-cursor".to_string()))
        );
    }

    #[test]
    fn delete_needs_an_explicitly_selected_slice_not_the_playhead() {
        let base = |active: Value| {
            HashMap::from([
                ("view-start".to_string(), number_value(0.0)),
                ("view-duration".to_string(), number_value(1.0)),
                ("slice-select".to_string(), Value::Bool(true)),
                ("playhead-time".to_string(), number_value(0.6)),
                ("active-slice".to_string(), active),
                (
                    "slices".to_string(),
                    list_value_raw(vec![number_value(0.25), number_value(0.5)]),
                ),
            ])
        };
        let rect = Rect {
            row: 0.0,
            col: 0.0,
            width: 32.0,
            height: 8.0,
        };
        let backspace = WidgetKeyEvent {
            code: KeyCode::Backspace,
            modifiers: KeyModifiers::NONE,
        };

        // `-1` is the panel's default: nothing picked. The playhead still
        // resolves a slice for *display*, and that must not become a delete
        // target — which marker dies would depend on where the transport was.
        let unpicked = base(number_value(-1.0));
        let view = WaveformView::from_props(&unpicked, rect);
        assert_eq!(
            view.active_slice,
            Some(1),
            "the playhead fallback still drives the display highlight"
        );
        assert!(
            view.handle_key(backspace).is_none(),
            "backspace with nothing picked must not delete a marker"
        );

        // An explicit pick deletes that slice, and only that slice.
        let picked = base(number_value(0.0));
        let view = WaveformView::from_props(&picked, rect);
        let Value::Map(action) = view.handle_key(backspace).expect("delete action") else {
            panic!("expected action map");
        };
        assert_eq!(
            action.get("type").map(|value| value.borrow().clone()),
            Some(Value::Keyword("delete-slice".to_string()))
        );
        assert_eq!(
            action.get("index").map(|value| value.borrow().clone()),
            Some(Value::Number(0.0))
        );
    }

    /// A 200-slice break on a 32-cell waveform: flags and dimmed markers
    /// would fuse into a solid bar, so both step down — and a hidden inactive
    /// marker must not keep stealing clicks from the body.
    #[test]
    fn dense_slices_drop_flags_and_hide_inactive_markers() {
        let view_for = |count: usize, active_every: usize| {
            let times = (0..count)
                .map(|i| number_value(i as f64 / count as f64))
                .collect::<Vec<_>>();
            let flags = (0..count)
                .map(|i| number_value(if i % active_every == 0 { 1.0 } else { 0.0 }))
                .collect::<Vec<_>>();
            let props = HashMap::from([
                ("view-start".to_string(), number_value(0.0)),
                ("view-duration".to_string(), number_value(1.0)),
                ("slice-select".to_string(), Value::Bool(true)),
                ("slices".to_string(), list_value_raw(times)),
                ("slice-active".to_string(), list_value_raw(flags)),
            ]);
            WaveformView::from_props(
                &props,
                Rect { row: 0.0, col: 0.0, width: 32.0, height: 8.0 },
            )
        };

        let sparse = view_for(8, 2).slice_lod();
        assert!(sparse.active_flags && sparse.show_inactive);
        assert_eq!(sparse.active_line_alpha, 1.0);

        let dense = view_for(200, 4);
        let lod = dense.slice_lod();
        assert!(!lod.active_flags, "50 flags in 32 cells overlap");
        assert!(!lod.show_inactive);
        assert!(lod.active_line_alpha < 1.0 && lod.active_line_alpha >= 0.35);
        // Marker 1 is inactive: once hidden it is not grabbable either.
        let x = dense.x_for_time(1.0 / 200.0);
        assert!(dense.slice_marker_hit_test(x).is_none_or(|(index, _)| index % 4 == 0));
        assert_eq!(dense.drawn_slices(&lod).count(), 50);
    }

    #[test]
    fn slice_markers_emit_add_move_and_delete_actions() {
        let props = HashMap::from([
            ("view-start".to_string(), number_value(0.0)),
            ("view-duration".to_string(), number_value(1.0)),
            ("slice-select".to_string(), Value::Bool(true)),
            (
                "slices".to_string(),
                list_value_raw(vec![number_value(0.25), number_value(0.5)]),
            ),
        ]);
        let view = WaveformView::from_props(
            &props,
            Rect {
                row: 0.0,
                col: 0.0,
                width: 32.0,
                height: 8.0,
            },
        );
        let action_type = |action: Value| {
            let Value::Map(action) = action else {
                panic!("expected action map");
            };
            action
                .get("type")
                .map(|value| value.borrow().clone())
                .expect("action type")
        };

        assert_eq!(
            action_type(
                view.handle_pointer_down(24.0, 2.0, KeyModifiers::SHIFT)
                    .expect("add action")
            ),
            Value::Keyword("add-slice".to_string())
        );
        assert_eq!(
            action_type(
                view.handle_pointer_down(8.0, 2.0, KeyModifiers::ALT)
                    .expect("delete action")
            ),
            Value::Keyword("delete-slice".to_string())
        );

        let gesture = view
            .begin_gesture(8.0, 2.0, KeyModifiers::NONE)
            .expect("slice drag gesture");
        assert_eq!(
            action_type(
                view.handle_pointer_drag(12.0, 2.0, Some(&gesture))
                    .expect("move action")
            ),
            Value::Keyword("move-slice".to_string())
        );
        assert_eq!(
            action_type(
                view.handle_pointer_up(12.0, 2.0, Some(&gesture))
                    .expect("end drag action")
            ),
            Value::Keyword("end-slice-drag".to_string())
        );
    }

    #[test]
    fn tui_render_draws_visible_waveform_cells() {
        let props = HashMap::from([
            ("buffer".to_string(), sample_buffer_value()),
            ("view-start".to_string(), number_value(0.0)),
            ("view-duration".to_string(), number_value(1.0)),
        ]);
        let mut buf = CellBuffer::new(40, 12);
        WAVEFORM_WIDGET.tui_render(
            &props,
            Rect {
                row: 0.0,
                col: 0.0,
                width: 40.0,
                height: 12.0,
            },
            &mut buf,
        );
        let has_waveform = buf
            .cells
            .iter()
            .flatten()
            .flatten()
            .any(|cell| cell.ch != ' ');
        assert!(
            has_waveform,
            "expected waveform stroke cells to be rendered"
        );
    }

    #[test]
    fn tui_render_highlights_the_active_slice_marker() {
        let props = HashMap::from([
            ("view-start".to_string(), number_value(0.0)),
            ("view-duration".to_string(), number_value(1.0)),
            (
                "slices".to_string(),
                list_value_raw(vec![number_value(0.25), number_value(0.75)]),
            ),
            ("active-slice".to_string(), number_value(1.0)),
            (
                "marker-color".to_string(),
                Value::Keyword("green".to_string()),
            ),
            (
                "active-marker-color".to_string(),
                Value::Keyword("purple".to_string()),
            ),
        ]);
        let mut buf = CellBuffer::new(40, 12);
        WAVEFORM_WIDGET.tui_render(
            &props,
            Rect {
                row: 0.0,
                col: 0.0,
                width: 40.0,
                height: 12.0,
            },
            &mut buf,
        );

        let marker_colors = buf
            .cells
            .iter()
            .flatten()
            .flatten()
            .filter(|cell| cell.ch == 'v')
            .map(|cell| cell.style.fg)
            .collect::<Vec<_>>();
        assert!(marker_colors.contains(&theme::GREEN()));
        assert!(marker_colors.contains(&theme::PURPLE()));
    }

    #[test]
    fn tui_render_uses_color_props_for_waveform_and_background() {
        let props = HashMap::from([
            ("buffer".to_string(), sample_buffer_value()),
            ("view-start".to_string(), number_value(0.0)),
            ("view-duration".to_string(), number_value(1.0)),
            (
                "waveform-color".to_string(),
                Value::Keyword("purple".to_string()),
            ),
            (
                "background-color".to_string(),
                Value::Keyword("status-bg".to_string()),
            ),
        ]);
        let mut buf = CellBuffer::new(40, 12);
        WAVEFORM_WIDGET.tui_render(
            &props,
            Rect {
                row: 0.0,
                col: 0.0,
                width: 40.0,
                height: 12.0,
            },
            &mut buf,
        );

        let has_custom_waveform = buf
            .cells
            .iter()
            .flatten()
            .flatten()
            .any(|cell| cell.ch == '|' && cell.style.fg == theme::PURPLE());
        let has_custom_background = buf
            .cells
            .iter()
            .flatten()
            .flatten()
            .any(|cell| cell.style.bg == Some(theme::STATUS_BG()));

        assert!(has_custom_waveform, "expected waveform color override");
        assert!(has_custom_background, "expected background color override");
    }

    /// `:marker-style :bar`: the strip under the ruler grabs the start and end
    /// at the bar's ends and slides the whole window from its middle; the
    /// waveform body never grabs loop start/end lines.
    #[test]
    fn bar_markers_grab_ends_and_slide_the_window() {
        let props = HashMap::from([
            ("view-start".to_string(), number_value(0.0)),
            ("view-duration".to_string(), number_value(4.0)),
            ("header-height".to_string(), number_value(0.5)),
            ("selection-start".to_string(), number_value(1.0)),
            ("selection-end".to_string(), number_value(3.0)),
            ("marker-selection".to_string(), Value::Bool(true)),
            ("marker-style".to_string(), Value::Keyword("bar".to_string())),
        ]);
        let view = WaveformView::from_props(
            &props,
            Rect { row: 0.0, col: 0.0, width: 40.0, height: 10.0 },
        );
        let strip = view.marker_bar_strip().expect("bar strip");
        let row = strip.row + strip.height / 2.0;
        let (start_x, end_x) = (view.x_for_time(1.0), view.x_for_time(3.0));
        assert!(matches!(view.hit_test(start_x + 0.1, row), Some(HitRegion::StartMarker)));
        assert!(matches!(view.hit_test(end_x - 0.1, row), Some(HitRegion::EndMarker)));
        assert!(matches!(view.hit_test((start_x + end_x) / 2.0, row), Some(HitRegion::SelectionBar)));
        let body = view.waveform_body_rect();
        assert!(body.row >= strip.row + strip.height, "the body starts below the strip");
        // Even directly on the loop start/end x-columns, the waveform body is content (never StartMarker/EndMarker).
        assert!(matches!(
            view.hit_test(start_x, body.row + 0.5),
            Some(HitRegion::Content { .. })
        ));
        assert!(matches!(
            view.hit_test(end_x, body.row + 0.5),
            Some(HitRegion::Content { .. })
        ));
        // Away from a line the body is content, not a flag.
        assert!(matches!(
            view.hit_test(start_x + 2.0, body.row + 0.2),
            Some(HitRegion::Content { .. })
        ));

        // Dragging the bar by one second slides both ends.
        let mid = (start_x + end_x) / 2.0;
        let gesture = view
            .begin_gesture(mid, row, KeyModifiers::empty())
            .expect("bar gesture");
        let one_second = view.x_for_time(2.0) - view.x_for_time(1.0);
        let action = view
            .handle_pointer_drag(mid + one_second, row, Some(&gesture))
            .expect("bar drag");
        let Value::Map(map) = action else { panic!("action map") };
        let number = |key: &str| match &*map[key].borrow() {
            Value::Number(n) => *n,
            other => panic!("{key}: {other:?}"),
        };
        assert!((number("start") - 2.0).abs() < 1e-3, "{}", number("start"));
        assert!((number("end") - 4.0).abs() < 1e-3, "{}", number("end"));

        // A drag across the body selects a range and leaves the markers.
        let body_row = body.row + body.height / 2.0;
        let from = view.x_for_time(0.5);
        let gesture = view
            .begin_gesture(from, body_row, KeyModifiers::empty())
            .expect("range gesture");
        let drag = view
            .handle_pointer_drag(view.x_for_time(1.5), body_row, Some(&gesture))
            .expect("range drag");
        let Value::Map(drag) = drag else { panic!("action map") };
        assert_eq!(*drag["type"].borrow(), Value::Keyword("set-range".to_string()));
        let up = view
            .handle_pointer_up(view.x_for_time(1.5), body_row, Some(&gesture))
            .expect("range release");
        let Value::Map(up) = up else { panic!("action map") };
        assert_eq!(*up["type"].borrow(), Value::Keyword("end-range".to_string()));
    }

    /// A clip view's playhead follows the song: the bound beat maps through
    /// the region onto source seconds, folding into a loop, and vanishes
    /// outside the region.
    #[test]
    fn playhead_beat_maps_through_the_region_and_its_loop() {
        let map = |loop_window: Option<(f64, f64)>| {
            let mut entries = vec![
                ("start", number_value(4.0)),
                ("end", number_value(12.0)),
                ("offset", number_value(1.0)),
                ("span", number_value(4.0)),
            ];
            if let Some((a, b)) = loop_window {
                entries.push(("loop-start", number_value(a)));
                entries.push(("loop-end", number_value(b)));
            }
            map_value_raw(entries)
        };
        let props = |beat: f64, loop_window| {
            HashMap::from([
                ("playhead-beat".to_string(), number_value(beat)),
                ("playhead-map".to_string(), map(loop_window)),
            ])
        };
        // Eight beats span four seconds: beat 6 is one second in.
        assert_eq!(mapped_playhead(&props(6.0, None), None), Some(2.0));
        assert_eq!(mapped_playhead(&props(3.0, None), None), None, "before the region");
        assert_eq!(mapped_playhead(&props(12.0, None), None), None, "past its end");
        // A one-second loop from 1 s: beat 8 is 3 s of playback -> 1 s again.
        assert_eq!(mapped_playhead(&props(8.0, Some((1.0, 2.0))), None), Some(1.0));
        // Warped at half an axis second per beat, the region starts at source
        // second 1, axis 2; two beats on is axis 3.
        let warp = [(0.0, 0.0), (1.0, 2.0), (3.0, 4.0)];
        assert_eq!(mapped_playhead(&props(6.0, None), Some((&warp, 0.5))), Some(3.0));
    }

    #[test]
    fn buffer_prop_accepts_string_registry_key() {
        let key = "test-converb-ir-buffer";
        let sample = crate::audio::sample::SampleBuffer::from_pcm(
            std::path::PathBuf::from(key),
            48_000,
            1,
            vec![0.0, 0.5, -0.5, 0.25, -0.25, 0.1, -0.1, 0.0],
        );
        crate::audio::sample::register_sample(sample);
        let parsed = parse_waveform_buffer(&Value::String(key.to_string()))
            .expect("bare string registry key should resolve registered SampleBuffer");
        assert_eq!(parsed.sample.sample_rate, 48_000);
        let mut rt = crate::runtime::Runtime::new();
        let res = rt.eval_str(
            r#"(waveform :buffer "test-converb-ir-buffer" :header-height 0 :sidebar-width 0 :width 20 :height 3)"#,
        );
        match res {
            Ok(Some(Value::Map(m))) => {
                assert_eq!(
                    *m.get("type").expect("widget type").borrow(),
                    Value::Keyword("waveform".to_string())
                );
            }
            other => panic!("expected waveform widget map with string :buffer, got {other:?}"),
        }
        crate::audio::sample::unregister_sample(key);
    }

    #[test]
    fn stamp_overlay_drags_inside_commits_outside_and_right_click_opens_context_menu() {
        let mut props = HashMap::new();
        props.insert("view-start".into(), Value::Number(0.0));
        props.insert("view-duration".into(), Value::Number(4.0));
        props.insert("header-height".into(), Value::Number(1.0));
        props.insert("marker-style".into(), keyword(":bar"));
        props.insert("marker-selection".into(), Value::Bool(true));
        props.insert("range-start".into(), Value::Number(1.0));
        props.insert("range-end".into(), Value::Number(2.0));
        props.insert(
            "stamp-overlay".into(),
            map_value(vec![
                ("start", Value::Number(1.0)),
                ("end", Value::Number(2.0)),
                ("gain", Value::Number(1.0)),
            ]),
        );
        let rect = Rect { row: 0.0, col: 0.0, width: 40.0, height: 10.0 };
        let view = WaveformView::from_props(&props, rect);
        // Dragging inside [1.0, 2.0] (cols 10..20) starts drag-stamp and emits :move-stamp.
        let gesture = view.begin_gesture(15.0, 5.0, KeyModifiers::empty()).expect("stamp gesture");
        let moved = view
            .handle_pointer_drag(25.0, 5.0, Some(&gesture))
            .expect("move-stamp");
        let moved = get_map(&moved).unwrap();
        assert_eq!(moved.get("type"), Some(&keyword(":move-stamp")));
        assert!((as_number(moved.get("time").unwrap()).unwrap() - 2.0).abs() < 1e-3);
        // Clicking outside [1.0, 2.0] (col 30 = 3.0s) commits the stamp.
        let commit = view
            .handle_pointer_down(30.0, 5.0, KeyModifiers::empty())
            .expect("commit-stamp");
        assert_eq!(get_map(&commit).unwrap().get("type"), Some(&keyword(":commit-stamp")));
        // Enter commits and Esc cancels while staging.
        let enter = view.handle_key(WidgetKeyEvent { code: KeyCode::Enter, modifiers: KeyModifiers::empty() }).unwrap();
        assert_eq!(get_map(&enter).unwrap().get("type"), Some(&keyword(":commit-stamp")));
        let esc = view.handle_key(WidgetKeyEvent { code: KeyCode::Esc, modifiers: KeyModifiers::empty() }).unwrap();
        assert_eq!(get_map(&esc).unwrap().get("type"), Some(&keyword(":cancel-stamp")));
        // Dragging right edge (col 20 = 2.0s) trims the end; left edge (col 10 = 1.0s) trims the start.
        let end_gesture = view.begin_gesture(20.0, 5.0, KeyModifiers::empty()).expect("stamp end gesture");
        let trimmed_end = view
            .handle_pointer_drag(16.0, 5.0, Some(&end_gesture))
            .expect("trim-stamp-end");
        let trimmed_end = get_map(&trimmed_end).unwrap();
        assert_eq!(trimmed_end.get("type"), Some(&keyword(":trim-stamp-end")));
        assert!((as_number(trimmed_end.get("time").unwrap()).unwrap() - 1.6).abs() < 1e-3);

        let start_gesture = view.begin_gesture(10.0, 5.0, KeyModifiers::empty()).expect("stamp start gesture");
        let trimmed_start = view
            .handle_pointer_drag(13.0, 5.0, Some(&start_gesture))
            .expect("trim-stamp-start");
        let trimmed_start = get_map(&trimmed_start).unwrap();
        assert_eq!(trimmed_start.get("type"), Some(&keyword(":trim-stamp-start")));
        assert!((as_number(trimmed_start.get("time").unwrap()).unwrap() - 1.3).abs() < 1e-3);

        // Right-click on the body emits :context-menu with :in-range true inside [1.0, 2.0].
        let menu = view.handle_right_click(15.0, 5.0).expect("context-menu");
        let map = get_map(&menu).unwrap();
        assert_eq!(map.get("type"), Some(&keyword(":context-menu")));
        assert_eq!(map.get("in-range"), Some(&Value::Bool(true)));
    }

    #[test]
    fn transient_snap_mode_snaps_to_nearest_onset_and_cmd_bypasses() {
        let mut props = HashMap::new();
        props.insert("view-start".into(), Value::Number(0.0));
        props.insert("view-duration".into(), Value::Number(4.0));
        props.insert("header-height".into(), Value::Number(1.0));
        props.insert("snap-mode".into(), keyword(":transients"));
        props.insert(
            "transients".into(),
            Value::List(vec![
                std::rc::Rc::new(std::cell::RefCell::new(Value::Number(1.23))),
                std::rc::Rc::new(std::cell::RefCell::new(Value::Number(2.75))),
            ]),
        );
        let rect = Rect { row: 0.0, col: 0.0, width: 40.0, height: 10.0 };
        let view = WaveformView::from_props(&props, rect);
        // Near 1.23s snaps right onto 1.23s; free=true leaves raw time.
        assert!((view.snap_with_free(1.27, false) - 1.23).abs() < 1e-6);
        assert!((view.snap_with_free(1.27, true) - 1.27).abs() < 1e-6);
    }

    #[test]
    fn gpu_waveform_primitive_selects_mip_level_from_physical_pixel_width() {
        let key = "test-waveform-mip-px-selection";
        let frames = 262_144usize;
        let sample_rate = 44_100u32;
        let pcm = vec![0.25f32; frames];
        crate::audio::sample::SampleBuffer::from_pcm(
            std::path::PathBuf::from(key),
            sample_rate,
            1,
            pcm,
        )
        .register();
        let duration = frames as f64 / sample_rate as f64;
        let mut props = HashMap::new();
        props.insert("buffer".into(), Value::String(key.to_string()));
        props.insert("view-start".into(), Value::Number(0.0));
        props.insert("view-duration".into(), Value::Number(duration));
        props.insert("header-height".into(), Value::Number(0.0));
        props.insert("sidebar-width".into(), Value::Number(0.0));
        let node = LayoutNode {
            widget_id: 1,
            stable_widget_id: None,
            subtree_root_id: None,
            parent_subtree_root_id: None,
            stable_key: None,
            widget_type: "waveform".to_string(),
            rect: Rect { row: 0.0, col: 0.0, width: 100.0, height: 8.0 },
            props,
            children: Vec::new(),
            focusable: false,
            animation: Default::default(),
        };
        let viewport = WidgetViewport::window(16.0, 32.0, 1600.0, 400.0, 0.0);
        let primitives = build_primitives(&node, viewport);
        let wf = primitives
            .iter()
            .find_map(|p| match p {
                GpuPrimitive::Waveform(w) => Some(w),
                _ => None,
            })
            .expect("waveform primitive");
        // 100 cells * 16 px/cell = 1600 px -> 262_144 / 1600 = 163.84 frames/px -> <= 81.92 spb -> 64.
        // Previously this divided by 100 cells and picked 1024 spb (16x too coarse).
        assert_eq!(wf.samples_per_bucket, 64);
        crate::audio::sample::unregister_sample(key);
    }

    #[test]
    fn grid_lines_snap_to_exact_one_screen_pixel_at_compact_cell_widths() {
        let mut props = HashMap::new();
        props.insert("view-start".into(), Value::Number(0.0));
        props.insert("view-duration".into(), Value::Number(3.73));
        props.insert("header-height".into(), Value::Number(1.0));
        props.insert("sidebar-width".into(), Value::Number(0.0));
        props.insert(
            "time-ruler".into(),
            map_value(vec![
                ("mode", keyword(":tempo")),
                ("bpm", Value::Number(120.0)),
                ("origin", Value::Number(0.0)),
            ]),
        );
        props.insert("grid-subdivide".into(), Value::Number(4.0));
        let node = LayoutNode {
            widget_id: 1,
            stable_widget_id: None,
            subtree_root_id: None,
            parent_subtree_root_id: None,
            stable_key: None,
            widget_type: "waveform".to_string(),
            rect: Rect { row: 0.0, col: 0.0, width: 120.0, height: 10.0 },
            props,
            children: Vec::new(),
            focusable: false,
            animation: Default::default(),
        };
        // cell_w = 7.0 px (where the old 0.125-cell width was 0.875 px and dropped out)
        let mut viewport = WidgetViewport::window(7.0, 14.0, 900.0, 200.0, 0.0);
        viewport.scroll_left = 0.37;
        let primitives = build_primitives(&node, viewport);
        let grid_quads: Vec<_> = primitives
            .iter()
            .filter_map(|p| match p {
                GpuPrimitive::Quad(q) if (q.height - 9.0).abs() < 1e-4 => Some(q),
                _ => None,
            })
            .collect();
        assert!(
            grid_quads.len() >= 16,
            "expected dense tempo grid lines, got {}",
            grid_quads.len()
        );
        for q in &grid_quads {
            let px_width = q.width * viewport.cell_w;
            assert!(
                (px_width - 1.0).abs() < 1e-4,
                "every grid line must be exactly 1.0 physical pixel wide, got {px_width}"
            );
            let screen_left_px = (q.x - viewport.scroll_left) * viewport.cell_w;
            assert!(
                (screen_left_px - screen_left_px.round()).abs() < 1e-4,
                "grid line left edge must snap to an integer pixel, got {screen_left_px}"
            );
        }
    }

    #[test]
    fn live_stamp_cut_range_splits_base_waveform_around_lifted_hole() {
        let pieces = exclude_source_range(vec![(0.0, 1.0, 0.0, 10.0)], 2.5, 5.0);
        assert_eq!(pieces.len(), 2, "expected left and right segments around hole: {pieces:?}");
        assert!((pieces[0].0 - 0.0).abs() < 1e-9 && (pieces[0].1 - 0.25).abs() < 1e-9);
        assert!((pieces[0].2 - 0.0).abs() < 1e-9 && (pieces[0].3 - 2.5).abs() < 1e-9);
        assert!((pieces[1].0 - 0.5).abs() < 1e-9 && (pieces[1].1 - 1.0).abs() < 1e-9);
        assert!((pieces[1].2 - 5.0).abs() < 1e-9 && (pieces[1].3 - 10.0).abs() < 1e-9);

        // Hole covering the entire view removes the base waveform cleanly.
        assert!(exclude_source_range(vec![(0.0, 1.0, 2.5, 5.0)], 2.0, 6.0).is_empty());
        // Hole outside the view leaves the piece untouched.
        assert_eq!(exclude_source_range(vec![(0.0, 1.0, 0.0, 2.0)], 5.0, 6.0), vec![(0.0, 1.0, 0.0, 2.0)]);
    }

    #[test]
    fn non_editable_slices_keep_default_cursor_and_exact_boundary_clicks() {
        let props = HashMap::from([
            ("view-start".to_string(), number_value(0.0)),
            ("view-duration".to_string(), number_value(10.0)),
            ("header-height".to_string(), number_value(0.0)),
            ("slice-select".to_string(), Value::Bool(true)),
            ("slices-editable".to_string(), Value::Bool(false)),
            (
                "slices".to_string(),
                list_value_raw(vec![number_value(0.0), number_value(5.0)]),
            ),
        ]);
        let rect = Rect { row: 0.0, col: 0.0, width: 20.0, height: 4.0 };
        let node = LayoutNode {
            widget_id: 1,
            stable_widget_id: None,
            subtree_root_id: None,
            parent_subtree_root_id: None,
            stable_key: None,
            widget_type: "waveform".to_string(),
            rect,
            props: props.clone(),
            children: Vec::new(),
            focusable: false,
            animation: Default::default(),
        };
        let view = WaveformView::from_props(&props, rect);
        // Hovering directly over slice 1's boundary (col 10.0) must NOT show EwResize.
        assert_eq!(WAVEFORM_WIDGET.cursor(&node, 10.0, 2.0), super::super::WidgetCursor::Default);
        // Clicking just left of slice 1's boundary (col 9.8, well within marker slop)
        // must select slice 0, not jump to the next slice.
        let action = view
            .handle_pointer_down(9.8, 2.0, KeyModifiers::NONE)
            .expect("select slice 0");
        let Value::Map(map) = action else {
            panic!("expected action map");
        };
        assert_eq!(*map["type"].borrow(), Value::Keyword("select-slice".to_string()));
        assert_eq!(*map["index"].borrow(), Value::Number(0.0));
    }
}
