use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use crossterm::event::{KeyCode, KeyModifiers, MouseButton, MouseEventKind};

use super::{
    CellBuffer, EventOutput, GpuPrimitive,
    GpuProportionalTextPrimitive, GpuQuadPrimitive,
    GpuRectPrimitive, MouseEventOutcome, WidgetDefinition, WidgetEvent, WidgetInstance,
    WidgetKeyEvent, WidgetViewport, ndc_bounds, resolve_named_color, stroke::ShadedMesh,
    styled_cell,
    time_view::{TimeRuler, TimeViewport},
};
use crate::layout::{Constraints, LayoutNode, MeasureCtx, Rect, Size, f64_to_f32, get_prop_num};
use crate::theme;
use crate::vm::Value;

pub(super) mod curve_lane;
mod fades;
mod loop_brace;

const ALIGNMENT_HELPER_BACKWARD_SNAP_PROXIMITY: f64 = 0.25;
const CURSOR_BLINK_PERIOD_SECS: f32 = 1.2;
/// The cursor pulses for this many whole periods after it last moved, then
/// rests on its base color so an idle timeline stops requesting frames.
const CURSOR_BLINK_PERIODS: f32 = 8.0;

pub struct TimelineWidget;

pub static TIMELINE_WIDGET: TimelineWidget = TimelineWidget;

pub(super) struct TimelineCursorMarkerWidget;

pub(super) static TIMELINE_CURSOR_MARKER_WIDGET: TimelineCursorMarkerWidget =
    TimelineCursorMarkerWidget;

const TIMELINE_CURSOR_MARKER_FRAGMENT_SHADER: super::ShaderSources = super::ShaderSources::both(r#"
fragment float4 widget_frag(WidgetVaryings in [[stage_in]])
{
    float2 instance_size_px = in.uniform_a.xy;
    float2 marker_size_px = in.uniform_a.zw;
    float padding_px = in.uniform_b.x;

    // Work in physical pixels so the edge transition remains one pixel wide
    // regardless of cell size or display scale.
    float2 p = in.uv * instance_size_px - float2(padding_px);
    float half_width = marker_size_px.x * 0.5;
    p.x -= half_width;

    float side_length = max(length(float2(marker_size_px.y, half_width)), 0.0001);
    float top_distance = p.y;
    float left_distance =
        (marker_size_px.y * (p.x + half_width) - half_width * p.y) / side_length;
    float right_distance =
        (marker_size_px.y * (half_width - p.x) - half_width * p.y) / side_length;
    float inside_distance = min(top_distance, min(left_distance, right_distance));

    float edge_width = max(fwidth(inside_distance), 0.75);
    float alpha = smoothstep(-edge_width * 0.5, edge_width * 0.5, inside_distance);
    if (alpha <= 0.001) {
        discard_fragment();
    }
    return float4(in.color_a.rgb, in.color_a.a * alpha);
}
"#, super::wgsl::TIMELINE_CURSOR_MARKER_FRAGMENT_SHADER);

#[derive(Clone)]
struct TimelineLane {
    _id: Value,
    label: Option<String>,
    sidebar_bg: Option<crate::backend::Color>,
    label_fg: Option<crate::backend::Color>,
    /// Piano sidebar: this lane is a black key. Read from the `sidebar-bg`
    /// keyword NAME (`:black`), not the resolved color — a light theme's
    /// `:black` and `:white` are both ink, so color equality cannot tell the
    /// two kinds of key apart.
    black_key: bool,
}

#[derive(Clone)]
struct TimelineItem {
    id: Value,
    lane: usize,
    start: f64,
    end: f64,
    selected: bool,
    label: Option<String>,
    color: Option<crate::backend::Color>,
    /// Rendering hint only (docs/arrangement-timeline-ui-spec.md 7): parsed
    /// so hosts can tag clips today; kinds gain distinct visuals as clip
    /// types diverge, so nothing consumes it yet.
    #[allow(dead_code)]
    kind: Option<TimelineItemKind>,
    content: Option<TimelineItemContent>,
    /// Sound-divergence indicator (takes spec §17.6): a small title-bar dot
    /// drawn when the clip's patch is not the track's scene-effective one.
    /// The color identifies the patch (§17.11 palette semantics); hosts pass
    /// `(r g b)` or `true` for the name-only gray fallback.
    sound_dot: Option<crate::backend::Color>,
    /// `:grow`: the item is still being recorded and its host-side end lags
    /// the record head (floored to a step), so the widget stretches it to the
    /// playhead at paint time ([`TimelineView::grow_items_to_playhead`]).
    grow: bool,
    /// Content `:cycle-beats`: the source cycle in beats rather than as a
    /// fraction of the item (`:cycle`), so the item's end can stay put while
    /// it grows. A recording's host-side end then never has to follow the
    /// record head, and the lane holding it never reruns on a head tick.
    cycle_beats: Option<f64>,
    /// `:fades` — an audio region's fade and crossfade handles
    /// ([`fades::ItemFades`]); `None` draws and offers none.
    fades: Option<fades::ItemFades>,
    /// `:dimmed`: a tinted item recedes into the lane (what it holds is not
    /// what plays).
    dimmed: bool,
}

/// What kind of clip an item represents (docs/arrangement-timeline-ui-spec.md
/// 7). Deliberately decoupled from `TimelineItemContent`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum TimelineItemKind {
    Midi,
    Audio,
    Scene,
}

/// Content drawn inside an item's rect. The widget stays dumb: dots and peak
/// buckets are pre-normalized by the host; no musical or audio-decoding
/// knowledge lives here. `cycle` is the fraction of the item span one
/// repetition covers relative to the item. Values below 1 repeat; values
/// above 1 mean the item shows only part of one cycle. `phase` is the source
/// position at the item's left edge (0..1), so trims preserve the notes'
/// absolute alignment instead of restarting or stretching the preview.
#[derive(Clone)]
enum TimelineItemContent {
    Dots {
        dots: Vec<TimelineDot>,
        cycle: f64,
        phase: f64,
        /// Whether the phase wraps around the source cycle when a live
        /// start-edge ghost shifts it (patterns loop; takes clamp at their
        /// beginning — `:wrap false`).
        wrap: bool,
    },
    Peaks(Vec<PeakBucket>),
    /// An audio region's waveform (docs/audio-tracks-spec.md §8.1): the item
    /// shows `span` seconds of a registered sample from `offset` on, drawn
    /// from the sample's peak pyramid, so no peak data crosses into Lisp.
    /// Audio plays at its native speed, so the window is in source seconds
    /// and simply maps onto the item's width.
    Waveform {
        sample: std::sync::Arc<crate::audio::sample::SampleBuffer>,
        /// The left and right channels' own waveforms when the sample is
        /// stereo (`SampleBuffer::register_channels`): a tall enough body
        /// draws them as two rows, as Ableton does.
        channels: Option<[std::sync::Arc<crate::audio::sample::SampleBuffer>; 2]>,
        offset: f64,
        span: f64,
        /// `[start, end)` source seconds a looping region repeats.
        loop_window: Option<(f64, f64)>,
        /// Linear amplitude multiplier (`1.0` = unity) for visual clip gain.
        gain: f32,
        /// Draw waveform mirrored left-to-right (non-destructive reverse).
        reversed: bool,
    },
    /// A rack-lane clip's ring summary (docs/arrangement-rack-lanes-spec.md
    /// §6, after Logic's Drum Machine Designer cells): one concentric ring
    /// per rack member, outermost first, each listing its hits as offsets
    /// (0..1 around the ring) in one member cycle. Drawn as a glyph at the
    /// start of each visible clip cycle; `cycle`/`phase` as for `Dots`.
    Rings {
        rings: Vec<Vec<f64>>,
        cycle: f64,
        phase: f64,
    },
    /// An automation curve over the item (a recorded scene push, epic
    /// eseq-vum0): `(offset, value)` points, both 0..1 relative to the item
    /// span and body height, sorted by offset. Linear between points; holds
    /// the first value before the first point and the last after the last.
    Curve(Vec<(f64, f64)>),
}

impl TimelineItemContent {
    /// `(cycle, phase, wrap)` of content that repeats along its item.
    fn cycle(&self) -> Option<(f64, f64, bool)> {
        match self {
            Self::Dots {
                cycle, phase, wrap, ..
            } => Some((*cycle, *phase, *wrap)),
            Self::Rings { cycle, phase, .. } => Some((*cycle, *phase, true)),
            // A looping waveform repeats like a pattern clip: one cycle is
            // its loop over the item's span, phased by where the item starts
            // inside the loop, so the clip draws a segment per repeat.
            Self::Waveform {
                offset,
                span,
                loop_window: Some((start, end)),
                ..
            } if *end > *start && *span > 0.0 => {
                let length = end - start;
                Some((length / span, ((offset - start) / length).rem_euclid(1.0), true))
            }
            Self::Peaks(_) | Self::Waveform { .. } | Self::Curve(_) => None,
        }
    }
}

#[derive(Clone, Copy)]
struct TimelineDot {
    /// 0.0..1.0 within one source-content cycle.
    offset: f64,
    /// 0.0..1.0 vertical placement within the item rect (1.0 = top).
    value: f64,
    /// Note length as a fraction of one source-content cycle, in the same
    /// normalized axis as `offset`
    /// (docs/arrangement-region-editing-spec.md 3.2). `0` (the default)
    /// draws the legacy point dot; anything larger draws a bar.
    width: f64,
}

/// One min/max amplitude bucket of a precomputed waveform peak cache
/// (docs/arrangement-timeline-ui-spec.md 7.2). Parsed now; rendering lands
/// with the audio-track asset pipeline (spec 3 non-goal), so the fields are
/// not read yet.
#[derive(Clone, Copy)]
#[allow(dead_code)]
struct PeakBucket {
    min: f32, // -1.0..1.0
    max: f32,
}

#[derive(Clone)]
struct TimelineSelectionRect {
    time_a: f64,
    time_b: f64,
    lane_a: usize,
    lane_b: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TimelineTool {
    Pointer,
    Draw,
    Erase,
    Marquee,
    Pan,
    Scrub,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SidebarStyle {
    Default,
    Piano,
}

#[derive(Clone)]
struct TimelineView {
    rect: Rect,
    /// Optional host-selected lane background. When absent, the timeline
    /// keeps its legacy per-lane defaults.
    background_color: Option<crate::backend::Color>,
    header_height: f32,
    /// Reserved empty strip at the bottom of the ruler header. Arrangement
    /// uses it as a transport-start marker gutter between loop chrome and
    /// scene content; zero preserves the historical compact header.
    header_bottom_gutter: f32,
    sidebar_width: f32,
    view_start: f64,
    view_duration: f64,
    zoom_min_duration: f64,
    zoom_max_duration: f64,
    /// `:grid-density` — asks the zoom-adaptive grid for a finer initial
    /// candidate. Crowded candidates are promoted to a readable aligned
    /// interval; the resolved interval drives both drawing and `:grid` snaps.
    grid_density: f64,
    /// `:fine-grid`: the zoomed-in grid density at every zoom.
    fine_grid: bool,
    /// `:grid-subdivide N` (1..8): N times the readable grid at every zoom
    /// (`TimeViewport::grid_subdivide`).
    grid_subdivide: f64,
    /// `:snap-subdivide N` (1..8): subdivides the drawn grid step by N for
    /// move and resize snapping without adding extra drawn gridlines (cursor
    /// clicks and double-click note insertion still snap to the visible drawn
    /// grid).
    snap_subdivide: f64,
    content_length: Option<f64>,
    /// `:content-start`: where the loop band starts (a pattern's loop start,
    /// clip-edit-target spec §5.2). Given, its edge drags like the end's
    /// (:resize-content-start); the time before it is shaded as outside.
    content_start: Option<f64>,
    content_length_min: f64,
    content_length_max: f64,
    /// `:selection-stretch true`: uses `:header-bottom-gutter` as an Ableton-style
    /// selection span row showing a cyan span bar and two draggable pentagon
    /// stretch markers whenever multiple items are selected.
    selection_stretch: bool,
    /// Dragging the loop band's BODY slides the loop window (clip-edit-target
    /// spec 5.1: band-body drag = slide window; today ≡ phase shift). Off by
    /// default; the piano roll opts in.
    band_slide: bool,
    /// Emit `:double-click-item` for a title-bar double-click (clip-edit
    /// target spec 4). Opt-in per instance: an instance that does not handle
    /// it (the scene lane) must NOT have the event consumed, or the second
    /// press would silently stop starting its drag gesture.
    double_click_items: bool,
    /// Loop-window overlay over the header band (clip-edit-target spec 5):
    /// a start marker at the source step under the clip's left edge…
    window_marker: Option<f64>,
    /// …the played window when the clip span is shorter than the source…
    window_span: Option<(f64, f64)>,
    /// …or a repeat-count badge when the span covers several passes.
    window_repeat: Option<f64>,
    time_ruler: Option<TimeRuler>,
    playhead_time: Option<f64>,
    cursor_time: Option<f64>,
    /// The piano-gutter key drawn held down (a host's audition), by lane.
    pressed_lane: Option<usize>,
    /// Cursor rendering is split so a composed timeline can put the marker
    /// on its ruler lane and the vertical line on a separate content lane.
    cursor_marker_visible: bool,
    cursor_line_visible: bool,
    /// `:cursor-blink true`: smoothly pulses the cursor between its base color
    /// and white over `CURSOR_BLINK_PERIOD_SECS` (never disappearing, resetting
    /// phase to the base color whenever the cursor moves).
    cursor_blink: bool,
    cursor_marker_scale: f32,
    cursor_marker_width_scale: f32,
    cursor_marker_height_scale: f32,
    cursor_color: crate::backend::Color,
    /// `:cursor-line-width` in design pixels: a lane cursor drawn as a bold
    /// line over everything in the lane (clip bodies, waveforms, fades), as
    /// Ableton's arrangement draws the paste position. 0 keeps the default
    /// hairline.
    cursor_line_px: f32,
    /// `:magnify-sensitivity`: pinch-zoom per magnification unit (1 stock).
    magnify_sensitivity: f64,
    item_color: crate::backend::Color,
    item_label_font_size: f32,
    item_label_color: crate::backend::Color,
    /// The ink drawn over an item body: note dots and ring-glyph ticks at
    /// full strength, ring guides faint.
    item_content_color: crate::backend::Color,
    /// `:item-tint`: items are tinted badges ([`item_tint`]) rather than
    /// flat fills of their color; the label and content colors are unused.
    item_tint: bool,
    /// `:item-tint-bright`: the tint swapped, a full-color fill with deep
    /// ink of the same hue.
    item_tint_bright: bool,
    loop_color: crate::backend::Color,
    loop_visible: bool,
    /// `:loop-brace`: the band row draws the loop brace instead of the
    /// content-length band (see `loop_brace`).
    loop_brace: Option<loop_brace::LoopBrace>,
    /// `:open-ended`: the time past `:content-length` is neither shaded nor
    /// a limit for item drags (the arrangement, where a clip landing past
    /// the song end extends the song).
    open_ended: bool,
    border_top_color: crate::backend::Color,
    border_bottom_color: crate::backend::Color,
    border_width: f32,
    sidebar_style: SidebarStyle,
    lane_scroll: f64,
    lane_height: Option<f32>,
    /// Corner radius of item fills, in CELLS so it scales with the UI zoom
    /// like every other timeline dimension. `0` — the default — keeps the
    /// square quads every host drew before; larger values round the clip
    /// (GarageBand-style).
    item_corner_radius: f32,
    /// Height (cells) of the Ableton-style clip title bar
    /// (docs/arrangement-region-editing-spec.md 3.1). `0` — the default and
    /// what the piano roll passes — reproduces the pre-title-bar behavior
    /// exactly: no title-bar zone, no start-edge handle, body drags move.
    title_bar_height: f32,
    /// Ableton-style collapsed lane: clips render as solid title-bar strips
    /// (label only, no inner MIDI/waveform/curve body or fade handles) while
    /// keeping title-bar move/trim/select/double-click interaction across the
    /// full clip height.
    collapsed: bool,
    scroll_viewport_height: Option<f32>,
    snap: f64,
    resize_snap: f64,
    resize_snap_to_grid: bool,
    /// `:marquee-snap :grid` — marquee spans are emitted quantized to the
    /// zoom-adaptive grid ladder, min down / max up
    /// (docs/arrangement-region-editing-spec.md 4.3), so a drag always selects
    /// whole grid cells. Default off: the piano roll keeps raw pointer times.
    marquee_snap_to_grid: bool,
    /// `:marquee-snap :item-start` — a marquee pressed on an item (its hover
    /// zone included) is anchored at that item's start rather than at the
    /// pointer, so a crop can begin exactly on a note.
    marquee_snap_to_item_start: bool,
    snap_floor: bool,
    resize_snap_floor: bool,
    min_duration: Option<f64>,
    create_duration: Option<f64>,
    move_alignment_helper: bool,
    /// `:move-snap-mode :mouse-delta` (`mouse_delta_move_start`).
    move_mouse_delta: bool,
    resize_alignment_helper: bool,
    /// `:resize-snap-mode :endpoint` — end-edge resizes quantize the note's
    /// END POINT to the active snap gridlines (never `start + k * grid`),
    /// avoiding instant snaps on click/jitter and respecting Cmd/Ctrl bypass.
    resize_snap_endpoint: bool,
    /// `:resize-direction-lock true` — an end-edge resize's first movement
    /// fixes its meaning for the whole gesture (`direction_locked_resize_end`).
    resize_direction_lock: bool,
    /// `:lane-center` — overrides `:lane-scroll`: the widget scrolls so this
    /// (fractional) lane sits mid-viewport, measured against its ACTUAL
    /// height, which the caller may not know (a remembered, draggable pane).
    lane_center: Option<f64>,
    smooth_scroll: bool,
    /// `:scroll-passthrough :vertical` — this instance owns no vertical
    /// scrolling: vertical-dominant wheel/touchpad deltas are declined so an
    /// enclosing scroll container can handle them, while horizontal deltas
    /// still pan the shared time axis.
    vertical_scroll_passthrough: bool,
    tool: TimelineTool,
    lanes: Vec<TimelineLane>,
    items: Vec<TimelineItem>,
    selection: Vec<Value>,
    selection_rect: Option<TimelineSelectionRect>,
    selection_rect_style: SelectionRectStyle,
}

/// How `:selection-rect` paints (`:selection-rect-style`).
#[derive(Clone, Copy, PartialEq, Eq)]
enum SelectionRectStyle {
    /// Default: a translucent blue wash with a bright outline — a marquee
    /// lassoing items, which is what the piano roll and the scene lane draw.
    Marquee,
    /// `:region` — Ableton's arrangement region
    /// (docs/arrangement-region-editing-spec.md 4.4): the selection LIGHTS the
    /// lane instead of shading over it. Empty lane background inside the span
    /// takes the selected-body colour, and every clip's BODY inside the span
    /// takes the same colour while its title bar keeps the clip colour, so the
    /// highlight reads as one continuous band across clips and gaps alike.
    Region,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct SelectionStretchSpan {
    bar_start: f64,
    bar_end: f64,
    left_marker: f64,
    right_marker: f64,
}

#[derive(Clone)]
enum HitRegion {
    Header,
    ContentLengthEnd,
    ContentLengthStart,
    LoopBrace(loop_brace::BracePart),
    StretchMarker {
        edge: HoverEdge,
    },
    Sidebar {
        lane: usize,
    },
    Background {
        time: f64,
    },
    ItemBody {
        item: TimelineItem,
    },
    ItemEdgeEnd {
        item: TimelineItem,
    },
    /// Title-bar zones, only produced when `title-bar-height > 0`
    /// (docs/arrangement-region-editing-spec.md 3.1).
    ItemTitleBar {
        item: TimelineItem,
    },
    ItemEdgeStart {
        item: TimelineItem,
    },
}

/// Which edge the pointer is over. Both are grabbable on a title-barred
/// clip, so the highlight has to say WHICH one — with narrow handles and
/// abutting clips, "some edge here" is exactly the ambiguity that made
/// resizing feel like a coin flip.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum HoverEdge {
    Start,
    End,
}

thread_local! {
    static TIMELINE_PLACEMENT: RefCell<Option<(u64, f64)>> = const { RefCell::new(None) };
    static TIMELINE_HOVER_EDGE: RefCell<Option<(u64, Value, HoverEdge)>> =
        const { RefCell::new(None) };
    static TIMELINE_HOVER_STRETCH: RefCell<Option<(u64, HoverEdge)>> =
        const { RefCell::new(None) };
    /// `(cursor_time_bits, phase_origin_seconds)` per widget id so moving the
    /// cursor immediately restarts the blink cycle in the visible state.
    static TIMELINE_CURSOR_BLINK: RefCell<HashMap<u64, (u64, f32)>> =
        RefCell::new(HashMap::new());
    /// The item with fades under the pointer (its handles show) and the
    /// handle under it, if any.
    static TIMELINE_HOVER_FADE: RefCell<Option<(u64, Value, Option<fades::FadeHandle>)>> =
        const { RefCell::new(None) };
}

fn set_timeline_hover_fade(widget_id: u64, hover: Option<(Value, Option<fades::FadeHandle>)>) {
    TIMELINE_HOVER_FADE.with(|state| {
        let mut state = state.borrow_mut();
        let next = hover.map(|(id, handle)| (widget_id, id, handle));
        if *state != next {
            *state = next;
            super::bump_widget_state_generation();
        }
    });
}

/// `Some(handle under the pointer)` while `item_id` of `widget_id` is
/// hovered.
fn timeline_hover_fade_for(widget_id: u64, item_id: &Value) -> Option<Option<fades::FadeHandle>> {
    TIMELINE_HOVER_FADE.with(|state| {
        state.borrow().as_ref().and_then(|(hover_widget_id, hover_item_id, handle)| {
            (*hover_widget_id == widget_id && hover_item_id == item_id).then_some(*handle)
        })
    })
}

fn set_timeline_hover_edge(widget_id: u64, hover: Option<(Value, HoverEdge)>) {
    TIMELINE_HOVER_EDGE.with(|state| {
        let mut state = state.borrow_mut();
        let next = hover.map(|(id, edge)| (widget_id, id, edge));
        if *state != next {
            *state = next;
            super::bump_widget_state_generation();
        }
    });
}

fn timeline_hover_edge_for(widget_id: u64, item_id: &Value) -> Option<HoverEdge> {
    TIMELINE_HOVER_EDGE.with(|state| {
        state
            .borrow()
            .as_ref()
            .and_then(|(hover_widget_id, hover_item_id, edge)| {
                (*hover_widget_id == widget_id && hover_item_id == item_id).then_some(*edge)
            })
    })
}

fn set_timeline_hover_stretch(widget_id: u64, hover: Option<HoverEdge>) {
    TIMELINE_HOVER_STRETCH.with(|state| {
        let mut state = state.borrow_mut();
        let next = hover.map(|edge| (widget_id, edge));
        if *state != next {
            *state = next;
            super::bump_widget_state_generation();
        }
    });
}

fn timeline_hover_stretch_for(widget_id: u64, edge: HoverEdge) -> bool {
    TIMELINE_HOVER_STRETCH.with(|state| {
        state
            .borrow()
            .is_some_and(|(hover_widget_id, hover_edge)| hover_widget_id == widget_id && hover_edge == edge)
    })
}

/// Whether `widget_id`'s cursor at `cursor_time` is still inside its blink
/// window. A new or moved cursor starts its window here, so a timeline that
/// never paints (culled, hidden) still stops requesting frames.
fn cursor_blink_active(widget_id: u64, cursor_time: f64) -> bool {
    let now = crate::widget_render::sdf_widget::current_sdf_time_seconds();
    let time_bits = (cursor_time + 0.0).to_bits();
    TIMELINE_CURSOR_BLINK.with(|state| {
        let mut state = state.borrow_mut();
        let entry = state.entry(widget_id).or_insert((time_bits, now));
        if entry.0 != time_bits {
            *entry = (time_bits, now);
        }
        now - entry.1 < CURSOR_BLINK_PERIODS * CURSOR_BLINK_PERIOD_SECS
    })
}

fn cursor_blink_color(
    widget_id: u64,
    cursor_time: f64,
    now_seconds: f32,
    base: crate::backend::Color,
) -> crate::backend::Color {
    let time_bits = (cursor_time + 0.0).to_bits();
    let origin = TIMELINE_CURSOR_BLINK.with(|state| {
        let mut state = state.borrow_mut();
        match state.get_mut(&widget_id) {
            Some((last_bits, origin)) if *last_bits == time_bits => {
                if now_seconds < *origin {
                    *origin = now_seconds;
                }
                *origin
            }
            _ => {
                state.insert(widget_id, (time_bits, now_seconds));
                now_seconds
            }
        }
    });
    let elapsed = (now_seconds - origin).max(0.0);
    if elapsed >= CURSOR_BLINK_PERIODS * CURSOR_BLINK_PERIOD_SECS {
        return base;
    }
    let phase = (elapsed / CURSOR_BLINK_PERIOD_SECS) * std::f32::consts::TAU;
    let mix = (0.5 - 0.5 * phase.cos()).clamp(0.0, 1.0);
    crate::backend::Color {
        r: base.r + (1.0 - base.r) * mix,
        g: base.g + (1.0 - base.g) * mix,
        b: base.b + (1.0 - base.b) * mix,
        a: base.a,
    }
}

fn normalized_corner_radius(rect: Rect, viewport: WidgetViewport, radius_px: f32) -> f32 {
    if radius_px <= 0.0 {
        return 0.001;
    }
    let px_h = (rect.height * viewport.cell_h).max(1.0);
    ((radius_px * 2.0) / px_h).clamp(0.001, 0.5)
}

fn push_rounded_rect(
    primitives: &mut Vec<GpuPrimitive>,
    rect: Rect,
    color: crate::backend::Color,
    viewport: WidgetViewport,
    radius_px: f32,
) {
    let (ndc_min, ndc_max) = ndc_bounds(rect, viewport);
    let px_w = rect.width * viewport.cell_w;
    let px_h = rect.height * viewport.cell_h;
    primitives.push(GpuPrimitive::WidgetInstance {
        widget_type: "box".to_string(),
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
            color_a: color.to_rgba(),
            color_b: [0.0; 4],
            color_c: [0.0; 4],
            color_d: [0.0; 4],
            corner_radius: normalized_corner_radius(rect, viewport, radius_px),
            pixel_aspect: if px_h > 0.0 { px_w / px_h } else { 1.0 },
        },
        is_background: false,
    });
}

fn push_cursor_marker(
    primitives: &mut Vec<GpuPrimitive>,
    center_x: f32,
    top: f32,
    width: f32,
    height: f32,
    color: crate::backend::Color,
    viewport: WidgetViewport,
) {
    const ANTIALIAS_PADDING_PX: f32 = 1.0;

    // Align the triangle's bounds to physical pixels. The marker may shift by
    // at most half a pixel, which is preferable to a different diagonal
    // rasterization pattern at otherwise equivalent timeline positions.
    let marker_width_px = (width * viewport.cell_w).round().max(1.0);
    let marker_height_px = (height * viewport.cell_h).round().max(1.0);
    let marker_left_px = (center_x * viewport.cell_w - marker_width_px * 0.5).round();
    let marker_top_px = (top * viewport.cell_h).round();
    let instance_width_px = marker_width_px + ANTIALIAS_PADDING_PX * 2.0;
    let instance_height_px = marker_height_px + ANTIALIAS_PADDING_PX * 2.0;
    let rect = Rect {
        row: (marker_top_px - ANTIALIAS_PADDING_PX) / viewport.cell_h,
        col: (marker_left_px - ANTIALIAS_PADDING_PX) / viewport.cell_w,
        width: instance_width_px / viewport.cell_w,
        height: instance_height_px / viewport.cell_h,
    };
    let (ndc_min, ndc_max) = ndc_bounds(rect, viewport);
    primitives.push(GpuPrimitive::WidgetInstance {
        widget_type: "timeline-cursor-marker".to_string(),
        instance: WidgetInstance {
            ndc_min,
            ndc_max,
            value_t: 0.0,
            orientation: 0.0,
            itime: viewport.time_seconds,
            uniform_a: [
                instance_width_px,
                instance_height_px,
                marker_width_px,
                marker_height_px,
            ],
            uniform_b: [ANTIALIAS_PADDING_PX, 0.0, 0.0, 0.0],
            uniform_c: [0.0; 4],
            uniform_d: [0.0; 4],
            color_a: color.to_rgba(),
            color_b: [0.0; 4],
            color_c: [0.0; 4],
            color_d: [0.0; 4],
            corner_radius: 0.0,
            pixel_aspect: instance_width_px / instance_height_px,
        },
        is_background: false,
    });
}

impl WidgetDefinition for TimelineCursorMarkerWidget {
    fn names(&self) -> &'static [&'static str] {
        &["timeline-cursor-marker"]
    }

    fn doc(&self) -> &'static str {
        "Internal: the playhead/cursor marker shape the timeline draws on its ruler; not \
meant to be placed by hand (use timeline's :cursor-time)."
    }

    fn measure(
        &self,
        _node: &Value,
        _children: &[&Value],
        _constraints: Constraints,
        _ctx: &MeasureCtx<'_>,
        _measure_child: &mut dyn FnMut(&Value, Constraints) -> Option<Size>,
    ) -> Option<Size> {
        Some(Size {
            width: 1.0,
            height: 1.0,
        })
    }

    fn fragment_shader(
        &self,
        _widget_type: &str,
        backend: super::ShaderBackend,
    ) -> Option<&'static str> {
        TIMELINE_CURSOR_MARKER_FRAGMENT_SHADER.source(backend)
    }
}

impl WidgetDefinition for TimelineWidget {
    fn names(&self) -> &'static [&'static str] {
        &["timeline"]
    }

    fn doc(&self) -> &'static str {
        "A horizontal clip/note editor over time, the engine of the piano roll and the \
arrangement: lanes stacked vertically, items (clips or notes) placed on them, \
a ruler header, playhead and cursor. Time is in steps. :lanes is a list of maps \
{:id :label :sidebar-bg :label-fg} (one lane by default; :sidebar-width shows \
the labels, :sidebar-style :piano draws keys). :items is a list of maps {:id \
:lane (index) :start :end :label :color :selected} with optional :content \
({:dots ({:offset :value :width}) :cycle :phase} note previews, {:rings ...}, \
{:sample registry-key :offset seconds :span seconds [:loop-start :loop-end]} an audio \
waveform, {:curve ({:offset :value})} an automation curve, both 0..1). The visible window is :view-start/:view-duration (default 0/16, \
zoom clamped to :zoom-min-duration..:zoom-max-duration); bind them to reactive \
fields to scroll several lanes together. :playhead-time and :cursor-time draw \
lines; :time-ruler (dict :mode :bars-beats :beats-per-bar 4 [:steps-per-beat 4]: a step axis) or :seconds labels \
(:mode :tempo :origin T :bpm N grids a seconds axis on that tempo from T) \
the header (:header-height, default 1). :content-length draws a draggable loop \
end. :tool is :pointer (default), :draw, :erase, :marquee, :pan or :scrub; :snap \
is the step grid (:snap-mode :floor, :resize-snap :grid, :move-snap-mode \
:alignment-helper, :resize-direction-lock true: an end resize dragged left first \
shrinks unsnapped, right first only grows by whole grid steps). :lane-center \
overrides :lane-scroll, centering that lane in the widget's real height; \
:zoom-lanes and lane-moving :scroll-view carry the :lane-scroll actually shown. The widget is stateless: every gesture and key calls \
:on-action with ONE map whose :type says what happened, e.g. :select (:ids \
:mode :time), :set-cursor (:time), :create-item/:finish-create-item (:lane \
:start :end), :move-items-absolute (:ids :anchor-id :start :lane) then \
:finish-move-items, :resize-item-absolute (:id :ids :edge :time :duration) then \
:finish-resize-items, :resize-content-length (:length), :resize-content-start (:start; \
with :content-start, the loop band's draggable start edge), :marquee-select (:time-a \
:time-b :lane-a :lane-b), :delete-items (:ids), :delete-range (:time-a :time-b, \
Backspace with no items selected but a :selection-rect-style :region rect), :scroll-view (:view-start \
:delta-time :delta-lanes), :zoom-view (:anchor-time :factor), :zoom-lanes, \
:nudge-selection (:ids :delta-time :delta-lane), :copy-items, :paste-items \
(:time), :split-items (:ids :time, Cmd+E at the cursor), :set-tool (:tool), :clear-selection, :double-click-item (with \
:double-click-items true); the host updates :items in response. While \
:placement-active is 1 a ghost of :placement-item follows the pointer and a \
click sends :place-item (:time), Esc :cancel-placement. With \
:focusable true it takes arrows, Backspace, Cmd+C/V/A/E, Esc and p/d/e tool keys. \
Example: (timeline :width :fill :height 10 :lanes lanes :items notes :snap 1 \
:view-start #'view.start :view-duration #'view.duration :on-action (lambda \
(a) (on-roll-action a)))"
    }

    fn completion_props(&self) -> &'static [&'static str] {
        &[
            "lanes", "items", "on-action", "view-start", "view-duration", "zoom-min-duration",
            "zoom-max-duration", "playhead-time", "cursor-time", "pressed-lane", "time-ruler", "header-height",
            "header-bottom-gutter", "sidebar-width", "sidebar-style", "tool", "snap", "snap-mode",
            "resize-snap", "resize-snap-mode", "resize-direction-lock", "move-snap-mode", "marquee-snap", "min-duration",
            "create-duration", "grid-density", "grid-subdivide", "snap-subdivide", "fine-grid", "content-length", "content-start", "content-length-min",
            "content-length-max", "selection", "selection-rect", "selection-rect-style", "selection-stretch",
            "double-click-items", "band-slide", "window-marker", "window-span", "window-repeat",
            "lane-scroll", "lane-center", "lane-height", "scroll-viewport-height", "scroll-mode",
            "scroll-passthrough", "title-bar-height", "collapsed", "item-corner-radius", "item-color",
            "item-label-color", "item-label-font-size", "item-content-color", "item-tint", "item-tint-bright", "loop-color",
            "loop-visible", "loop-brace", "loop-brace-style", "loop-start", "loop-end", "loop-on",
            "open-ended", "cursor-color", "cursor-marker-visible", "cursor-line-visible", "cursor-blink",
            "cursor-marker-scale", "cursor-marker-width-scale", "cursor-marker-height-scale",
            "background-color", "border-top-color", "border-bottom-color", "border-width",
            "placement-active", "placement-item", "drop-ghost-start", "drop-ghost-end",
            "drop-ghost-lane", "drop-ghost-color", "drop-ghost-sample",
            "drop-ghost-seconds", "drop-ghost-generation", "on-drag-over", "lane-key", "cursor-lane", "selected-id",
            "selected-lane", "bound-id", "bound-lane", "ghost-kind", "ghost-id", "ghost-time",
            "ghost-lane-a", "ghost-lane-b", "ghost-region-a", "ghost-region-b", "region-a",
            "region-b", "region-on", "region-lane-a", "region-lane-b", "focusable", "width",
            "height",
        ]
    }

    fn size_affecting_props(&self) -> &'static [&'static str] {
        &["width", "height", "header-height", "sidebar-width"]
    }

    fn bindable_props(&self) -> &'static [&'static str] {
        &[
            "playhead-time",
            "cursor-time",
            // A held piano key repaints only the gutter.
            "pressed-lane",
            "background-color",
            "border-width",
            "item-label-font-size",
            "item-label-color",
            "item-content-color",
            // Shared arrangement time axis: scroll/zoom repaint every lane
            // without rerunning any effect (UI_PERFORMANCE_TUNING.md).
            "view-start",
            "view-duration",
            "content-length",
            "content-start",
            // Live gesture ghost for THIS lane's items (move/resize/region
            // move) and the live/committed region highlight — per-lane float
            // channels so one drag tick dirties only the affected widgets.
            "ghost-kind",
            "ghost-id",
            "ghost-time",
            "ghost-region-a",
            "ghost-region-b",
            "region-a",
            "region-b",
            "region-on",
            "selected-id",
            "bound-id",
            "placement-active",
            // Lane ownership (see `lane_owns`): every lane binds the same
            // view-state slots and draws a channel only while it owns it.
            "lane-key",
            "cursor-lane",
            "selected-lane",
            "bound-lane",
            "ghost-lane-a",
            "ghost-lane-b",
            "region-lane-a",
            "region-lane-b",
            // The loop brace (`loop_brace`), live while it is dragged.
            "loop-start",
            "loop-end",
            "loop-on",
            // A dragged sample's landing preview (`drop_ghost_item`).
            "drop-ghost-start",
            "drop-ghost-end",
            "drop-ghost-lane",
            "drop-ghost-sample",
            "drop-ghost-seconds",
            // Bumped as the preview decodes, so the waveform fills in.
            "drop-ghost-generation",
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
            .unwrap_or(8.0)
            .max(1.0);
        Some(Size { width, height })
    }

    fn tui_render(&self, props: &HashMap<String, Value>, rect: Rect, buf: &mut CellBuffer) {
        let view = TimelineView::from_props(props, rect);
        let content = view.content_rect();
        if content.width == 0.0 || content.height == 0.0 {
            return;
        }

        for row_offset in 0..(rect.height.round() as u16) {
            let row = rect.row.round() as u16 + row_offset;
            for col_offset in 0..(rect.width.round() as u16) {
                let col = rect.col.round() as u16 + col_offset;
                buf.set(
                    row,
                    col,
                    styled_cell(
                        ' ',
                        theme::FG(),
                        Some(view.background_color.unwrap_or(theme::BG())),
                    ),
                );
            }
        }

        if view.header_height > 0.0 {
            let header_row = rect.row.round() as u16;
            for col_offset in 0..(rect.width.round() as u16) {
                let col = rect.col.round() as u16 + col_offset;
                buf.set(
                    header_row,
                    col,
                    styled_cell(' ', theme::FG(), Some(theme::TIMELINE_RULER_BG())),
                );
            }
            for (absolute_col, is_major) in view.grid_columns() {
                if header_row < (rect.row + rect.height).round() as u16 {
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
                            Some(theme::TIMELINE_RULER_BG()),
                        ),
                    );
                }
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
                        styled_cell(ch, theme::FG(), Some(theme::TIMELINE_RULER_BG())),
                    );
                }
            }
        }

        for row_offset in 0..(content.height.round() as u16) {
            let row = content.row.round() as u16 + row_offset;
            for col_offset in 0..(content.width.round() as u16) {
                let col = content.col.round() as u16 + col_offset;
                let lane = view.lane_at_row(row as f32);
                let bg = view.background_color.unwrap_or_else(|| {
                    if lane % 2 == 0 {
                        theme::BLACK()
                    } else {
                        theme::BG()
                    }
                });
                buf.set(row, col, styled_cell(' ', theme::FG(), Some(bg)));
            }
        }

        for (col, is_major) in view.grid_columns() {
            for row_offset in 0..(content.height.round() as u16) {
                let row = content.row.round() as u16 + row_offset;
                buf.set(
                    row,
                    col,
                    styled_cell(
                        '|',
                        if is_major {
                            theme::BRIGHT_BLACK()
                        } else {
                            theme::TIMELINE_GRID_MINOR()
                        },
                        None,
                    ),
                );
            }
        }

        if let Some(playhead_col) = view.playhead_col() {
            if view.header_height > 0.0 && rect.row < rect.row + rect.height {
                buf.set(
                    rect.row.round() as u16,
                    playhead_col,
                    styled_cell('|', theme::YELLOW(), Some(theme::TIMELINE_RULER_BG())),
                );
            }
            for row_offset in 0..(content.height.round() as u16) {
                let row = content.row.round() as u16 + row_offset;
                buf.set(row, playhead_col, styled_cell('|', theme::YELLOW(), None));
            }
        }

        if let Some(cursor_col) = view.cursor_col() {
            if view.cursor_marker_visible && content.height > 0.0 {
                let marker_row = view.cursor_marker_top(1.0).round() as u16;
                buf.set(
                    marker_row,
                    cursor_col,
                    styled_cell('▼', view.cursor_color, None),
                );
            }
            if view.cursor_line_visible {
                let line_start = usize::from(view.cursor_marker_visible);
                for row_offset in line_start..content.height.round() as usize {
                    let row = content.row.round() as u16 + row_offset as u16;
                    buf.set(row, cursor_col, styled_cell('|', view.cursor_color, None));
                }
            }
        }

        for (lane_index, lane) in view.lanes.iter().enumerate() {
            let Some((row_start, row_end)) = view.visible_lane_rows(lane_index) else {
                continue;
            };
            if view.sidebar_width > 0.0 {
                let sidebar_bg = lane.sidebar_bg.unwrap_or(theme::BLACK());
                let label_fg = lane.label_fg.unwrap_or(theme::FG());
                for row in row_start..row_end {
                    for col_offset in 0..(view.sidebar_width.round() as u16) {
                        let col = rect.col.round() as u16 + col_offset;
                        buf.set(row, col, styled_cell(' ', label_fg, Some(sidebar_bg)));
                    }
                }
                let label = lane.label.as_deref().unwrap_or("");
                for (idx, ch) in label.chars().take(view.sidebar_width as usize).enumerate() {
                    let col = rect.col.round() as u16 + idx as u16;
                    if row_start < (rect.row + rect.height).round() as u16 {
                        buf.set(row_start, col, styled_cell(ch, label_fg, Some(sidebar_bg)));
                    }
                }
                for row in row_start..row_end {
                    let divider_col = rect.col.round() as u16
                        + (view.sidebar_width - 1.0).max(0.0).round() as u16;
                    if divider_col < (rect.col + rect.width).round() as u16 {
                        buf.set(
                            row,
                            divider_col,
                            styled_cell('│', theme::BRIGHT_BLACK(), Some(sidebar_bg)),
                        );
                    }
                }
            }
        }

        for item in &view.items {
            let Some(item_rect) = view.item_rect(item) else {
                continue;
            };
            let item_color = if view.item_selected(item) {
                theme::PURPLE()
            } else {
                item.color.unwrap_or(theme::WHITE())
            };
            for row_offset in 0..(item_rect.height.round() as u16) {
                let row = item_rect.row.round() as u16 + row_offset;
                for col_offset in 0..(item_rect.width.round() as u16) {
                    let col = item_rect.col.round() as u16 + col_offset;
                    buf.set(row, col, styled_cell(' ', item_color, Some(item_color)));
                }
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
        let view = TimelineView::from_node(node);
        if get_num(&node.props, "placement-active", 0.0) > 0.0 {
            return Some(action_map(vec![("kind", keyword(":placement"))]));
        }
        let local_row = super::scroll::event_content_row(local_row);
        // Shift+click on a clip adds it to (or drops it from) the selection;
        // it moves nothing.
        if modifiers.contains(KeyModifiers::SHIFT) && view.shift_toggle_target(local_col, local_row).is_some() {
            return None;
        }
        view.begin_gesture_with_modifiers(local_col, local_row, modifiers)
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
        let view = TimelineView::from_node(node);
        let placing = get_num(&node.props, "placement-active", 0.0) > 0.0;
        if placing {
            let time = view.snap_time(view.time_at_col(local_col)).max(0.0);
            match mouse_kind {
                MouseEventKind::Moved => {
                    TIMELINE_PLACEMENT.with(|state| {
                        let next = Some((node.widget_id, time));
                        if *state.borrow() != next {
                            *state.borrow_mut() = next;
                            super::bump_widget_state_generation();
                        }
                    });
                    return MouseEventOutcome::Consume;
                }
                MouseEventKind::Down(MouseButton::Left)
                | MouseEventKind::Drag(MouseButton::Left) => return MouseEventOutcome::Consume,
                MouseEventKind::Up(MouseButton::Left) => {
                    return MouseEventOutcome::Dispatch(WidgetEvent::Custom(action_map(vec![
                        ("type", keyword(":place-item")),
                        ("time", Value::Number(time)),
                    ])));
                }
                _ => {}
            }
        }
        match mouse_kind {
            MouseEventKind::Moved => {
                let fade_hit = fades::hit(&view, local_col, local_row);
                let hit = view.hit_test(local_col, local_row);
                let hovered_edge = match (&fade_hit, &hit) {
                    (Some(_), _) => None,
                    (None, Some(HitRegion::ItemEdgeEnd { item })) => Some((item.id.clone(), HoverEdge::End)),
                    (None, Some(HitRegion::ItemEdgeStart { item })) => Some((item.id.clone(), HoverEdge::Start)),
                    _ => None,
                };
                let hovered_stretch = match (&fade_hit, &hit) {
                    (None, Some(HitRegion::StretchMarker { edge })) => Some(*edge),
                    _ => None,
                };
                set_timeline_hover_edge(node.widget_id, hovered_edge);
                set_timeline_hover_stretch(node.widget_id, hovered_stretch);
                let hovered_fade = match (fade_hit, hit) {
                    (Some((item, spot, _)), _) => Some((item.id, Some(spot.handle))),
                    (
                        None,
                        Some(
                            HitRegion::ItemBody { item }
                            | HitRegion::ItemTitleBar { item }
                            | HitRegion::ItemEdgeEnd { item }
                            | HitRegion::ItemEdgeStart { item },
                        ),
                    ) if item.fades.is_some() => Some((item.id, None)),
                    _ => None,
                };
                set_timeline_hover_fade(node.widget_id, hovered_fade);
                MouseEventOutcome::Consume
            }
            MouseEventKind::Down(MouseButton::Left) => {
                // Opt+Cmd (or Opt+Ctrl) on a waveform item starts a slip drag
                // instead of clearing selection or starting a marquee.
                if view.slip_target(local_col, local_row, modifiers).is_some() {
                    return MouseEventOutcome::Consume;
                }
                view.shift_toggle_target(local_col, local_row)
                    .filter(|_| modifiers.contains(KeyModifiers::SHIFT))
                    .map(|item| view.select_action(item.id, ":toggle", local_col))
                    .or_else(|| view.handle_pointer_down(local_col, local_row))
                    .map(WidgetEvent::Custom)
                    .map(MouseEventOutcome::Dispatch)
                    .unwrap_or(MouseEventOutcome::Consume)
            }
            MouseEventKind::Drag(MouseButton::Left) => view
                .handle_pointer_drag_with_modifiers(local_col, local_row, gesture, modifiers)
                .map(WidgetEvent::Custom)
                .map(MouseEventOutcome::Dispatch)
                .unwrap_or(MouseEventOutcome::Consume),
            MouseEventKind::ScrollUp
            | MouseEventKind::ScrollDown
            | MouseEventKind::ScrollLeft
            | MouseEventKind::ScrollRight => view
                .handle_scroll(mouse_kind, local_col, local_row)
                .map(WidgetEvent::Custom)
                .map(MouseEventOutcome::Dispatch)
                .unwrap_or(MouseEventOutcome::Consume),
            MouseEventKind::Up(MouseButton::Left) => view
                .handle_pointer_up_with_modifiers(local_col, local_row, gesture, modifiers)
                .map(WidgetEvent::Custom)
                .map(MouseEventOutcome::Dispatch)
                .unwrap_or(MouseEventOutcome::Consume),
            _ => MouseEventOutcome::Consume,
        }
    }

    fn cursor(&self, node: &LayoutNode, local_col: f32, local_row: f32) -> super::WidgetCursor {
        if get_num(&node.props, "placement-active", 0.0) > 0.0 {
            return super::WidgetCursor::DragCopy;
        }
        let view = TimelineView::from_node(node);
        let local_row = super::scroll::event_content_row(local_row);
        if let Some((_, spot, _)) = fades::hit(&view, local_col, local_row) {
            return if spot.handle.is_curve() {
                super::WidgetCursor::NsResize
            } else {
                super::WidgetCursor::EwResize
            };
        }
        match view.hit_test(local_col, local_row) {
            Some(HitRegion::ItemEdgeEnd { .. })
            | Some(HitRegion::ItemEdgeStart { .. })
            | Some(HitRegion::StretchMarker { .. })
            | Some(HitRegion::ContentLengthEnd)
            | Some(HitRegion::ContentLengthStart)
            | Some(HitRegion::LoopBrace(loop_brace::BracePart::Start | loop_brace::BracePart::End)) => {
                super::WidgetCursor::EwResize
            }
            Some(HitRegion::ItemTitleBar { .. }) | Some(HitRegion::LoopBrace(_)) => {
                super::WidgetCursor::Grab
            }
            _ => super::WidgetCursor::Default,
        }
    }

    fn captures_drag(&self) -> bool {
        true
    }

    fn key_event(&self, node: &LayoutNode, key: WidgetKeyEvent) -> Option<WidgetEvent> {
        if key.code == KeyCode::Esc && get_num(&node.props, "placement-active", 0.0) > 0.0 {
            return Some(WidgetEvent::Custom(action_map(vec![
                ("type", keyword(":cancel-placement")),
            ])));
        }
        let view = TimelineView::from_node(node);
        view.handle_key(key).map(WidgetEvent::Custom)
    }

    fn double_click_event(
        &self,
        node: &LayoutNode,
        local_col: f32,
        local_row: f32,
        _modifiers: KeyModifiers,
    ) -> Option<WidgetEvent> {
        if get_num(&node.props, "placement-active", 0.0) > 0.0 {
            return None;
        }
        let view = TimelineView::from_node(node);
        view.handle_double_click(local_col, super::scroll::event_content_row(local_row))
            .map(WidgetEvent::Custom)
    }

    fn magnify_event(
        &self,
        node: &LayoutNode,
        local_col: f32,
        local_row: f32,
        delta: f64,
    ) -> Option<WidgetEvent> {
        let view = TimelineView::from_node(node);
        view.handle_magnify(local_col, super::scroll::event_content_row(local_row), delta)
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
        let view = TimelineView::from_node(node);
        view.handle_touchpad_scroll(local_col, super::scroll::event_content_row(local_row), delta_x, delta_y)
            .map(WidgetEvent::Custom)
    }

    fn captures_scroll_gesture(&self, node: &LayoutNode) -> bool {
        // Pass-through instances let declined (vertical) gestures bubble to
        // the enclosing scroll container instead of swallowing them.
        !vertical_scroll_passthrough(&node.props)
    }

    fn build_primitives(
        &self,
        _widget_type: &str,
        node: &LayoutNode,
        viewport: super::WidgetViewport,
    ) -> Vec<GpuPrimitive> {
        build_primitives(node, viewport)
    }

    /// A piano gutter animates its key press and release; a blinking cursor
    /// keeps animation frames active while visible.
    fn wants_animation_frames(&self, node: &LayoutNode) -> bool {
        let cursor_blinks = node.props.get("cursor-blink").and_then(as_bool).unwrap_or(false)
            && node
                .props
                .get("cursor-time")
                .and_then(as_number)
                .is_some_and(|time| time >= 0.0 && cursor_blink_active(node.widget_id, time));
        cursor_blinks
            || (get_sidebar_style(&node.props) == SidebarStyle::Piano
                && super::piano_keyboard::piano_animation_active(
                    node.widget_id,
                    crate::widget_render::sdf_widget::current_sdf_time_seconds(),
                ))
    }

    fn animation_frame_policy(&self) -> super::AnimationFramePolicy {
        super::AnimationFramePolicy::RuntimeState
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
}

/// Test accessor for a laid-out timeline's grid: `(grid step, grid line xs,
/// ruler labels)`. Hosts compose several timeline instances over one shared
/// time axis (the arrangement's ruler lane plus one lane per track), and every
/// one of them must land on the SAME grid — it is what both the drawn lines
/// and `:grid` snapping quantize to. This exists so a test can assert that
/// across instances, which no public render output makes checkable.
pub fn debug_grid(node: &LayoutNode) -> (f64, Vec<f32>, Vec<(f32, String)>) {
    let view = TimelineView::from_node(node);
    let vp = view.time_viewport();
    (
        view.alignment_helper_grid_step(),
        vp.metal_grid_lines(view.time_ruler.as_ref())
            .into_iter()
            .map(|(x, _)| x)
            .collect(),
        vp.metal_time_ruler_labels(view.time_ruler.as_ref()),
    )
}

/// `view.view_start` moved to the nearest whole device pixel of scroll.
/// Solid quads rasterize hard-edged, so a thin grid line or clip gap at a
/// fractional x covers 2 pixels on one frame and 3 on the next: while the
/// view scrolls, every thin vertical shimmers. Scrolling by whole pixels
/// keeps each edge's sub-pixel phase fixed, so shapes translate unchanged.
/// Only the drawing snaps: hit-testing still reads the exact `view-start`.
fn pixel_snapped_view_start(view: &TimelineView, cell_w: f32) -> f64 {
    let pixels = view.content_rect().width as f64 * cell_w as f64;
    let pixels_per_time = pixels / view.view_duration;
    if !(pixels_per_time.is_finite() && pixels_per_time > 0.0) {
        return view.view_start;
    }
    (view.view_start * pixels_per_time).round() / pixels_per_time
}

/// The host's drop preview (`:drop-ghost-start`..`:drop-ghost-end` on lane
/// `:drop-ghost-lane`, tinted `:drop-ghost-color`), drawn as a translucent
/// item only while a drag hovers this timeline as its drop target.
fn drop_ghost_item(node: &LayoutNode, fallback: crate::backend::Color) -> Option<TimelineItem> {
    if !super::drop_target_hovered(node.widget_id)
        || !lane_owns(&node.props, "drop-ghost-lane", "drop-ghost-lane")
    {
        return None;
    }
    let start = get_num(&node.props, "drop-ghost-start", f64::NAN);
    let end = get_num(&node.props, "drop-ghost-end", f64::NAN);
    if !(start.is_finite() && end > start) {
        return None;
    }
    let mut fields = vec![
        ("id", Value::Number(-1.0)),
        ("lane", Value::Number(0.0)),
        ("start", Value::Number(start)),
        ("end", Value::Number(end)),
    ];
    if let Some(color) = node.props.get("drop-ghost-color") {
        fields.push(("color", color.clone()));
    }
    // `:drop-ghost-sample` names a drag preview the host is decoding
    // (`audio::sample::drag_preview_key`); its waveform spans
    // `:drop-ghost-seconds` and draws as much as has decoded.
    let preview = get_num(&node.props, "drop-ghost-sample", -1.0);
    let seconds = get_num(&node.props, "drop-ghost-seconds", 0.0);
    if preview >= 0.0 && seconds > 0.0 {
        fields.push((
            "content",
            map_value(vec![
                (
                    "sample",
                    Value::String(crate::audio::sample::drag_preview_key(preview as u64)),
                ),
                ("offset", Value::Number(0.0)),
                ("span", Value::Number(seconds)),
            ]),
        ));
    }
    let mut preview = item_from_value(map_value(fields))?;
    preview.color = Some(ghost_tint(preview.color.unwrap_or(fallback)));
    Some(preview)
}

/// One item map parsed as `:items` parses each.
fn item_from_value(item: Value) -> Option<TimelineItem> {
    get_items(&HashMap::from([("items".to_string(), list_value(vec![item]))])).into_iter().next()
}

const SIDEBAR_LABEL_INSET: f32 = 0.12;
const SIDEBAR_LABEL_FONT_SIZE: f32 = 10.5;

/// A lane label cut to the sidebar's width with an ellipsis, so a long name
/// stops at the gutter's edge instead of running under the lane's items.
fn sidebar_label_fitted(label: &str, max_width: f32, cell_w: f32) -> String {
    let width = |text: &str| super::dropdown::render_text_width_cells(text, SIDEBAR_LABEL_FONT_SIZE, cell_w);
    if label.is_empty() || width(label) <= max_width {
        return label.to_string();
    }
    let budget = max_width - width("…");
    let kept = super::dropdown::truncate_text_to_width(label, budget, SIDEBAR_LABEL_FONT_SIZE, cell_w);
    let kept = kept.trim_end();
    if kept.is_empty() { String::new() } else { format!("{kept}…") }
}

/// A preview item's see-through tint.
fn ghost_tint(color: crate::backend::Color) -> crate::backend::Color {
    crate::backend::Color { a: 0.5, ..color }
}

fn build_primitives(
    node: &LayoutNode,
    viewport: super::WidgetViewport,
) -> Vec<GpuPrimitive> {
    if !matches!(node.widget_type.as_str(), "timeline" | "curve-lane") {
        return Vec::new();
    }

    let rect = node.rect;
    let mut view = TimelineView::from_node(node);
    if get_num(&node.props, "placement-active", 0.0) > 0.0
        && super::pointer_hovered(node.widget_id)
    {
        let time = TIMELINE_PLACEMENT.with(|state| state.borrow()
            .filter(|(id, _)| *id == node.widget_id).map(|(_, time)| time));
        if let (Some(time), Some(item)) = (time, node.props.get("placement-item")) {
            if let Some(mut preview) = item_from_value(item.clone()) {
                let duration = preview.end - preview.start;
                preview.start = time;
                preview.end = time + duration;
                let overlaps = view.items.iter().any(|item|
                    item.end > preview.start && item.start < preview.end);
                preview.color = Some(ghost_tint(if overlaps {
                    crate::backend::Color::from_hex(0xee, 0x55, 0x55)
                } else {
                    preview.color.unwrap_or(view.item_color)
                }));
                view.items.push(preview);
            }
        }
    }
    if let Some(preview) = drop_ghost_item(node, view.item_color) {
        view.items.push(preview);
    }
    view.view_start = pixel_snapped_view_start(&view, viewport.cell_w);
    let content = view.content_rect();
    let lane_color = view.background_color.unwrap_or(theme::BUFFER_BG());
    let mut primitives = Vec::new();

    if view.header_height > 0.0 {
        let header_chrome_height = (view.header_height - view.header_bottom_gutter).max(0.0);
        // The brace's row, kept while the brace scrolls out of view so the
        // ruler ticks keep their height.
        let brace_row = view
            .loop_brace
            .filter(|_| header_chrome_height > 0.2)
            .and_then(|_| view.loop_band_rows())
            .map(|(top, bottom)| (top, bottom - top));
        let loop_band = if header_chrome_height > 0.2 && view.loop_brace.is_none() {
            view.loop_band_rect().map(|(x, width)| {
                let y = rect.row + (header_chrome_height * 0.55).min(header_chrome_height - 0.18);
                let bottom_inset = 0.08_f32.min(header_chrome_height * 0.12);
                let height = (header_chrome_height - (y - rect.row) - bottom_inset).max(0.12);
                (x, y, width, height)
            })
        } else {
            None
        };
        primitives.push(GpuPrimitive::Rect(GpuRectPrimitive {
            rect: Rect {
                row: rect.row,
                col: rect.col,
                width: rect.width,
                height: view.header_height,
            },
            color: theme::TIMELINE_RULER_BG(),
        }));
        if let Some((x, y, width, height)) = loop_band {
            primitives.push(GpuPrimitive::Quad(GpuQuadPrimitive {
                x,
                y,
                width,
                height,
                color: crate::backend::Color {
                    a: 0.16,
                    ..view.loop_color
                },
            }));
        }
        let label_font_size = 10.5_f32;
        // Cap height of the label glyphs in framebuffer pixels; the text
        // primitive centers its glyphs in the row it is given, so the cap
        // spans `center ± cap/2`.
        let cap_rows = super::with_render_text_measurer(|m| m.cap_height_px(label_font_size))
            .unwrap_or(viewport.cell_h * 0.5)
            / viewport.cell_h.max(1.0);
        let px_rows = 1.0 / viewport.cell_h.max(1.0);
        // The bar tick stands on the loop band (or the chrome bottom when
        // there is none), Ableton-style. On a tall header the label sits
        // just above the band too, so the tick reads as label-height rather
        // than running up the whole row.
        let tick_bottom = loop_band
            .map(|(_, y, _, _)| y)
            .or(brace_row.map(|(y, _)| y))
            .unwrap_or(rect.row + header_chrome_height);
        let label_row = if header_chrome_height >= 1.6 {
            (tick_bottom - 0.5 - cap_rows * 0.5 - 3.0 * px_rows).max(rect.row)
        } else {
            rect.row + 0.06
        };
        let label_center = label_row + 0.5;
        let tick_top = (label_center - cap_rows * 0.5 - 3.0 * px_rows).max(rect.row + 0.04);
        let tick_height = (tick_bottom - tick_top).max(0.0);
        let ruler_labels = view.metal_time_ruler_labels();
        if tick_height > 0.0 {
            for (x, is_major) in view.metal_grid_lines() {
                let has_label = ruler_labels.iter().any(|(lx, _)| (*lx - x).abs() < 0.01);
                if is_major || has_label {
                    let (tx, tw) = viewport.snap_vline(x, 1.0);
                    primitives.push(GpuPrimitive::Quad(GpuQuadPrimitive {
                        x: tx,
                        y: tick_top,
                        width: tw,
                        height: tick_height,
                        color: theme::TIMELINE_RULER_FG(),
                    }));
                } else {
                    let (tx, tw) = viewport.snap_vline(x, 1.0);
                    let (ty, th) = viewport.snap_hline(
                        tick_bottom - 0.16,
                        (0.12 * viewport.cell_h).round().max(1.0),
                    );
                    primitives.push(GpuPrimitive::Quad(GpuQuadPrimitive {
                        x: tx,
                        y: ty,
                        width: tw,
                        height: th,
                        color: theme::BRIGHT_BLACK(),
                    }));
                }
            }
        }
        for (x, label) in ruler_labels {
            let label_col = x + 0.36;
            let label_width = label.chars().count() as f32 * 0.58 + 0.28;
            primitives.push(GpuPrimitive::Rect(GpuRectPrimitive {
                rect: Rect {
                    row: label_row - 0.04,
                    col: label_col - 0.10,
                    width: label_width,
                    height: 0.86,
                },
                color: theme::TIMELINE_RULER_BG(),
            }));
            primitives.push(GpuPrimitive::ProportionalText(
                GpuProportionalTextPrimitive {
                    row: label_row,
                    col: label_col,
                    align_width: 0.0,
                    h_align: 0.0,
                    text: label,
                    font_size: 10.5,
                    scale: 1.0,
                    fg: theme::TIMELINE_RULER_FG(),
                    bg: theme::TIMELINE_RULER_BG(),
                    face: crate::ui::glyph_atlas::TextFace::Regular,
                    fade_width: 0.0,
                },
            ));
        }
        if let (Some(brace), Some(row)) = (view.loop_brace, brace_row) {
            loop_brace::push_loop_brace(&mut primitives, &view, brace, row, viewport);
        }
        // Loop-window overlay (clip-edit-target spec 5): the played window
        // and its start marker over the band (or over the brace), or a
        // repeat-count badge when the clip span covers several passes.
        if let Some((y, height)) = loop_band
            .map(|(_, y, _, height)| (y, height))
            .or(brace_row.filter(|_| view.loop_brace.is_some()))
        {
            // Over the brace's bar (in loop-color) the overlay needs its
            // own color.
            let overlay_color = if view.loop_brace.is_some() {
                theme::TIMELINE_RULER_FG()
            } else {
                view.loop_color
            };
            let content_len = view.content_length.unwrap_or(0.0);
            let view_end = view.view_start + view.view_duration;
            let mut band_segment = |seg_start: f64, seg_end: f64, alpha: f32| {
                let seg_start = seg_start.max(view.view_start).max(0.0);
                let seg_end = seg_end.min(content_len).min(view_end);
                if seg_end <= seg_start {
                    return;
                }
                let x0 = view.x_for_time(seg_start).max(content.col);
                let x1 = view.x_for_time(seg_end).min(content.col + content.width);
                if x1 <= x0 {
                    return;
                }
                primitives.push(GpuPrimitive::Quad(GpuQuadPrimitive {
                    x: x0,
                    y,
                    width: x1 - x0,
                    height,
                    color: crate::backend::Color {
                        a: alpha,
                        ..overlay_color
                    },
                }));
            };
            if let Some((span_start, span_end)) = view.window_span {
                // The window may wrap past the source end (the phase offset
                // slid it): draw the tail from 0.
                band_segment(span_start, span_end.min(content_len), 0.34);
                if span_end > content_len {
                    // ...back to the loop's start (`:content-start`).
                    let wrap = view.content_start.unwrap_or(0.0);
                    band_segment(wrap, wrap + span_end - content_len, 0.34);
                }
            }
            if let Some(marker) = view.window_marker {
                if marker >= view.view_start && marker < view_end && marker < content_len {
                    let x = view.x_for_time(marker);
                    if x >= content.col && x <= content.col + content.width {
                        primitives.push(GpuPrimitive::Quad(GpuQuadPrimitive {
                            x: x - 0.09,
                            y,
                            width: 0.18,
                            height,
                            color: crate::backend::Color {
                                a: 1.0,
                                ..overlay_color
                            },
                        }));
                    }
                }
            }
            if let Some(repeat) = view.window_repeat {
                let text = format!("×{}", repeat.round() as i64);
                let band_end = view
                    .x_for_time(content_len.min(view_end))
                    .min(content.col + content.width);
                primitives.push(GpuPrimitive::ProportionalText(
                    GpuProportionalTextPrimitive {
                        row: y + (height - 0.86).max(0.0) * 0.5,
                        col: (band_end - text.chars().count() as f32 * 0.62 - 0.3).max(content.col),
                        align_width: 0.0,
                        h_align: 0.0,
                        text,
                        font_size: 10.0,
                        scale: 1.0,
                        fg: theme::TIMELINE_RULER_FG(),
                        bg: theme::TIMELINE_RULER_BG(),
                        face: crate::ui::glyph_atlas::TextFace::Regular,
                        fade_width: 0.0,
                    },
                ));
            }
        }
        if let Some((x, y, width, height)) = loop_band {
            let border_color = crate::backend::Color {
                a: 0.95,
                ..view.loop_color
            };
            let h = (1.0 / viewport.cell_h).min(height);
            let v = (1.0 / viewport.cell_w).min(width);
            primitives.push(GpuPrimitive::Quad(GpuQuadPrimitive {
                x,
                y,
                width,
                height: h,
                color: border_color,
            }));
            primitives.push(GpuPrimitive::Quad(GpuQuadPrimitive {
                x,
                y: y + height - h,
                width,
                height: h,
                color: border_color,
            }));
            primitives.push(GpuPrimitive::Quad(GpuQuadPrimitive {
                x,
                y,
                width: v,
                height,
                color: border_color,
            }));
            primitives.push(GpuPrimitive::Quad(GpuQuadPrimitive {
                x: x + width - v,
                y,
                width: v,
                height,
                color: border_color,
            }));
        }
        if let Some((strip_top, strip_bottom)) = view.selection_stretch_strip_rows() {
            let strip_height = (strip_bottom - strip_top).max(0.0);
            let px_h = (1.0 / viewport.cell_h.max(1.0)).min(strip_height);
            let px_w = 1.0 / viewport.cell_w.max(1.0);
            // Dedicated dark row under the loop band for Ableton's selection
            // span bar and stretch markers.
            primitives.push(GpuPrimitive::Quad(GpuQuadPrimitive {
                x: content.col,
                y: strip_top,
                width: content.width,
                height: strip_height,
                color: crate::backend::Color {
                    a: 0.35,
                    ..theme::BG()
                },
            }));
            for &(x, is_major) in &view.metal_grid_lines() {
                let (gx, gw) = viewport.snap_vline(x, 1.0);
                let mut color = if is_major {
                    theme::BRIGHT_BLACK()
                } else {
                    theme::TIMELINE_GRID_MINOR()
                };
                color.a *= 0.65;
                primitives.push(GpuPrimitive::Quad(GpuQuadPrimitive {
                    x: gx,
                    y: strip_top,
                    width: gw,
                    height: strip_height,
                    color,
                }));
            }
            let hairline = crate::backend::Color {
                a: 0.45,
                ..theme::BRIGHT_BLACK()
            };
            primitives.push(GpuPrimitive::Quad(GpuQuadPrimitive {
                x: content.col,
                y: strip_top,
                width: content.width,
                height: px_h,
                color: hairline,
            }));
            primitives.push(GpuPrimitive::Quad(GpuQuadPrimitive {
                x: content.col,
                y: strip_bottom - px_h,
                width: content.width,
                height: px_h,
                color: hairline,
            }));
            if let Some(span) = view.selection_stretch_span() {
                let view_end = view.view_start + view.view_duration;
                let bar_h = (strip_height * 0.24).clamp(px_h * 2.0, strip_height * 0.34);
                let bar_bottom = strip_bottom - px_h;
                let bar_top = (bar_bottom - bar_h).max(strip_top);
                let mut mesh = ShadedMesh::new();

                if span.bar_end > view.view_start && span.bar_start < view_end {
                    let x0 = view.x_for_time(span.bar_start.max(view.view_start)).max(content.col);
                    let x1 = view.x_for_time(span.bar_end.min(view_end)).min(content.col + content.width);
                    if x1 > x0 {
                        primitives.push(GpuPrimitive::Quad(GpuQuadPrimitive {
                            x: x0,
                            y: bar_top,
                            width: x1 - x0,
                            height: bar_h,
                            color: SELECTED_ITEM_BORDER_COLOR,
                        }));
                        // Outward corner brackets at the visible start/end of the span bar.
                        let wing = (bar_h * viewport.cell_h / viewport.cell_w.max(1.0)).max(px_w * 2.0);
                        if span.bar_start >= view.view_start && x0 - wing >= content.col {
                            mesh.push_convex_polygon(
                                &[[x0 - wing, bar_top], [x0, bar_top], [x0, bar_bottom]],
                                SELECTED_ITEM_BORDER_COLOR,
                                viewport,
                            );
                        }
                        if span.bar_end <= view_end && x1 + wing <= content.col + content.width {
                            mesh.push_convex_polygon(
                                &[[x1, bar_top], [x1 + wing, bar_top], [x1, bar_bottom]],
                                SELECTED_ITEM_BORDER_COLOR,
                                viewport,
                            );
                        }
                    }
                }

                // Two pentagon/shield stretch markers standing directly on top
                // of the selection bar (matching Ableton's MIDI stretch markers
                // and our waveform warp markers).
                let marker_top = strip_top + px_h * 1.5;
                let marker_bottom = bar_top + px_h * 0.5;
                let marker_h = (marker_bottom - marker_top).max(0.0);
                if marker_h > px_h * 2.0 {
                    let shoulder = marker_top + marker_h * 0.62;
                    let half = (marker_h * 0.44 * viewport.cell_h / viewport.cell_w.max(1.0))
                        .clamp(0.32, 0.62);
                    let inset_x = px_w * 1.1;
                    let inset_y = px_h * 1.1;
                    for (edge, time) in [
                        (HoverEdge::Start, span.left_marker),
                        (HoverEdge::End, span.right_marker),
                    ] {
                        if time < view.view_start || time > view_end {
                            continue;
                        }
                        let x = view.x_for_time(time);
                        if x < content.col || x > content.col + content.width {
                            continue;
                        }
                        let hovered = timeline_hover_stretch_for(node.widget_id, edge);
                        let border = if hovered {
                            SELECTED_ITEM_BORDER_COLOR
                        } else {
                            crate::backend::Color::rgba(0.76, 0.80, 0.86, 1.0)
                        };
                        let fill = if hovered {
                            crate::backend::Color::rgba(0.54, 0.62, 0.70, 1.0)
                        } else {
                            crate::backend::Color::rgba(0.36, 0.39, 0.44, 1.0)
                        };
                        let outer = [
                            [x - half, marker_top],
                            [x + half, marker_top],
                            [x + half, shoulder],
                            [x, marker_bottom],
                            [x - half, shoulder],
                        ];
                        mesh.push_convex_polygon(&outer, border, viewport);
                        let inner_half = (half - inset_x).max(0.05);
                        let inner_top = marker_top + inset_y;
                        let inner_bottom = (marker_bottom - inset_y * 1.3).max(inner_top);
                        let inner_shoulder =
                            (inner_top + (inner_bottom - inner_top) * 0.62).min(inner_bottom);
                        if inner_bottom > inner_top {
                            let inner = [
                                [x - inner_half, inner_top],
                                [x + inner_half, inner_top],
                                [x + inner_half, inner_shoulder],
                                [x, inner_bottom],
                                [x - inner_half, inner_shoulder],
                            ];
                            mesh.push_convex_polygon(&inner, fill, viewport);
                        }
                    }
                }
                mesh.push_into(&mut primitives);
            }
        }
    }

    for lane_index in 0..view.lanes.len() {
        let Some((row_start, lane_height)) = view.metal_lane_rect(lane_index) else {
            continue;
        };
        // The piano gutter is drawn whole after the lanes (its keys span
        // lane edges); a plain gutter is one quad and label per lane.
        if view.sidebar_width > 0.0 && view.sidebar_style != SidebarStyle::Piano {
            let lane = &view.lanes[lane_index];
            let sidebar_bg = lane.sidebar_bg.unwrap_or(theme::BLACK());
            primitives.push(GpuPrimitive::Quad(GpuQuadPrimitive {
                x: rect.col,
                y: row_start,
                width: view.sidebar_width,
                height: lane_height,
                color: sidebar_bg,
            }));
            let label = sidebar_label_fitted(
                lane.label.as_deref().unwrap_or(""),
                view.sidebar_width - 2.0 * SIDEBAR_LABEL_INSET,
                viewport.cell_w,
            );
            if !label.is_empty() {
                primitives.push(GpuPrimitive::ProportionalText(
                    GpuProportionalTextPrimitive {
                        row: row_start + ((lane_height - 1.0).max(0.0) * 0.5) - 0.02,
                        col: rect.col + SIDEBAR_LABEL_INSET,
                        align_width: 0.0,
                        h_align: 0.0,
                        text: label,
                        font_size: SIDEBAR_LABEL_FONT_SIZE,
                        scale: 1.0,
                        fg: lane.label_fg.unwrap_or(theme::FG()),
                        bg: sidebar_bg,
                        face: crate::ui::glyph_atlas::TextFace::Regular,
                        fade_width: 0.0,
                    },
                ));
            }
        }
        let lane = &view.lanes[lane_index];
        let sidebar_bg = lane.sidebar_bg.unwrap_or(theme::BLACK());
        let grid_color = view.background_color.unwrap_or_else(|| {
            let white_lane = if view.sidebar_style == SidebarStyle::Piano {
                !lane.black_key
            } else {
                sidebar_bg == theme::WHITE()
            };
            if white_lane {
                theme::PIANO_WHITE_LANE()
            } else {
                theme::PIANO_BLACK_LANE()
            }
        });
        primitives.push(GpuPrimitive::Quad(GpuQuadPrimitive {
            x: content.col,
            y: row_start,
            width: content.width,
            height: lane_height,
            color: grid_color,
        }));
    }

    if view.sidebar_width > 0.0 && view.sidebar_style == SidebarStyle::Piano {
        push_piano_gutter(&mut primitives, &view, rect, node.widget_id, viewport);
    }

    let grid_lines = view.metal_grid_lines();
    for &(x, is_major) in &grid_lines {
        let (gx, gw) = viewport.snap_vline(x, 1.0);
        primitives.push(GpuPrimitive::Quad(GpuQuadPrimitive {
            x: gx,
            y: content.row,
            width: gw,
            height: content.height,
            color: if is_major {
                theme::BRIGHT_BLACK()
            } else {
                theme::TIMELINE_GRID_MINOR()
            },
        }));
    }

    for (x, y, width, height) in view.outside_loop_rects() {
        primitives.push(GpuPrimitive::Quad(GpuQuadPrimitive {
            x,
            y,
            width,
            height,
            color: crate::backend::Color { r: 0.0, g: 0.0, b: 0.0, a: 0.36 },
        }));
    }
    if let Some((x, y, width, height)) = view.unavailable_rect() {
        primitives.push(GpuPrimitive::Quad(GpuQuadPrimitive {
            x,
            y,
            width,
            height,
            color: crate::backend::Color {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.36,
            },
        }));
    }

    // The region span this instance draws, if any: reused below to light each
    // clip's body over the same x-range, so the highlight is continuous across
    // clips and the gaps between them.
    let region_span = match (view.selection_rect_style, view.metal_selection_rect()) {
        (SelectionRectStyle::Region, Some((x, _, width, _))) => Some((x, x + width)),
        _ => None,
    };
    if let Some((x, y, width, height)) = view.metal_selection_rect() {
        if view.selection_rect_style == SelectionRectStyle::Region {
            // Lane background inside the region: the SAME colour a selected
            // clip's body takes, so an empty lane and a clip body inside the
            // selection read as one band (Ableton's arrangement region).
            // Clips draw over this and re-light their own bodies below.
            primitives.push(GpuPrimitive::Quad(GpuQuadPrimitive {
                x,
                y,
                width,
                height,
                color: SELECTED_ITEM_BODY_COLOR,
            }));
            // The fill is opaque — it REPLACES the lane colour rather than
            // shading it, which is what makes a bare lane and a clip body read
            // as one band — so the lane's grid would vanish under it. Redraw
            // it on top in the same dark wash clips use for their in-body grid
            // continuation, so the bar lines stay legible and identical either
            // side of a clip edge.
            for &(grid_x, is_major) in &grid_lines {
                if grid_x <= x || grid_x >= x + width {
                    continue;
                }
                let (gx, gw) = viewport.snap_vline(grid_x, 1.0);
                primitives.push(GpuPrimitive::Quad(GpuQuadPrimitive {
                    x: gx,
                    y,
                    width: gw,
                    height,
                    color: crate::backend::Color {
                        r: 0.02,
                        g: 0.025,
                        b: 0.03,
                        a: if is_major { 0.22 } else { 0.10 },
                    },
                }));
            }
        } else {
            primitives.push(GpuPrimitive::Quad(GpuQuadPrimitive {
                x,
                y,
                width,
                height,
                color: crate::backend::Color {
                    r: 0.38,
                    g: 0.68,
                    b: 0.92,
                    a: 0.15,
                },
            }));
            let border_color = crate::backend::Color {
                r: 0.38,
                g: 0.68,
                b: 0.92,
                a: 0.78,
            };
            let thickness = 0.07;
            primitives.push(GpuPrimitive::Quad(GpuQuadPrimitive {
                x,
                y,
                width,
                height: thickness,
                color: border_color,
            }));
            primitives.push(GpuPrimitive::Quad(GpuQuadPrimitive {
                x,
                y: y + height - thickness,
                width,
                height: thickness,
                color: border_color,
            }));
            primitives.push(GpuPrimitive::Quad(GpuQuadPrimitive {
                x,
                y,
                width: thickness,
                height,
                color: border_color,
            }));
            primitives.push(GpuPrimitive::Quad(GpuQuadPrimitive {
                x: x + width - thickness,
                y,
                width: thickness,
                height,
                color: border_color,
            }));
        }
    }

    let mut item_rects = Vec::new();
    for item in &view.items {
        let Some((x, y, width, height)) = view.metal_item_rect(item) else {
            continue;
        };
        let hue = item.color.unwrap_or(view.item_color);
        let (item_color, label_color, content_color) = if view.item_tint {
            let (fill, ink) = item_tint(hue, lane_color, item.dimmed, view.item_tint_bright);
            (fill, ink, ink)
        } else {
            (hue, view.item_label_color, view.item_content_color)
        };
        // Ink over the lit body, which is one light color for every item.
        let lit_ink = if view.item_tint {
            readable_ink(hue, SELECTED_ITEM_BODY_COLOR, SELECTED_ITEM_BODY_COLOR)
        } else {
            content_color
        };
        // Ableton clip anatomy (docs/arrangement-region-editing-spec.md 3.1):
        // title bar and body share the clip's one color and are read apart by
        // a 1px hairline, not by a shade change. Without a title bar the item
        // is one flat fill, as before.
        let title_bar_height = view.item_title_bar_bottom(&Rect {
            row: y,
            col: x,
            width,
            height,
        });
        let title_bar_height = title_bar_height.map(|bottom| bottom - y);
        let (content_rect, title_bar) = match title_bar_height {
            Some(bar_height) => (
                (x, y + bar_height, width, height - bar_height),
                Some((y, bar_height)),
            ),
            None => ((x, y, width, height), None),
        };
        // Selection is a fill change, not a border: the body lights up while
        // the title bar keeps the clip color (Ableton's selected clip).
        let selected = view.item_selected(item);
        let body_color = if selected && title_bar_height.is_some() {
            SELECTED_ITEM_BODY_COLOR
        } else {
            item_color
        };
        // The radius prop is in cells, so it scales with the UI zoom exactly
        // like every other timeline dimension.
        let radius_cells = view.item_corner_radius;
        let radius_px = radius_cells * viewport.cell_h;
        let loop_segment_xs = if title_bar_height.is_some() && radius_px > 0.5 {
            item_cycle_separator_xs(&view, item, viewport)
        } else {
            Vec::new()
        };
        // Fills are built from the item's TRUE span and then clipped to the
        // visible content, not from the view-clamped rect: an item scrolled
        // partly off-screen must be CUT at the viewport edge, not redrawn as
        // a shorter clip that rounds its corners there.
        let (fill_rect, clip) = view.item_fill_rect(item, y, height);
        // Square edge quads would poke out of a rounded clip's corners, so a
        // rounded item is outlined by drawing the border colour at the item's
        // own bounds and insetting the fill inside it — never by inflating,
        // which would push the clip into the neighbouring lane. Square items
        // keep the four edge quads below.
        //
        // Repeated play-throughs are individual rounded FILL segments over
        // this one continuous outline. Their shared x edges are not inset,
        // so adjacent segments meet through the middle while their top and
        // bottom corners expose the dark outline as a compact loop cue.
        let mut fill_rect = fill_rect;
        let thickness =
            item_border_thickness(width, height, selected_border(selected, title_bar_height));
        if radius_px > 0.0 {
            if thickness > 0.0 {
                push_item_fill(
                    &mut primitives,
                    fill_rect,
                    if selected_border(selected, title_bar_height) {
                        SELECTED_ITEM_BORDER_COLOR
                    } else {
                        ITEM_BORDER_COLOR
                    },
                    viewport,
                    radius_px,
                    clip,
                );
                fill_rect = Rect {
                    row: fill_rect.row + thickness,
                    col: fill_rect.col + thickness,
                    width: (fill_rect.width - thickness * 2.0).max(0.0),
                    height: (fill_rect.height - thickness * 2.0).max(0.0),
                };
            }
        }
        let fill_segments = item_loop_segment_rects(fill_rect, &loop_segment_xs);
        let loops_segmented = fill_segments.len() > 1;
        push_item_segment_fills(
            &mut primitives,
            &fill_segments,
            body_color,
            viewport,
            radius_px,
            clip,
        );
        // Region highlight over a clip: relight the fill across the part of
        // the clip the region covers, using the same rounded geometry (so the
        // clip's corners still round) merely clipped to the region's x-range.
        // The title bar redraws on top right below, which is what keeps the
        // bar in the clip's own colour while the BODY lights up.
        if let Some((region_x0, region_x1)) = region_span {
            let region_clip = (clip.0.max(region_x0), clip.1.min(region_x1));
            if region_clip.1 > region_clip.0 {
                push_item_segment_fills(
                    &mut primitives,
                    &fill_segments,
                    SELECTED_ITEM_BODY_COLOR,
                    viewport,
                    radius_px,
                    region_clip,
                );
            }
        }
        if let Some(bar_height) = title_bar_height.filter(|_| !view.collapsed) {
            // The bar rounds only its top corners: the arc rows are laid out
            // over a rect that runs one radius past the bar, then the draw is
            // cut at the bar's bottom, so no bottom arc is ever emitted.
            let bar_segments: Vec<_> = fill_segments
                .iter()
                .map(|segment| Rect {
                    height: bar_height - (segment.row - y) + radius_cells,
                    ..*segment
                })
                .collect();
            let mut bar_primitives = Vec::new();
            push_item_segment_fills(
                &mut bar_primitives,
                &bar_segments,
                item_color,
                viewport,
                radius_px,
                clip,
            );
            let bar_bottom = y + bar_height;
            primitives.extend(bar_primitives.into_iter().filter_map(|primitive| {
                let GpuPrimitive::Quad(mut quad) = primitive else {
                    return Some(primitive);
                };
                let bottom = (quad.y + quad.height).min(bar_bottom);
                if bottom <= quad.y {
                    return None;
                }
                quad.height = bottom - quad.y;
                Some(GpuPrimitive::Quad(quad))
            }));
            let hairline = (1.0 / viewport.cell_h).min(height - bar_height);
            primitives.push(GpuPrimitive::Quad(GpuQuadPrimitive {
                x,
                y: y + bar_height,
                width,
                height: hairline,
                color: crate::backend::Color {
                    r: 0.02,
                    g: 0.025,
                    b: 0.03,
                    a: 0.72,
                },
            }));
        }
        // Faint grid continuation inside the clip body (DAW convention): the
        // background grid stays legible through items without competing with
        // their content. The title bar is deliberately excluded so the label
        // remains a clean visual band; loop boundaries are expressed by the
        // abutting rounded segment fills instead.
        if !view.collapsed {
            for &(grid_x, is_major) in &grid_lines {
                if grid_x <= x + 0.1 || grid_x >= x + width - 0.1 {
                    continue;
                }
                let (gx, gw) = viewport.snap_vline(grid_x, 1.0);
                primitives.push(GpuPrimitive::Quad(GpuQuadPrimitive {
                    x: gx,
                    y: content_rect.1,
                    width: gw,
                    height: content_rect.3,
                    color: crate::backend::Color {
                        r: 0.02,
                        g: 0.025,
                        b: 0.03,
                        a: if is_major { 0.22 } else { 0.10 },
                    },
                }));
            }
        }
        // Labels live in the title bar when there is one; content (notes)
        // draws in the body below it. The text run is explicitly scissored
        // to the visible item/title-bar rect: proportional text has no
        // intrinsic width constraint, and a short clip must never paint its
        // label over the next clip or an empty part of the lane.
        let label_height = if view.collapsed {
            height
        } else {
            title_bar_height.unwrap_or(height)
        };
        // Sound-identity square (takes spec §17.6): a letter-sized colored
        // square at the title bar's left edge — deliberately large enough to
        // read as a click target (a future palette-overlay trigger). Sized
        // in PIXELS so it is visually square regardless of the cell aspect,
        // roughly the label's letter height. The label shifts right.
        let mut label_col = x + 0.34;
        if let Some(dot) = item.sound_dot {
            if width >= 1.2 && label_height >= 0.85 {
                let side_px = super::ui_design_px((view.item_label_font_size * 1.26).max(5.0));
                let mut side_rows = (side_px / viewport.cell_h).min(label_height * 0.66);
                let mut side_cols = side_rows * viewport.cell_h / viewport.cell_w;
                // The quad is not scissored (only the label run is), so it
                // must also fit the clip's own width or it paints into the
                // neighbor; when the width cap binds, re-derive the height
                // from it so the square stays square.
                let max_cols = (width - 0.6).max(0.0);
                if side_cols > max_cols {
                    side_cols = max_cols;
                    side_rows = side_cols * viewport.cell_w / viewport.cell_h;
                }
                // Nudged slightly below true center to sit on the label's
                // optical line (the text row leans low in the bar).
                primitives.push(GpuPrimitive::Quad(GpuQuadPrimitive {
                    x: x + 0.30,
                    y: y + ((label_height - side_rows).max(0.0) * 0.5) + 0.04,
                    width: side_cols,
                    height: side_rows,
                    color: dot,
                }));
                label_col = x + 0.30 + side_cols + 0.28;
            }
        }
        if let Some(label) = &item.label {
            if width >= 3.0 && label_height >= 0.85 {
                primitives.push(GpuPrimitive::PushClipRect(Rect {
                    row: y,
                    col: x,
                    width,
                    height: label_height,
                }));
                primitives.push(GpuPrimitive::ProportionalText(
                    GpuProportionalTextPrimitive {
                        row: y + ((label_height - 0.80).max(0.0) * 0.5) - 0.02,
                        col: label_col,
                        align_width: 0.0,
                        h_align: 0.0,
                        text: label.clone(),
                        font_size: view.item_label_font_size,
                        scale: 1.0,
                        // A collapsed item is all body, so a selected one's
                        // name sits on the lit color.
                        fg: if view.collapsed && selected && view.item_tint {
                            lit_ink
                        } else {
                            label_color
                        },
                        bg: if view.collapsed { body_color } else { item_color },
                        face: crate::ui::glyph_atlas::TextFace::Regular,
                        fade_width: 0.0,
                    },
                ));
                primitives.push(GpuPrimitive::PopClipRect);
            }
        }
        if !view.collapsed {
            let mut push_content = |ink, clip: Option<(f32, f32)>| {
                if let Some((x0, x1)) = clip {
                    primitives.push(GpuPrimitive::PushClipRect(Rect {
                        row: y,
                        col: x0,
                        width: x1 - x0,
                        height,
                    }));
                }
                push_item_content_primitives(
                    &mut primitives,
                    &view,
                    item,
                    content_rect,
                    title_bar,
                    loops_segmented,
                    ink,
                    viewport,
                );
                if clip.is_some() {
                    primitives.push(GpuPrimitive::PopClipRect);
                }
            };
            // The part of the clip a region lights takes the lit ink.
            let lit = region_span
                .map(|(x0, x1)| (x0.max(x), x1.min(x + width)))
                .filter(|(x0, x1)| view.item_tint && x1 > x0);
            match lit {
                _ if body_color != item_color => push_content(lit_ink, None),
                Some((x0, x1)) => {
                    if x0 > x {
                        push_content(content_color, Some((x, x0)));
                    }
                    push_content(lit_ink, Some((x0, x1)));
                    if x1 < x + width {
                        push_content(content_color, Some((x1, x + width)));
                    }
                }
                None => push_content(content_color, None),
            }
            if let Some(item_fades) = item.fades.as_ref() {
                fades::push_fades(
                    &mut primitives,
                    &view,
                    item,
                    item_fades,
                    hue,
                    if !view.item_tint {
                        fades::CURVE_INK
                    } else if body_color != item_color {
                        lit_ink
                    } else {
                        content_color
                    },
                    timeline_hover_fade_for(node.widget_id, &item.id),
                    viewport,
                );
            }
        }
        item_rects.push((
            x,
            y,
            width,
            height,
            selected_border(selected, title_bar_height),
            timeline_hover_edge_for(node.widget_id, &item.id),
        ));
    }

    let item_radius = view.item_corner_radius;
    for (x, y, width, height, selected, resize_hovered) in item_rects {
        let thickness = item_border_thickness(width, height, selected);
        if thickness <= 0.0 {
            continue;
        }
        let border_color = if selected {
            SELECTED_ITEM_BORDER_COLOR
        } else {
            ITEM_BORDER_COLOR
        };
        // Rounded items were already outlined under their fill, in the loop
        // above; only the square ones get edge quads here.
        if item_radius <= 0.0 {
            primitives.push(GpuPrimitive::Quad(GpuQuadPrimitive {
                x,
                y,
                width,
                height: thickness,
                color: border_color,
            }));
            primitives.push(GpuPrimitive::Quad(GpuQuadPrimitive {
                x,
                y: y + height - thickness,
                width,
                height: thickness,
                color: border_color,
            }));
            primitives.push(GpuPrimitive::Quad(GpuQuadPrimitive {
                x,
                y,
                width: thickness,
                height,
                color: border_color,
            }));
            primitives.push(GpuPrimitive::Quad(GpuQuadPrimitive {
                x: x + width - thickness,
                y,
                width: thickness,
                height,
                color: border_color,
            }));
        }
        if let Some(hovered_edge) = resize_hovered {
            let hover_width = 0.22_f32.min(width.max(0.0));
            let hover_col = match hovered_edge {
                HoverEdge::Start => x,
                HoverEdge::End => x + width - hover_width,
            };
            push_item_fill(
                &mut primitives,
                Rect {
                    row: y,
                    col: hover_col,
                    width: hover_width,
                    height,
                },
                crate::backend::Color {
                    r: 0.74,
                    g: 0.94,
                    b: 1.0,
                    a: 0.95,
                },
                viewport,
                item_radius * viewport.cell_h,
                (content.col, content.col + content.width),
            );
        }
    }

    // Cursor and playhead draw ABOVE items so position markers stay visible
    // through clip bodies (DAW convention).
    if let Some(cursor_x) = view.metal_cursor_x() {
        let line_width = (1.0 / viewport.cell_w).max(0.08);
        let marker_width = (((8.0 * view.cursor_marker_scale * view.cursor_marker_width_scale)
            / viewport.cell_w)
            .max(line_width * 4.0)
            * viewport.cell_w)
            .round()
            / viewport.cell_w;
        let marker_height_scale = view.cursor_marker_scale * view.cursor_marker_height_scale;
        let marker_height = ((((5.0 * marker_height_scale) / viewport.cell_h)
            .max(0.28 * marker_height_scale)
            .min(content.height))
            * viewport.cell_h)
            .round()
            / viewport.cell_h;
        let cursor_color = if view.cursor_blink {
            view.cursor_time
                .map(|time| {
                    cursor_blink_color(node.widget_id, time, viewport.time_seconds, view.cursor_color)
                })
                .unwrap_or(view.cursor_color)
        } else {
            view.cursor_color
        };
        let marker_y = view.cursor_marker_top(marker_height);
        if view.cursor_marker_visible && marker_height > 0.0 {
            push_cursor_marker(
                &mut primitives,
                cursor_x,
                marker_y,
                marker_width,
                marker_height,
                cursor_color,
                viewport,
            );
        }
        let line_y = content.row
            + if view.cursor_marker_visible
                && (view.header_bottom_gutter <= 0.0 || view.selection_stretch)
            {
                marker_height
            } else {
                0.0
            };
        let line_height = (content.row + content.height - line_y).max(0.0);
        if !view.cursor_line_visible || line_height <= 0.0 {
            // No line.
        } else if view.cursor_line_px > 0.0 {
            // Whole device pixels, so the bold line stays crisp.
            let width = super::ui_design_px(view.cursor_line_px).round().max(1.0) / viewport.cell_w;
            // A one-pixel dark edge each side keeps it legible over pale
            // (selected) bodies as well as dark lanes.
            let edge = 1.0 / viewport.cell_w;
            primitives.push(GpuPrimitive::ForegroundRect(super::GpuRectPrimitive {
                rect: Rect {
                    row: line_y,
                    col: cursor_x - width * 0.5 - edge,
                    width: width + edge * 2.0,
                    height: line_height,
                },
                color: crate::backend::Color { r: 0.0, g: 0.0, b: 0.0, a: 0.55 },
            }));
            primitives.push(GpuPrimitive::ForegroundRect(super::GpuRectPrimitive {
                rect: Rect { row: line_y, col: cursor_x - width * 0.5, width, height: line_height },
                color: cursor_color,
            }));
        } else {
            primitives.push(GpuPrimitive::Quad(GpuQuadPrimitive {
                x: cursor_x - line_width * 0.5,
                y: line_y,
                width: line_width,
                height: line_height,
                color: cursor_color,
            }));
        }
    }

    // Whole device pixels, like the scroll: a followed playhead sits still
    // while the snapped content moves under it.
    if let Some(playhead_x) = view.metal_playhead_x() {
        let (px, pw) = viewport.snap_vline(playhead_x, (0.125 * viewport.cell_w).round().max(1.0));
        if view.header_height > 0.0 {
            primitives.push(GpuPrimitive::Quad(GpuQuadPrimitive {
                x: px,
                y: rect.row,
                width: pw,
                height: view.header_height,
                color: theme::TIMELINE_PLAYHEAD(),
            }));
        }
        primitives.push(GpuPrimitive::Quad(GpuQuadPrimitive {
            x: px,
            y: content.row,
            width: pw,
            height: content.height,
            color: theme::TIMELINE_PLAYHEAD(),
        }));
    }

    // Timeline edge decoration is independent of lane/header geometry. Draw
    // inside the assigned rect so borders neither shift the time axis nor clip.
    let border_height = (view.border_width / viewport.cell_h).min(rect.height);
    if border_height > 0.0 {
        for (y, color) in [
            (rect.row, view.border_top_color),
            (rect.row + rect.height - border_height, view.border_bottom_color),
        ] {
            if color.a > 0.0 {
                primitives.push(GpuPrimitive::Quad(GpuQuadPrimitive {
                    x: rect.col, y, width: rect.width, height: border_height, color,
                }));
            }
        }
    }
    primitives
}

const ITEM_BORDER_COLOR: crate::backend::Color = crate::backend::Color {
    r: 0.02,
    g: 0.025,
    b: 0.03,
    a: 0.72,
};

const SELECTED_ITEM_BORDER_COLOR: crate::backend::Color = crate::backend::Color {
    r: 0.725,
    g: 0.933,
    b: 1.0,
    a: 1.0,
};

/// A title-barred clip shows selection through its lit body, so it keeps the
/// ordinary dark outline; bar-less hosts (piano roll) still get the bright
/// selected border.
fn selected_border(selected: bool, title_bar_height: Option<f32>) -> bool {
    selected && title_bar_height.is_none()
}

fn item_border_thickness(width: f32, height: f32, selected: bool) -> f32 {
    if selected { 0.16_f32 } else { 0.08_f32 }
        .min(width * 0.5)
        .min(height * 0.5)
}

/// Corner arc resolution cap: one slab per device pixel of radius, bounded so
/// a huge radius cannot flood the primitive list.
const ITEM_CORNER_ROWS_MAX: usize = 24;

/// Render all loop play-through fills. Segment rects abut exactly and are
/// clipped only at the item's/view's true visible bounds.
fn push_item_segment_fills(
    primitives: &mut Vec<GpuPrimitive>,
    segments: &[Rect],
    color: crate::backend::Color,
    viewport: super::WidgetViewport,
    radius_px: f32,
    clip: (f32, f32),
) {
    for segment in segments {
        push_item_fill(primitives, *segment, color, viewport, radius_px, clip);
    }
}

/// Fill one item rect, rounded when the host asked for a corner radius and a
/// plain quad otherwise (`:item-corner-radius`, default 0 — every pre-existing
/// host keeps square clips).
///
/// The rounding is built from plain quads rather than the rounded-rect
/// shader: widget instances are batched into their own pass that composites
/// either under every quad (burying the clip under its own lane background)
/// or over every quad (burying the clip's notes, grid and hairline). One
/// slab per device-pixel row walks the corner arc, and each row's boundary
/// pixel is drawn at fractional alpha equal to its coverage — the same
/// coverage an `fwidth` mask computes, resolved on the CPU, blending against
/// whatever is already beneath the clip.
fn push_item_fill(
    primitives: &mut Vec<GpuPrimitive>,
    rect: Rect,
    color: crate::backend::Color,
    viewport: super::WidgetViewport,
    radius_px: f32,
    clip: (f32, f32),
) {
    let cell_w = viewport.cell_w.max(0.0001);
    let cell_h = viewport.cell_h.max(0.0001);
    let radius_px = radius_px
        .min(rect.width * cell_w * 0.5)
        .min(rect.height * cell_h * 0.5);
    if radius_px <= 0.5 {
        push_clipped_quad(primitives, rect, color, clip);
        return;
    }
    let radius_y = radius_px / cell_h;

    push_clipped_quad(
        primitives,
        Rect {
            row: rect.row + radius_y,
            col: rect.col,
            width: rect.width,
            height: rect.height - radius_y * 2.0,
        },
        color,
        clip,
    );

    let rows = (radius_px.ceil() as usize).min(ITEM_CORNER_ROWS_MAX);
    let row_height = radius_y / rows as f32;
    for row in 0..rows {
        // Horizontal inset of the arc at this row's center: the corner circle
        // is centred `radius` in from both edges.
        let offset_px = (row as f32 + 0.5) * (radius_px / rows as f32);
        let above_center = radius_px - offset_px;
        let inset_px = radius_px
            - (radius_px * radius_px - above_center * above_center)
                .max(0.0)
                .sqrt();
        // Boundary pixel: partial coverage becomes partial alpha.
        let solid_inset_px = inset_px.ceil();
        let coverage = (solid_inset_px - inset_px).clamp(0.0, 1.0);
        let solid_inset = solid_inset_px / cell_w;
        let edge_pixel = 1.0 / cell_w;
        let solid_width = rect.width - solid_inset * 2.0;
        let offset = radius_y * (row as f32 / rows as f32);
        for top in [
            rect.row + offset,
            rect.row + rect.height - offset - row_height,
        ] {
            if solid_width > 0.0 {
                push_clipped_quad(
                    primitives,
                    Rect {
                        row: top,
                        col: rect.col + solid_inset,
                        width: solid_width,
                        height: row_height,
                    },
                    color,
                    clip,
                );
            }
            if coverage <= 0.004 {
                continue;
            }
            let feathered = crate::backend::Color {
                a: color.a * coverage,
                ..color
            };
            for col in [
                rect.col + solid_inset - edge_pixel,
                rect.col + rect.width - solid_inset,
            ] {
                push_clipped_quad(
                    primitives,
                    Rect {
                        row: top,
                        col,
                        width: edge_pixel,
                        height: row_height,
                    },
                    feathered,
                    clip,
                );
            }
        }
    }
}

/// Push one quad clipped to a horizontal `[min, max]` window, dropping it when
/// nothing of it is visible. Horizontal only: lanes already clip vertically.
fn push_clipped_quad(
    primitives: &mut Vec<GpuPrimitive>,
    rect: Rect,
    color: crate::backend::Color,
    clip: (f32, f32),
) {
    let left = rect.col.max(clip.0);
    let right = (rect.col + rect.width).min(clip.1);
    if right <= left || rect.height <= 0.0 {
        return;
    }
    primitives.push(GpuPrimitive::Quad(GpuQuadPrimitive {
        x: left,
        y: rect.row,
        width: right - left,
        height: rect.height,
        color,
    }));
}

/// Body fill of a selected clip that has a title bar
/// (docs/arrangement-region-editing-spec.md 3.1): a fixed warm light tint,
/// the same for every clip color, so selection reads at a glance the way
/// Ableton's does. The bar keeps the clip's own color.
const SELECTED_ITEM_BODY_COLOR: crate::backend::Color = crate::backend::Color {
    r: 0.94,
    g: 0.87,
    b: 0.68,
    a: 1.0,
};

/// How far a tinted item's fill moves from the lane toward its color: the
/// most of this range its ink still reads on.
const ITEM_TINT: std::ops::RangeInclusive<f32> = 0.22..=0.36;
const DIMMED_ITEM_TINT: f32 = 0.14;
/// A bright item's ink as a fraction of its own color, and how far its fill
/// moves from the lane when dimmed.
const BRIGHT_ITEM_INK: f32 = 0.34;
const DIMMED_BRIGHT_ITEM_TINT: f32 = 0.45;
/// The least contrast (WCAG ratio) between a tinted item and its ink.
const ITEM_INK_CONTRAST: f32 = 4.2;

fn relative_luminance(c: crate::backend::Color) -> f32 {
    let linear = |v: f32| if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) };
    crate::backend::Color { r: linear(c.r), g: linear(c.g), b: linear(c.b), a: 1.0 }.luma()
}

fn contrast_ratio(a: crate::backend::Color, b: crate::backend::Color) -> f32 {
    let (a, b) = (relative_luminance(a), relative_luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// `hue` as ink on `fill`: itself where it reads, else moved toward white or
/// black (away from `ground`, the surface the fill sits on) just until it
/// does.
fn readable_ink(
    hue: crate::backend::Color,
    fill: crate::backend::Color,
    ground: crate::backend::Color,
) -> crate::backend::Color {
    use crate::backend::Color;
    let hue = Color { a: 1.0, ..hue };
    let end = if contrast_ratio(Color::WHITE, ground) >= contrast_ratio(Color::BLACK, ground) {
        Color::WHITE
    } else {
        Color::BLACK
    };
    (0..=20)
        .map(|step| hue.mix(end, step as f32 / 20.0))
        .find(|ink| contrast_ratio(*ink, fill) >= ITEM_INK_CONTRAST)
        .unwrap_or(end)
}

/// A tinted item's (fill, ink), as a macOS calendar event wears its
/// calendar's color: the fill is the lane tinted with the color, and what is
/// written on it is the color itself. A see-through color (a drag preview)
/// is its own fill. `bright` swaps the two: the fill is the color, and the ink
/// a deep shade of it.
fn item_tint(
    hue: crate::backend::Color,
    lane: crate::backend::Color,
    dimmed: bool,
    bright: bool,
) -> (crate::backend::Color, crate::backend::Color) {
    let lane = crate::backend::Color { a: 1.0, ..lane };
    if hue.a < 1.0 {
        return (hue, readable_ink(hue, lane.mix(hue, hue.a), lane));
    }
    // Mixing with the grey lane washes a color out, so the fill mixes a
    // purer one: the hue less half of its own grey.
    let grey = hue.r.min(hue.g).min(hue.b) * 0.5;
    let peak = hue.r.max(hue.g).max(hue.b);
    let gain = if peak > grey { peak / (peak - grey) } else { 1.0 };
    let pure = crate::backend::Color {
        r: (hue.r - grey) * gain,
        g: (hue.g - grey) * gain,
        b: (hue.b - grey) * gain,
        a: 1.0,
    };
    if bright {
        let deep = crate::backend::Color::BLACK.mix(pure, BRIGHT_ITEM_INK);
        let ink = readable_ink(deep, hue, crate::backend::Color::WHITE);
        let fill = if dimmed { lane.mix(hue, DIMMED_BRIGHT_ITEM_TINT) } else { hue };
        return (fill, ink);
    }
    let (least, most) = (*ITEM_TINT.start(), *ITEM_TINT.end());
    let fill = (0..=9)
        .map(|step| lane.mix(pure, most + (least - most) * step as f32 / 9.0))
        .find(|fill| contrast_ratio(hue, *fill) >= ITEM_INK_CONTRAST)
        .unwrap_or_else(|| lane.mix(pure, least));
    let ink = readable_ink(hue, fill, lane);
    if dimmed {
        let fill = lane.mix(pure, DIMMED_ITEM_TINT);
        return (fill, fill.mix(ink, 0.5));
    }
    (fill, ink)
}

/// Minimum on-screen item width (px) below which item content is skipped
/// entirely — narrower than this the dots/bars would only alias
/// (docs/arrangement-timeline-ui-spec.md 7.3). Waveforms are exempt.
const ITEM_CONTENT_MIN_WIDTH_PX: f32 = 14.0;

fn item_cycle_separator_xs(
    view: &TimelineView,
    item: &TimelineItem,
    viewport: super::WidgetViewport,
) -> Vec<f32> {
    let Some((cycle, phase, wrap)) = item.content.as_ref().and_then(TimelineItemContent::cycle)
    else {
        return Vec::new();
    };
    // Non-wrapping content (takes) plays its source exactly once: there are
    // no repeat play-throughs, so there is no loop boundary to cue — an item
    // stretched past the source end is silence, not another pass.
    if !wrap {
        return Vec::new();
    }
    let span = item.end - item.start;
    if span <= 0.0 {
        return Vec::new();
    }
    let cycle = cycle.max(f64::EPSILON);
    let phase = phase.rem_euclid(1.0);
    if item_cycle_width_px(view, item, viewport).is_none_or(|width| width < 5.0) {
        return Vec::new();
    }
    let view_end = view.view_start + view.view_duration;
    let visible_offset_start =
        ((view.view_start.max(item.start) - item.start) / span).clamp(0.0, 1.0);
    let visible_offset_end = ((view_end.min(item.end) - item.start) / span).clamp(0.0, 1.0);
    if visible_offset_end <= visible_offset_start {
        return Vec::new();
    }

    let first_offset = (1.0 - phase) * cycle;
    let first_visible_index = ((visible_offset_start - first_offset) / cycle)
        .ceil()
        .max(0.0);
    let mut offset = first_offset + first_visible_index * cycle;
    let mut separators = Vec::new();
    while offset < visible_offset_end && offset < 1.0 {
        let time = item.start + span * offset;
        separators.push(view.x_for_time(time));
        offset += cycle;
    }
    separators
}

/// Split an item's true fill rect at each visible source-cycle boundary.
/// Segment edges touch exactly: there is no border or spacing between repeat
/// play-throughs. Rounding each segment independently leaves only the small
/// top/bottom corner cutouts that communicate the loop.
///
/// Separators outside the viewport are intentionally absent. The first and
/// last returned rects still extend to the item's true (possibly off-screen)
/// edges, so horizontal clipping cannot invent rounded corners at the view.
fn item_loop_segment_rects(rect: Rect, separator_xs: &[f32]) -> Vec<Rect> {
    let right = rect.col + rect.width;
    let mut segments = Vec::with_capacity(separator_xs.len() + 1);
    let mut left = rect.col;
    for separator in separator_xs {
        let separator = separator.clamp(rect.col, right);
        if separator <= left {
            continue;
        }
        segments.push(Rect {
            col: left,
            width: separator - left,
            ..rect
        });
        left = separator;
    }
    if right > left {
        segments.push(Rect {
            col: left,
            width: right - left,
            ..rect
        });
    }
    if segments.is_empty() {
        segments.push(rect);
    }
    segments
}

fn item_cycle_width_px(
    view: &TimelineView,
    item: &TimelineItem,
    viewport: super::WidgetViewport,
) -> Option<f32> {
    let (cycle, _, _) = item.content.as_ref()?.cycle()?;
    let cycle_duration = (item.end - item.start).max(0.0) * cycle.max(f64::EPSILON);
    let content_width_px = view.content_rect().width * viewport.cell_w;
    Some((cycle_duration / view.view_duration.max(0.0001)) as f32 * content_width_px)
}

/// Draw an item's `content` payload as additional quads clipped to the item's
/// on-screen rect (docs/arrangement-timeline-ui-spec.md 7.3). `rect` is the
/// already view-clipped rect from `metal_item_rect`; dot x positions come
/// from the item's unclipped time span so partially visible items keep their
/// content aligned. `title_bar` is the `(y, height)` of the clip's title bar
/// when it has one. Rounded title-barred clips express visible repeats through
/// their abutting fill segments; square or bar-less hosts retain the explicit
/// separator rule.
#[allow(clippy::too_many_arguments)]
fn push_item_content_primitives(
    primitives: &mut Vec<GpuPrimitive>,
    view: &TimelineView,
    item: &TimelineItem,
    rect: (f32, f32, f32, f32),
    title_bar: Option<(f32, f32)>,
    loop_segments_enabled: bool,
    ink: crate::backend::Color,
    viewport: super::WidgetViewport,
) {
    let (x, y, width, height) = rect;
    // A waveform is one min/max column per pixel, so it stays legible on a
    // slice only a few pixels wide; only dot/bar content aliases there.
    let is_waveform = matches!(item.content, Some(TimelineItemContent::Waveform { .. }));
    if width * viewport.cell_w < ITEM_CONTENT_MIN_WIDTH_PX && !is_waveform {
        return;
    }
    match &item.content {
        Some(TimelineItemContent::Dots {
            dots,
            cycle,
            phase,
            wrap,
        }) => {
            let span = item.end - item.start;
            if span <= 0.0 {
                return;
            }
            let cycle = cycle.max(f64::EPSILON);
            let phase = phase.rem_euclid(1.0);
            // Derive one source cycle directly from time, not from clamped
            // screen edges, so density stays stable when a long clip extends
            // beyond either side of the viewport.
            let cycle_width_px = item_cycle_width_px(view, item, viewport).unwrap_or(0.0) as f64;

            // Cycle separators: the first boundary is the remaining part of
            // the source cycle after `phase`; later boundaries are one full
            // cycle apart. This works for both repeating clips (`cycle < 1`)
            // and a short clip that happens to cross one source boundary.
            if cycle_width_px >= 5.0 && (title_bar.is_none() || !loop_segments_enabled) {
                let separator_color = crate::backend::Color {
                    r: 0.02,
                    g: 0.025,
                    b: 0.03,
                    a: 0.42,
                };
                // Bar-less hosts keep the full-height repeat rule. A square
                // title-barred host has no rounded corners to express segment
                // boundaries, so it keeps the short legacy tick.
                let (separator_y, separator_height) = match title_bar {
                    Some((bar_y, bar_height)) => (bar_y, (bar_height * 0.55).max(0.12)),
                    None => (y, height),
                };
                for line_x in item_cycle_separator_xs(view, item, viewport) {
                    let (lx, lw) = viewport.snap_vline(line_x, 1.0);
                    primitives.push(GpuPrimitive::Quad(GpuQuadPrimitive {
                        x: lx,
                        y: separator_y,
                        width: lw,
                        height: separator_height,
                        color: separator_color,
                    }));
                }
            }

            if cycle_width_px < 8.0 {
                return;
            }
            let dot_width = (3.0 / viewport.cell_w).min(width);
            let dot_height = (3.0 / viewport.cell_h).min(height);
            let inner_height = (height - dot_height).max(0.0);
            let dot_color = ink.with_alpha(if view.item_tint { 1.0 } else { 0.78 });
            // One partial source cycle can straddle the left edge, hence the
            // extra iteration beyond the number of complete visible cycles.
            // Non-wrapping content (takes) never repeats: one pass only, so
            // the stretch past the source end stays visibly empty — extending
            // a take must read as growth, not looping.
            let repetitions = if *wrap {
                (1.0 / cycle).ceil().min(512.0) as usize + 1
            } else {
                1
            };
            for index in 0..repetitions {
                for dot in dots {
                    let offset = (dot.offset - phase + index as f64) * cycle;
                    if offset < 0.0 {
                        continue;
                    }
                    if offset >= 1.0 {
                        continue;
                    }
                    let time = item.start + offset * span;
                    if time < view.view_start || time >= view.view_start + view.view_duration {
                        continue;
                    }
                    let dot_x = view
                        .x_for_time(time)
                        .clamp(x, (x + width - dot_width).max(x));
                    let dot_y = y + (1.0 - dot.value) as f32 * inner_height;
                    // Real note length (spec 3.2): a bar spanning the note's
                    // duration, never narrower than the legacy 3px dot and
                    // never painted past the item's end.
                    let quad_width = if dot.width > 0.0 {
                        let end_offset = (offset + dot.width * cycle).min(1.0);
                        let end_x = view.x_for_time(item.start + end_offset * span);
                        (end_x - dot_x)
                            .max(dot_width)
                            .min((x + width - dot_x).max(dot_width))
                    } else {
                        dot_width
                    };
                    primitives.push(GpuPrimitive::Quad(GpuQuadPrimitive {
                        x: dot_x,
                        y: dot_y,
                        width: quad_width,
                        height: dot_height,
                        color: dot_color,
                    }));
                }
            }
        }
        Some(TimelineItemContent::Rings { rings, .. }) => {
            push_ring_glyphs(primitives, view, item, rect, rings, ink, viewport);
        }
        Some(TimelineItemContent::Waveform { sample, channels, offset, span, loop_window, gain, reversed }) => {
            let Some((body_y, body_height)) = item_body(rect, title_bar, viewport) else {
                return;
            };
            // Two rows once each is tall enough to read as a waveform.
            let gap = (2.0 / viewport.cell_h).min(body_height * 0.1);
            let row_height = (body_height - gap) * 0.5;
            match channels {
                Some([left, right]) if row_height * viewport.cell_h >= 18.0 => {
                    for (channel, row_y) in [(left, body_y), (right, body_y + row_height + gap)] {
                        push_waveform_columns(
                            primitives, view, item, rect, (row_y, row_height), channel, *offset, *span,
                            *loop_window, *gain, *reversed, ink, viewport,
                        );
                    }
                }
                _ => push_waveform_columns(
                    primitives, view, item, rect, (body_y, body_height), sample, *offset, *span,
                    *loop_window, *gain, *reversed, ink, viewport,
                ),
            }
        }
        Some(TimelineItemContent::Curve(points)) => {
            push_curve_area(primitives, view, item, rect, title_bar, points, ink, viewport);
        }
        // Inline peak lists are parsed but unused: audio items name their
        // sample instead (`Waveform`).
        Some(TimelineItemContent::Peaks(_)) | None => {}
    }
}

/// The value of a `Curve` content at item offset `offset` (0..1).
fn curve_value_at(points: &[(f64, f64)], offset: f64) -> f64 {
    let Some(&(first_offset, first_value)) = points.first() else {
        return 0.0;
    };
    if offset <= first_offset {
        return first_value;
    }
    let next = points.partition_point(|(point, _)| *point <= offset);
    let Some(&(after_offset, after_value)) = points.get(next) else {
        return points.last().map_or(0.0, |(_, value)| *value);
    };
    let (before_offset, before_value) = points[next - 1];
    let span = after_offset - before_offset;
    if span <= 0.0 {
        return after_value;
    }
    before_value + (after_value - before_value) * (offset - before_offset) / span
}

/// An item's body (y, height): what its title bar leaves, or `None` when
/// that is under 4 device pixels tall.
fn item_body(
    (_, y, _, height): (f32, f32, f32, f32),
    title_bar: Option<(f32, f32)>,
    viewport: super::WidgetViewport,
) -> Option<(f32, f32)> {
    let (body_y, body_height) = match title_bar {
        Some((bar_y, bar_height)) if (bar_y - y).abs() < 1e-4 => {
            (bar_y + bar_height, (height - bar_height).max(0.0))
        }
        _ => (y, height),
    };
    (body_height * viewport.cell_h >= 4.0).then_some((body_y, body_height))
}

/// `TimelineView::x_for_time` clamps to the view; this extends its in-view
/// mapping linearly both ways, for content that runs past the view edges.
struct UnclampedTimeAxis {
    view_start: f64,
    view_x0: f32,
    per_time: f64,
}

impl UnclampedTimeAxis {
    fn new(view: &TimelineView) -> Self {
        let view_x0 = view.x_for_time(view.view_start);
        let view_x1 = view.x_for_time(view.view_start + view.view_duration);
        let per_time = (view_x1 - view_x0) as f64 / view.view_duration.max(0.0001);
        Self { view_start: view.view_start, view_x0, per_time }
    }

    fn x(&self, time: f64) -> f32 {
        self.view_x0 + ((time - self.view_start) * self.per_time) as f32
    }

    fn time(&self, x: f32) -> f64 {
        self.view_start + (x - self.view_x0) as f64 / self.per_time.max(f64::EPSILON)
    }
}

/// A `Curve` item's automation: a translucent fill under the curve and an
/// anti-aliased line along it. The curve is linear between its points, so
/// the geometry is its breakpoints inside the item's visible body plus the
/// two visible edges, whatever the zoom.
#[allow(clippy::too_many_arguments)]
fn push_curve_area(
    primitives: &mut Vec<GpuPrimitive>,
    view: &TimelineView,
    item: &TimelineItem,
    rect: (f32, f32, f32, f32),
    title_bar: Option<(f32, f32)>,
    points: &[(f64, f64)],
    ink: crate::backend::Color,
    viewport: super::WidgetViewport,
) {
    let span = item.end - item.start;
    if span <= 0.0 || points.is_empty() {
        return;
    }
    let Some((body_y, body_height)) = item_body(rect, title_bar, viewport) else {
        return;
    };
    let (x, _, width, _) = rect;
    // Inset so a full push does not touch the title bar and zero stays
    // visible above the clip's bottom edge.
    let inset = (2.0 / viewport.cell_h).min(body_height * 0.25);
    let (top, bottom) = (body_y + inset, body_y + body_height - inset);
    let value_y = |value: f64| bottom - (value.clamp(0.0, 1.0) as f32) * (bottom - top);
    let axis = UnclampedTimeAxis::new(view);
    let offset_at = |px: f32| ((axis.time(px) - item.start) / span).clamp(0.0, 1.0);
    let (lo, hi) = (offset_at(x), offset_at(x + width));
    if hi <= lo {
        return;
    }
    let offsets = std::iter::once(lo)
        .chain(points.iter().map(|(offset, _)| *offset).filter(|offset| *offset > lo && *offset < hi))
        .chain(std::iter::once(hi));
    let (mut tops, mut bottoms) = (Vec::new(), Vec::new());
    for offset in offsets {
        let px = axis.x(item.start + offset * span).clamp(x, x + width);
        tops.push([px, value_y(curve_value_at(points, offset))]);
        bottoms.push([px, bottom]);
    }
    let mut mesh = super::stroke::ShadedMesh::new();
    mesh.push_band(&tops, &bottoms, ink.with_alpha(0.22));
    mesh.push_polyline(&tops, ink.with_alpha(0.9), viewport, 0.75);
    mesh.push_into(primitives);
}

/// An audio item's waveform (docs/audio-tracks-spec.md §8.1), drawn with the
/// same GPU waveform shader the clip view uses, so it is smooth at any zoom
/// and steady while the view scrolls. One shader instance per stretch of
/// source the item plays: the whole span for a one-shot region, one per pass
/// for a looping one. Past the source's end the body stays empty, as the
/// region plays silence there.
#[allow(clippy::too_many_arguments)]
fn push_waveform_columns(
    primitives: &mut Vec<GpuPrimitive>,
    view: &TimelineView,
    item: &TimelineItem,
    rect: (f32, f32, f32, f32),
    (body_y, body_height): (f32, f32),
    sample: &crate::audio::sample::SampleBuffer,
    offset: f64,
    span: f64,
    loop_window: Option<(f64, f64)>,
    gain: f32,
    reversed: bool,
    ink: crate::backend::Color,
    viewport: super::WidgetViewport,
) {
    let duration = sample.duration_seconds;
    if item.end <= item.start || span <= 0.0 || duration <= 0.0 || sample.peaks.is_empty() {
        return;
    }
    let axis = UnclampedTimeAxis::new(view);
    let unclamped_x = |time: f64| axis.x(time);
    let (x, _, width, _) = rect;
    let (item_x0, item_x1) = (unclamped_x(item.start), unclamped_x(item.end));
    if item_x1 <= item_x0 {
        return;
    }
    let seconds_per_col = span / (item_x1 - item_x0) as f64;
    let color = ink.with_alpha(0.82);
    let transparent = crate::backend::Color { r: 0.0, g: 0.0, b: 0.0, a: 0.0 };
    // Source passes as (item-relative seconds where it starts, source start,
    // source end): straight through, or folded at the loop.
    let mut passes: Vec<(f64, f64, f64)> = Vec::new();
    match loop_window {
        Some((loop_start, loop_end)) if loop_end > loop_start => {
            let mut played = 0.0;
            let mut source = offset;
            if source >= loop_end {
                source = loop_start + (source - loop_end).rem_euclid(loop_end - loop_start);
            }
            while played < span && passes.len() < 4096 {
                let length = (loop_end - source).min(span - played);
                if length <= 0.0 {
                    break;
                }
                passes.push((played, source, source + length));
                played += length;
                source = loop_start;
            }
        }
        _ => passes.push((0.0, offset, offset + span)),
    }
    let (clip_x0, clip_x1) = (x, x + width);
    for (played, source_start, source_end) in passes {
        // Only the audio that exists draws.
        let audible_start = source_start.max(0.0);
        let audible_end = source_end.min(duration);
        if audible_end <= audible_start {
            continue;
        }
        let (mut sx0, mut sx1, mut s_left, mut s_right) = if reversed {
            let x0 = item_x0 + ((played + source_end - audible_end) / seconds_per_col) as f32;
            let x1 = item_x0 + ((played + source_end - audible_start) / seconds_per_col) as f32;
            (x0, x1, audible_end, audible_start)
        } else {
            let x0 = item_x0 + ((played + audible_start - source_start) / seconds_per_col) as f32;
            let x1 = item_x0 + ((played + audible_end - source_start) / seconds_per_col) as f32;
            (x0, x1, audible_start, audible_end)
        };
        if sx1 <= clip_x0 || sx0 >= clip_x1 {
            continue;
        }
        if sx0 < clip_x0 {
            let delta = (clip_x0 - sx0) as f64 * seconds_per_col;
            if reversed {
                s_left -= delta;
            } else {
                s_left += delta;
            }
            sx0 = clip_x0;
        }
        if sx1 > clip_x1 {
            let delta = (sx1 - clip_x1) as f64 * seconds_per_col;
            if reversed {
                s_right += delta;
            } else {
                s_right -= delta;
            }
            sx1 = clip_x1;
        }
        let s_span = (s_right - s_left).abs();
        if sx1 - sx0 <= 0.0 || s_span <= 0.0 {
            continue;
        }
        let Some(level) = sample.best_peak_level(
            s_span * sample.sample_rate as f64,
            (sx1 - sx0) * viewport.cell_w,
        ) else {
            continue;
        };
        primitives.push(GpuPrimitive::Waveform(super::GpuWaveformPrimitive {
            rect: Rect { row: body_y, col: sx0, width: sx1 - sx0, height: body_height },
            sample_key: sample.cache_key(),
            sample_start: (s_left / duration) as f32,
            sample_end: (s_right / duration) as f32,
            samples_per_bucket: level.samples_per_bucket as u32,
            bucket_count: level.buckets.len() as u32,
            selection_start: 0.0,
            selection_end: 1.0,
            show_selection_start: false,
            show_selection_end: false,
            playhead_position: 0.0,
            show_playhead: false,
            waveform_color: color,
            inactive_waveform_color: color,
            marker_color: transparent,
            active_marker_color: transparent,
            active_selection_start: false,
            active_selection_end: false,
            selection_color: transparent,
            gain,
            open_edges: 0,
        }));
    }
}

/// Rings at most per glyph: past this the rings crowd into a fingerprint
/// and stop reading as separate pads.
const RING_GLYPH_MAX_RINGS: usize = 5;

/// The ring summary of a rack-lane clip (`TimelineItemContent::Rings`): one
/// glyph at the item's left edge and at every later cycle start with room
/// for it, each a stack of concentric guide rings (outermost = first ring)
/// with a tick per hit, clockwise from twelve o'clock. Only pads that hit get
/// a ring: a silent pad's empty circle says nothing and crowds the rest. Drawn as one
/// anti-aliased mesh (hairline outlines plus tick discs), so the thin rings
/// stay as crisp as an SVG at any size.
fn push_ring_glyphs(
    primitives: &mut Vec<GpuPrimitive>,
    view: &TimelineView,
    item: &TimelineItem,
    (x, y, width, height): (f32, f32, f32, f32),
    rings: &[Vec<f64>],
    ink: crate::backend::Color,
    viewport: super::WidgetViewport,
) {
    let hitting = || {
        rings
            .iter()
            .filter(|hits| !hits.is_empty())
            .take(RING_GLYPH_MAX_RINGS)
    };
    let count = hitting().count();
    if count == 0 {
        return;
    }
    let (cell_w, cell_h) = (viewport.cell_w, viewport.cell_h);
    let radius_px = height * cell_h * 0.42;
    if radius_px < 4.0 {
        return;
    }
    let diameter_cols = 2.0 * radius_px / cell_w;
    let pad_cols = 4.0 / cell_w;
    // Glyph anchors: the item's start, then each later cycle boundary.
    let mut anchors = vec![view.x_for_time(item.start)];
    anchors.extend(item_cycle_separator_xs(view, item, viewport));
    let right = x + width;
    let row = y + height * 0.5;
    let guide = ink.with_alpha(0.35);
    let tick = ink.with_alpha(0.85);
    let inner_fraction = 0.34_f32;
    let ring_radius = |index: usize| {
        if count == 1 {
            radius_px * 0.8
        } else {
            radius_px * (1.0 - (1.0 - inner_fraction) * index as f32 / (count - 1) as f32)
        }
    };
    let spacing = if count == 1 {
        radius_px * 0.5
    } else {
        radius_px * (1.0 - inner_fraction) / (count - 1) as f32
    };
    // Guides a design pixel and a half, thinner only when the rings crowd.
    let guide_px = super::ui_design_px(1.5).min(spacing * 0.45);
    let tick_px = (spacing * 0.4).clamp(1.5, 3.0);
    let mut mesh = super::stroke::ShadedMesh::new();
    for (index, anchor) in anchors.iter().enumerate() {
        let left = anchor + pad_cols;
        let next = anchors.get(index + 1).copied().unwrap_or(right);
        // Skip an anchor left of the visible rect and any cycle too narrow
        // to hold a whole glyph.
        if left < x || left + diameter_cols + pad_cols > next.min(right) {
            continue;
        }
        let center = [left + diameter_cols * 0.5, row];
        for ring in 0..count {
            mesh.push_ring_px(center, ring_radius(ring), guide_px, guide, viewport);
        }
        for (ring, hits) in hitting().enumerate() {
            let radius = ring_radius(ring);
            for offset in hits.iter() {
                let angle = std::f64::consts::TAU * offset.rem_euclid(1.0);
                let (dx, dy) = (angle.sin() as f32 * radius, -(angle.cos() as f32) * radius);
                mesh.push_disc_px(
                    [center[0] + dx / cell_w, center[1] + dy / cell_h],
                    tick_px,
                    tick,
                    viewport,
                );
            }
        }
    }
    mesh.push_into(primitives);
}

impl TimelineView {
    fn time_viewport(&self) -> TimeViewport {
        TimeViewport {
            rect: self.rect,
            header_height: self.header_height,
            sidebar_width: self.sidebar_width,
            view_start: self.view_start,
            view_duration: self.view_duration,
            zoom_min_duration: self.zoom_min_duration,
            zoom_max_duration: self.zoom_max_duration,
            grid_density: self.grid_density,
            fine_grid: self.fine_grid,
            grid_subdivide: self.grid_subdivide,
        }
    }

    /// The view of a laid-out timeline: its items parsed once per items
    /// list ([`cached_items`]), so a repaint for a bound channel reparses
    /// nothing.
    fn from_node(node: &LayoutNode) -> Self {
        Self::build(&node.props, node.rect, Some(node.widget_id))
    }

    fn from_props(props: &HashMap<String, Value>, rect: Rect) -> Self {
        Self::build(props, rect, None)
    }

    fn build(props: &HashMap<String, Value>, rect: Rect, widget_id: Option<u64>) -> Self {
        let view_duration = get_num(props, "view-duration", 16.0).max(0.0001);
        let view_start = get_num(props, "view-start", 0.0).max(0.0);
        let header_height = get_num(props, "header-height", 1.0).max(0.0) as f32;
        let move_snap_mode = props.get("move-snap-mode").and_then(as_string);
        let move_snap_mode = move_snap_mode.as_deref();
        let mut view = Self {
            rect,
            background_color: props
                .get("background-color")
                .and_then(theme::parse_color_value),
            header_height,
            header_bottom_gutter: get_num(props, "header-bottom-gutter", 0.0)
                .clamp(0.0, header_height as f64) as f32,
            sidebar_width: get_num(props, "sidebar-width", 0.0).max(0.0) as f32,
            view_start,
            view_duration,
            zoom_min_duration: get_num(props, "zoom-min-duration", 8.0).max(0.0001),
            zoom_max_duration: get_num(props, "zoom-max-duration", 128.0).max(0.0001),
            grid_density: get_num(props, "grid-density", 1.0).clamp(1.0, 8.0),
            fine_grid: props.get("fine-grid").and_then(as_bool).unwrap_or(false),
            grid_subdivide: get_num(props, "grid-subdivide", 1.0),
            snap_subdivide: get_num(props, "snap-subdivide", 1.0).clamp(1.0, 8.0),
            content_length: props
                .get("content-length")
                .and_then(as_number)
                .map(|length| length.max(0.0)),
            content_start: props
                .get("content-start")
                .and_then(as_number)
                .map(|start| start.max(0.0)),
            content_length_min: get_num(props, "content-length-min", 1.0).max(0.0),
            content_length_max: get_num(props, "content-length-max", 256.0).max(1.0),
            selection_stretch: props
                .get("selection-stretch")
                .and_then(as_bool)
                .unwrap_or(false),
            band_slide: props
                .get("band-slide")
                .and_then(as_bool)
                .unwrap_or(false),
            double_click_items: props
                .get("double-click-items")
                .and_then(as_bool)
                .unwrap_or(false),
            window_marker: props
                .get("window-marker")
                .and_then(as_number)
                .filter(|marker| *marker >= 0.0),
            window_span: props.get("window-span").and_then(|value| {
                let Value::List(items) = value else { return None };
                let start = as_number(&items.first()?.borrow())?;
                let end = as_number(&items.get(1)?.borrow())?;
                (end > start).then_some((start, end))
            }),
            window_repeat: props
                .get("window-repeat")
                .and_then(as_number)
                .filter(|count| *count > 1.0),
            time_ruler: props
                .get("time-ruler")
                .and_then(get_map)
                .and_then(|map| TimeRuler::from_map(&map)),
            playhead_time: props.get("playhead-time").and_then(as_number),
            // Bound as a float, so "no key held" is any negative value.
            pressed_lane: props
                .get("pressed-lane")
                .and_then(as_number)
                .filter(|lane| *lane >= 0.0)
                .map(|lane| lane.round() as usize),
            // Negative cursor times mean "no cursor in this lane": the
            // arrangement publishes the per-lane cursor as a bound float, and
            // floats have no nil.
            cursor_time: props
                .get("cursor-time")
                .and_then(as_number)
                .filter(|time| *time >= 0.0 && lane_owns(props, "cursor-lane", "cursor-lane")),
            cursor_marker_visible: props
                .get("cursor-marker-visible")
                .and_then(as_bool)
                .unwrap_or(true),
            cursor_line_visible: props
                .get("cursor-line-visible")
                .and_then(as_bool)
                .unwrap_or(true),
            cursor_blink: props
                .get("cursor-blink")
                .and_then(as_bool)
                .unwrap_or(false),
            cursor_marker_scale: get_num(props, "cursor-marker-scale", 1.0)
                .clamp(0.25, 4.0) as f32,
            cursor_marker_width_scale: get_num(props, "cursor-marker-width-scale", 1.0)
                .clamp(0.5, 4.0) as f32,
            cursor_marker_height_scale: get_num(props, "cursor-marker-height-scale", 1.0)
                .clamp(0.25, 4.0) as f32,
            cursor_color: resolve_named_color(props, "cursor-color", theme::CURSOR()),
            cursor_line_px: get_num(props, "cursor-line-width", 0.0).max(0.0) as f32,
            magnify_sensitivity: get_num(props, "magnify-sensitivity", 1.0),
            item_color: resolve_named_color(props, "item-color", theme::BLUE()),
            item_label_font_size: get_num(props, "item-label-font-size", 10.5).max(1.0) as f32,
            item_label_color: resolve_named_color(props, "item-label-color", theme::BLACK()),
            item_content_color: resolve_named_color(
                props,
                "item-content-color",
                crate::backend::Color { r: 0.02, g: 0.025, b: 0.03, a: 1.0 },
            ),
            item_tint: props.get("item-tint").and_then(as_bool).unwrap_or(false),
            item_tint_bright: props.get("item-tint-bright").and_then(as_bool).unwrap_or(false),
            loop_color: resolve_named_color(props, "loop-color", theme::BLUE()),
            loop_visible: props.get("loop-visible").and_then(as_bool).unwrap_or(true),
            loop_brace: loop_brace::parse(props),
            open_ended: props.get("open-ended").and_then(as_bool).unwrap_or(false),
            border_top_color: resolve_named_color(props, "border-top-color",
                crate::backend::Color { a: 0.0, ..theme::FG() }),
            border_bottom_color: resolve_named_color(props, "border-bottom-color",
                crate::backend::Color { a: 0.0, ..theme::FG() }),
            border_width: get_num(props, "border-width", 1.0).max(0.0) as f32,
            sidebar_style: get_sidebar_style(props),
            lane_scroll: get_num(props, "lane-scroll", 0.0).max(0.0),
            lane_height: props
                .get("lane-height")
                .and_then(as_number)
                .map(|height| height.max(0.2) as f32),
            item_corner_radius: get_num(props, "item-corner-radius", 0.0).max(0.0) as f32,
            title_bar_height: get_num(props, "title-bar-height", 0.0).max(0.0) as f32,
            collapsed: props.get("collapsed").and_then(as_bool).unwrap_or(false),
            scroll_viewport_height: props
                .get("scroll-viewport-height")
                .and_then(as_number)
                .map(|height| height.max(0.0) as f32),
            snap: get_num(props, "snap", 0.0).max(0.0),
            resize_snap: get_num(props, "resize-snap", get_num(props, "snap", 0.0)).max(0.0),
            resize_snap_to_grid: matches!(
                props.get("resize-snap"),
                Some(Value::Keyword(mode)) | Some(Value::String(mode)) if mode == "grid"
            ),
            marquee_snap_to_grid: matches!(
                props.get("marquee-snap"),
                Some(Value::Keyword(mode)) | Some(Value::String(mode)) if mode == "grid"
            ),
            marquee_snap_to_item_start: matches!(
                props.get("marquee-snap"),
                Some(Value::Keyword(mode)) | Some(Value::String(mode)) if mode == "item-start"
            ),
            snap_floor: matches!(
                props.get("snap-mode"),
                Some(Value::Keyword(mode)) | Some(Value::String(mode)) if mode == "floor"
            ),
            resize_snap_floor: props.get("resize-snap-mode").map_or_else(
                || {
                    matches!(
                        props.get("snap-mode"),
                        Some(Value::Keyword(mode)) | Some(Value::String(mode)) if mode == "floor"
                    )
                },
                |mode| matches!(mode, Value::Keyword(mode) | Value::String(mode) if mode == "floor"),
            ),
            min_duration: props
                .get("min-duration")
                .and_then(as_number)
                .map(|duration| duration.max(0.0001)),
            create_duration: props
                .get("create-duration")
                .and_then(as_number)
                .map(|duration| duration.max(0.0001)),
            move_alignment_helper: move_snap_mode == Some("alignment-helper"),
            move_mouse_delta: move_snap_mode == Some("mouse-delta"),
            resize_alignment_helper: matches!(
                props.get("resize-snap-mode"),
                Some(Value::Keyword(mode)) | Some(Value::String(mode)) if mode == "alignment-helper"
            ),
            resize_snap_endpoint: matches!(
                props.get("resize-snap-mode"),
                Some(Value::Keyword(mode)) | Some(Value::String(mode)) if mode == "endpoint"
            ),
            resize_direction_lock: props
                .get("resize-direction-lock")
                .and_then(as_bool)
                .unwrap_or(false),
            lane_center: props.get("lane-center").and_then(as_number),
            smooth_scroll: matches!(
                props.get("scroll-mode"),
                Some(Value::Keyword(mode)) | Some(Value::String(mode)) if mode == "smooth"
            ),
            vertical_scroll_passthrough: vertical_scroll_passthrough(props),
            tool: get_tool(props),
            lanes: get_lanes(props),
            items: match widget_id {
                Some(widget_id) => cached_items(widget_id, props),
                None => get_items(props),
            },
            selection: get_selection(props),
            selection_rect: get_selection_rect(props),
            selection_rect_style: match props.get("selection-rect-style") {
                Some(Value::Keyword(style)) | Some(Value::String(style)) if style == "region" => {
                    SelectionRectStyle::Region
                }
                _ => SelectionRectStyle::Marquee,
            },
        };
        view.lane_scroll = match view.lane_center {
            Some(center) => view.centered_lane_scroll(center),
            None => view.clamp_lane_scroll(view.lane_scroll),
        };
        view.apply_bound_channels(props);
        view.grow_items_to_playhead();
        view
    }

    /// Stretch each `:grow` item's end to the playhead when the playhead is
    /// past it. The host pushes a growing item's end in coarse steps (one
    /// Lisp rerun per step), while the playhead is a bound field that
    /// repaints every frame; extending here keeps the recording's edge glued
    /// to the playhead line instead of trailing it in jumps. Content keeps
    /// its absolute placement exactly as an end-edge resize ghost does: the
    /// cycle is rescaled by old span / new span.
    fn grow_items_to_playhead(&mut self) {
        let Some(playhead) = self.playhead_time else {
            return;
        };
        // A recording the playhead has not reached yet (a launch quantized
        // ahead of it) holds nothing to draw.
        self.items.retain(|item| !item.grow || playhead >= item.start);
        for item in self.items.iter_mut().filter(|item| item.grow) {
            if playhead <= item.end {
                continue;
            }
            let old_span = (item.end - item.start).max(1e-9);
            item.end = playhead;
            if item.cycle_beats.is_some() {
                item.resolve_cycle_beats();
                continue;
            }
            let new_span = (item.end - item.start).max(1e-9);
            match item.content.as_mut() {
                Some(TimelineItemContent::Dots { cycle, .. })
                | Some(TimelineItemContent::Rings { cycle, .. }) => {
                    *cycle = (*cycle * old_span / new_span).max(1e-9);
                }
                _ => {}
            }
        }
    }

    /// Per-lane bound float channels (UI_PERFORMANCE_TUNING.md ownership
    /// boundary: gesture-only state must not be globally reactive). The
    /// arrangement publishes live drag ghosts, the click selection, the sound
    /// binding and the region highlight as reactive floats, so a drag tick
    /// repaints only the affected lane widgets instead of rerunning the
    /// arrangement effect. The geometry below is an exact port of the Lisp
    /// ghost projection it replaces (arrangement-track-ghost-clip): move is
    /// rigid, the end edge clamps to [start+1, content-length], the start
    /// edge clamps to [0, end-1] and re-anchors the content phase by the
    /// split rule (patterns wrap, takes clamp at zero).
    fn apply_bound_channels(&mut self, props: &HashMap<String, Value>) {
        // A clicked clip is usually BOTH channels (a click selects and binds
        // the sound), so pushing without the dedup would hold the same id
        // twice — and Backspace would emit two :delete-items for one clip,
        // deleting it and then erroring on the second, already-gone id.
        let mut select = |id: f64| {
            if id >= 0.0
                && !self
                    .selection
                    .iter()
                    .any(|existing| matches!(existing, Value::Number(n) if *n == id))
            {
                self.selection.push(Value::Number(id));
            }
        };
        if lane_owns(props, "selected-lane", "selected-lane") {
            select(get_num(props, "selected-id", -1.0));
        }
        if lane_owns(props, "bound-lane", "bound-lane") {
            select(get_num(props, "bound-id", -1.0));
        }
        let ghost_region_a = get_num(props, "ghost-region-a", f64::NAN);
        let ghost_region_b = get_num(props, "ghost-region-b", f64::NAN);
        let ghost_kind = if lane_owns(props, "ghost-lane-a", "ghost-lane-b") {
            get_num(props, "ghost-kind", 0.0)
        } else {
            0.0
        };
        // Region highlight: the in-flight marquee/region ghost wins over the
        // committed region; either overrides a static :selection-rect prop.
        if ghost_kind >= 3.5 && ghost_kind < 4.5 && ghost_region_a.is_finite() {
            self.selection_rect = Some(TimelineSelectionRect {
                time_a: ghost_region_a,
                time_b: ghost_region_b,
                lane_a: 0,
                lane_b: 0,
            });
        } else if get_num(props, "region-on", 0.0) > 0.5
            && lane_owns(props, "region-lane-a", "region-lane-b")
        {
            self.selection_rect = Some(TimelineSelectionRect {
                time_a: get_num(props, "region-a", 0.0),
                time_b: get_num(props, "region-b", 0.0),
                lane_a: 0,
                lane_b: 0,
            });
        }
        if ghost_kind < 0.5 {
            return;
        }
        let ghost_time = get_num(props, "ghost-time", f64::NAN);
        if !ghost_time.is_finite() {
            return;
        }
        // Region move (kind 5): every item the SOURCE rectangle covers slides
        // by the drag delta; the shifted rectangle is the region highlight.
        if ghost_kind >= 4.5 {
            if !ghost_region_a.is_finite() || !ghost_region_b.is_finite() {
                return;
            }
            for item in &mut self.items {
                if item.end > ghost_region_a && item.start < ghost_region_b {
                    item.start += ghost_time;
                    item.end += ghost_time;
                }
            }
            self.selection_rect = Some(TimelineSelectionRect {
                time_a: ghost_region_a + ghost_time,
                time_b: ghost_region_b + ghost_time,
                lane_a: 0,
                lane_b: 0,
            });
            return;
        }
        if ghost_kind >= 3.5 {
            // Kind 4 is the marquee rect alone, handled above.
            return;
        }
        let ghost_id = get_num(props, "ghost-id", f64::NAN);
        let max_end = self
            .content_length
            .filter(|_| !self.open_ended)
            .unwrap_or(f64::INFINITY);
        // The host's :min-duration, as the commit honours it, not a fixed
        // beat: zoomed in, an audio region trims to a fraction of one.
        let min_span = self.minimum_duration();
        let Some(item) = self
            .items
            .iter_mut()
            .find(|item| matches!(item.id, Value::Number(id) if id == ghost_id))
        else {
            return;
        };
        let old_span = (item.end - item.start).max(1e-9);
        if ghost_kind < 1.5 {
            // Move: rigid slide, content untouched. A clip of the host's
            // multi-selection (items flagged `:selected`) carries the rest
            // of the selection along, as the commit will.
            let carries_selection = item.selected;
            let mut delta = ghost_time.max(0.0) - item.start;
            if carries_selection {
                // The selection moves rigidly, so its earliest clip stops at
                // beat 0, as the commit clamps it.
                let earliest = self
                    .items
                    .iter()
                    .filter(|other| other.selected)
                    .map(|other| other.start)
                    .fold(f64::INFINITY, f64::min);
                delta = delta.max(-earliest);
                for other in self.items.iter_mut().filter(|other| other.selected) {
                    other.start += delta;
                    other.end += delta;
                }
                return;
            }
            item.start += delta;
            item.end += delta;
        } else if ghost_kind < 2.5 {
            // Start-edge resize: phase re-anchors by the split rule.
            let new_start = ghost_time.max(0.0).min(item.end - min_span);
            let delta = new_start - item.start;
            item.start = new_start;
            let new_span = (item.end - item.start).max(1e-9);
            if let Some(TimelineItemContent::Dots {
                cycle, phase, wrap, ..
            }) = item.content.as_mut()
            {
                let length_beats = *cycle * old_span;
                if length_beats > 0.0 {
                    let shifted = *phase + delta / length_beats;
                    *phase = if *wrap {
                        shifted.rem_euclid(1.0)
                    } else {
                        shifted.max(0.0)
                    };
                }
                *cycle = (*cycle * old_span / new_span).max(1e-9);
            }
            // Audio plays at a fixed rate: trimming the start skips the
            // audio under it instead of squeezing the rest into the span.
            if let Some(TimelineItemContent::Waveform { offset, span, .. }) = item.content.as_mut() {
                let rate = *span / old_span;
                *offset += delta * rate;
                *span = new_span * rate;
            }
        } else {
            // End-edge resize: pure occlusion, clamped to the song end.
            let new_end = ghost_time.min(max_end).max(item.start + min_span);
            item.end = new_end;
            let new_span = (item.end - item.start).max(1e-9);
            if let Some(TimelineItemContent::Dots { cycle, .. }) = item.content.as_mut() {
                *cycle = (*cycle * old_span / new_span).max(1e-9);
            }
            // Growing reveals more audio (or more loop passes); it never
            // stretches what is there.
            if let Some(TimelineItemContent::Waveform { span, .. }) = item.content.as_mut() {
                *span *= new_span / old_span;
            }
        }
    }

    fn content_rect(&self) -> Rect {
        self.time_viewport().content_rect()
    }

    fn unavailable_rect(&self) -> Option<(f32, f32, f32, f32)> {
        if self.open_ended {
            return None;
        }
        let content_length = self.content_length?;
        if content_length >= self.view_start + self.view_duration {
            return None;
        }
        let content = self.content_rect();
        if content.width <= 0.0 || self.rect.width <= 0.0 || self.rect.height <= 0.0 {
            return None;
        }
        let start_time = content_length.max(self.view_start);
        let x = self.x_for_time(start_time).max(content.col);
        let width = (self.rect.col + self.rect.width - x).max(0.0);
        if width <= 0.0 {
            return None;
        }
        Some((x, self.rect.row, width, self.rect.height))
    }

    /// The time outside the loop, shaded like the time past the end: before
    /// `:content-start`, or with a `:loop-brace-style :bar` brace, before
    /// its start and from its end to `:content-length`.
    fn outside_loop_rects(&self) -> Vec<(f32, f32, f32, f32)> {
        let content = self.content_rect();
        if content.width <= 0.0 || self.rect.height <= 0.0 {
            return Vec::new();
        }
        let mut spans = Vec::new();
        match self.loop_brace.filter(|brace| brace.bar) {
            Some(brace) => {
                spans.push((0.0, brace.start));
                if let Some(length) = self.content_length {
                    spans.push((brace.end, length));
                }
            }
            None => spans.extend(self.content_start.map(|start| (0.0, start))),
        }
        let view_end = self.view_start + self.view_duration;
        spans
            .into_iter()
            .filter_map(|(from, to)| {
                let (from, to) = (from.max(self.view_start), to.min(view_end));
                if to <= from {
                    return None;
                }
                let x0 = self.x_for_time(from).max(content.col);
                let x1 = self.x_for_time(to).min(content.col + content.width);
                (x1 > x0).then_some((x0, self.rect.row, x1 - x0, self.rect.height))
            })
            .collect()
    }

    /// The loop band's vertical extent inside the header — the SAME geometry
    /// the metal renderer draws (clip-edit-target spec 5.1: band-BODY drag =
    /// slide window; the ruler rows above the band must keep scrubbing).
    fn loop_band_rows(&self) -> Option<(f32, f32)> {
        let chrome = (self.header_height - self.header_bottom_gutter).max(0.0);
        if !self.loop_visible || chrome <= 0.2 {
            return None;
        }
        let y = self.rect.row + (chrome * 0.55).min(chrome - 0.18);
        let bottom_inset = 0.08_f32.min(chrome * 0.12);
        let height = (chrome - (y - self.rect.row) - bottom_inset).max(0.12);
        Some((y, y + height))
    }

    fn loop_band_rect(&self) -> Option<(f32, f32)> {
        if !self.loop_visible {
            return None;
        }

        let content_length = self.content_length?;
        if content_length <= 0.0 {
            return None;
        }
        let view_end = self.view_start + self.view_duration;
        if view_end <= 0.0 || self.view_start >= content_length {
            return None;
        }
        let content = self.content_rect();
        let band_start = self.content_start.unwrap_or(0.0).min(content_length);
        if band_start >= view_end {
            return None;
        }
        let start = self
            .x_for_time(band_start.max(self.view_start))
            .max(content.col);
        let end = self
            .x_for_time(content_length.min(view_end))
            .min(content.col + content.width);
        if end <= start {
            return None;
        }
        Some((start, end - start))
    }

    /// A start-edge drag at `time`: whole steps, at least one before the end.
    fn content_start_at(&self, time: f64) -> f64 {
        let end = self.content_length.unwrap_or(1.0).max(1.0);
        time.round().clamp(0.0, end - 1.0)
    }

    fn minimum_duration(&self) -> f64 {
        self.min_duration
            .unwrap_or_else(|| self.effective_resize_snap())
            .max(0.0001)
    }

    fn default_create_duration(&self) -> f64 {
        self.create_duration
            .unwrap_or_else(|| self.minimum_duration())
            .max(self.minimum_duration())
    }

    fn minimum_end_for(&self, item: &TimelineItem) -> f64 {
        item.start + self.minimum_duration()
    }

    fn bounded_span(&self, start_time: f64, current_time: f64) -> (f64, f64) {
        let min_duration = self.minimum_duration();
        if current_time >= start_time {
            (start_time, current_time.max(start_time + min_duration))
        } else {
            (current_time, start_time.max(current_time + min_duration))
        }
    }

    fn lane_height(&self) -> f32 {
        if let Some(lane_height) = self.lane_height {
            return lane_height.max(0.2);
        }
        let content = self.content_rect();
        let first_visible_lane = self.lane_scroll.floor().max(0.0) as usize;
        let lane_count = self.lanes.len().saturating_sub(first_visible_lane).max(1);
        let visible_lanes = (content.height.ceil().max(1.0) as usize)
            .min(lane_count)
            .max(1);
        (content.height / visible_lanes as f32).max(0.2)
    }

    fn max_lane_scroll(&self) -> f64 {
        let scroll_content_height = self
            .scroll_viewport_height
            .map(|height| (height - self.header_height).max(0.0))
            .unwrap_or(self.content_rect().height);
        if scroll_content_height <= 0.0 || self.lanes.is_empty() {
            return 0.0;
        }
        self.lane_scroll_range(scroll_content_height).1
    }

    /// The lanes a `height` shows, and the furthest scroll that keeps them full.
    fn lane_scroll_range(&self, height: f32) -> (f64, f64) {
        let lane_height = self.lane_height().max(0.2) as f64;
        let visible = (height as f64 / lane_height).max(1.0);
        (visible, (self.lanes.len() as f64 - visible).max(0.0))
    }

    fn clamp_lane_scroll(&self, lane_scroll: f64) -> f64 {
        lane_scroll.max(0.0).min(self.max_lane_scroll())
    }

    /// The lane scroll that puts lane position `center` mid-viewport, using
    /// the rendered content height (not `:scroll-viewport-height`, which a
    /// caller sizes for its smallest pane).
    fn centered_lane_scroll(&self, center: f64) -> f64 {
        let (visible, max_scroll) = self.lane_scroll_range(self.content_rect().height);
        (center - visible * 0.5).clamp(0.0, max_scroll)
    }

    /// A lane zoom by `factor` anchored at `local_row`.
    fn zoom_lanes_action(&self, local_row: f32, factor: f64) -> Value {
        action_map(vec![
            ("type", keyword(":zoom-lanes")),
            (
                "anchor-lane",
                Value::Number(self.anchor_lane_at_row(local_row)),
            ),
            ("factor", Value::Number(factor)),
            // The scroll the anchor was measured against (`:lane-center`
            // can make it differ from the caller's `:lane-scroll`).
            ("lane-scroll", Value::Number(self.lane_scroll)),
        ])
    }

    fn anchor_lane_at_row(&self, local_row: f32) -> f64 {
        let content = self.content_rect();
        if content.height == 0.0 {
            return self.lane_scroll;
        }
        let relative = ((local_row - content.row) / self.lane_height()).max(0.0) as f64;
        self.lane_scroll + relative
    }

    fn visible_lane_rows(&self, lane_index: usize) -> Option<(u16, u16)> {
        let content = self.content_rect();
        if content.height == 0.0 {
            return None;
        }
        let lane_height = self.lane_height();
        let row_start = content.row + (lane_index as f32 - self.lane_scroll as f32) * lane_height;
        let row_end = row_start + lane_height;
        let clip_top = content.row;
        let clip_bottom = content.row + content.height;
        let row_start = row_start.max(clip_top);
        let row_end = row_end.min(clip_bottom);
        if row_end <= row_start {
            return None;
        }
        Some((
            row_start.round() as u16,
            row_end.max(row_start + 1.0).round() as u16,
        ))
    }

    fn lane_at_row(&self, local_row: f32) -> usize {
        let content = self.content_rect();
        if content.height == 0.0 {
            return 0;
        }
        let relative = ((local_row - content.row) / self.lane_height()).max(0.0) as f64;
        ((self.lane_scroll + relative).floor().max(0.0) as usize)
            .min(self.lanes.len().saturating_sub(1))
    }

    fn time_at_col(&self, local_col: f32) -> f64 {
        self.time_viewport().time_at_col(local_col)
    }

    fn snap_value(&self, time: f64, snap: f64, floor: bool) -> f64 {
        if snap <= 0.0 {
            time
        } else if floor {
            (time / snap).floor() * snap
        } else {
            (time / snap).round() * snap
        }
    }

    fn snap_time(&self, time: f64) -> f64 {
        self.snap_value(time, self.snap, self.snap_floor)
    }

    fn snap_resize_time(&self, time: f64) -> f64 {
        self.snap_value(time, self.effective_resize_snap(), self.resize_snap_floor)
    }

    fn snap_edit_time(&self, time: f64) -> f64 {
        self.snap_value(time, self.effective_resize_snap(), true)
    }

    fn drawn_grid_step(&self) -> f64 {
        self.time_viewport()
            .grid_step(self.time_ruler.as_ref())
            .max(0.0001)
    }

    fn snap_grid_step(&self) -> f64 {
        (self.drawn_grid_step() / self.snap_subdivide.clamp(1.0, 8.0)).max(0.0001)
    }

    fn alignment_helper_grid_step(&self) -> f64 {
        self.snap_grid_step()
    }

    fn alignment_helper_snapped_time(
        &self,
        raw_time: f64,
        anchor_cell_start: f64,
        previous_cell_snap_start: f64,
        anchor_has_delay: bool,
        grid: f64,
    ) -> f64 {
        if anchor_has_delay && raw_time < anchor_cell_start && raw_time > previous_cell_snap_start {
            anchor_cell_start
        } else {
            (raw_time / grid).floor() * grid
        }
    }

    fn alignment_helper_time_for_drag(
        &self,
        raw_time: f64,
        anchor_time: f64,
        gesture_value: &Value,
    ) -> f64 {
        let grid = self.alignment_helper_grid_step();
        let anchor_cell_start = (anchor_time / grid).floor() * grid;
        let anchor_cell_end = anchor_cell_start + grid;
        let previous_cell_snap_start =
            anchor_cell_start - grid * (1.0 - ALIGNMENT_HELPER_BACKWARD_SNAP_PROXIMITY);
        let anchor_has_delay = anchor_time > anchor_cell_start + f64::EPSILON;
        let has_snapped = map_bool(gesture_value, "move-snapped");

        if has_snapped {
            return self.alignment_helper_snapped_time(
                raw_time,
                anchor_cell_start,
                previous_cell_snap_start,
                anchor_has_delay,
                grid,
            );
        }

        if raw_time >= anchor_cell_end
            || (raw_time < anchor_cell_start && anchor_has_delay)
            || raw_time <= previous_cell_snap_start
        {
            set_map_bool(gesture_value, "move-snapped", true);
            self.alignment_helper_snapped_time(
                raw_time,
                anchor_cell_start,
                previous_cell_snap_start,
                anchor_has_delay,
                grid,
            )
        } else {
            raw_time
        }
    }

    fn move_start_for_drag(
        &self,
        raw_time: f64,
        snapped_time: f64,
        gesture_value: &Value,
        gesture: &HashMap<String, Value>,
        anchor_start: f64,
    ) -> Option<f64> {
        if self.move_mouse_delta {
            let raw_time_offset = as_number(
                gesture
                    .get("raw-time-offset")
                    .or_else(|| gesture.get("time-offset"))?,
            )?;
            let latched = map_bool(gesture_value, "move-snapped");
            let (start, snapped) =
                self.mouse_delta_move_start(raw_time - raw_time_offset, anchor_start, latched);
            if snapped {
                set_map_bool(gesture_value, "move-snapped", true);
            }
            return Some(start);
        }
        if !self.move_alignment_helper {
            let time_offset = as_number(gesture.get("time-offset")?)?;
            return Some(self.snap_time(snapped_time - time_offset));
        }

        let raw_time_offset = as_number(
            gesture
                .get("raw-time-offset")
                .or_else(|| gesture.get("time-offset"))?,
        )?;
        let raw_start = raw_time - raw_time_offset;
        Some(self.alignment_helper_time_for_drag(raw_start, anchor_start, gesture_value))
    }

    /// `:move-snap-mode :mouse-delta` (Ableton's note drag), a pure function
    /// of the pointer's travel since the press (`delta`, in grid steps of
    /// the zoom-adaptive ruler):
    /// - between the grid lines just below and just above the original
    ///   start the note moves freely;
    /// - forward, the first snap is its start crossing the line above; the
    ///   next comes at 1.5 steps of travel, then one per step (the snapped
    ///   offset from the original cell is `round(delta)`, never below that
    ///   first line);
    /// - backward, the first snap is its start crossing the line below, then
    ///   one per further step of travel;
    /// - once a gesture has snapped (`latched`), it never moves freely again:
    ///   back between those two lines, the start takes the nearest line.
    ///
    /// Returns the start and whether it is snapped.
    fn mouse_delta_move_start(&self, raw_start: f64, anchor_start: f64, latched: bool) -> (f64, bool) {
        const EPS: f64 = 1e-9;
        let grid = self.alignment_helper_grid_step();
        let cell = (anchor_start / grid + EPS).floor();
        let on_grid = (anchor_start / grid - cell).abs() < 1e-6;
        let line_above = (cell + 1.0) * grid;
        let line_below = if on_grid { (cell - 1.0) * grid } else { cell * grid };
        if raw_start >= line_above - EPS {
            let delta = (raw_start - anchor_start) / grid;
            let stepped = (cell + (delta + 0.5 + EPS).floor()) * grid;
            (stepped.max(line_above), true)
        } else if raw_start <= line_below + EPS {
            ((raw_start / grid - EPS).ceil() * grid, true)
        } else if latched {
            ((raw_start / grid).round() * grid, true)
        } else {
            (raw_start, false)
        }
    }

    fn resize_end_for_drag(
        &self,
        raw_time: f64,
        snapped_resize_time: f64,
        gesture_value: &Value,
        gesture: &HashMap<String, Value>,
        anchor_end: f64,
    ) -> Option<f64> {
        if !self.resize_alignment_helper {
            return Some(snapped_resize_time);
        }

        let raw_time_offset = as_number(gesture.get("raw-time-offset")?)?;
        let raw_end = raw_time - raw_time_offset;
        Some(self.alignment_helper_time_for_drag(raw_end, anchor_end, gesture_value))
    }

    /// `:resize-direction-lock`: the gesture's first movement picks what it
    /// does. Left first shrinks: the end follows the pointer unsnapped for
    /// the rest of the gesture, even back past where it started. Right first
    /// grows: the duration takes whole multiples of the grid step and never
    /// drops below the original, so swinging back left returns the note to
    /// its original length instead of flooring it to its grid cell (which
    /// collapsed a short note to `:min-duration`).
    fn direction_locked_resize_end(
        &self,
        raw_time: f64,
        gesture_value: &Value,
        gesture: &HashMap<String, Value>,
        anchor_end: f64,
        start: f64,
    ) -> Option<f64> {
        let raw_end = raw_time - as_number(gesture.get("raw-time-offset")?)?;
        if !map_bool(gesture_value, "resize-grow") && !map_bool(gesture_value, "resize-shrink") {
            // A quarter column of dead zone so the click itself never picks.
            let content = self.content_rect();
            let threshold = self.view_duration / content.width.max(1.0) as f64 * 0.25;
            if raw_end > anchor_end + threshold {
                set_map_bool(gesture_value, "resize-grow", true);
            } else if raw_end < anchor_end - threshold {
                set_map_bool(gesture_value, "resize-shrink", true);
            } else {
                return Some(anchor_end);
            }
        }
        if map_bool(gesture_value, "resize-shrink") {
            return Some(raw_end);
        }
        let grid = self.alignment_helper_grid_step();
        let original = anchor_end - start;
        let cells = ((raw_end - start) / grid + 1e-9).floor();
        Some(start + original.max(cells * grid))
    }

    /// Start-edge mirror of `resize_end_for_drag`
    /// (docs/arrangement-region-editing-spec.md 3.1): same snap ladder, same
    /// alignment-helper behavior, anchored on the item's start.
    fn resize_start_for_drag(
        &self,
        raw_time: f64,
        snapped_resize_time: f64,
        gesture_value: &Value,
        gesture: &HashMap<String, Value>,
        anchor_start: f64,
    ) -> Option<f64> {
        if !self.resize_alignment_helper {
            return Some(snapped_resize_time);
        }

        let raw_time_offset = as_number(gesture.get("raw-time-offset")?)?;
        let raw_start = raw_time - raw_time_offset;
        Some(self.alignment_helper_time_for_drag(raw_start, anchor_start, gesture_value))
    }

    /// Ordered marquee span, grid-quantized under `:marquee-snap :grid`
    /// (docs/arrangement-region-editing-spec.md 4.3): each edge snaps to the
    /// NEAREST line of the zoom-adaptive ladder, as Ableton's selection does,
    /// so a drag started in a clip's second half selects from there instead
    /// of jumping back a whole cell to the clip's start. A span that snaps to
    /// nothing (a short or vertical-only drag between two lines) widens to
    /// the one cell the pointer is in rather than selecting zero time.
    fn marquee_span(&self, time_a: f64, time_b: f64) -> (f64, f64) {
        let low = time_a.min(time_b);
        let high = time_a.max(time_b);
        if !self.marquee_snap_to_grid {
            return (low, high);
        }
        let grid = self.alignment_helper_grid_step();
        let start = (low / grid).round() * grid;
        let end = (high / grid).round() * grid;
        if end > start + f64::EPSILON {
            return (start, end);
        }
        let cell = (low / grid).floor() * grid;
        (cell, cell + grid)
    }

    /// `:resize-snap-mode :endpoint`: quantizes the note's END POINT to the
    /// active snap gridlines (`effective_resize_snap()`), never to
    /// `start + k * grid`, so an off-grid note's end still lands cleanly on
    /// gridlines. Before latching onto a gridline, it only snaps once the
    /// dragged end enters a valid gridline's rounding zone in the direction of
    /// movement (never jumping opposite the drag on tiny/off-grid notes). Once
    /// latched (or after free Cmd movement), subsequent frames snap to the
    /// nearest valid gridline `>= start + min_duration`.
    fn endpoint_resize_end(
        &self,
        raw_end: f64,
        anchor_end: f64,
        item: &TimelineItem,
        gesture_value: &Value,
    ) -> Option<f64> {
        const EPS: f64 = 1e-9;
        let grid = self.effective_resize_snap().max(0.0001);
        let min_end = self.minimum_end_for(item);
        let min_grid_end = ((min_end - EPS) / grid).ceil() * grid;
        let rounded = (raw_end / grid).round() * grid;
        if map_bool(gesture_value, "move-snapped") || map_bool(gesture_value, "moved") {
            set_map_bool(gesture_value, "move-snapped", true);
            return Some(rounded.max(min_grid_end));
        }
        let moving_right = raw_end > anchor_end + EPS;
        let moving_left = raw_end < anchor_end - EPS;
        let valid_target = rounded >= min_grid_end - EPS
            && ((moving_right && rounded > anchor_end + EPS)
                || (moving_left && rounded < anchor_end - EPS));
        if !valid_target {
            return None;
        }
        set_map_bool(gesture_value, "move-snapped", true);
        Some(rounded.max(min_grid_end))
    }

    fn effective_resize_snap(&self) -> f64 {
        if self.resize_snap_to_grid {
            self.snap_grid_step()
        } else {
            self.resize_snap
        }
    }

    fn playhead_col(&self) -> Option<u16> {
        self.time_viewport().playhead_col(self.playhead_time)
    }

    fn grid_columns(&self) -> Vec<(u16, bool)> {
        self.time_viewport().grid_columns(self.time_ruler.as_ref())
    }

    fn time_ruler_labels(&self) -> Vec<(u16, String)> {
        self.time_viewport()
            .time_ruler_labels(self.time_ruler.as_ref())
    }

    fn metal_grid_lines(&self) -> Vec<(f32, bool)> {
        self.time_viewport()
            .metal_grid_lines(self.time_ruler.as_ref())
    }

    fn metal_time_ruler_labels(&self) -> Vec<(f32, String)> {
        self.time_viewport()
            .metal_time_ruler_labels(self.time_ruler.as_ref())
    }

    fn edge_for_time(&self, time: f64) -> f32 {
        self.time_viewport().edge_for_time(time)
    }

    fn x_for_time(&self, time: f64) -> f32 {
        self.time_viewport().x_for_time(time)
    }

    fn metal_playhead_x(&self) -> Option<f32> {
        self.time_viewport().metal_playhead_x(self.playhead_time)
    }

    fn cursor_col(&self) -> Option<u16> {
        self.time_viewport().playhead_col(self.cursor_time)
    }

    fn metal_cursor_x(&self) -> Option<f32> {
        self.time_viewport().metal_playhead_x(self.cursor_time)
    }

    fn cursor_marker_top(&self, marker_height: f32) -> f32 {
        let content_top = self.content_rect().row;
        if self.header_bottom_gutter <= 0.0 || self.selection_stretch {
            return content_top;
        }
        let gutter_top = content_top - self.header_bottom_gutter;
        gutter_top + (self.header_bottom_gutter - marker_height).max(0.0) * 0.5
    }

    fn selection_stretch_strip_rows(&self) -> Option<(f32, f32)> {
        if !self.selection_stretch || self.header_bottom_gutter <= 0.2 || self.header_height <= 0.2 {
            return None;
        }
        let top = self.rect.row + (self.header_height - self.header_bottom_gutter).max(0.0);
        let bottom = self.rect.row + self.header_height;
        (bottom > top + 0.1).then_some((top, bottom))
    }

    fn selection_stretch_span(&self) -> Option<SelectionStretchSpan> {
        self.selection_stretch_strip_rows()?;
        let mut count = 0usize;
        let mut min_start = f64::INFINITY;
        let mut max_start = f64::NEG_INFINITY;
        let mut max_end = f64::NEG_INFINITY;
        for item in &self.items {
            if !self.item_selected(item) {
                continue;
            }
            count += 1;
            min_start = min_start.min(item.start);
            max_start = max_start.max(item.start);
            max_end = max_end.max(item.end);
        }
        if count < 2 || !min_start.is_finite() || !max_end.is_finite() {
            return None;
        }
        let left_marker = min_start;
        let right_marker = if max_start > min_start + 1e-6 {
            max_start
        } else {
            max_end
        };
        if right_marker <= left_marker + 1e-6 {
            return None;
        }
        Some(SelectionStretchSpan {
            bar_start: min_start,
            bar_end: max_end.max(right_marker),
            left_marker,
            right_marker,
        })
    }

    fn stretch_marker_hit(&self, local_col: f32, local_row: f32) -> Option<HoverEdge> {
        let (strip_top, strip_bottom) = self.selection_stretch_strip_rows()?;
        if local_row < strip_top || local_row >= strip_bottom {
            return None;
        }
        let span = self.selection_stretch_span()?;
        let content = self.content_rect();
        let view_end = self.view_start + self.view_duration;
        let hit_half = 0.9_f32;
        let mut best: Option<(f32, HoverEdge)> = None;
        for (edge, time) in [
            (HoverEdge::Start, span.left_marker),
            (HoverEdge::End, span.right_marker),
        ] {
            if time < self.view_start || time > view_end {
                continue;
            }
            let x = self.x_for_time(time);
            if x < content.col - hit_half || x > content.col + content.width + hit_half {
                continue;
            }
            let dist = (local_col - x).abs();
            if dist <= hit_half && best.is_none_or(|(best_dist, _)| dist < best_dist) {
                best = Some((dist, edge));
            }
        }
        best.map(|(_, edge)| edge)
    }

    fn cursor_snap_time(&self, time: f64) -> f64 {
        let grid = self.drawn_grid_step();
        (time / grid).round() * grid
    }

    fn metal_lane_rect(&self, lane_index: usize) -> Option<(f32, f32)> {
        let content = self.content_rect();
        if content.height == 0.0 {
            return None;
        }
        let lane_height = self.lane_height();
        let top = content.row + (lane_index as f32 - self.lane_scroll as f32) * lane_height;
        let bottom = top + lane_height;
        let clip_top = content.row;
        let clip_bottom = content.row + content.height;
        let visible_top = top.max(clip_top);
        let visible_bottom = bottom.min(clip_bottom);
        if visible_bottom <= visible_top {
            return None;
        }
        Some((visible_top, (visible_bottom - visible_top).max(0.25)))
    }

    fn metal_item_rect(&self, item: &TimelineItem) -> Option<(f32, f32, f32, f32)> {
        let (y, height) = self.metal_lane_rect(item.lane)?;
        let view_end = self.view_start + self.view_duration;
        if item.end <= self.view_start || item.start >= view_end {
            return None;
        }
        let start = item.start.max(self.view_start);
        let end = item.end.min(view_end);
        let x = self.x_for_time(start);
        let x_end = self.x_for_time(end);
        Some((x, y, (x_end - x).max(0.25), height))
    }

    /// An item's fill geometry: the rect its TRUE `[start, end)` span would
    /// occupy (which may run past either side of the view) plus the
    /// horizontal window that geometry must be clipped to. Rounded corners
    /// then only appear at the item's real edges — an item scrolled partly
    /// off-screen is cut square at the viewport edge instead of looking like
    /// a shorter clip that begins there.
    fn item_fill_rect(&self, item: &TimelineItem, row: f32, height: f32) -> (Rect, (f32, f32)) {
        let content = self.content_rect();
        let left = self.unclamped_x_for_time(item.start);
        let right = self.unclamped_x_for_time(item.end);
        (
            Rect {
                row,
                col: left,
                width: (right - left).max(0.25),
                height,
            },
            (content.col, content.col + content.width),
        )
    }

    /// `x_for_time` clamps to the visible window; this doesn't, so off-screen
    /// item edges keep their true position (bounded to one viewport width
    /// either side, which is off-screen enough and keeps the math finite).
    fn unclamped_x_for_time(&self, time: f64) -> f32 {
        let content = self.content_rect();
        if content.width == 0.0 {
            return content.col;
        }
        let position = content.col as f64
            + content.width as f64 * ((time - self.view_start) / self.view_duration.max(0.0001));
        (position as f32).clamp(
            content.col - content.width,
            content.col + content.width * 2.0,
        )
    }

    fn item_selected(&self, item: &TimelineItem) -> bool {
        item.selected || self.selection.iter().any(|id| id == &item.id)
    }

    fn metal_selection_rect(&self) -> Option<(f32, f32, f32, f32)> {
        let selection = self.selection_rect.as_ref()?;
        let content = self.content_rect();
        let time_a = selection.time_a.min(selection.time_b);
        let time_b = selection.time_a.max(selection.time_b);
        let view_end = self.view_start + self.view_duration;
        if time_b <= self.view_start || time_a >= view_end {
            return None;
        }

        let x0 = self
            .x_for_time(time_a.max(self.view_start))
            .max(content.col);
        let x1 = self
            .x_for_time(time_b.min(view_end))
            .min(content.col + content.width);
        if x1 <= x0 {
            return None;
        }

        let lane_a = selection.lane_a.min(selection.lane_b);
        let lane_b = selection.lane_a.max(selection.lane_b);
        let top = content.row + (lane_a as f32 - self.lane_scroll as f32) * self.lane_height();
        let bottom =
            content.row + ((lane_b + 1) as f32 - self.lane_scroll as f32) * self.lane_height();
        let y0 = top.max(content.row);
        let y1 = bottom.min(content.row + content.height);
        if y1 <= y0 {
            return None;
        }
        Some((x0, y0, x1 - x0, y1 - y0))
    }

    fn item_rect(&self, item: &TimelineItem) -> Option<Rect> {
        let content = self.content_rect();
        let (row_start, row_height) = self.metal_lane_rect(item.lane)?;
        let view_end = self.view_start + self.view_duration;
        if item.end <= self.view_start || item.start >= view_end {
            return None;
        }
        let start_edge = self.edge_for_time(item.start);
        let end_edge = self.edge_for_time(item.end);
        let start_col = content.col + start_edge.min((content.width - 1.0).max(0.0));
        let width = (end_edge - start_edge).max(1.0);
        Some(Rect {
            row: row_start,
            col: start_col.min(content.col + (content.width - 1.0).max(0.0)),
            width: width.min(content.width),
            height: row_height.max(0.25),
        })
    }

    /// Whether items draw a title bar at all
    /// (docs/arrangement-region-editing-spec.md 3.1).
    fn has_title_bar(&self) -> bool {
        self.title_bar_height > 0.0
    }

    /// Bottom row of an item's title bar, or `None` when the bar is off. The
    /// bar never eats the whole item: a body row always remains so the clip
    /// keeps a selection surface even in a short lane.
    fn item_title_bar_bottom(&self, rect: &Rect) -> Option<f32> {
        if !self.has_title_bar() {
            return None;
        }
        if self.collapsed {
            return Some(rect.row + rect.height);
        }
        let height = self.title_bar_height.min(rect.height * 0.5);
        (height > 0.0).then(|| rect.row + height)
    }

    fn hit_item_rect(&self, item: &TimelineItem) -> Option<Rect> {
        let (col, row, width, height) = self.metal_item_rect(item)?;
        Some(Rect {
            row,
            col,
            width,
            height,
        })
    }

    fn hit_test(&self, local_col: f32, local_row: f32) -> Option<HitRegion> {
        if local_col < self.rect.col || local_row < self.rect.row {
            return None;
        }
        if local_col < self.rect.col + self.sidebar_width {
            let lane = self.lane_at_row(local_row);
            return Some(HitRegion::Sidebar { lane });
        }
        if local_row < self.rect.row + self.header_height {
            if let Some(edge) = self.stretch_marker_hit(local_col, local_row) {
                return Some(HitRegion::StretchMarker { edge });
            }
            if let Some(part) = self.loop_brace_hit(local_col, local_row) {
                return Some(HitRegion::LoopBrace(part));
            }
            if self.loop_visible && self.loop_brace.is_none() && self.content_length.is_some() {
                let content = self.content_rect();
                let content_end = self.x_for_time(self.content_length?);
                let edge_slop = 0.75;
                if content_end >= content.col
                    && content_end <= content.col + content.width
                    && local_col >= content_end - edge_slop
                    && local_col <= content_end + edge_slop
                {
                    return Some(HitRegion::ContentLengthEnd);
                }
                if let Some(start) = self.content_start {
                    let start_x = self.x_for_time(start);
                    if start_x >= content.col
                        && start_x <= content.col + content.width
                        && local_col >= start_x - edge_slop
                        && local_col <= start_x + edge_slop
                    {
                        return Some(HitRegion::ContentLengthStart);
                    }
                }
            }
            return Some(HitRegion::Header);
        }
        // A handle hit INSIDE an item always beats a slop hit from a
        // neighbour that merely ends/starts nearby: back-to-back clips share
        // a boundary, and without this the two slop zones overlap and the
        // winner is decided by draw order — grabbing a clip's end edge would
        // flip to resizing the NEXT clip's start a pixel later. Slop hits are
        // therefore collected as a fallback (preferring the closest edge) and
        // only used when no item contains the pointer at all.
        let mut slop_hit: Option<(f32, HitRegion)> = None;
        for item in self.items.iter().rev() {
            let Some(rect) = self.hit_item_rect(item) else {
                continue;
            };
            if local_row < rect.row || local_row >= rect.row + rect.height {
                continue;
            }

            let left = rect.col;
            let right = rect.col + rect.width;
            // Title-barred clips keep Ableton's narrow fixed-width grips on the
            // title bar. Bar-less items (piano roll notes) devote at most 20%
            // of the note's interior to the end resize grip (capped at 2.0
            // cells on wide notes), leaving at least 80% of even tiny notes for
            // move/select, while the outside slop just right of the note stays
            // a forgiving resize target.
            let handle_width = if self.has_title_bar() {
                (rect.width * 0.24).clamp(0.5, 1.25)
            } else {
                (rect.width * 0.20).min(2.0)
            };
            let outside_slop = 0.75;

            // With a title bar the drag handles live on the bar only, so the
            // body stays a pure selection surface
            // (docs/arrangement-region-editing-spec.md 3.1). Without one
            // (piano roll) the end handle spans the item's full height and
            // stays available even on narrow notes via the 20% interior strip
            // plus the outside-right slop.
            let title_bar_bottom = self.item_title_bar_bottom(&rect);
            let in_title_bar = match title_bar_bottom {
                Some(bottom) => local_row < bottom,
                None => true,
            };
            let has_handles = if title_bar_bottom.is_some() {
                in_title_bar && rect.width > 1.0
            } else {
                true
            };
            // `hit_item_rect` clamps a clip that begins left of the view to the
            // content's left edge, so `left` is NOT the clip's start edge for
            // a scrolled-off clip. Offering a start grip there would trim an
            // invisible boundary on what looks like a plain title-bar drag.
            let start_edge_visible = item.start >= self.view_start;

            if local_col >= left && local_col < right {
                if has_handles && local_col >= right - handle_width {
                    return Some(HitRegion::ItemEdgeEnd { item: item.clone() });
                }
                if has_handles
                    && start_edge_visible
                    && title_bar_bottom.is_some()
                    && local_col <= left + handle_width
                {
                    return Some(HitRegion::ItemEdgeStart { item: item.clone() });
                }
                if in_title_bar && title_bar_bottom.is_some() {
                    return Some(HitRegion::ItemTitleBar { item: item.clone() });
                }
                return Some(HitRegion::ItemBody { item: item.clone() });
            }

            if has_handles {
                if local_col >= right && local_col <= right + outside_slop {
                    let dist = local_col - right;
                    if slop_hit.as_ref().is_none_or(|(best, _)| dist < *best) {
                        slop_hit = Some((dist, HitRegion::ItemEdgeEnd { item: item.clone() }));
                    }
                } else if title_bar_bottom.is_some()
                    && start_edge_visible
                    && local_col <= left
                    && local_col >= left - outside_slop
                {
                    let dist = left - local_col;
                    if slop_hit.as_ref().is_none_or(|(best, _)| dist < *best) {
                        slop_hit = Some((dist, HitRegion::ItemEdgeStart { item: item.clone() }));
                    }
                }
            }
        }
        slop_hit.map(|(_, hit)| hit).or(Some(HitRegion::Background {
            time: self.time_at_col(local_col),
        }))
    }

    fn slip_target(&self, local_col: f32, local_row: f32, modifiers: KeyModifiers) -> Option<TimelineItem> {
        if self.tool != TimelineTool::Pointer
            || !(modifiers.contains(KeyModifiers::ALT) && snap_bypassed(modifiers))
        {
            return None;
        }
        match self.hit_test(local_col, local_row)? {
            HitRegion::ItemBody { item } | HitRegion::ItemTitleBar { item }
                if matches!(item.content, Some(TimelineItemContent::Waveform { .. })) =>
            {
                Some(item)
            }
            _ => None,
        }
    }

    fn begin_gesture(&self, local_col: f32, local_row: f32) -> Option<Value> {
        self.begin_gesture_with_modifiers(local_col, local_row, KeyModifiers::NONE)
    }

    fn begin_gesture_with_modifiers(
        &self,
        local_col: f32,
        local_row: f32,
        modifiers: KeyModifiers,
    ) -> Option<Value> {
        if let Some(item) = self.slip_target(local_col, local_row, modifiers) {
            return Some(map_value(vec![
                ("kind", keyword(":slip")),
                ("id", item.id),
                ("last-time", Value::Number(self.time_at_col(local_col))),
            ]));
        }
        if self.tool == TimelineTool::Pointer {
            if let Some((item, spot, (body_top, body_height))) = fades::hit(self, local_col, local_row) {
                return Some(map_value(vec![
                    ("kind", keyword(":fade")),
                    ("id", item.id),
                    ("handle", fades::handle_keyword(spot.handle)),
                    ("curve", Value::Bool(spot.handle.is_curve())),
                    ("anchor-raw", Value::Number(self.time_at_col(local_col))),
                    ("anchor-time", Value::Number(spot.time)),
                    ("item-start", Value::Number(item.start)),
                    ("item-end", Value::Number(item.end)),
                    ("body-top", Value::Number(body_top as f64)),
                    ("body-height", Value::Number(body_height as f64)),
                ]));
            }
        }
        let hit = self.hit_test(local_col, local_row)?;
        let current_time = self.snap_time(self.time_at_col(local_col));
        let current_marquee_time = self.time_at_col(local_col);
        let current_lane = self.lane_at_row(local_row);
        match self.tool {
            TimelineTool::Pointer => match hit {
                // With a title bar the body is a region-selection surface,
                // not a move surface (docs/arrangement-region-editing-spec.md
                // 3.1); moves start from the bar instead.
                HitRegion::ItemBody { .. } if self.has_title_bar() => Some(map_value(vec![
                    ("kind", keyword(":marquee")),
                    ("time", Value::Number(current_marquee_time)),
                    ("lane", Value::Number(current_lane as f64)),
                    ("row", Value::Number(local_row as f64)),
                    // A body marquee starts on a clip the pointer-down
                    // already selected; a zero-movement release must not
                    // then clear that selection the way a background click
                    // does.
                    ("origin", keyword(":item-body")),
                ])),
                HitRegion::ItemBody { item } | HitRegion::ItemTitleBar { item } => {
                    let ids = if self.item_selected(&item) {
                        self.selected_ids_for(item.id.clone())
                    } else {
                        vec![item.id.clone()]
                    };
                    let preserve_multi_select = ids.len() > 1;
                    let raw_time = self.time_at_col(local_col);
                    // Captured at press: the drag clamp must not read the
                    // item list again mid-gesture, because the host's ghost
                    // projection rewrites the dragged item's start there.
                    let min_start = self.min_selected_start(&ids).unwrap_or(item.start);
                    Some(map_value(vec![
                        ("kind", keyword(":move")),
                        ("ids", list_value(ids)),
                        ("anchor-id", item.id),
                        ("anchor-start", Value::Number(item.start)),
                        ("min-start", Value::Number(min_start)),
                        ("time-offset", Value::Number(current_time - item.start)),
                        ("raw-time-offset", Value::Number(raw_time - item.start)),
                        ("move-snapped", Value::Bool(false)),
                        ("preserve-multi-select", Value::Bool(preserve_multi_select)),
                        // Flipped by the first drag event that leaves home
                        // (`set_map_bool` only writes keys that exist).
                        ("moved", Value::Bool(false)),
                        // The last emitted start/lane (`:mouse-delta` skips
                        // a frame that would repeat it).
                        ("last-start", Value::Number(f64::NAN)),
                        ("last-lane", Value::Number(f64::NAN)),
                        (
                            "lane-offset",
                            Value::Number(current_lane as f64 - item.lane as f64),
                        ),
                        ("row", Value::Number(local_row as f64)),
                    ]))
                }
                HitRegion::ItemEdgeEnd { item } => {
                    let ids = if self.item_selected(&item) {
                        self.selected_ids_for(item.id.clone())
                    } else {
                        vec![item.id.clone()]
                    };
                    let raw_time = self.time_at_col(local_col);
                    Some(map_value(vec![
                        ("kind", keyword(":resize-end")),
                        ("id", item.id),
                        ("ids", list_value(ids)),
                        ("anchor-end", Value::Number(item.end)),
                        ("anchor-col", Value::Number(local_col as f64)),
                        ("raw-time-offset", Value::Number(raw_time - item.end)),
                        ("move-snapped", Value::Bool(false)),
                        ("moved", Value::Bool(false)),
                        ("last-end", Value::Number(f64::NAN)),
                        ("resize-grow", Value::Bool(false)),
                        ("resize-shrink", Value::Bool(false)),
                    ]))
                }
                HitRegion::ItemEdgeStart { item } => {
                    let ids = if self.item_selected(&item) {
                        self.selected_ids_for(item.id.clone())
                    } else {
                        vec![item.id.clone()]
                    };
                    let raw_time = self.time_at_col(local_col);
                    Some(map_value(vec![
                        ("kind", keyword(":resize-start")),
                        ("id", item.id),
                        ("ids", list_value(ids)),
                        ("anchor-start", Value::Number(item.start)),
                        ("anchor-end", Value::Number(item.end)),
                        ("raw-time-offset", Value::Number(raw_time - item.start)),
                        ("move-snapped", Value::Bool(false)),
                    ]))
                }
                HitRegion::ContentLengthEnd => {
                    Some(map_value(vec![("kind", keyword(":resize-content-length"))]))
                }
                HitRegion::ContentLengthStart => {
                    Some(map_value(vec![("kind", keyword(":resize-content-start"))]))
                }
                HitRegion::LoopBrace(part) => {
                    self.loop_brace_gesture(part, self.time_at_col(local_col))
                }
                HitRegion::StretchMarker { edge } => {
                    let span = self.selection_stretch_span()?;
                    let ids = self.selected_ids_for(Value::Nil);
                    let ids: Vec<Value> = ids
                        .into_iter()
                        .filter(|id| !matches!(id, Value::Nil))
                        .collect();
                    if ids.len() < 2 {
                        return None;
                    }
                    let (anchor, drag_origin, edge_kw) = match edge {
                        HoverEdge::Start => (span.right_marker, span.left_marker, ":start"),
                        HoverEdge::End => (span.left_marker, span.right_marker, ":end"),
                    };
                    let raw_time = self.time_at_col(local_col);
                    Some(map_value(vec![
                        ("kind", keyword(":stretch-selection")),
                        ("edge", keyword(edge_kw)),
                        ("ids", list_value(ids)),
                        ("anchor-time", Value::Number(anchor)),
                        ("drag-origin", Value::Number(drag_origin)),
                        ("raw-time-offset", Value::Number(raw_time - drag_origin)),
                        ("last-target", Value::Number(f64::NAN)),
                    ]))
                }
                HitRegion::Background { .. } => Some(map_value(vec![
                    ("kind", keyword(":marquee")),
                    ("time", Value::Number(current_marquee_time)),
                    ("lane", Value::Number(current_lane as f64)),
                    ("row", Value::Number(local_row as f64)),
                ])),
                HitRegion::Header => {
                    // With band-slide enabled, a drag starting inside the
                    // loop band slides the loop window (clip-edit-target
                    // spec 5.1) instead of scrubbing; the plain click still
                    // parks the cursor via pointer-down as before.
                    let raw_time = self.time_at_col(local_col);
                    let in_band = self
                        .content_length
                        .is_some_and(|length| {
                            raw_time >= self.content_start.unwrap_or(0.0) && raw_time < length
                        })
                        && self
                            .loop_band_rows()
                            .is_some_and(|(top, bottom)| local_row >= top && local_row < bottom);
                    if self.band_slide && in_band {
                        Some(map_value(vec![
                            ("kind", keyword(":slide-band")),
                            ("anchor-time", Value::Number(raw_time)),
                        ]))
                    } else {
                        Some(map_value(vec![("kind", keyword(":scrub"))]))
                    }
                }
                HitRegion::Sidebar { lane } => Some(map_value(vec![
                    ("kind", keyword(":sidebar")),
                    ("lane", Value::Number(lane as f64)),
                ])),
            },
            TimelineTool::Draw => Some(map_value(vec![
                ("kind", keyword(":draw")),
                ("time", Value::Number(current_time)),
                ("lane", Value::Number(current_lane as f64)),
            ])),
            TimelineTool::Marquee => {
                let mut gesture = vec![
                    ("kind", keyword(":marquee")),
                    ("lane", Value::Number(current_lane as f64)),
                    ("row", Value::Number(local_row as f64)),
                ];
                match &hit {
                    HitRegion::ItemBody { item }
                    | HitRegion::ItemEdgeEnd { item }
                    | HitRegion::ItemEdgeStart { item }
                    | HitRegion::ItemTitleBar { item }
                        if self.marquee_snap_to_item_start =>
                    {
                        // The anchor is the item's start; the press itself is
                        // kept to tell a click from a drag.
                        gesture.push(("time", Value::Number(item.start)));
                        gesture.push(("press-time", Value::Number(current_marquee_time)));
                    }
                    _ => gesture.push(("time", Value::Number(current_marquee_time))),
                }
                Some(map_value(gesture))
            }
            TimelineTool::Pan => Some(map_value(vec![
                ("kind", keyword(":pan")),
                ("time", Value::Number(current_time)),
                ("lane", Value::Number(current_lane as f64)),
            ])),
            TimelineTool::Scrub => Some(map_value(vec![("kind", keyword(":scrub"))])),
            TimelineTool::Erase => None,
        }
    }

    /// A `:select` action for item `id` with `mode` (`:replace`, `:toggle`),
    /// parking the cursor at the grid line nearest `local_col`.
    fn select_action(&self, id: Value, mode: &str, local_col: f32) -> Value {
        action_map(vec![
            ("type", keyword(":select")),
            ("ids", list_value(vec![id])),
            ("mode", keyword(mode)),
            ("time", Value::Number(self.cursor_snap_time(self.time_at_col(local_col)))),
        ])
    }

    /// The clip a Shift+click toggles in the selection: one pressed on its
    /// title bar or edges (the body stays a time-selection surface), or
    /// anywhere on it in a host without title bars.
    fn shift_toggle_target(&self, local_col: f32, local_row: f32) -> Option<TimelineItem> {
        if self.tool != TimelineTool::Pointer {
            return None;
        }
        match self.hit_test(local_col, local_row)? {
            HitRegion::ItemTitleBar { item }
            | HitRegion::ItemEdgeStart { item }
            | HitRegion::ItemEdgeEnd { item } => Some(item),
            HitRegion::ItemBody { item } if !self.has_title_bar() => Some(item),
            _ => None,
        }
    }

    fn handle_pointer_down(&self, local_col: f32, local_row: f32) -> Option<Value> {
        if self.tool == TimelineTool::Pointer && fades::hit(self, local_col, local_row).is_some() {
            return None;
        }
        let hit = self.hit_test(local_col, local_row)?;
        match self.tool {
            TimelineTool::Pointer => match hit {
                // With a title bar the body is a REGION surface, not the clip:
                // pressing it must not select the clip
                // (docs/arrangement-region-editing-spec.md 3.1/4.4 — only the
                // bar selects). It behaves like pressing empty lane space:
                // drop the current selection and park the edit cursor, which
                // is also where the region drag about to start begins.
                HitRegion::ItemBody { item } if self.has_title_bar() => {
                    Some(action_map(vec![
                        ("type", keyword(":clear-selection")),
                        // Preserve which clip body was pressed so hosts with
                        // an explicit clip-editor mode can promote the same
                        // press to clip selection. Hosts that treat bodies as
                        // region surfaces keep the clear-selection semantics.
                        ("ids", list_value(vec![item.id])),
                        (
                            "time",
                            Value::Number(self.cursor_snap_time(self.time_at_col(local_col))),
                        ),
                    ]))
                }
                HitRegion::ItemBody { item }
                | HitRegion::ItemEdgeEnd { item }
                | HitRegion::ItemTitleBar { item }
                | HitRegion::ItemEdgeStart { item } => {
                    if self.item_selected(&item)
                        && self.selected_ids_for(item.id.clone()).len() > 1
                    {
                        Some(action_map(vec![
                            ("type", keyword(":set-cursor")),
                            (
                                "time",
                                Value::Number(self.cursor_snap_time(self.time_at_col(local_col))),
                            ),
                        ]))
                    } else {
                        Some(self.select_action(item.id, ":replace", local_col))
                    }
                }
                HitRegion::ContentLengthEnd
                | HitRegion::ContentLengthStart
                | HitRegion::LoopBrace(_)
                | HitRegion::StretchMarker { .. } => None,
                HitRegion::Background { time, .. } => Some(action_map(vec![
                    ("type", keyword(":clear-selection")),
                    ("time", Value::Number(self.cursor_snap_time(time))),
                ])),
                HitRegion::Header => Some(action_map(vec![
                    ("type", keyword(":set-cursor")),
                    (
                        "time",
                        Value::Number(self.cursor_snap_time(self.time_at_col(local_col))),
                    ),
                ])),
                // `:sidebar` marks a press on the lane gutter (a piano
                // key): a host can audition the lane until the gesture's
                // `:release-sidebar`.
                HitRegion::Sidebar { lane } => Some(action_map(vec![
                    ("type", keyword(":set-cursor")),
                    ("lane", Value::Number(lane as f64)),
                    ("sidebar", Value::Bool(true)),
                ])),
            },
            TimelineTool::Erase => match hit {
                HitRegion::ItemBody { item }
                | HitRegion::ItemEdgeEnd { item }
                | HitRegion::ItemTitleBar { item }
                | HitRegion::ItemEdgeStart { item } => Some(action_map(vec![
                    ("type", keyword(":delete-items")),
                    ("ids", list_value(vec![item.id])),
                ])),
                _ => None,
            },
            TimelineTool::Scrub => Some(action_map(vec![
                ("type", keyword(":set-cursor")),
                (
                    "time",
                    Value::Number(self.snap_time(self.time_at_col(local_col))),
                ),
            ])),
            _ => None,
        }
    }

    fn handle_double_click(&self, local_col: f32, local_row: f32) -> Option<Value> {
        if self.tool != TimelineTool::Pointer || fades::hit(self, local_col, local_row).is_some() {
            return None;
        }
        match self.hit_test(local_col, local_row)? {
            HitRegion::Background { .. } => {
                // Single-click parks the edit cursor at the nearest (rounded)
                // snap line, while double-clicking to insert a note floors to
                // the visible drawn grid cell containing the pointer (Ableton-style).
                let grid = self.drawn_grid_step();
                let start = ((self.time_at_col(local_col) / grid) + 1e-9).floor() * grid;
                let default_duration = self.default_create_duration();
                Some(action_map(vec![
                    ("type", keyword(":finish-create-item")),
                    ("lane", Value::Number(self.lane_at_row(local_row) as f64)),
                    ("start", Value::Number(start)),
                    ("end", Value::Number(start + default_duration)),
                ]))
            }
            // Title bar only (clip-edit-target spec 4, locked decision 5):
            // "the top part of the clip" opens its editor. Body and edge hits
            // keep returning None so a body double-click starts nothing, and
            // instances that never handle the action (the scene lane) opt
            // out entirely so the press still starts its normal gesture.
            HitRegion::ItemTitleBar { item } if self.double_click_items => Some(action_map(vec![
                ("type", keyword(":double-click-item")),
                ("ids", list_value(vec![item.id])),
                (
                    "time",
                    Value::Number(self.cursor_snap_time(self.time_at_col(local_col))),
                ),
            ])),
            _ => None,
        }
    }

    fn handle_pointer_drag(
        &self,
        local_col: f32,
        local_row: f32,
        gesture: Option<&Value>,
    ) -> Option<Value> {
        self.handle_pointer_drag_with_modifiers(local_col, local_row, gesture, KeyModifiers::NONE)
    }

    fn handle_pointer_drag_with_modifiers(
        &self,
        local_col: f32,
        local_row: f32,
        gesture: Option<&Value>,
        modifiers: KeyModifiers,
    ) -> Option<Value> {
        let current_hit = self.hit_test(local_col, local_row);
        let raw_time = self.time_at_col(local_col);
        let current_time = self.snap_time(raw_time);
        let current_resize_time = self.snap_resize_time(raw_time);
        let current_marquee_time = raw_time;
        let current_lane = self.lane_at_row(local_row);
        let bypass_snap = snap_bypassed(modifiers);
        let gesture_value = gesture?;
        let gesture = get_map(gesture_value)?;
        // A marquee, fade, move, resize, or slip in progress must survive the
        // pointer leaving this instance: with one widget instance per
        // arrangement track, vertical travel onto another track leaves this
        // lane's rect while drag capture keeps routing events here.
        let survives_outside = matches!(
            gesture.get("kind"),
            Some(Value::Keyword(kind))
                if matches!(kind.as_str(), "marquee" | "fade" | "move" | "resize-start" | "resize-end" | "stretch-selection" | "slip")
        );
        if current_hit.is_none() && !survives_outside {
            return None;
        }
        match gesture.get("kind") {
            Some(Value::Keyword(kind)) if kind == "slip" => {
                let last_time = as_number(gesture.get("last-time")?)?;
                let delta = raw_time - last_time;
                if delta.abs() <= 1e-9 {
                    return None;
                }
                set_map_number(gesture_value, "last-time", raw_time);
                Some(action_map(vec![
                    ("type", keyword(":slip-item")),
                    ("id", gesture.get("id")?.clone()),
                    ("delta-beats", Value::Number(delta)),
                ]))
            }
            Some(Value::Keyword(kind)) if kind == "fade" => {
                let value = if map_bool(gesture_value, "curve") {
                    // The level the curve should pass at its midpoint.
                    let top = as_number(gesture.get("body-top")?)? as f32;
                    let height = (as_number(gesture.get("body-height")?)? as f32).max(0.01);
                    (1.0 - (local_row - top) / height).clamp(0.0, 1.0) as f64
                } else {
                    // The handle's song time, following the pointer from
                    // where it was grabbed. A fade never crosses its item.
                    let anchor_raw = as_number(gesture.get("anchor-raw")?)?;
                    let time = as_number(gesture.get("anchor-time")?)? + raw_time - anchor_raw;
                    let (start, end) =
                        (as_number(gesture.get("item-start")?)?, as_number(gesture.get("item-end")?)?);
                    let in_side = matches!(
                        gesture.get("handle"),
                        Some(Value::Keyword(handle)) if fades::FadeHandle::parse(handle).is_some_and(|h| h.is_in_side())
                    );
                    if in_side { time.min(end) } else { time.max(start) }
                };
                Some(action_map(vec![
                    ("type", keyword(":fade-item")),
                    ("id", gesture.get("id")?.clone()),
                    ("handle", gesture.get("handle")?.clone()),
                    ("value", Value::Number(value)),
                ]))
            }
            Some(Value::Keyword(kind)) if kind == "move" => {
                let anchor_id = gesture.get("anchor-id")?.clone();
                let anchor_start = self
                    .items
                    .iter()
                    .find(|item| item.id == anchor_id)
                    .map(|item| item.start)
                    .unwrap_or(0.0);
                let anchor_start = gesture
                    .get("anchor-start")
                    .and_then(as_number)
                    .unwrap_or(anchor_start);
                let unclamped_start = if bypass_snap {
                    let raw_time_offset = as_number(
                        gesture
                            .get("raw-time-offset")
                            .or_else(|| gesture.get("time-offset"))?,
                    )?;
                    raw_time - raw_time_offset
                } else {
                    self.move_start_for_drag(
                        raw_time,
                        current_time,
                        gesture_value,
                        &gesture,
                        anchor_start,
                    )?
                };
                // The leftmost selected start as of the press. Hosts that
                // preview the drag by projecting a ghost into `items` (the
                // arrangement) move the anchor itself, so recomputing this
                // from `items` here made the clamp chase the ghost: the
                // bound `anchor_start - min_start` grew with every leftward
                // step and pinned the clip at half its original start.
                let min_start = gesture
                    .get("min-start")
                    .and_then(as_number)
                    .or_else(|| self.min_selected_start_from_value(gesture.get("ids")?))
                    .unwrap_or(anchor_start);
                let clamped_start = unclamped_start.max(anchor_start - min_start).max(0.0);
                let next_lane = (current_lane as f64 - as_number(gesture.get("lane-offset")?)?)
                    .round()
                    .max(0.0);
                let anchor_lane = self
                    .items
                    .iter()
                    .find(|item| item.id == anchor_id)
                    .map(|item| item.lane as f64)
                    .unwrap_or(next_lane);
                let row_delta = marquee_row_delta(&gesture, local_row);
                let copy = modifiers.contains(KeyModifiers::ALT);
                // A drag that never left home is a no-op and emits nothing
                // (a click must not become a move). Once it HAS moved, a
                // return to the original start is a real update: the host's
                // ghost is sitting elsewhere and needs to be told to come
                // back, otherwise the original slot is the one position the
                // clip can never be dragged to.
                let at_home = (clamped_start - anchor_start).abs() < f64::EPSILON
                    && (next_lane - anchor_lane).abs() < f64::EPSILON
                    && row_delta.abs() < 0.25;
                if at_home && !map_bool(gesture_value, "moved") {
                    return None;
                }
                set_map_bool(gesture_value, "moved", true);
                if self.move_mouse_delta && !bypass_snap {
                    // A snapped note sits still while the pointer travels;
                    // re-sending the same position would make the host redo
                    // a whole edit frame per mouse move for nothing.
                    let last_start = map_number(gesture_value, "last-start");
                    let last_lane = map_number(gesture_value, "last-lane");
                    if last_start == Some(clamped_start) && last_lane == Some(next_lane) {
                        return None;
                    }
                    set_map_number(gesture_value, "last-start", clamped_start);
                    set_map_number(gesture_value, "last-lane", next_lane);
                }
                Some(action_map(vec![
                    ("type", keyword(":move-items-absolute")),
                    ("ids", gesture.get("ids")?.clone()),
                    ("anchor-id", anchor_id),
                    ("start", Value::Number(clamped_start)),
                    ("lane", Value::Number(next_lane)),
                    ("row-delta", Value::Number(row_delta)),
                    ("copy", Value::Bool(copy)),
                ]))
            }
            Some(Value::Keyword(kind)) if kind == "resize-end" => {
                let id = gesture.get("id")?.clone();
                let item = self.items.iter().find(|item| item.id == id)?;
                let anchor_end = gesture
                    .get("anchor-end")
                    .and_then(as_number)
                    .unwrap_or(item.end);
                if self.resize_snap_endpoint && !map_bool(gesture_value, "moved") {
                    if let Some(anchor_col) = gesture.get("anchor-col").and_then(as_number) {
                        if (local_col as f64 - anchor_col).abs() < 0.25 {
                            return None;
                        }
                    }
                }
                let next_time = if bypass_snap {
                    let raw_time_offset = gesture
                        .get("raw-time-offset")
                        .and_then(as_number)
                        .unwrap_or(0.0);
                    raw_time - raw_time_offset
                } else if self.resize_snap_endpoint {
                    let raw_time_offset = gesture
                        .get("raw-time-offset")
                        .and_then(as_number)
                        .unwrap_or(0.0);
                    let raw_end = raw_time - raw_time_offset;
                    self.endpoint_resize_end(raw_end, anchor_end, item, gesture_value)?
                } else if self.resize_direction_lock {
                    self.direction_locked_resize_end(
                        raw_time,
                        gesture_value,
                        &gesture,
                        anchor_end,
                        item.start,
                    )?
                } else {
                    self.resize_end_for_drag(
                        raw_time,
                        current_resize_time,
                        gesture_value,
                        &gesture,
                        anchor_end,
                    )?
                }
                .max(self.minimum_end_for(item));
                if self.resize_snap_endpoint {
                    set_map_bool(gesture_value, "moved", true);
                    if !bypass_snap && map_number(gesture_value, "last-end") == Some(next_time) {
                        return None;
                    }
                    set_map_number(gesture_value, "last-end", next_time);
                }
                Some(action_map(vec![
                    ("type", keyword(":resize-item-absolute")),
                    ("id", id.clone()),
                    ("ids", gesture.get("ids")?.clone()),
                    ("edge", keyword(":end")),
                    ("time", Value::Number(next_time)),
                    ("duration", Value::Number(next_time - item.start)),
                    ("duration-delta", Value::Number(next_time - item.end)),
                    ("stretch", Value::Bool(modifiers.contains(KeyModifiers::SHIFT))),
                ]))
            }
            Some(Value::Keyword(kind)) if kind == "resize-start" => {
                let id = gesture.get("id")?.clone();
                let item = self.items.iter().find(|item| item.id == id)?;
                let anchor_start = gesture
                    .get("anchor-start")
                    .and_then(as_number)
                    .unwrap_or(item.start);
                let next_time = if bypass_snap {
                    let raw_time_offset = gesture
                        .get("raw-time-offset")
                        .and_then(as_number)
                        .unwrap_or(0.0);
                    raw_time - raw_time_offset
                } else {
                    self.resize_start_for_drag(
                        raw_time,
                        current_resize_time,
                        gesture_value,
                        &gesture,
                        anchor_start,
                    )?
                }
                .max(0.0)
                .min(item.end - self.minimum_duration());
                Some(action_map(vec![
                    ("type", keyword(":resize-item-absolute")),
                    ("id", id.clone()),
                    ("ids", gesture.get("ids")?.clone()),
                    ("edge", keyword(":start")),
                    ("time", Value::Number(next_time)),
                    ("duration", Value::Number(item.end - next_time)),
                    ("duration-delta", Value::Number(item.start - next_time)),
                ]))
            }
            Some(Value::Keyword(kind)) if kind == "stretch-selection" => {
                let anchor = as_number(gesture.get("anchor-time")?)?;
                let drag_origin = as_number(gesture.get("drag-origin")?)?;
                let orig_span = drag_origin - anchor;
                if orig_span.abs() < 1e-9 {
                    return None;
                }
                let raw_time_offset = gesture
                    .get("raw-time-offset")
                    .and_then(as_number)
                    .unwrap_or(0.0);
                let raw_target = raw_time - raw_time_offset;
                let snapped_target = if bypass_snap {
                    raw_target
                } else {
                    let grid = self.effective_resize_snap().max(0.0001);
                    (raw_target / grid).round() * grid
                };
                let min_span = self.minimum_duration().max(0.0625);
                let target = if orig_span > 0.0 {
                    snapped_target.max(anchor + min_span)
                } else {
                    snapped_target.max(0.0).min(anchor - min_span)
                };
                if !bypass_snap && map_number(gesture_value, "last-target") == Some(target) {
                    return None;
                }
                set_map_number(gesture_value, "last-target", target);
                let scale = ((target - anchor) / orig_span).max(0.01);
                Some(action_map(vec![
                    ("type", keyword(":stretch-items")),
                    ("ids", gesture.get("ids")?.clone()),
                    ("anchor", Value::Number(anchor)),
                    ("scale", Value::Number(scale)),
                ]))
            }
            Some(Value::Keyword(kind)) if kind == "resize-content-length" => {
                let length = current_resize_time
                    .round()
                    .clamp(self.content_length_min, self.content_length_max);
                Some(action_map(vec![
                    ("type", keyword(":resize-content-length")),
                    ("length", Value::Number(length)),
                ]))
            }
            Some(Value::Keyword(kind)) if kind == "resize-content-start" => {
                Some(action_map(vec![
                    ("type", keyword(":resize-content-start")),
                    ("start", Value::Number(self.content_start_at(current_resize_time))),
                ]))
            }
            Some(Value::Keyword(kind)) if kind == "loop-brace" => {
                self.loop_brace_action(&gesture, raw_time, false)
            }
            Some(Value::Keyword(kind)) if kind == "slide-band" => {
                let anchor = as_number(gesture.get("anchor-time")?)?;
                Some(action_map(vec![
                    ("type", keyword(":slide-band")),
                    ("delta-time", Value::Number(raw_time - anchor)),
                ]))
            }
            Some(Value::Keyword(kind)) if kind == "marquee" => {
                let start_time = as_number(gesture.get("time")?)?;
                let start_lane = as_number(gesture.get("lane")?)? as usize;
                let row_delta = marquee_row_delta(&gesture, local_row);
                if marquee_item_start_click(&gesture, current_marquee_time) {
                    return None;
                }
                if (start_time - current_marquee_time).abs() < f64::EPSILON
                    && start_lane == current_lane
                    && row_delta == 0.0
                {
                    if marquee_from_item_body(&gesture) {
                        return None;
                    }
                    return Some(action_map(vec![("type", keyword(":clear-selection"))]));
                }
                let lane_a = start_lane.min(current_lane);
                let lane_b = start_lane.max(current_lane);
                let (time_a, time_b) = self.marquee_span(start_time, current_marquee_time);
                Some(action_map(vec![
                    ("type", keyword(":marquee-select")),
                    ("time-a", Value::Number(time_a)),
                    ("time-b", Value::Number(time_b)),
                    ("lane-a", Value::Number(lane_a as f64)),
                    ("lane-b", Value::Number(lane_b as f64)),
                    (
                        "row-delta",
                        Value::Number(marquee_row_delta(&gesture, local_row)),
                    ),
                    ("mode", keyword(":replace")),
                ]))
            }
            Some(Value::Keyword(kind)) if kind == "draw" => {
                let start_time = as_number(gesture.get("time")?)?;
                let start_lane = as_number(gesture.get("lane")?)?;
                let (start, end) = self.bounded_span(start_time, current_resize_time);
                Some(action_map(vec![
                    ("type", keyword(":create-item")),
                    ("lane", Value::Number(start_lane)),
                    ("start", Value::Number(start)),
                    ("end", Value::Number(end)),
                ]))
            }
            Some(Value::Keyword(kind)) if kind == "pan" => {
                let start_time = as_number(gesture.get("time")?)?;
                let start_lane = as_number(gesture.get("lane")?)?;
                let next_view_start = (self.view_start + start_time - current_time).max(0.0);
                let next_lane_scroll =
                    self.clamp_lane_scroll(self.lane_scroll + start_lane - current_lane as f64);
                Some(action_map(vec![
                    ("type", keyword(":scroll-view")),
                    (
                        "delta-time",
                        Value::Number(next_view_start - self.view_start),
                    ),
                    ("view-start", Value::Number(next_view_start)),
                    (
                        "delta-lanes",
                        Value::Number(next_lane_scroll - self.lane_scroll),
                    ),
                    ("lane-scroll", Value::Number(next_lane_scroll)),
                ]))
            }
            Some(Value::Keyword(kind)) if kind == "scrub" => Some(action_map(vec![
                ("type", keyword(":set-cursor")),
                ("time", Value::Number(current_time)),
            ])),
            // A press on the gutter glides along it (each lane it reaches,
            // a piano roll auditions in turn); off the gutter it does
            // nothing — it must never fall through to the erase sweep below.
            Some(Value::Keyword(kind)) if kind == "sidebar" => match current_hit? {
                HitRegion::Sidebar { lane } => Some(action_map(vec![
                    ("type", keyword(":drag-sidebar")),
                    ("lane", Value::Number(lane as f64)),
                ])),
                _ => None,
            },
            _ => match current_hit? {
                HitRegion::ItemBody { item }
                | HitRegion::ItemEdgeEnd { item }
                | HitRegion::ItemTitleBar { item }
                | HitRegion::ItemEdgeStart { item } => Some(action_map(vec![
                    ("type", keyword(":delete-items")),
                    ("ids", list_value(vec![item.id])),
                ])),
                _ => None,
            },
        }
    }

    fn handle_scroll(
        &self,
        mouse_kind: MouseEventKind,
        local_col: f32,
        local_row: f32,
    ) -> Option<Value> {
        let hit = self.hit_test(local_col, local_row)?;
        let time_step = self.scroll_time_step();
        if matches!(hit, HitRegion::Header) {
            let anchor_time = self.time_at_col(local_col);
            let factor = match mouse_kind {
                MouseEventKind::ScrollUp | MouseEventKind::ScrollRight => 1.05,
                MouseEventKind::ScrollDown | MouseEventKind::ScrollLeft => 1.0 / 1.05,
                _ => return None,
            };
            return self.zoom_action(anchor_time, factor);
        }
        if matches!(hit, HitRegion::Sidebar { .. }) {
            let factor = match mouse_kind {
                MouseEventKind::ScrollUp => 1.08,
                MouseEventKind::ScrollDown => 1.0 / 1.08,
                _ => return None,
            };
            return Some(self.zoom_lanes_action(local_row, factor));
        }
        match mouse_kind {
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                if self.vertical_scroll_passthrough {
                    return None;
                }
                let lane_step = if self.smooth_scroll { 0.35 } else { 1.0 };
                let delta_lanes = match mouse_kind {
                    MouseEventKind::ScrollUp => -lane_step,
                    MouseEventKind::ScrollDown => lane_step,
                    _ => unreachable!(),
                };
                let next_lane_scroll = self.clamp_lane_scroll(self.lane_scroll + delta_lanes);
                if (next_lane_scroll - self.lane_scroll).abs() < f64::EPSILON {
                    return None;
                }
                Some(action_map(vec![
                    ("type", keyword(":scroll-view")),
                    ("delta-time", Value::Number(0.0)),
                    (
                        "delta-lanes",
                        Value::Number(next_lane_scroll - self.lane_scroll),
                    ),
                    ("lane-scroll", Value::Number(next_lane_scroll)),
                ]))
            }
            MouseEventKind::ScrollLeft | MouseEventKind::ScrollRight => {
                let time_scroll_step = if self.smooth_scroll {
                    time_step * 0.35
                } else {
                    time_step
                };
                let delta_time = match mouse_kind {
                    MouseEventKind::ScrollLeft => -time_scroll_step,
                    MouseEventKind::ScrollRight => time_scroll_step,
                    _ => unreachable!(),
                };
                let next_view_start = (self.view_start + delta_time).max(0.0);
                if (next_view_start - self.view_start).abs() < f64::EPSILON {
                    return None;
                }
                Some(action_map(vec![
                    ("type", keyword(":scroll-view")),
                    (
                        "delta-time",
                        Value::Number(next_view_start - self.view_start),
                    ),
                    ("view-start", Value::Number(next_view_start)),
                    ("delta-lanes", Value::Number(0.0)),
                ]))
            }
            _ => None,
        }
    }

    fn handle_magnify(&self, local_col: f32, local_row: f32, delta: f64) -> Option<Value> {
        let hit = self.hit_test(local_col, local_row)?;
        if delta.abs() < f64::EPSILON {
            return None;
        }
        // `:magnify-sensitivity` scales a pinch (the arrangement zooms much
        // further per gesture than the piano roll, as Ableton's does).
        let sensitivity = self.magnify_sensitivity.max(0.0);
        let factor = 2.0_f64.powf((delta * sensitivity).clamp(-2.0, 2.0));
        if matches!(hit, HitRegion::Sidebar { .. }) {
            return Some(self.zoom_lanes_action(local_row, factor));
        }
        self.zoom_action(self.time_at_col(local_col), factor)
    }

    fn handle_touchpad_scroll(
        &self,
        local_col: f32,
        local_row: f32,
        delta_x: f32,
        delta_y: f32,
    ) -> Option<Value> {
        let hit = self.hit_test(local_col, local_row)?;
        let content = self.content_rect();
        if content.width == 0.0 || content.height == 0.0 {
            return None;
        }

        if matches!(hit, HitRegion::Header) {
            let zoom_delta = if delta_y.abs() >= delta_x.abs() {
                delta_y as f64
            } else {
                delta_x as f64
            };
            if zoom_delta.abs() < f64::EPSILON {
                return None;
            }
            let factor = 2.0_f64.powf((zoom_delta as f64 / 240.0).clamp(-1.0, 1.0));
            return self.zoom_action(self.time_at_col(local_col), factor);
        }

        if matches!(hit, HitRegion::Sidebar { .. }) {
            if delta_y.abs() < f32::EPSILON {
                return None;
            }
            let factor = 2.0_f64.powf((delta_y as f64 / 240.0).clamp(-1.0, 1.0));
            return Some(self.zoom_lanes_action(local_row, factor));
        }

        let horizontal_dominant = delta_x.abs() >= delta_y.abs();
        if !horizontal_dominant && self.vertical_scroll_passthrough {
            return None;
        }
        let lane_height = self.lane_height();
        let delta_time = if horizontal_dominant {
            -(delta_x as f64 / content.width.max(1.0) as f64) * self.view_duration * 0.0625
        } else {
            0.0
        };
        let delta_lanes = if !horizontal_dominant && lane_height > 0.0 {
            -(delta_y / lane_height) as f64 * 0.0625
        } else {
            0.0
        };

        let next_view_start = (self.view_start + delta_time).max(0.0);
        let next_lane_scroll = self.clamp_lane_scroll(self.lane_scroll + delta_lanes);
        let applied_time = next_view_start - self.view_start;
        let applied_lanes = next_lane_scroll - self.lane_scroll;
        if applied_time.abs() < f64::EPSILON && applied_lanes.abs() < f64::EPSILON {
            return None;
        }
        Some(action_map(vec![
            ("type", keyword(":scroll-view")),
            ("delta-time", Value::Number(applied_time)),
            ("view-start", Value::Number(next_view_start)),
            ("delta-lanes", Value::Number(applied_lanes)),
            ("lane-scroll", Value::Number(next_lane_scroll)),
        ]))
    }

    fn handle_pointer_up(
        &self,
        local_col: f32,
        local_row: f32,
        gesture: Option<&Value>,
    ) -> Option<Value> {
        self.handle_pointer_up_with_modifiers(local_col, local_row, gesture, KeyModifiers::NONE)
    }

    fn handle_pointer_up_with_modifiers(
        &self,
        local_col: f32,
        local_row: f32,
        gesture: Option<&Value>,
        modifiers: KeyModifiers,
    ) -> Option<Value> {
        let raw_time = self.time_at_col(local_col);
        let current_resize_time = self.snap_resize_time(raw_time);
        let current_marquee_time = raw_time;
        let current_lane = self.lane_at_row(local_row);
        let gesture_value = gesture?;
        let gesture = get_map(gesture_value)?;
        match gesture.get("kind") {
            Some(Value::Keyword(kind)) if kind == "slip" => Some(action_map(vec![
                ("type", keyword(":finish-slip-item")),
                ("id", gesture.get("id")?.clone()),
            ])),
            Some(Value::Keyword(kind)) if kind == "fade" => Some(action_map(vec![
                ("type", keyword(":finish-fade-item")),
                ("id", gesture.get("id")?.clone()),
                ("handle", gesture.get("handle")?.clone()),
            ])),
            Some(Value::Keyword(kind)) if kind == "draw" => {
                let start_time = as_number(gesture.get("time")?)?;
                let start_lane = as_number(gesture.get("lane")?)?;
                let (start, end) = if (start_time - current_resize_time).abs() < f64::EPSILON {
                    (start_time, start_time + self.default_create_duration())
                } else {
                    self.bounded_span(start_time, current_resize_time)
                };
                Some(action_map(vec![
                    ("type", keyword(":finish-create-item")),
                    ("lane", Value::Number(start_lane)),
                    ("start", Value::Number(start)),
                    ("end", Value::Number(end)),
                ]))
            }
            Some(Value::Keyword(kind)) if kind == "marquee" => {
                let start_time = as_number(gesture.get("time")?)?;
                let start_lane = as_number(gesture.get("lane")?)? as usize;
                // Vertical travel counts as movement: a single-lane instance
                // (one arrangement track lane) reports every cross-track drag
                // as lane 0 -> lane 0, so without this a straight-down region
                // sweep would read as a plain click (region spec 4.2/4.4).
                let row_delta = marquee_row_delta(&gesture, local_row);
                // A click on an item under `:marquee-snap :item-start` parks
                // the cursor on that item's start.
                if marquee_item_start_click(&gesture, current_marquee_time) {
                    return Some(action_map(vec![
                        ("type", keyword(":set-cursor")),
                        ("time", Value::Number(start_time)),
                    ]));
                }
                if (start_time - current_marquee_time).abs() < f64::EPSILON
                    && start_lane == current_lane
                    && row_delta == 0.0
                {
                    if marquee_from_item_body(&gesture) {
                        return None;
                    }
                    return Some(action_map(vec![("type", keyword(":clear-selection"))]));
                }
                let lane_a = start_lane.min(current_lane);
                let lane_b = start_lane.max(current_lane);
                let (time_a, time_b) = self.marquee_span(start_time, current_marquee_time);
                Some(action_map(vec![
                    ("type", keyword(":finish-marquee-select")),
                    ("time-a", Value::Number(time_a)),
                    ("time-b", Value::Number(time_b)),
                    ("lane-a", Value::Number(lane_a as f64)),
                    ("lane-b", Value::Number(lane_b as f64)),
                    (
                        "row-delta",
                        Value::Number(marquee_row_delta(&gesture, local_row)),
                    ),
                    ("mode", keyword(":replace")),
                ]))
            }
            Some(Value::Keyword(kind)) if kind == "move" => {
                if map_bool(gesture_value, "preserve-multi-select")
                    && !map_bool(gesture_value, "moved")
                {
                    return Some(self.select_action(
                        gesture.get("anchor-id")?.clone(),
                        ":replace",
                        local_col,
                    ));
                }
                Some(action_map(vec![
                    ("type", keyword(":finish-move-items")),
                    ("ids", gesture.get("ids")?.clone()),
                    ("anchor-id", gesture.get("anchor-id")?.clone()),
                    ("row-delta", Value::Number(marquee_row_delta(&gesture, local_row))),
                    ("copy", Value::Bool(modifiers.contains(KeyModifiers::ALT))),
                ]))
            }
            Some(Value::Keyword(kind)) if kind == "resize-end" || kind == "resize-start" => {
                Some(action_map(vec![
                    ("type", keyword(":finish-resize-items")),
                    ("ids", gesture.get("ids")?.clone()),
                    ("id", gesture.get("id")?.clone()),
                ]))
            }
            Some(Value::Keyword(kind)) if kind == "stretch-selection" => Some(action_map(vec![
                ("type", keyword(":finish-stretch-items")),
                ("ids", gesture.get("ids")?.clone()),
            ])),
            // Terminal pair for the content-length drag, mirroring the other
            // paired gestures: hosts that must not commit per drag-frame
            // (arrangement song-end -> one undoable primitive) listen for
            // this; hosts that apply :resize-content-length live are
            // unaffected by the extra release action.
            Some(Value::Keyword(kind)) if kind == "resize-content-length" => {
                let length = current_resize_time
                    .round()
                    .clamp(self.content_length_min, self.content_length_max);
                Some(action_map(vec![
                    ("type", keyword(":finish-resize-content-length")),
                    ("length", Value::Number(length)),
                ]))
            }
            Some(Value::Keyword(kind)) if kind == "resize-content-start" => {
                let start = self.content_start_at(self.time_at_col(local_col));
                Some(action_map(vec![
                    ("type", keyword(":finish-resize-content-start")),
                    ("start", Value::Number(start)),
                ]))
            }
            Some(Value::Keyword(kind)) if kind == "loop-brace" => {
                self.loop_brace_action(&gesture, self.time_at_col(local_col), true)
            }
            // Terminal for a band slide: one action with the TOTAL delta, so
            // the host lowers the whole drag to a single undoable primitive
            // (clip-edit-target spec 5: slide = phase edit).
            Some(Value::Keyword(kind)) if kind == "slide-band" => {
                let anchor = as_number(gesture.get("anchor-time")?)?;
                let raw_time = self.time_at_col(local_col);
                Some(action_map(vec![
                    ("type", keyword(":finish-slide-band")),
                    ("delta-time", Value::Number(raw_time - anchor)),
                ]))
            }
            // Wherever the pointer is released: ends the gutter press. The
            // host tracks the held key itself (a glide moves it).
            Some(Value::Keyword(kind)) if kind == "sidebar" => {
                Some(action_map(vec![("type", keyword(":release-sidebar"))]))
            }
            _ => None,
        }
    }

    fn handle_key(&self, key: WidgetKeyEvent) -> Option<Value> {
        let selected_ids = self.selected_ids_for(Value::Nil);
        let selected_ids = selected_ids
            .into_iter()
            .filter(|id| !matches!(id, Value::Nil))
            .collect::<Vec<_>>();
        let fine_time = if self.time_ruler.is_some() {
            self.drawn_grid_step()
        } else {
            self.snap.max(1.0)
        };
        let coarse_time = fine_time * 4.0;
        let time_step = if key.modifiers.contains(KeyModifiers::SHIFT) {
            coarse_time
        } else {
            fine_time
        };
        let chorded = key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER);
        let lane_step = if key.modifiers.contains(KeyModifiers::SHIFT) {
            4.0
        } else {
            1.0
        };
        match key.code {
            KeyCode::Char('c') | KeyCode::Char('C')
                if !selected_ids.is_empty()
                    && key
                        .modifiers
                        .intersects(KeyModifiers::SUPER | KeyModifiers::CONTROL) =>
            {
                Some(action_map(vec![
                    ("type", keyword(":copy-items")),
                    ("ids", list_value(selected_ids)),
                ]))
            }
            KeyCode::Char('v') | KeyCode::Char('V')
                if key
                    .modifiers
                    .intersects(KeyModifiers::SUPER | KeyModifiers::CONTROL) =>
            {
                Some(action_map(vec![
                    ("type", keyword(":paste-items")),
                    (
                        "time",
                        Value::Number(self.cursor_time.unwrap_or(self.view_start)),
                    ),
                ]))
            }
            // Cmd+E (Ableton's Split): cut the items under the cursor there.
            // The host decides which items the cursor splits.
            KeyCode::Char('e') | KeyCode::Char('E')
                if self.cursor_time.is_some()
                    && key
                        .modifiers
                        .intersects(KeyModifiers::SUPER | KeyModifiers::CONTROL) =>
            {
                Some(action_map(vec![
                    ("type", keyword(":split-items")),
                    ("ids", list_value(selected_ids)),
                    ("time", Value::Number(self.cursor_time.unwrap_or(0.0))),
                ]))
            }
            KeyCode::Char('a') | KeyCode::Char('A')
                if key
                    .modifiers
                    .intersects(KeyModifiers::SUPER | KeyModifiers::CONTROL) =>
            {
                let ids = self
                    .items
                    .iter()
                    .map(|item| item.id.clone())
                    .collect::<Vec<_>>();
                Some(action_map(vec![
                    ("type", keyword(":select")),
                    ("ids", list_value(ids)),
                    ("mode", keyword(":replace")),
                ]))
            }
            KeyCode::Left if !selected_ids.is_empty() => Some(action_map(vec![
                ("type", keyword(":nudge-selection")),
                ("ids", list_value(selected_ids)),
                (
                    "delta-time",
                    Value::Number(
                        self.clamp_nudge_delta(&self.selected_ids_for(Value::Nil), -time_step),
                    ),
                ),
                ("delta-lane", Value::Number(0.0)),
            ])),
            KeyCode::Right if !selected_ids.is_empty() => Some(action_map(vec![
                ("type", keyword(":nudge-selection")),
                ("ids", list_value(selected_ids)),
                ("delta-time", Value::Number(time_step)),
                ("delta-lane", Value::Number(0.0)),
            ])),
            KeyCode::Up if !selected_ids.is_empty() => Some(action_map(vec![
                ("type", keyword(":nudge-selection")),
                ("ids", list_value(selected_ids)),
                ("delta-time", Value::Number(0.0)),
                ("delta-lane", Value::Number(-lane_step)),
            ])),
            KeyCode::Down if !selected_ids.is_empty() => Some(action_map(vec![
                ("type", keyword(":nudge-selection")),
                ("ids", list_value(selected_ids)),
                ("delta-time", Value::Number(0.0)),
                ("delta-lane", Value::Number(lane_step)),
            ])),
            KeyCode::Backspace | KeyCode::Delete if !selected_ids.is_empty() => {
                Some(action_map(vec![
                    ("type", keyword(":delete-items")),
                    ("ids", list_value(selected_ids)),
                ]))
            }
            // No items selected but a region range is: delete what it covers
            // (the host decides; lanes that keep no range ignore it). Only
            // the `:region` style opts in, so a marquee-style rect (a crop,
            // a lasso) never swallows Backspace.
            KeyCode::Backspace | KeyCode::Delete
                if self.selection_rect.is_some()
                    && self.selection_rect_style == SelectionRectStyle::Region =>
            {
                let rect = self.selection_rect.as_ref()?;
                Some(action_map(vec![
                    ("type", keyword(":delete-range")),
                    ("time-a", Value::Number(rect.time_a.min(rect.time_b))),
                    ("time-b", Value::Number(rect.time_a.max(rect.time_b))),
                ]))
            }
            // Escape clears whatever is selected — items OR a region
            // (docs/arrangement-region-editing-spec.md 4.4). Gating on items
            // alone left a region highlight with no way to dismiss it, since
            // an arrangement region names no items in this lane. Still gated
            // on there being SOMETHING to clear, so Escape keeps falling
            // through to its global binding when the lane holds no selection.
            KeyCode::Esc if !selected_ids.is_empty() || self.selection_rect.is_some() => {
                Some(action_map(vec![("type", keyword(":clear-selection"))]))
            }
            // Tool and zoom keys are BARE letters. A chord on the same letter
            // (Cmd+D duplicate, Cmd+E, Ctrl+P place …) belongs to the buffer
            // mode; a focused lane swallowing it as "set tool" left the
            // arrangement's Cmd+D dead whenever a lane had focus.
            KeyCode::Char('p') if !chorded => Some(action_map(vec![
                ("type", keyword(":set-tool")),
                ("tool", keyword(":pointer")),
            ])),
            KeyCode::Char('d') if !chorded => Some(action_map(vec![
                ("type", keyword(":set-tool")),
                ("tool", keyword(":draw")),
            ])),
            KeyCode::Char('e') if !chorded => Some(action_map(vec![
                ("type", keyword(":set-tool")),
                ("tool", keyword(":erase")),
            ])),
            KeyCode::Char('+') | KeyCode::Char('=') if !chorded => {
                self.zoom_action(self.view_start + self.view_duration * 0.5, 1.1)
            }
            KeyCode::Char('-') if !chorded => {
                self.zoom_action(self.view_start + self.view_duration * 0.5, 1.0 / 1.1)
            }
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

    /// Every selected id: the bound `:selected-id`/`:bound-id` selection
    /// plus items flagged `:selected` (a host's multi-selection), else
    /// `fallback` alone.
    fn selected_ids_for(&self, fallback: Value) -> Vec<Value> {
        let mut selected = self.selection.clone();
        for item in self.items.iter().filter(|item| item.selected) {
            if !selected.contains(&item.id) {
                selected.push(item.id.clone());
            }
        }
        if selected.is_empty() {
            vec![fallback]
        } else {
            selected
        }
    }

    fn min_selected_start_from_value(&self, ids: &Value) -> Option<f64> {
        let Value::List(ids) = ids else {
            return None;
        };
        self.min_selected_start(&ids.iter().map(|id| id.borrow().clone()).collect::<Vec<_>>())
    }

    fn min_selected_start(&self, ids: &[Value]) -> Option<f64> {
        self.items
            .iter()
            .filter(|item| ids.iter().any(|id| *id == item.id))
            .map(|item| item.start)
            .reduce(f64::min)
    }

    fn clamp_nudge_delta(&self, ids: &[Value], delta_time: f64) -> f64 {
        if delta_time >= 0.0 {
            return delta_time;
        }
        let Some(min_start) = self.min_selected_start(ids) else {
            return delta_time;
        };
        delta_time.max(-min_start)
    }

    fn scroll_time_step(&self) -> f64 {
        self.snap.max(1.0)
    }
}

/// Whether a `:marquee` gesture began on a clip body rather than empty lane
/// background (docs/arrangement-region-editing-spec.md 3.1).
/// An item-start-snapped marquee whose pointer has not left the column it
/// was pressed on: a click on the item, not a span from its start.
fn marquee_item_start_click(gesture: &HashMap<String, Value>, current_time: f64) -> bool {
    gesture.get("press-time").and_then(as_number)
        .is_some_and(|press| (press - current_time).abs() < f64::EPSILON)
}

fn marquee_from_item_body(gesture: &HashMap<String, Value>) -> bool {
    matches!(gesture.get("origin"), Some(Value::Keyword(origin)) if origin == "item-body")
}

/// Vertical travel of a `:marquee` gesture in cells: the pointer's current
/// row minus the row the gesture began on, signed and **unclamped** — the
/// pointer routinely leaves the instance rect, and drag capture keeps the
/// events here (docs/arrangement-region-editing-spec.md 4.2). A host with one
/// widget instance per track reconstructs the track span from this; a
/// multi-lane host reads `lane-a`/`lane-b` instead and ignores it.
///
/// Both rows are already scroll-adjusted (`scroll::event_content_row`), so the
/// difference is free of any scroll the container did mid-drag.
fn snap_bypassed(modifiers: KeyModifiers) -> bool {
    modifiers.intersects(KeyModifiers::SUPER | KeyModifiers::CONTROL)
}

fn marquee_row_delta(gesture: &HashMap<String, Value>, local_row: f32) -> f64 {
    // A gesture map without a start row cannot say how far the pointer
    // travelled; report no travel rather than the raw row.
    let Some(start_row) = gesture.get("row").and_then(as_number) else {
        return 0.0;
    };
    local_row as f64 - start_row
}

fn vertical_scroll_passthrough(props: &HashMap<String, Value>) -> bool {
    matches!(
        props.get("scroll-passthrough"),
        Some(Value::Keyword(mode)) | Some(Value::String(mode)) if mode == "vertical"
    )
}

fn get_tool(props: &HashMap<String, Value>) -> TimelineTool {
    match props.get("tool") {
        Some(Value::Keyword(tool)) | Some(Value::String(tool)) => match tool.as_str() {
            "draw" => TimelineTool::Draw,
            "erase" => TimelineTool::Erase,
            "marquee" => TimelineTool::Marquee,
            "pan" => TimelineTool::Pan,
            "scrub" => TimelineTool::Scrub,
            _ => TimelineTool::Pointer,
        },
        _ => TimelineTool::Pointer,
    }
}

fn get_sidebar_style(props: &HashMap<String, Value>) -> SidebarStyle {
    match props.get("sidebar-style") {
        Some(Value::Keyword(style)) | Some(Value::String(style)) if style == "piano" => {
            SidebarStyle::Piano
        }
        _ => SidebarStyle::Default,
    }
}

/// Whether this lane owns a per-lane channel. Lanes that share one set of
/// view-state slots (the arrangement's track lanes) pass their own
/// `:lane-key` and, per channel, the lane or inclusive lane range that owns
/// it (`lo` and `hi` may be the same prop, or in either order); a lane
/// outside it draws the channel as unset. Without `:lane-key`, or without
/// the owner props, every lane owns every channel.
fn lane_owns(props: &HashMap<String, Value>, lo: &str, hi: &str) -> bool {
    let lane = get_num(props, "lane-key", f64::NAN);
    let (a, b) = (get_num(props, lo, f64::NAN), get_num(props, hi, f64::NAN));
    if lane.is_nan() || a.is_nan() || b.is_nan() {
        return true;
    }
    a.min(b) <= lane && lane <= a.max(b)
}

fn get_num(props: &HashMap<String, Value>, key: &str, default: f64) -> f64 {
    match props.get(key) {
        Some(Value::Number(n)) => *n,
        // Bindable props arrive as reactive float refs; resolving here lets
        // high-rate props (the shared arrangement view axis, live gesture
        // ghosts) update by widget repaint instead of an effect rerun.
        Some(Value::ReactiveRef { slot, .. }) => crate::reactive::read_float_slot(slot),
        _ => default,
    }
}

fn get_lanes(props: &HashMap<String, Value>) -> Vec<TimelineLane> {
    let Some(Value::List(items)) = props.get("lanes") else {
        return vec![TimelineLane {
            _id: Value::Number(0.0),
            label: None,
            sidebar_bg: None,
            label_fg: None,
            black_key: false,
        }];
    };
    items
        .iter()
        .filter_map(|item| {
            get_map(&item.borrow()).map(|map| TimelineLane {
                _id: map.get("id").cloned().unwrap_or(Value::Nil),
                label: map.get("label").and_then(as_string),
                sidebar_bg: map.get("sidebar-bg").and_then(as_color),
                label_fg: map.get("label-fg").and_then(as_color),
                black_key: map
                    .get("sidebar-bg")
                    .and_then(as_string)
                    .is_some_and(|name| name == "black"),
            })
        })
        .collect()
}

/// One widget's parsed `:items`, under the list cells they came from.
struct ParsedItems {
    cells: Vec<Rc<RefCell<Value>>>,
    items: Rc<Vec<TimelineItem>>,
}

/// Widgets with a parse kept at most; past it the cache starts over.
const PARSED_ITEMS_CAP: usize = 512;

/// The piano-roll gutter as a real keyboard on its side. A key is its lane
/// plus, toward a black neighbour, half of that neighbour's lane: white keys
/// meet at E/F and B/C lane edges and under the black keys' centers, so each
/// key's outline holds its own note row. The held key (`:pressed-lane`) is
/// drawn pressed exactly as `piano-keyboard` draws one (the same motion,
/// inset and track-color fill), on that outline.
fn push_piano_gutter(
    primitives: &mut Vec<GpuPrimitive>,
    view: &TimelineView,
    rect: Rect,
    widget_id: u64,
    viewport: super::WidgetViewport,
) {
    use super::piano_keyboard::{held_key_press_depths, pressed_key_color, pressed_key_rect};
    let content = view.content_rect();
    if content.height <= 0.0 {
        return;
    }
    let (clip_top, clip_bottom) = (content.row, content.row + content.height);
    let lane_height = view.lane_height();
    let lane_top =
        |index: usize| content.row + (index as f32 - view.lane_scroll as f32) * lane_height;
    let is_black = |index: Option<usize>| {
        index.and_then(|index| view.lanes.get(index)).is_some_and(|lane| lane.black_key)
    };
    let depths = held_key_press_depths(widget_id, view.pressed_lane, viewport.time_seconds);
    let depth = |index: usize| depths.get(index).copied().unwrap_or(0.0);
    let clip = |key: Rect| {
        let top = key.row.max(clip_top);
        let bottom = (key.row + key.height).min(clip_bottom);
        (bottom > top).then(|| Rect { row: top, height: bottom - top, ..key })
    };
    // The gutter's ground shows through the gaps between keys as their seams.
    primitives.push(GpuPrimitive::Quad(GpuQuadPrimitive {
        x: rect.col,
        y: clip_top,
        width: view.sidebar_width,
        height: content.height,
        color: theme::PIANO_KEY_BORDER(),
    }));
    let seam = (1.0 / viewport.cell_h.max(1.0)).min(lane_height * 0.2);
    let pressed_fill = |black: bool| pressed_key_color(view.item_color, black);
    let visible = |index: usize| {
        let top = lane_top(index);
        top + lane_height * 1.5 > clip_top && top - lane_height * 0.5 < clip_bottom
    };
    let mut labels = Vec::new();
    for index in (0..view.lanes.len()).filter(|index| !view.lanes[*index].black_key) {
        if !visible(index) {
            continue;
        }
        let top = lane_top(index);
        let above = if is_black(index.checked_sub(1)) { lane_height * 0.5 } else { 0.0 };
        let below = if is_black(Some(index + 1)) { lane_height * 0.5 } else { 0.0 };
        let key = Rect {
            row: top - above,
            col: rect.col,
            width: view.sidebar_width,
            height: (above + lane_height + below - seam).max(0.0),
        };
        let key = pressed_key_rect(key, depth(index), 1.0);
        let color = if view.pressed_lane == Some(index) {
            pressed_fill(false)
        } else {
            theme::PIANO_WHITE_KEY()
        };
        if let Some(key) = clip(key) {
            primitives.push(GpuPrimitive::Quad(GpuQuadPrimitive {
                x: key.col,
                y: key.row,
                width: key.width,
                height: key.height,
                color,
            }));
        }
        let label = view.lanes[index].label.as_deref().unwrap_or("");
        if !label.is_empty() {
            labels.push((index, label.to_string(), color));
        }
    }
    for index in (0..view.lanes.len()).filter(|index| view.lanes[*index].black_key) {
        if !visible(index) {
            continue;
        }
        let height = (lane_height * 0.78).max(0.24);
        let width = (view.sidebar_width * 0.66).max(0.0);
        let key = Rect {
            row: lane_top(index) + (lane_height - height) * 0.5,
            col: rect.col,
            width,
            height,
        };
        let key = pressed_key_rect(key, depth(index), 1.0);
        let color = if view.pressed_lane == Some(index) {
            pressed_fill(true)
        } else {
            theme::PIANO_BLACK_KEY()
        };
        let Some(key) = clip(key) else { continue };
        let cap_width = (key.height * 0.7).min(key.width);
        primitives.push(GpuPrimitive::Quad(GpuQuadPrimitive {
            x: key.col,
            y: key.row,
            width: (key.width - cap_width * 0.5).max(0.0),
            height: key.height,
            color,
        }));
        push_rounded_rect(
            primitives,
            Rect { col: key.col + key.width - cap_width, width: cap_width, ..key },
            color,
            viewport,
            super::ui_design_px(16.0),
        );
    }
    // Labels last: a C key's label sits on its own row, under nothing.
    for (index, label, bg) in labels {
        let top = lane_top(index);
        let row = top + ((lane_height - 1.0).max(0.0) * 0.5) - 0.02 - lane_height * 0.5;
        if row < clip_top - 0.5 || row > clip_bottom - 0.5 {
            continue;
        }
        primitives.push(GpuPrimitive::ProportionalText(GpuProportionalTextPrimitive {
            row,
            col: rect.col + 0.24,
            align_width: 0.0,
            h_align: 0.0,
            text: label,
            font_size: 10.5,
            scale: 1.0,
            fg: view.lanes[index].label_fg.unwrap_or(theme::FG()),
            bg,
            face: crate::ui::glyph_atlas::TextFace::Regular,
            fade_width: 0.0,
        }));
    }
}

thread_local! {
    /// Parsed items per timeline widget id.
    static PARSED_ITEMS: RefCell<HashMap<u64, ParsedItems>> = RefCell::new(HashMap::new());
}

#[cfg(test)]
thread_local! {
    /// Item lists parsed (tests: a channel repaint parses none).
    static ITEM_PARSES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Widget `widget_id`'s items. A bound channel's repaint (a drag ghost, the
/// selection, the cursor, on every lane that binds it) keeps the props, and
/// so the same items list: its parse is reused while the list holds the same
/// item cells (kept alive here, so their addresses cannot be reused). A
/// re-render builds new item values and parses once.
fn cached_items(widget_id: u64, props: &HashMap<String, Value>) -> Vec<TimelineItem> {
    let Some(Value::List(cells)) = props.get("items") else {
        return vec![];
    };
    let same = |kept: &ParsedItems| {
        kept.cells.len() == cells.len()
            && kept.cells.iter().zip(cells).all(|(a, b)| Rc::ptr_eq(a, b))
    };
    let kept = PARSED_ITEMS.with(|cache| {
        let cache = cache.borrow();
        cache
            .get(&widget_id)
            .filter(|kept| same(kept))
            .map(|kept| kept.items.clone())
    });
    let items = kept.unwrap_or_else(|| {
        let items = Rc::new(get_items(props));
        PARSED_ITEMS.with(|cache| {
            let mut cache = cache.borrow_mut();
            if cache.len() >= PARSED_ITEMS_CAP && !cache.contains_key(&widget_id) {
                cache.clear();
            }
            let cells = cells.clone();
            cache.insert(
                widget_id,
                ParsedItems {
                    cells,
                    items: items.clone(),
                },
            );
        });
        items
    });
    items.as_ref().clone()
}

fn get_items(props: &HashMap<String, Value>) -> Vec<TimelineItem> {
    let Some(Value::List(items)) = props.get("items") else {
        return vec![];
    };
    #[cfg(test)]
    ITEM_PARSES.with(|parses| parses.set(parses.get() + 1));
    items
        .iter()
        .filter_map(|item| {
            let map = get_map(&item.borrow())?;
            Some(TimelineItem {
                id: map.get("id").cloned().unwrap_or(Value::Nil),
                lane: map.get("lane").and_then(as_usize).unwrap_or(0),
                start: map.get("start").and_then(as_number).unwrap_or(0.0),
                end: map.get("end").and_then(as_number).unwrap_or(0.0),
                selected: map.get("selected").and_then(as_bool).unwrap_or(false),
                label: map.get("label").and_then(as_string),
                color: map.get("color").map(|value| {
                    resolve_named_color(
                        &HashMap::from([("color".to_string(), value.clone())]),
                        "color",
                        theme::WIDGET_SLIDER_FILLED(),
                    )
                }),
                kind: map.get("kind").and_then(parse_item_kind),
                content: map.get("content").and_then(parse_item_content),
                sound_dot: map.get("sound-dot").and_then(parse_sound_dot),
                grow: map.get("grow").and_then(as_bool).unwrap_or(false),
                cycle_beats: map.get("content").and_then(parse_cycle_beats),
                fades: map.get("fades").and_then(fades::parse_fades),
                dimmed: map.get("dimmed").and_then(as_bool).unwrap_or(false),
            })
        })
        .map(|mut item| {
            item.resolve_cycle_beats();
            item
        })
        .collect()
}

/// A content map's `:cycle-beats` (finite and positive), if it has one.
fn parse_cycle_beats(content: &Value) -> Option<f64> {
    get_map(content)?
        .get("cycle-beats")
        .and_then(as_number)
        .filter(|beats| beats.is_finite() && *beats > 0.0)
}

impl TimelineItem {
    /// Turn `:cycle-beats` into the content's span-relative cycle for the
    /// item's current span (a zero span keeps the parsed cycle: nothing of
    /// it is drawn).
    fn resolve_cycle_beats(&mut self) {
        let (Some(beats), span) = (self.cycle_beats, self.end - self.start) else {
            return;
        };
        if span <= 0.0 {
            return;
        }
        match self.content.as_mut() {
            Some(TimelineItemContent::Dots { cycle, .. })
            | Some(TimelineItemContent::Rings { cycle, .. }) => *cycle = beats / span,
            _ => {}
        }
    }
}

/// The sound-identity dot of a patch without a palette color (takes spec
/// §17.11's name-only gray fallback).
pub const SOUND_DOT_GRAY: crate::backend::Color = crate::backend::Color {
    r: 0.62,
    g: 0.62,
    b: 0.66,
    a: 1.0,
};

/// Lenient `:sound-dot` parse: an `(r g b)` list becomes the dot color, a
/// bare `true` the name-only gray fallback (takes spec §17.11); anything
/// else is no dot, never a render error.
fn parse_sound_dot(value: &Value) -> Option<crate::backend::Color> {
    match value {
        Value::List(items) if items.len() >= 3 => {
            let channel = |idx: usize| as_number(&items[idx].borrow());
            Some(crate::backend::Color {
                r: channel(0)? as f32,
                g: channel(1)? as f32,
                b: channel(2)? as f32,
                a: 1.0,
            })
        }
        Value::Bool(true) => Some(SOUND_DOT_GRAY),
        _ => None,
    }
}

#[cfg(test)]
mod sound_dot_tests {
    use super::*;

    #[test]
    fn sound_dot_parses_rgb_list_gray_fallback_and_rejects_junk() {
        let rgb = Value::List(
            [0.9, 0.6, 0.3]
                .iter()
                .map(|v| std::rc::Rc::new(std::cell::RefCell::new(Value::Number(*v))))
                .collect(),
        );
        let color = parse_sound_dot(&rgb).expect("rgb list parses");
        assert!((color.r - 0.9).abs() < 1e-6);
        assert!((color.b - 0.3).abs() < 1e-6);
        assert!(
            parse_sound_dot(&Value::Bool(true)).is_some(),
            "true is the name-only gray fallback"
        );
        assert!(parse_sound_dot(&Value::Bool(false)).is_none());
        assert!(parse_sound_dot(&Value::Nil).is_none());
        assert!(parse_sound_dot(&Value::String("red".to_string())).is_none());
    }
}

/// Lenient `:kind` parse (docs/arrangement-timeline-ui-spec.md 7): unknown or
/// malformed values are `None`, never a render error.
fn parse_item_kind(value: &Value) -> Option<TimelineItemKind> {
    match as_string(value)?.as_str() {
        "midi" => Some(TimelineItemKind::Midi),
        "audio" => Some(TimelineItemKind::Audio),
        "scene" => Some(TimelineItemKind::Scene),
        _ => None,
    }
}

/// Lenient `:content` parse (docs/arrangement-timeline-ui-spec.md 7): a map
/// with a `:dots` or `:peaks` list; malformed entries are skipped in the same
/// `filter_map` spirit as `get_items`, and anything else is `None`.
fn parse_item_content(value: &Value) -> Option<TimelineItemContent> {
    let map = get_map(value)?;
    if let Some(Value::List(entries)) = map.get("dots") {
        let dots = entries
            .iter()
            .filter_map(|entry| {
                let entry = get_map(&entry.borrow())?;
                Some(TimelineDot {
                    offset: entry.get("offset").and_then(as_number)?.clamp(0.0, 1.0),
                    value: entry.get("value").and_then(as_number)?.clamp(0.0, 1.0),
                    // Optional (spec 3.2): a missing or malformed :width
                    // degrades to the point dot, never a parse failure.
                    width: entry
                        .get("width")
                        .and_then(as_number)
                        .map(|width| width.clamp(0.0, 1.0))
                        .unwrap_or(0.0),
                })
            })
            .collect();
        // `cycle` is the source-cycle length relative to the item. It may be
        // above one when a short item shows only a source window.
        let cycle = map
            .get("cycle")
            .and_then(as_number)
            .filter(|cycle| cycle.is_finite() && *cycle > 0.0)
            .unwrap_or(1.0);
        // `phase` is normalized rather than clamped so negative or >1 host
        // values remain meaningful source positions.
        let phase = map
            .get("phase")
            .and_then(as_number)
            .filter(|phase| phase.is_finite())
            .map(|phase| phase.rem_euclid(1.0))
            .unwrap_or(0.0);
        let wrap = !matches!(map.get("wrap"), Some(Value::Bool(false)));
        return Some(TimelineItemContent::Dots {
            dots,
            cycle,
            phase,
            wrap,
        });
    }
    if let Some(Value::List(entries)) = map.get("rings") {
        let rings = entries
            .iter()
            .filter_map(|ring| match &*ring.borrow() {
                Value::List(hits) => Some(
                    hits.iter()
                        .filter_map(|hit| as_number(&hit.borrow()))
                        .filter(|hit| hit.is_finite())
                        .map(|hit| hit.rem_euclid(1.0))
                        .collect(),
                ),
                _ => None,
            })
            .collect();
        let cycle = map
            .get("cycle")
            .and_then(as_number)
            .filter(|cycle| cycle.is_finite() && *cycle > 0.0)
            .unwrap_or(1.0);
        let phase = map
            .get("phase")
            .and_then(as_number)
            .filter(|phase| phase.is_finite())
            .map(|phase| phase.rem_euclid(1.0))
            .unwrap_or(0.0);
        return Some(TimelineItemContent::Rings { rings, cycle, phase });
    }
    if let Some(key) = map.get("sample").and_then(as_string) {
        let sample = crate::audio::sample::get_registered_sample(&key)?;
        let number = |name: &str| map.get(name).and_then(as_number).filter(|n| n.is_finite());
        let loop_window = match (number("loop-start"), number("loop-end")) {
            (Some(start), Some(end)) if end > start => Some((start, end)),
            _ => None,
        };
        let channels = crate::audio::sample::get_registered_channels(&key);
        return Some(TimelineItemContent::Waveform {
            sample,
            channels,
            offset: number("offset").unwrap_or(0.0).max(0.0),
            span: number("span").filter(|span| *span > 0.0)?,
            loop_window,
            gain: number("gain").map_or(1.0, |g| (g as f32).max(0.0)),
            reversed: matches!(map.get("reversed"), Some(Value::Bool(true))),
        });
    }
    if let Some(Value::List(entries)) = map.get("curve") {
        let mut points: Vec<(f64, f64)> = entries
            .iter()
            .filter_map(|entry| {
                let entry = get_map(&entry.borrow())?;
                let offset = entry.get("offset").and_then(as_number).filter(|n| n.is_finite())?;
                let value = entry.get("value").and_then(as_number).filter(|n| n.is_finite())?;
                Some((offset.clamp(0.0, 1.0), value.clamp(0.0, 1.0)))
            })
            .collect();
        points.sort_by(|a, b| a.0.total_cmp(&b.0));
        return Some(TimelineItemContent::Curve(points));
    }
    if let Some(Value::List(entries)) = map.get("peaks") {
        let peaks = entries
            .iter()
            .filter_map(|entry| {
                let entry = get_map(&entry.borrow())?;
                Some(PeakBucket {
                    min: entry.get("min").and_then(as_number)?.clamp(-1.0, 1.0) as f32,
                    max: entry.get("max").and_then(as_number)?.clamp(-1.0, 1.0) as f32,
                })
            })
            .collect();
        return Some(TimelineItemContent::Peaks(peaks));
    }
    None
}

fn get_selection(props: &HashMap<String, Value>) -> Vec<Value> {
    let Some(Value::List(items)) = props.get("selection") else {
        return vec![];
    };
    items.iter().map(|item| item.borrow().clone()).collect()
}

fn get_selection_rect(props: &HashMap<String, Value>) -> Option<TimelineSelectionRect> {
    let map = props.get("selection-rect").and_then(get_map)?;
    Some(TimelineSelectionRect {
        time_a: map.get("time-a").and_then(as_number)?,
        time_b: map.get("time-b").and_then(as_number)?,
        lane_a: map.get("lane-a").and_then(as_usize)?,
        lane_b: map.get("lane-b").and_then(as_usize)?,
    })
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

fn as_bool(value: &Value) -> Option<bool> {
    match value {
        Value::Bool(b) => Some(*b),
        _ => None,
    }
}

fn map_bool(value: &Value, key: &str) -> bool {
    let Value::Map(map) = value else {
        return false;
    };
    map.get(key)
        .and_then(|value| as_bool(&value.borrow()))
        .unwrap_or(false)
}

fn map_number(value: &Value, key: &str) -> Option<f64> {
    let Value::Map(map) = value else {
        return None;
    };
    map.get(key).and_then(|value| as_number(&value.borrow()))
}

/// Overwrites an existing gesture-map entry (absent keys stay absent).
fn set_map_value(value: &Value, key: &str, next: Value) {
    let Value::Map(map) = value else {
        return;
    };
    if let Some(value) = map.get(key) {
        crate::vm::debug_assert_cell_not_frozen(value, "timeline set_map_value");
        *value.borrow_mut() = next;
    }
}

fn set_map_number(value: &Value, key: &str, next: f64) {
    set_map_value(value, key, Value::Number(next));
}

fn set_map_bool(value: &Value, key: &str, next: bool) {
    set_map_value(value, key, Value::Bool(next));
}

fn as_usize(value: &Value) -> Option<usize> {
    as_number(value).map(|n| n.max(0.0) as usize)
}

fn as_string(value: &Value) -> Option<String> {
    match value {
        Value::String(s) | Value::Keyword(s) => Some(s.clone()),
        _ => None,
    }
}

fn as_color(value: &Value) -> Option<crate::backend::Color> {
    let name = as_string(value)?;
    Some(resolve_named_color(
        &HashMap::from([("color".to_string(), Value::Keyword(name))]),
        "color",
        theme::FG(),
    ))
}

fn action_map(entries: Vec<(&str, Value)>) -> Value {
    map_value(entries)
}

fn keyword(name: &str) -> Value {
    Value::Keyword(name.trim_start_matches(':').to_string())
}

fn map_value(entries: Vec<(&str, Value)>) -> Value {
    Value::Map(
        entries
            .into_iter()
            .map(|(key, value)| (key.to_string(), Rc::new(RefCell::new(value))))
            .collect(),
    )
}

fn list_value(items: Vec<Value>) -> Value {
    Value::List(
        items
            .into_iter()
            .map(|value| Rc::new(RefCell::new(value)))
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ruler_can_hide_loop_visuals_and_hit_targets() {
        let rect = Rect { row: 0.0, col: 0.0, width: 64.0, height: 1.0 };
        let mut props = HashMap::from([
            ("header-height".into(), Value::Number(1.0)),
            ("sidebar-width".into(), Value::Number(0.0)),
            ("content-length".into(), Value::Number(16.0)),
            ("view-duration".into(), Value::Number(32.0)),
        ]);
        let visible = TimelineView::from_props(&props, rect);
        assert!(visible.loop_band_rect().is_some());
        assert!(visible.loop_band_rows().is_some());
        assert!(matches!(visible.hit_test(visible.x_for_time(16.0), 0.7),
            Some(HitRegion::ContentLengthEnd)));
        props.insert("loop-visible".into(), Value::Bool(false));
        let hidden = TimelineView::from_props(&props, rect);
        assert!(hidden.loop_band_rect().is_none());
        assert!(hidden.loop_band_rows().is_none());
        assert!(matches!(hidden.hit_test(hidden.x_for_time(16.0), 0.7),
            Some(HitRegion::Header)));
        assert_eq!(visible.metal_time_ruler_labels(), hidden.metal_time_ruler_labels());
    }

    #[test]
    fn timeline_edge_borders_cover_lanes_and_rulers_without_changing_geometry() {
        use std::sync::{Arc, atomic::AtomicU64};
        let width = Value::ReactiveRef {
            namespace: "TEST".into(), field: "border-width".into(), index: None,
            kind: crate::vm::BindingKind::Float,
            slot: Arc::new(AtomicU64::new(2.0_f64.to_bits())),
        };
        let widget = crate::widgets::build_widget("timeline", vec![
            keyword(":border-width"), width.clone(),
        ]);
        let Value::Map(widget) = widget else { panic!("reactive border width rejected"); };
        assert!(!widget.contains_key("__widget-diagnostic"));
        let viewport = WidgetViewport {
            cell_w: 10.0, cell_h: 20.0, vp_w: 1920.0, vp_h: 1080.0,
            time_seconds: 0.0, focused_widget_id: None, focused_branch: false,
            overlay_viewport_bottom: 12.0, scroll_top: 0.0, scroll_left: 0.0,
            inherited_hover: false,
        };
        for (header, height) in [(0.0, 3.0), (1.0, 1.0)] {
            let rect = Rect { row: 2.0, col: 5.0, width: 64.0, height };
            let mut node = LayoutNode {
                widget_id: 987, stable_widget_id: None, subtree_root_id: None,
                parent_subtree_root_id: None, stable_key: None,
                widget_type: "timeline".into(), rect,
                props: HashMap::from([
                    ("header-height".into(), Value::Number(header)),
                    ("sidebar-width".into(), Value::Number(0.0)),
                ]),
                children: vec![], focusable: false, animation: Default::default(),
            };
            let baseline = build_primitives(&node, viewport);
            let content = TimelineView::from_props(&node.props, rect).content_rect();
            node.props.insert("border-top-color".into(), keyword(":red"));
            node.props.insert("border-bottom-color".into(), keyword(":blue"));
            node.props.insert("border-width".into(), width.clone());
            let bordered = build_primitives(&node, viewport);
            assert_eq!(bordered.len(), baseline.len() + 2);
            let next_content = TimelineView::from_props(&node.props, rect).content_rect();
            assert_eq!((content.row, content.col, content.width, content.height),
                (next_content.row, next_content.col, next_content.width, next_content.height));
            for (primitive, y) in bordered[baseline.len()..].iter()
                .zip([rect.row, rect.row + rect.height - 0.1]) {
                let GpuPrimitive::Quad(border) = primitive else { panic!("edge quad"); };
                assert_eq!(border.x, rect.col);
                assert_eq!(border.width, rect.width);
                assert!((border.y - y).abs() < 0.0001);
                assert!((border.height - 0.1).abs() < 0.0001);
            }
            node.props.insert("border-width".into(), Value::Number(0.0));
            assert_eq!(build_primitives(&node, viewport).len(), baseline.len());
        }
    }

    /// The piano gutter draws real key outlines: a white key reaches half
    /// into a black neighbour's lane and stops at a white neighbour's lane
    /// edge, so each outline holds its own note row. `:pressed-lane` draws
    /// that key pressed the way `piano-keyboard` does: inset inside its
    /// outline and filled with the track color; -1 is "none".
    #[test]
    fn piano_gutter_keys_hold_their_rows_and_the_pressed_key_sinks() {
        let viewport = WidgetViewport {
            cell_w: 10.0, cell_h: 20.0, vp_w: 1920.0, vp_h: 1080.0,
            time_seconds: 10.0, focused_widget_id: None, focused_branch: false,
            overlay_viewport_bottom: 12.0, scroll_top: 0.0, scroll_left: 0.0,
            inherited_hover: false,
        };
        // Top to bottom: D, C#, C, B (lane 1 black).
        let lanes = list_value_raw(
            [("D", false), ("C#", true), ("C", false), ("B", false)]
                .into_iter()
                .enumerate()
                .map(|(id, (label, black))| {
                    map_value_raw(vec![
                        ("id", number_value(id as f64)),
                        ("label", Value::String(label.into())),
                        ("sidebar-bg", keyword_value(if black { "black" } else { "white" })),
                    ])
                })
                .collect(),
        );
        let rect = Rect { row: 0.0, col: 0.0, width: 32.0, height: 9.0 };
        let node_with = |pressed: f64, id: u64| LayoutNode {
            widget_id: id, stable_widget_id: None, subtree_root_id: None,
            parent_subtree_root_id: None, stable_key: None,
            widget_type: "timeline".into(), rect,
            props: HashMap::from([
                ("sidebar-width".into(), Value::Number(4.0)),
                ("sidebar-style".into(), keyword(":piano")),
                ("header-height".into(), Value::Number(1.0)),
                ("lane-height".into(), Value::Number(2.0)),
                ("lanes".into(), lanes.clone()),
                ("item-color".into(), keyword(":red")),
                ("pressed-lane".into(), Value::Number(pressed)),
            ]),
            children: vec![], focusable: false, animation: Default::default(),
        };
        let view = TimelineView::from_node(&node_with(-1.0, 990));
        assert!(view.lanes[1].black_key, "lanes parse their black keys");
        let quads_at = |node: &LayoutNode, time_seconds: f32| {
            build_primitives(node, WidgetViewport { time_seconds, ..viewport })
                .into_iter()
                .filter_map(|primitive| match primitive {
                    GpuPrimitive::Quad(quad) if quad.x < 4.0 => Some(quad),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        let white = theme::PIANO_WHITE_KEY();
        let idle = quads_at(&node_with(-1.0, 990), 10.0);
        let whites: Vec<_> = idle.iter().filter(|q| q.color == white).collect();
        assert_eq!(whites.len(), 3);
        let content_top = view.content_rect().row;
        let lane_top = |lane: f32| content_top + lane * 2.0;
        let seam = 1.0 / 20.0;
        // D: its lane plus half of C#'s below.
        assert!((whites[0].y - lane_top(0.0)).abs() < 1e-4);
        assert!((whites[0].y + whites[0].height - (lane_top(1.5) - seam)).abs() < 1e-4);
        // C: half of C#'s above, down to the B/C lane edge — its own row.
        assert!((whites[1].y - lane_top(1.5)).abs() < 1e-4);
        assert!((whites[1].y + whites[1].height - (lane_top(3.0) - seam)).abs() < 1e-4);

        // Hold C: the press motion settles, inset inside C's outline, filled
        // with the track color.
        let held_node = node_with(2.0, 991);
        let _ = quads_at(&held_node, 10.0);
        let held = quads_at(&held_node, 11.0);
        let fill = super::super::piano_keyboard::pressed_key_color(view.item_color, false);
        let pressed = held.iter().find(|q| q.color == fill).expect("C is drawn pressed");
        assert!(pressed.y > whites[1].y && pressed.y + pressed.height < whites[1].y + whites[1].height);
        assert!(pressed.width < 4.0);
        assert_eq!(held.iter().filter(|q| q.color == white).count(), 2);
    }

    #[test]
    fn placement_with_reactive_activation_snaps_and_cancels_without_creating_takes() {
        use std::sync::{Arc, atomic::AtomicU64};
        let active = Value::ReactiveRef {
            namespace: "SEQV".to_string(), field: "placement".to_string(), index: None,
            kind: crate::vm::BindingKind::Float,
            slot: Arc::new(AtomicU64::new(1.0_f64.to_bits())),
        };
        let node = LayoutNode {
            widget_id: 987, stable_widget_id: None, subtree_root_id: None,
            parent_subtree_root_id: None, stable_key: None,
            widget_type: "timeline".into(),
            rect: Rect { row: 0.0, col: 0.0, width: 64.0, height: 3.0 },
            props: HashMap::from([
                ("placement-active".into(), active),
                ("sidebar-width".into(), Value::Number(0.0)),
                ("header-height".into(), Value::Number(0.0)),
                ("view-duration".into(), Value::Number(64.0)),
                ("snap".into(), Value::Number(4.0)),
                ("snap-mode".into(), keyword(":floor")),
            ]),
            children: vec![], focusable: true, animation: Default::default(),
        };
        assert!(TIMELINE_WIDGET.bindable_props().contains(&"placement-active"));
        let widget = crate::widgets::build_widget("timeline", vec![
            keyword(":placement-active"), node.props["placement-active"].clone(),
        ]);
        let Value::Map(widget) = widget else { panic!("timeline must accept reactive activation"); };
        assert!(!widget.contains_key("__widget-diagnostic"));
        let cancel = TIMELINE_WIDGET.key_event(&node, WidgetKeyEvent {
            code: KeyCode::Esc, modifiers: KeyModifiers::NONE,
        }).expect("Escape cancels placement");
        let WidgetEvent::Custom(cancel) = cancel else { panic!("cancel action"); };
        assert_eq!(get_map(&cancel).unwrap().get("type"), Some(&keyword(":cancel-placement")));
        assert!(
            TIMELINE_WIDGET
                .double_click_event(&node, 10.0, 1.0, KeyModifiers::empty())
                .is_none()
        );
        let event = TIMELINE_WIDGET.mouse_event(&node, MouseEventKind::Up(MouseButton::Left),
            10.0, 1.0, None, None, KeyModifiers::NONE, 10.0, 20.0);
        let MouseEventOutcome::Dispatch(WidgetEvent::Custom(action)) = event else {
            panic!("placement must dispatch one action");
        };
        let map = get_map(&action).unwrap();
        assert_eq!(map.get("type"), Some(&keyword(":place-item")));
        assert_eq!(map.get("time"), Some(&Value::Number(8.0)));
    }

    /// A `:grow` item (a recording in flight) stretches to the playhead at
    /// paint time, its dots keeping their beat positions; it never shrinks
    /// below its pushed end, and items without the flag are left alone.
    #[test]
    fn grow_items_stretch_to_the_playhead() {
        let item = |id: f64, grow: bool| {
            map_value_raw(vec![
                ("id", number_value(id)),
                ("lane", number_value(0.0)),
                ("start", number_value(8.0)),
                ("end", number_value(16.0)),
                ("grow", Value::Bool(grow)),
                (
                    "content",
                    map_value_raw(vec![
                        (
                            "dots",
                            list_value_raw(vec![map_value_raw(vec![
                                ("offset", number_value(0.0)),
                                ("value", number_value(0.5)),
                            ])]),
                        ),
                        ("cycle", number_value(0.5)),
                    ]),
                ),
            ])
        };
        let rect = Rect {
            row: 0.0,
            col: 0.0,
            width: 32.0,
            height: 8.0,
        };
        let view_at = |playhead: f64| {
            let props = HashMap::from([
                (
                    "items".to_string(),
                    list_value_raw(vec![item(1.0, true), item(2.0, false)]),
                ),
                ("view-start".to_string(), number_value(0.0)),
                ("view-duration".to_string(), number_value(64.0)),
                ("playhead-time".to_string(), number_value(playhead)),
            ]);
            TimelineView::from_props(&props, rect)
        };
        let cycle = |item: &TimelineItem| match &item.content {
            Some(TimelineItemContent::Dots { cycle, .. }) => *cycle,
            _ => panic!("dots content"),
        };

        let view = view_at(16.2);
        assert_eq!(view.items[0].end, 16.2, "glued to the playhead");
        // 4 beats per cycle before (0.5 of 8) and after.
        assert!((cycle(&view.items[0]) * (16.2 - 8.0) - 4.0).abs() < 1e-9);
        assert_eq!(view.items[1].end, 16.0, "no flag, no stretch");
        assert_eq!(cycle(&view.items[1]), 0.5);

        let view = view_at(12.0);
        assert_eq!(view.items[0].end, 16.0, "never shrinks below its end");
        assert_eq!(cycle(&view.items[0]), 0.5);
    }

    /// A growing item can be pushed with no span at all (its end at its
    /// start, so the host never moves it with the record head): its
    /// `:cycle-beats` content still lands on the beat grid once the playhead
    /// stretches it, and it draws nothing until the playhead reaches it.
    #[test]
    fn scrolling_snaps_the_drawn_view_to_whole_device_pixels() {
        let props = HashMap::from([
            ("view-start".to_string(), Value::Number(1.3)),
            ("view-duration".to_string(), Value::Number(10.0)),
            ("sidebar-width".to_string(), Value::Number(0.0)),
        ]);
        let view = TimelineView::from_props(&props, Rect { row: 0.0, col: 0.0, width: 100.0, height: 4.0 });
        // 100 cells * 8 px over 10 beats: 80 px per beat, so 1.3 beats
        // (104 px) is already whole and 1.3001 (104.008 px) rounds back.
        assert!((pixel_snapped_view_start(&view, 8.0) - 1.3).abs() < 1e-9);
        let mut nudged = view;
        nudged.view_start = 1.3001;
        assert!((pixel_snapped_view_start(&nudged, 8.0) - 1.3).abs() < 1e-9);
        nudged.view_start = 1.307; // 104.56 px
        assert!((pixel_snapped_view_start(&nudged, 8.0) - 105.0 / 80.0).abs() < 1e-9);
    }

    #[test]
    fn a_spanless_grow_item_draws_its_cycle_in_beats_from_the_playhead() {
        let item = |start: f64, end: f64, grow: bool| {
            map_value_raw(vec![
                ("lane", number_value(0.0)),
                ("start", number_value(start)),
                ("end", number_value(end)),
                ("grow", Value::Bool(grow)),
                (
                    "content",
                    map_value_raw(vec![
                        (
                            "dots",
                            list_value_raw(vec![map_value_raw(vec![
                                ("offset", number_value(0.0)),
                                ("value", number_value(0.5)),
                            ])]),
                        ),
                        ("cycle-beats", number_value(4.0)),
                    ]),
                ),
            ])
        };
        let rect = Rect {
            row: 0.0,
            col: 0.0,
            width: 32.0,
            height: 8.0,
        };
        let view_at = |playhead: f64| {
            let props = HashMap::from([
                (
                    "items".to_string(),
                    list_value_raw(vec![item(8.0, 8.0, true), item(0.0, 8.0, false)]),
                ),
                ("view-start".to_string(), number_value(0.0)),
                ("view-duration".to_string(), number_value(64.0)),
                ("playhead-time".to_string(), number_value(playhead)),
            ]);
            TimelineView::from_props(&props, rect)
        };
        let cycle = |item: &TimelineItem| match &item.content {
            Some(TimelineItemContent::Dots { cycle, .. }) => *cycle,
            _ => panic!("dots content"),
        };

        let view = view_at(6.0);
        assert_eq!(view.items.len(), 1, "unreached: the growing item is hidden");
        // A committed item resolves its beats against its own span.
        assert!((cycle(&view.items[0]) - 0.5).abs() < 1e-9);

        for playhead in [8.0, 13.0, 21.5] {
            let view = view_at(playhead);
            let growing = &view.items[0];
            assert_eq!(growing.end, playhead);
            if playhead > 8.0 {
                assert!(
                    (cycle(growing) * (playhead - 8.0) - 4.0).abs() < 1e-9,
                    "4 beats per cycle at playhead {playhead}"
                );
            }
        }
    }

    /// The bound ghost channels must reproduce the arrangement's Lisp ghost
    /// projection exactly: rigid move, clamped end resize with cycle
    /// rescaling, and start resize with the split-rule phase re-anchor
    /// (patterns wrap, takes clamp at zero).
    #[test]
    fn bound_ghost_channels_transform_items_like_the_lisp_projection() {
        let base_items = || {
            list_value_raw(vec![map_value_raw(vec![
                ("id", number_value(7.0)),
                ("lane", number_value(0.0)),
                ("start", number_value(8.0)),
                ("end", number_value(16.0)),
                (
                    "content",
                    map_value_raw(vec![
                        (
                            "dots",
                            list_value_raw(vec![map_value_raw(vec![
                                ("offset", number_value(0.0)),
                                ("value", number_value(0.5)),
                            ])]),
                        ),
                        ("cycle", number_value(0.5)),
                        ("phase", number_value(0.25)),
                    ]),
                ),
            ])])
        };
        let rect = Rect {
            row: 0.0,
            col: 0.0,
            width: 32.0,
            height: 8.0,
        };
        let view_with = |ghost: Vec<(&str, Value)>| {
            let mut props = HashMap::from([
                ("items".to_string(), base_items()),
                ("view-start".to_string(), number_value(0.0)),
                ("view-duration".to_string(), number_value(64.0)),
                ("content-length".to_string(), number_value(32.0)),
            ]);
            for (key, value) in ghost {
                props.insert(key.to_string(), value);
            }
            TimelineView::from_props(&props, rect)
        };

        // Kind 1: rigid move — span slides, content untouched.
        let view = view_with(vec![
            ("ghost-kind", number_value(1.0)),
            ("ghost-id", number_value(7.0)),
            ("ghost-time", number_value(20.0)),
        ]);
        assert_eq!(view.items[0].start, 20.0);
        assert_eq!(view.items[0].end, 28.0);
        let Some(TimelineItemContent::Dots { cycle, phase, .. }) = &view.items[0].content else {
            panic!("dots content");
        };
        assert_eq!((*cycle, *phase), (0.5, 0.25));

        // Kind 3: end resize — clamped to content-length, cycle rescales so
        // the drawn repetition length stays the same in beats.
        let view = view_with(vec![
            ("ghost-kind", number_value(3.0)),
            ("ghost-id", number_value(7.0)),
            ("ghost-time", number_value(40.0)),
        ]);
        assert_eq!(view.items[0].end, 32.0, "end clamps to the song end");
        let Some(TimelineItemContent::Dots { cycle, .. }) = &view.items[0].content else {
            panic!("dots content");
        };
        // length_beats = 0.5 * 8 = 4 -> cycle over the 24-beat span = 1/6.
        assert!((cycle - 4.0 / 24.0).abs() < 1e-9);

        // Kind 2: start resize — the split rule re-anchors the phase:
        // delta = +4 beats over length_beats 4 -> phase 0.25 + 1 wraps to
        // 0.25.
        let view = view_with(vec![
            ("ghost-kind", number_value(2.0)),
            ("ghost-id", number_value(7.0)),
            ("ghost-time", number_value(12.0)),
        ]);
        assert_eq!(view.items[0].start, 12.0);
        let Some(TimelineItemContent::Dots { cycle, phase, .. }) = &view.items[0].content else {
            panic!("dots content");
        };
        assert!((phase - 0.25).abs() < 1e-9, "a whole-cycle trim wraps back");
        assert!((cycle - 1.0).abs() < 1e-9, "cycle rescales to the new span");

        // Kind 5: region move — every item intersecting the source rect
        // slides by the delta, and the highlight rect follows.
        let view = view_with(vec![
            ("ghost-kind", number_value(5.0)),
            ("ghost-time", number_value(4.0)),
            ("ghost-region-a", number_value(0.0)),
            ("ghost-region-b", number_value(32.0)),
        ]);
        assert_eq!(view.items[0].start, 12.0);
        assert_eq!(view.items[0].end, 20.0);
        let rect = view.selection_rect.as_ref().expect("region rect");
        assert_eq!((rect.time_a, rect.time_b), (4.0, 36.0));

        // Selection channels: selected-id / bound-id merge into the
        // selection set; negative means unset.
        let view = view_with(vec![("selected-id", number_value(7.0))]);
        assert!(view.selection.iter().any(|id| id == &number_value(7.0)));
        let view = view_with(vec![("selected-id", number_value(-1.0))]);
        assert!(view.selection.is_empty());

        // Lane ownership: a lane draws a shared channel only while its
        // :lane-key is the owner (or within the owner range).
        let lane = |key: f64, mut props: Vec<(&'static str, Value)>| {
            props.push(("lane-key", number_value(key)));
            view_with(props)
        };
        let selected = vec![
            ("selected-id", number_value(7.0)),
            ("selected-lane", number_value(2.0)),
        ];
        assert!(!lane(2.0, selected.clone()).selection.is_empty());
        assert!(lane(1.0, selected).selection.is_empty());
        let bound = vec![
            ("bound-id", number_value(7.0)),
            ("bound-lane", number_value(0.0)),
        ];
        assert!(!lane(0.0, bound.clone()).selection.is_empty());
        assert!(lane(3.0, bound).selection.is_empty());
        let moved = vec![
            ("ghost-kind", number_value(1.0)),
            ("ghost-id", number_value(7.0)),
            ("ghost-time", number_value(20.0)),
            ("ghost-lane-a", number_value(3.0)),
            ("ghost-lane-b", number_value(1.0)),
        ];
        assert_eq!(
            lane(2.0, moved.clone()).items[0].start,
            20.0,
            "within the range"
        );
        assert_eq!(lane(4.0, moved).items[0].start, 8.0, "outside it");
        let region = vec![
            ("region-on", number_value(1.0)),
            ("region-a", number_value(4.0)),
            ("region-b", number_value(12.0)),
            ("region-lane-a", number_value(0.0)),
            ("region-lane-b", number_value(1.0)),
        ];
        assert!(lane(1.0, region.clone()).selection_rect.is_some());
        assert!(lane(2.0, region.clone()).selection_rect.is_none());
        assert!(
            view_with(region).selection_rect.is_some(),
            "no :lane-key, no gate"
        );
        let cursor = |key: f64| {
            lane(
                key,
                vec![
                    ("cursor-time", number_value(6.0)),
                    ("cursor-lane", number_value(1.0)),
                ],
            )
            .cursor_time
        };
        assert_eq!((cursor(1.0), cursor(0.0)), (Some(6.0), None));
    }

    /// A bound channel's repaint keeps the props' items list, so the widget
    /// reuses its parse: N lanes repainting for one ghost write parse
    /// nothing, and a re-render's new list parses once.
    #[test]
    fn a_channel_repaint_reuses_the_parsed_items() {
        let parses = || ITEM_PARSES.with(std::cell::Cell::get);
        let rect = Rect {
            row: 0.0,
            col: 0.0,
            width: 64.0,
            height: 3.0,
        };
        let item = |id: f64| {
            map_value_raw(vec![
                ("id", number_value(id)),
                ("start", number_value(id * 4.0)),
                ("end", number_value(id * 4.0 + 2.0)),
            ])
        };
        let mut props = HashMap::from([
            (
                "items".to_string(),
                list_value_raw(vec![item(1.0), item(2.0)]),
            ),
            ("view-duration".to_string(), number_value(64.0)),
        ]);
        let before = parses();
        let view = TimelineView::build(&props, rect, Some(4242));
        assert_eq!(view.items.len(), 2);
        assert_eq!(parses(), before + 1, "the first paint parses");
        // A channel write: only a bound prop moves (here as a plain value).
        props.insert("ghost-kind".to_string(), number_value(1.0));
        props.insert("ghost-id".to_string(), number_value(2.0));
        props.insert("ghost-time".to_string(), number_value(20.0));
        for _ in 0..3 {
            let view = TimelineView::build(&props, rect, Some(4242));
            assert_eq!(view.items[1].start, 20.0, "the ghost still applies");
            assert_eq!(view.items[0].start, 4.0);
        }
        let view = TimelineView::build(&props, rect, Some(4242));
        assert_eq!(
            view.items[1].start, 20.0,
            "the kept parse is not moved by a ghost"
        );
        assert_eq!(parses(), before + 1, "repaints parse nothing");
        // Another widget, or a re-render's new list, parses again.
        TimelineView::build(&props, rect, Some(4243));
        assert_eq!(parses(), before + 2);
        props.insert("items".to_string(), list_value_raw(vec![item(1.0)]));
        let view = TimelineView::build(&props, rect, Some(4242));
        assert_eq!(view.items.len(), 1);
        assert_eq!(parses(), before + 3);
    }

    fn keyword_value(name: &str) -> Value {
        Value::Keyword(name.to_string())
    }

    fn number_value(value: f64) -> Value {
        Value::Number(value)
    }

    fn bool_value(value: bool) -> Value {
        Value::Bool(value)
    }

    fn list_value_raw(items: Vec<Value>) -> Value {
        Value::List(
            items
                .into_iter()
                .map(|value| Rc::new(RefCell::new(value)))
                .collect(),
        )
    }

    fn map_value_raw(entries: Vec<(&str, Value)>) -> Value {
        Value::Map(
            entries
                .into_iter()
                .map(|(key, value)| (key.to_string(), Rc::new(RefCell::new(value))))
                .collect(),
        )
    }

    fn lanes_value(count: usize) -> Value {
        list_value_raw(
            (0..count)
                .map(|index| {
                    map_value_raw(vec![
                        ("id", number_value(index as f64)),
                        ("label", Value::String(format!("L{index}"))),
                    ])
                })
                .collect(),
        )
    }

    fn cursor_marker_instance(primitives: &[GpuPrimitive]) -> Option<WidgetInstance> {
        primitives.iter().find_map(|primitive| match primitive {
            GpuPrimitive::WidgetInstance {
                widget_type,
                instance,
                ..
            } if widget_type == "timeline-cursor-marker" => Some(*instance),
            _ => None,
        })
    }

    /// docs/arrangement-timeline-ui-spec.md 7: `:kind`/`:content` are
    /// optional and lenient — absent keys parse exactly as before (piano-roll
    /// regression), malformed values become `None`/get skipped, never a
    /// render error.
    #[test]
    fn items_parse_optional_kind_and_content_leniently() {
        let items = list_value_raw(vec![
            // Piano-roll-shaped item: no kind/content keys at all.
            map_value_raw(vec![
                ("id", number_value(1.0)),
                ("lane", number_value(0.0)),
                ("start", number_value(0.0)),
                ("end", number_value(4.0)),
            ]),
            // MIDI clip with dots; one malformed dot entry is skipped and
            // out-of-range values clamp.
            map_value_raw(vec![
                ("id", number_value(2.0)),
                ("start", number_value(4.0)),
                ("end", number_value(8.0)),
                ("kind", keyword_value("midi")),
                (
                    "content",
                    map_value_raw(vec![(
                        "dots",
                        list_value_raw(vec![
                            map_value_raw(vec![
                                ("offset", number_value(0.25)),
                                ("value", number_value(0.5)),
                            ]),
                            map_value_raw(vec![
                                ("offset", number_value(2.0)),
                                ("value", number_value(-1.0)),
                            ]),
                            map_value_raw(vec![("offset", number_value(0.5))]),
                            Value::String("junk".to_string()),
                        ]),
                    )]),
                ),
            ]),
            // Audio clip with peak buckets.
            map_value_raw(vec![
                ("id", number_value(3.0)),
                ("start", number_value(8.0)),
                ("end", number_value(12.0)),
                ("kind", keyword_value("audio")),
                (
                    "content",
                    map_value_raw(vec![(
                        "peaks",
                        list_value_raw(vec![map_value_raw(vec![
                            ("min", number_value(-0.5)),
                            ("max", number_value(0.5)),
                        ])]),
                    )]),
                ),
            ]),
            // Unknown kind and malformed content are None, not errors.
            map_value_raw(vec![
                ("id", number_value(4.0)),
                ("start", number_value(12.0)),
                ("end", number_value(16.0)),
                ("kind", keyword_value("automation")),
                ("content", number_value(3.0)),
            ]),
        ]);
        let props = HashMap::from([("items".to_string(), items)]);
        let items = get_items(&props);
        assert_eq!(items.len(), 4);

        assert!(items[0].kind.is_none());
        assert!(items[0].content.is_none());

        assert_eq!(items[1].kind, Some(TimelineItemKind::Midi));
        let Some(TimelineItemContent::Dots {
            dots, cycle, phase, ..
        }) = &items[1].content
        else {
            panic!("expected dots content");
        };
        assert_eq!(dots.len(), 2, "malformed dot entries are skipped");
        assert_eq!(dots[0].offset, 0.25);
        assert_eq!(dots[0].value, 0.5);
        assert_eq!(dots[1].offset, 1.0, "offset clamps to 0..1");
        assert_eq!(dots[1].value, 0.0, "value clamps to 0..1");
        assert_eq!(*cycle, 1.0, "absent :cycle means content spans the item");
        assert_eq!(*phase, 0.0, "absent :phase starts at the source beginning");

        assert_eq!(items[2].kind, Some(TimelineItemKind::Audio));
        let Some(TimelineItemContent::Peaks(peaks)) = &items[2].content else {
            panic!("expected peaks content");
        };
        assert_eq!(peaks.len(), 1);

        assert!(items[3].kind.is_none(), "unknown kind parses to None");
        assert!(
            items[3].content.is_none(),
            "malformed content parses to None"
        );
    }

    /// `:cycle` is the source-cycle length relative to the item, so values
    /// above one represent partial-cycle clips. `:phase` wraps into 0..1.
    #[test]
    fn dots_content_parses_optional_cycle_and_phase() {
        let content_with_cycle = |cycle: Value, phase: Option<Value>| {
            let mut entries = vec![
                (
                    "dots",
                    list_value_raw(vec![map_value_raw(vec![
                        ("offset", number_value(0.5)),
                        ("value", number_value(0.5)),
                    ])]),
                ),
                ("cycle", cycle),
            ];
            if let Some(phase) = phase {
                entries.push(("phase", phase));
            }
            map_value_raw(entries)
        };
        let parsed = |cycle: Value, phase: Option<Value>| match parse_item_content(
            &content_with_cycle(cycle, phase),
        ) {
            Some(TimelineItemContent::Dots { cycle, phase, .. }) => (cycle, phase),
            _ => panic!("expected dots content"),
        };
        assert_eq!(parsed(number_value(0.25), None), (0.25, 0.0));
        assert_eq!(
            parsed(number_value(2.0), Some(number_value(0.75))),
            (2.0, 0.75)
        );
        assert_eq!(
            parsed(number_value(4.0), Some(number_value(-0.25))),
            (4.0, 0.75)
        );
        assert_eq!(
            parsed(number_value(0.0), None),
            (1.0, 0.0),
            "zero cycle degrades"
        );
        assert_eq!(
            parsed(number_value(-0.5), None),
            (1.0, 0.0),
            "negative cycle degrades"
        );
        assert_eq!(
            parsed(Value::String("junk".to_string()), None),
            (1.0, 0.0),
            "malformed values degrade"
        );
    }

    /// The ruler must not invent a grid line/label at the view's left edge:
    /// the first mark is the first one at or after view-start, not an
    /// off-screen mark clamped to the edge.
    #[test]
    fn ruler_starts_at_first_mark_inside_the_view() {
        let props = HashMap::from([
            ("view-start".to_string(), number_value(2.5)),
            ("view-duration".to_string(), number_value(16.0)),
            ("header-height".to_string(), number_value(2.0)),
            (
                "time-ruler".to_string(),
                map_value_raw(vec![
                    ("mode", keyword_value("bars-beats")),
                    ("beats-per-bar", number_value(4.0)),
                ]),
            ),
        ]);
        let view = TimelineView::from_props(
            &props,
            Rect {
                row: 0.0,
                col: 0.0,
                width: 32.0,
                height: 8.0,
            },
        );
        let ruler = view.time_ruler.clone();
        let viewport = view.time_viewport();
        // At this zoom the grid step is 4 beats; the first mark inside
        // [2.5, 18.5) is beat 4 — nothing may sit clamped at the left edge.
        let lines = viewport.metal_grid_lines(ruler.as_ref());
        assert!(!lines.is_empty());
        let content_left = viewport.content_rect().col;
        let expected_x = view.x_for_time(4.0);
        assert!(
            (lines[0].0 - expected_x).abs() < 0.01,
            "first grid line must be at beat 4 (x {expected_x}), got {}",
            lines[0].0
        );
        assert!(lines[0].0 > content_left + 0.5, "no edge-clamped line");

        let labels = viewport.metal_time_ruler_labels(ruler.as_ref());
        assert!(!labels.is_empty());
        assert_eq!(labels[0].1, "2", "beat 4 labels as bar 2");
        assert!(
            (labels[0].0 - expected_x).abs() < 0.5,
            "first label sits on its grid line, not pinned to the view edge"
        );
    }

    /// `:scroll-passthrough :vertical` declines vertical wheel/touchpad
    /// deltas (so an enclosing scroll container can take them) while
    /// horizontal deltas still pan the shared time axis.
    #[test]
    fn vertical_scroll_passthrough_declines_vertical_but_pans_horizontal() {
        let props = HashMap::from([
            ("scroll-passthrough".to_string(), keyword_value("vertical")),
            ("view-start".to_string(), number_value(8.0)),
            ("view-duration".to_string(), number_value(16.0)),
            ("lanes".to_string(), lanes_value(8)),
            ("lane-height".to_string(), number_value(1.0)),
        ]);
        let view = TimelineView::from_props(
            &props,
            Rect {
                row: 0.0,
                col: 0.0,
                width: 32.0,
                height: 4.0,
            },
        );
        assert!(vertical_scroll_passthrough(&props));
        // Vertical-dominant touchpad delta: declined even though the lanes
        // could scroll (8 lanes in a 4-row viewport).
        assert!(view.handle_touchpad_scroll(10.0, 2.0, 0.0, -30.0).is_none());
        // Vertical wheel: declined.
        assert!(
            view.handle_scroll(MouseEventKind::ScrollDown, 10.0, 2.0)
                .is_none()
        );
        // Horizontal-dominant touchpad delta still pans the time axis.
        let action = view
            .handle_touchpad_scroll(10.0, 2.0, -30.0, 2.0)
            .expect("horizontal pan still handled");
        let Value::Map(map) = action else {
            panic!("expected action map");
        };
        assert_eq!(
            map.get("type").map(|value| value.borrow().clone()),
            Some(Value::Keyword("scroll-view".to_string()))
        );

        // Without the prop, the same vertical deltas scroll the lanes.
        let mut default_props = props.clone();
        default_props.remove("scroll-passthrough");
        let view = TimelineView::from_props(
            &default_props,
            Rect {
                row: 0.0,
                col: 0.0,
                width: 32.0,
                height: 4.0,
            },
        );
        assert!(view.handle_touchpad_scroll(10.0, 2.0, 0.0, -30.0).is_some());
        assert!(
            view.handle_scroll(MouseEventKind::ScrollDown, 10.0, 2.0)
                .is_some()
        );
    }

    /// The content-length drag gets a terminal action on release (mirroring
    /// the other paired gestures) so hosts can commit one undoable edit
    /// instead of applying per drag-frame.
    #[test]
    fn content_length_drag_release_emits_finish_action_with_final_length() {
        let props = HashMap::from([
            ("tool".to_string(), keyword_value("pointer")),
            ("lanes".to_string(), lanes_value(1)),
            ("view-start".to_string(), number_value(0.0)),
            ("view-duration".to_string(), number_value(16.0)),
            ("content-length".to_string(), number_value(8.0)),
            ("content-length-min".to_string(), number_value(1.0)),
            ("content-length-max".to_string(), number_value(64.0)),
        ]);
        let view = TimelineView::from_props(
            &props,
            Rect {
                row: 0.0,
                col: 0.0,
                width: 32.0,
                height: 8.0,
            },
        );
        let gesture = map_value_raw(vec![("kind", keyword_value("resize-content-length"))]);
        let action = view
            .handle_pointer_up(24.0, 2.0, Some(&gesture))
            .expect("release action");
        let Value::Map(map) = action else {
            panic!("expected action map");
        };
        assert_eq!(
            map.get("type").map(|value| value.borrow().clone()),
            Some(Value::Keyword("finish-resize-content-length".to_string()))
        );
        assert_eq!(
            map.get("length").map(|value| value.borrow().clone()),
            Some(Value::Number(12.0)),
            "24 of 32 cols over a 16-duration view is time 12"
        );
    }

    /// `:content-start` (a pattern's loop start): the band starts there, its
    /// edge is a resize handle, the drag emits :resize-content-start and its
    /// release :finish-resize-content-start, kept a step short of the end.
    #[test]
    fn content_start_edge_drags_the_loop_start() {
        let props = HashMap::from([
            ("tool".to_string(), keyword_value("pointer")),
            ("lanes".to_string(), lanes_value(1)),
            ("view-start".to_string(), number_value(0.0)),
            ("view-duration".to_string(), number_value(16.0)),
            ("content-length".to_string(), number_value(12.0)),
            ("content-start".to_string(), number_value(4.0)),
            ("header-height".to_string(), number_value(2.0)),
        ]);
        let view = TimelineView::from_props(
            &props,
            Rect { row: 0.0, col: 0.0, width: 32.0, height: 8.0 },
        );
        let (band_x, band_width) = view.loop_band_rect().expect("band");
        assert_eq!((band_x, band_width), (8.0, 16.0), "steps 4..12 at 2 cols a step");
        assert!(matches!(view.hit_test(8.0, 1.5), Some(HitRegion::ContentLengthStart)));
        assert_eq!(view.outside_loop_rects().len(), 1, "the time before the loop is shaded");

        let gesture = map_value_raw(vec![("kind", keyword_value("resize-content-start"))]);
        let field = |action: Value, key: &str| {
            let Value::Map(map) = action else { panic!("expected action map") };
            map.get(key).map(|value| value.borrow().clone())
        };
        let release = view.handle_pointer_up(12.0, 1.5, Some(&gesture)).expect("release");
        assert_eq!(
            field(release.clone(), "type"),
            Some(Value::Keyword("finish-resize-content-start".to_string()))
        );
        assert_eq!(field(release, "start"), Some(Value::Number(6.0)));
        // Past the end it stops one step short of it.
        let release = view.handle_pointer_up(31.0, 1.5, Some(&gesture)).expect("release");
        assert_eq!(field(release, "start"), Some(Value::Number(11.0)));
    }

    #[test]
    fn latched_move_gesture_continues_after_pointer_leaves_item_bounds() {
        let props = HashMap::from([
            ("tool".to_string(), keyword_value("pointer")),
            (
                "lanes".to_string(),
                list_value_raw(vec![map_value_raw(vec![
                    ("id", number_value(0.0)),
                    ("label", Value::String("L0".to_string())),
                ])]),
            ),
            (
                "items".to_string(),
                list_value_raw(vec![map_value_raw(vec![
                    ("id", number_value(10.0)),
                    ("lane", number_value(0.0)),
                    ("start", number_value(4.0)),
                    ("end", number_value(8.0)),
                    ("selected", bool_value(true)),
                ])]),
            ),
            ("view-start".to_string(), number_value(0.0)),
            ("view-duration".to_string(), number_value(16.0)),
            ("snap".to_string(), number_value(1.0)),
        ]);

        let view = TimelineView::from_props(
            &props,
            Rect {
                row: 0.0,
                col: 0.0,
                width: 32.0,
                height: 8.0,
            },
        );

        let gesture = view.begin_gesture(10.0, 2.0).expect("gesture");

        let action = view
            .handle_pointer_drag(27.0, 2.0, Some(&gesture))
            .expect("drag action");

        let Value::Map(map) = action else {
            panic!("expected action map");
        };
        assert_eq!(
            map.get("type").map(|value| value.borrow().clone()),
            Some(Value::Keyword("move-items-absolute".to_string()))
        );
    }

    /// Regression: while a move is live, the arrangement publishes the ghost
    /// back into `items`, so the dragged item's start already reflects the
    /// previous drag event. The leftward clamp must come from the press-time
    /// selection, not from those projected items, or every leftward step
    /// raises the floor and the clip sticks at half its original start.
    #[test]
    fn leftward_move_is_not_clamped_by_the_projected_ghost() {
        let props_at = |start: f64| {
            HashMap::from([
                ("tool".to_string(), keyword_value("pointer")),
                (
                    "lanes".to_string(),
                    list_value_raw(vec![map_value_raw(vec![
                        ("id", number_value(0.0)),
                        ("label", Value::String("L0".to_string())),
                    ])]),
                ),
                (
                    "items".to_string(),
                    list_value_raw(vec![map_value_raw(vec![
                        ("id", number_value(10.0)),
                        ("lane", number_value(0.0)),
                        ("start", number_value(start)),
                        ("end", number_value(start + 4.0)),
                        ("selected", bool_value(true)),
                    ])]),
                ),
                ("view-start".to_string(), number_value(0.0)),
                ("view-duration".to_string(), number_value(16.0)),
                ("snap".to_string(), number_value(1.0)),
            ])
        };
        let rect = Rect {
            row: 0.0,
            col: 0.0,
            width: 32.0,
            height: 8.0,
        };
        // Press on a clip at 8..12 (2 cols per beat), grabbing at beat 10.
        let pressed = TimelineView::from_props(&props_at(8.0), rect);
        let gesture = pressed.begin_gesture(20.0, 2.0).expect("gesture");

        // The host has already applied a ghost that slid the clip to 3; the
        // pointer is now at beat 5, i.e. a start of 3. Before the fix the
        // floor was 8 - 3 = 5 and this drag was clamped to 5.
        let projected = TimelineView::from_props(&props_at(3.0), rect);
        let action = projected
            .handle_pointer_drag(10.0, 2.0, Some(&gesture))
            .expect("drag action");
        let Value::Map(map) = action else {
            panic!("expected action map");
        };
        assert_eq!(
            map.get("start").map(|value| value.borrow().clone()),
            Some(Value::Number(3.0)),
            "the clamp floor is the press-time min start, so 3 stays 3"
        );

        // And all the way to 0, with the ghost sitting at 1.
        let projected = TimelineView::from_props(&props_at(1.0), rect);
        let action = projected
            .handle_pointer_drag(4.0, 2.0, Some(&gesture))
            .expect("drag action");
        let Value::Map(map) = action else {
            panic!("expected action map");
        };
        assert_eq!(
            map.get("start").map(|value| value.borrow().clone()),
            Some(Value::Number(0.0))
        );
    }

    /// A move that has already left its origin must be able to come back:
    /// the host previews the drag with a ghost elsewhere, so a drag event
    /// landing on the original start is a real update, not a no-op.
    #[test]
    fn moved_gesture_returning_home_still_emits_move_action() {
        let props = HashMap::from([
            ("tool".to_string(), keyword_value("pointer")),
            (
                "lanes".to_string(),
                list_value_raw(vec![map_value_raw(vec![
                    ("id", number_value(0.0)),
                    ("label", Value::String("L0".to_string())),
                ])]),
            ),
            (
                "items".to_string(),
                list_value_raw(vec![map_value_raw(vec![
                    ("id", number_value(10.0)),
                    ("lane", number_value(0.0)),
                    ("start", number_value(4.0)),
                    ("end", number_value(8.0)),
                    ("selected", bool_value(true)),
                ])]),
            ),
            ("view-start".to_string(), number_value(0.0)),
            ("view-duration".to_string(), number_value(16.0)),
            ("snap".to_string(), number_value(1.0)),
        ]);
        let view = TimelineView::from_props(
            &props,
            Rect {
                row: 0.0,
                col: 0.0,
                width: 32.0,
                height: 8.0,
            },
        );
        let gesture = view.begin_gesture(10.0, 2.0).expect("gesture");
        assert!(
            view.handle_pointer_drag(10.0, 2.0, Some(&gesture)).is_none(),
            "a drag that never left home is still a no-op"
        );
        assert!(view.handle_pointer_drag(20.0, 2.0, Some(&gesture)).is_some());
        let action = view
            .handle_pointer_drag(10.0, 2.0, Some(&gesture))
            .expect("returning to the original start emits a move");
        let Value::Map(map) = action else {
            panic!("expected action map");
        };
        assert_eq!(
            map.get("start").map(|value| value.borrow().clone()),
            Some(Value::Number(4.0))
        );
    }

    #[test]
    fn no_op_item_drag_emits_no_move_action() {
        let props = HashMap::from([
            ("tool".to_string(), keyword_value("pointer")),
            (
                "lanes".to_string(),
                list_value_raw(vec![map_value_raw(vec![
                    ("id", number_value(0.0)),
                    ("label", Value::String("L0".to_string())),
                ])]),
            ),
            (
                "items".to_string(),
                list_value_raw(vec![map_value_raw(vec![
                    ("id", number_value(10.0)),
                    ("lane", number_value(0.0)),
                    ("start", number_value(4.0)),
                    ("end", number_value(8.0)),
                    ("selected", bool_value(false)),
                ])]),
            ),
            ("view-start".to_string(), number_value(0.0)),
            ("view-duration".to_string(), number_value(16.0)),
            ("snap".to_string(), number_value(1.0)),
        ]);

        let view = TimelineView::from_props(
            &props,
            Rect {
                row: 0.0,
                col: 0.0,
                width: 32.0,
                height: 8.0,
            },
        );

        let gesture = view.begin_gesture(10.0, 2.0).expect("gesture");
        assert!(
            view.handle_pointer_drag(10.2, 2.1, Some(&gesture))
                .is_none()
        );
    }

    fn mouse_delta_view(start: f64) -> TimelineView {
        let props = HashMap::from([
            ("tool".to_string(), keyword_value("pointer")),
            (
                "lanes".to_string(),
                list_value_raw(vec![map_value_raw(vec![("id", number_value(0.0))])]),
            ),
            (
                "items".to_string(),
                list_value_raw(vec![map_value_raw(vec![
                    ("id", number_value(10.0)),
                    ("lane", number_value(0.0)),
                    ("start", number_value(start)),
                    ("end", number_value(start + 1.0)),
                ])]),
            ),
            ("view-start".to_string(), number_value(0.0)),
            ("view-duration".to_string(), number_value(16.0)),
            ("snap".to_string(), number_value(1.0)),
            ("move-snap-mode".to_string(), keyword_value("mouse-delta")),
        ]);
        // 8 cells per unit so the shared grid resolves at step 1.0.
        TimelineView::from_props(
            &props,
            Rect { row: 0.0, col: 0.0, width: 128.0, height: 8.0 },
        )
    }

    /// (pointer travel in grid steps, expected start) for a note at `start`.
    fn assert_mouse_delta_moves(start: f64, cases: &[(f64, f64)]) {
        let view = mouse_delta_view(start);
        assert_eq!(view.alignment_helper_grid_step(), 1.0);
        for &(delta, expected) in cases {
            let (got, _) = view.mouse_delta_move_start(start + delta, start, false);
            assert!((got - expected).abs() < 1e-6, "start {start} delta {delta}: got {got}, want {expected}");
        }
    }

    #[test]
    fn mouse_delta_move_on_grid_note_snaps_at_line_then_one_and_a_half_then_every_step() {
        assert_mouse_delta_moves(
            4.0,
            &[
                // Free until the start crosses the next line.
                (0.6, 4.6),
                (0.99, 4.99),
                (1.0, 5.0),
                (1.49, 5.0),
                // Second snap at 1.5 steps of travel, then one per step.
                (1.5, 6.0),
                (2.49, 6.0),
                (2.5, 7.0),
                // Backward: free until the line below, then one per step.
                (-0.5, 3.5),
                (-1.0, 3.0),
                (-1.9, 3.0),
                (-2.0, 2.0),
            ],
        );
    }

    #[test]
    fn mouse_delta_move_delayed_note_snaps_at_line_then_one_and_a_half_then_every_step() {
        assert_mouse_delta_moves(
            4.3,
            &[
                (0.5, 4.8),
                (0.7, 5.0),
                (1.4, 5.0),
                (1.5, 6.0),
                (2.5, 7.0),
                (-0.2, 4.1),
                (-0.3, 4.0),
                (-1.29, 4.0),
                (-1.3, 3.0),
            ],
        );
    }

    #[test]
    fn mouse_delta_move_drives_the_pointer_drag() {
        let view = mouse_delta_view(4.0);
        // Press mid-note (4.5 = col 36), drag 1.5 steps (12 cols).
        let gesture = view.begin_gesture(36.0, 2.0).expect("gesture");
        let Some(Value::Map(map)) = view.handle_pointer_drag(48.0, 2.0, Some(&gesture)) else {
            panic!("expected move action");
        };
        assert_eq!(
            map.get("start").map(|value| value.borrow().clone()),
            Some(Value::Number(6.0))
        );
        // Further travel that keeps the snapped start emits nothing.
        assert!(view.handle_pointer_drag(50.0, 2.0, Some(&gesture)).is_none());
        assert!(view.handle_pointer_drag(55.0, 2.0, Some(&gesture)).is_none(), "2.375 steps: still 6");
        let Some(Value::Map(map)) = view.handle_pointer_drag(56.0, 2.0, Some(&gesture)) else {
            panic!("2.5 steps of travel: the next snap");
        };
        assert_eq!(
            map.get("start").map(|value| value.borrow().clone()),
            Some(Value::Number(7.0))
        );
    }

    /// Once a drag has snapped it stays snapped: swinging back between the
    /// lines around the original start takes the nearest line instead of
    /// moving freely again.
    #[test]
    fn mouse_delta_move_stays_snapped_after_its_first_snap() {
        let start_of = |action: Option<Value>| {
            let Some(Value::Map(map)) = action else {
                panic!("expected move action");
            };
            let start = map.get("start").map(|value| value.borrow().clone());
            start
        };
        let view = mouse_delta_view(4.0);
        // Press mid-note (4.5 = col 36). Before any snap, a small move is free.
        let gesture = view.begin_gesture(36.0, 2.0).expect("gesture");
        assert_eq!(start_of(view.handle_pointer_drag(38.0, 2.0, Some(&gesture))), Some(Value::Number(4.25)));
        // Cross the line above: snapped.
        assert_eq!(start_of(view.handle_pointer_drag(44.0, 2.0, Some(&gesture))), Some(Value::Number(5.0)));
        // Back to a quarter step past the start: the nearest line, not 4.25.
        assert_eq!(start_of(view.handle_pointer_drag(38.0, 2.0, Some(&gesture))), Some(Value::Number(4.0)));
        // A quarter step before it, too: not 3.75.
        assert!(view.handle_pointer_drag(34.0, 2.0, Some(&gesture)).is_none(), "still 4.0");
        // Past the half: the next line.
        assert_eq!(start_of(view.handle_pointer_drag(41.0, 2.0, Some(&gesture))), Some(Value::Number(5.0)));

        let (unlatched, snapped) = view.mouse_delta_move_start(4.25, 4.0, false);
        assert_eq!((unlatched, snapped), (4.25, false));
        // An off-grid note's free zone latches to its nearest line as well.
        let delayed = mouse_delta_view(4.3);
        assert_eq!(delayed.mouse_delta_move_start(4.3, 4.3, true), (4.0, true));
        assert_eq!(delayed.mouse_delta_move_start(4.6, 4.3, true), (5.0, true));
    }

    #[test]
    fn alignment_helper_move_edits_fractional_start_until_next_grid_line() {
        let props = HashMap::from([
            ("tool".to_string(), keyword_value("pointer")),
            (
                "lanes".to_string(),
                list_value_raw(vec![map_value_raw(vec![
                    ("id", number_value(0.0)),
                    ("label", Value::String("L0".to_string())),
                ])]),
            ),
            (
                "items".to_string(),
                list_value_raw(vec![map_value_raw(vec![
                    ("id", number_value(10.0)),
                    ("lane", number_value(0.0)),
                    ("start", number_value(4.25)),
                    ("end", number_value(5.25)),
                    ("selected", bool_value(false)),
                ])]),
            ),
            ("view-start".to_string(), number_value(0.0)),
            ("view-duration".to_string(), number_value(16.0)),
            ("snap".to_string(), number_value(1.0)),
            (
                "move-snap-mode".to_string(),
                keyword_value("alignment-helper"),
            ),
        ]);

        // 128 cells over 16 units = 8 cells per unit: wide enough that the
        // readability promotion in `grid_spec` resolves the shared grid at
        // the 1.0 step this scenario is written against.
        let view = TimelineView::from_props(
            &props,
            Rect {
                row: 0.0,
                col: 0.0,
                width: 128.0,
                height: 8.0,
            },
        );

        let gesture = view.begin_gesture(35.2, 2.0).expect("gesture");
        let action = view
            .handle_pointer_drag(38.2, 2.0, Some(&gesture))
            .expect("fractional move action");
        let Value::Map(map) = action else {
            panic!("expected action map");
        };
        let Some(Value::Number(start)) = map.get("start").map(|value| value.borrow().clone())
        else {
            panic!("expected fractional start");
        };
        assert!((start - 4.625).abs() < 0.0001, "start was {start}");

        let action = view
            .handle_pointer_drag(41.6, 2.0, Some(&gesture))
            .expect("grid move action");
        let Value::Map(map) = action else {
            panic!("expected action map");
        };
        assert_eq!(
            map.get("start").map(|value| value.borrow().clone()),
            Some(Value::Number(5.0))
        );

        let action = view
            .handle_pointer_drag(38.2, 2.0, Some(&gesture))
            .expect("latched grid move action");
        let Value::Map(map) = action else {
            panic!("expected action map");
        };
        assert_eq!(
            map.get("start").map(|value| value.borrow().clone()),
            Some(Value::Number(4.0))
        );
    }

    #[test]
    fn alignment_helper_move_allows_backwards_fractional_start_before_previous_grid_line() {
        let props = HashMap::from([
            ("tool".to_string(), keyword_value("pointer")),
            (
                "lanes".to_string(),
                list_value_raw(vec![map_value_raw(vec![
                    ("id", number_value(0.0)),
                    ("label", Value::String("L0".to_string())),
                ])]),
            ),
            (
                "items".to_string(),
                list_value_raw(vec![map_value_raw(vec![
                    ("id", number_value(10.0)),
                    ("lane", number_value(0.0)),
                    ("start", number_value(4.0)),
                    ("end", number_value(5.0)),
                    ("selected", bool_value(false)),
                ])]),
            ),
            ("view-start".to_string(), number_value(0.0)),
            ("view-duration".to_string(), number_value(16.0)),
            ("snap".to_string(), number_value(1.0)),
            (
                "move-snap-mode".to_string(),
                keyword_value("alignment-helper"),
            ),
        ]);

        // 8 cells per unit so the promoted shared grid stays at step 1.0.
        let view = TimelineView::from_props(
            &props,
            Rect {
                row: 0.0,
                col: 0.0,
                width: 128.0,
                height: 8.0,
            },
        );

        let gesture = view.begin_gesture(32.8, 2.0).expect("gesture");
        let action = view
            .handle_pointer_drag(28.8, 2.0, Some(&gesture))
            .expect("backwards fractional move action");
        let Value::Map(map) = action else {
            panic!("expected action map");
        };
        let Some(Value::Number(start)) = map.get("start").map(|value| value.borrow().clone())
        else {
            panic!("expected backwards fractional start");
        };
        assert!((start - 3.5).abs() < 0.0001, "start was {start}");

        let action = view
            .handle_pointer_drag(26.4, 2.0, Some(&gesture))
            .expect("backwards snapped move action");
        let Value::Map(map) = action else {
            panic!("expected action map");
        };
        assert_eq!(
            map.get("start").map(|value| value.borrow().clone()),
            Some(Value::Number(3.0))
        );

        let action = view
            .handle_pointer_drag(28.8, 2.0, Some(&gesture))
            .expect("latched backwards snapped move action");
        let Value::Map(map) = action else {
            panic!("expected action map");
        };
        assert_eq!(
            map.get("start").map(|value| value.borrow().clone()),
            Some(Value::Number(3.0))
        );
    }

    #[test]
    fn alignment_helper_move_sticks_to_current_grid_when_delayed_note_moves_backwards() {
        let props = HashMap::from([
            ("tool".to_string(), keyword_value("pointer")),
            (
                "lanes".to_string(),
                list_value_raw(vec![map_value_raw(vec![
                    ("id", number_value(0.0)),
                    ("label", Value::String("L0".to_string())),
                ])]),
            ),
            (
                "items".to_string(),
                list_value_raw(vec![map_value_raw(vec![
                    ("id", number_value(10.0)),
                    ("lane", number_value(0.0)),
                    ("start", number_value(4.25)),
                    ("end", number_value(5.25)),
                    ("selected", bool_value(false)),
                ])]),
            ),
            ("view-start".to_string(), number_value(0.0)),
            ("view-duration".to_string(), number_value(16.0)),
            ("snap".to_string(), number_value(1.0)),
            (
                "move-snap-mode".to_string(),
                keyword_value("alignment-helper"),
            ),
        ]);

        // 8 cells per unit so the promoted shared grid stays at step 1.0.
        let view = TimelineView::from_props(
            &props,
            Rect {
                row: 0.0,
                col: 0.0,
                width: 128.0,
                height: 8.0,
            },
        );

        let gesture = view.begin_gesture(34.4, 2.0).expect("gesture");
        let action = view
            .handle_pointer_drag(33.2, 2.0, Some(&gesture))
            .expect("fractional move action");
        let Value::Map(map) = action else {
            panic!("expected action map");
        };
        let Some(Value::Number(start)) = map.get("start").map(|value| value.borrow().clone())
        else {
            panic!("expected fractional start");
        };
        assert!((start - 4.1).abs() < 0.0001, "start was {start}");

        let action = view
            .handle_pointer_drag(31.6, 2.0, Some(&gesture))
            .expect("current-grid snapped move action");
        let Value::Map(map) = action else {
            panic!("expected action map");
        };
        assert_eq!(
            map.get("start").map(|value| value.borrow().clone()),
            Some(Value::Number(4.0))
        );

        let action = view
            .handle_pointer_drag(28.4, 2.0, Some(&gesture))
            .expect("current-grid sticky move action");
        let Value::Map(map) = action else {
            panic!("expected action map");
        };
        assert_eq!(
            map.get("start").map(|value| value.borrow().clone()),
            Some(Value::Number(4.0))
        );

        let action = view
            .handle_pointer_drag(26.0, 2.0, Some(&gesture))
            .expect("previous-grid snapped move action");
        let Value::Map(map) = action else {
            panic!("expected action map");
        };
        assert_eq!(
            map.get("start").map(|value| value.borrow().clone()),
            Some(Value::Number(3.0))
        );
    }

    #[test]
    fn alignment_helper_move_uses_zoomed_ruler_grid_step() {
        let props = HashMap::from([
            ("tool".to_string(), keyword_value("pointer")),
            (
                "lanes".to_string(),
                list_value_raw(vec![map_value_raw(vec![
                    ("id", number_value(0.0)),
                    ("label", Value::String("L0".to_string())),
                ])]),
            ),
            (
                "items".to_string(),
                list_value_raw(vec![map_value_raw(vec![
                    ("id", number_value(10.0)),
                    ("lane", number_value(0.0)),
                    ("start", number_value(4.25)),
                    ("end", number_value(5.25)),
                    ("selected", bool_value(false)),
                ])]),
            ),
            (
                "time-ruler".to_string(),
                map_value_raw(vec![
                    ("mode", keyword_value("bars-beats")),
                    ("beats-per-bar", number_value(4.0)),
                ]),
            ),
            ("view-start".to_string(), number_value(0.0)),
            ("view-duration".to_string(), number_value(8.0)),
            ("snap".to_string(), number_value(1.0)),
            (
                "move-snap-mode".to_string(),
                keyword_value("alignment-helper"),
            ),
        ]);

        let view = TimelineView::from_props(
            &props,
            Rect {
                row: 0.0,
                col: 0.0,
                width: 192.0,
                height: 8.0,
            },
        );
        assert_eq!(view.alignment_helper_grid_step(), 0.5);

        let gesture = view.begin_gesture(102.0, 2.0).expect("gesture");
        let action = view
            .handle_pointer_drag(108.0, 2.0, Some(&gesture))
            .expect("zoomed grid move action");
        let Value::Map(map) = action else {
            panic!("expected action map");
        };
        assert_eq!(
            map.get("start").map(|value| value.borrow().clone()),
            Some(Value::Number(4.5))
        );
    }

    #[test]
    fn pointer_click_sets_cursor_time_to_zoomed_grid() {
        let props = HashMap::from([
            ("tool".to_string(), keyword_value("pointer")),
            (
                "time-ruler".to_string(),
                map_value_raw(vec![
                    ("mode", keyword_value("bars-beats")),
                    ("beats-per-bar", number_value(4.0)),
                ]),
            ),
            ("view-start".to_string(), number_value(0.0)),
            ("view-duration".to_string(), number_value(8.0)),
        ]);

        let view = TimelineView::from_props(
            &props,
            Rect {
                row: 0.0,
                col: 0.0,
                width: 192.0,
                height: 8.0,
            },
        );

        let action = view.handle_pointer_down(107.0, 2.0).expect("clear action");
        let Value::Map(map) = action else {
            panic!("expected action map");
        };
        assert_eq!(
            map.get("type").map(|value| value.borrow().clone()),
            Some(Value::Keyword("clear-selection".to_string()))
        );
        assert_eq!(
            map.get("time").map(|value| value.borrow().clone()),
            Some(Value::Number(4.5))
        );
    }

    #[test]
    fn item_click_sets_cursor_time_to_zoomed_grid() {
        let props = HashMap::from([
            ("tool".to_string(), keyword_value("pointer")),
            (
                "time-ruler".to_string(),
                map_value_raw(vec![
                    ("mode", keyword_value("bars-beats")),
                    ("beats-per-bar", number_value(4.0)),
                ]),
            ),
            (
                "items".to_string(),
                list_value_raw(vec![map_value_raw(vec![
                    ("id", number_value(10.0)),
                    ("lane", number_value(0.0)),
                    ("start", number_value(4.0)),
                    ("end", number_value(5.0)),
                ])]),
            ),
            ("view-start".to_string(), number_value(0.0)),
            ("view-duration".to_string(), number_value(8.0)),
        ]);

        let view = TimelineView::from_props(
            &props,
            Rect {
                row: 0.0,
                col: 0.0,
                width: 192.0,
                height: 8.0,
            },
        );

        let action = view.handle_pointer_down(107.0, 2.0).expect("select action");
        let Value::Map(map) = action else {
            panic!("expected action map");
        };
        assert_eq!(
            map.get("type").map(|value| value.borrow().clone()),
            Some(Value::Keyword("select".to_string()))
        );
        assert_eq!(
            map.get("time").map(|value| value.borrow().clone()),
            Some(Value::Number(4.5))
        );
    }

    /// `:selection-rect-style :region` (region spec 4.4, Ableton arrangement):
    /// the selection LIGHTS the lane rather than washing a translucent
    /// marquee over the top of it. Empty lane background inside the span and
    /// every covered clip's BODY take the selected-body colour, while the
    /// clip's title bar keeps the clip colour — so the highlight reads as one
    /// continuous band across clips and the gaps between them, and never
    /// hides the clips behind a veil the way the marquee style would.
    #[test]
    fn region_selection_style_lights_the_lane_and_clip_bodies() {
        const CLIP: crate::backend::Color = crate::backend::Color {
            r: 0.9,
            g: 0.2,
            b: 0.4,
            a: 1.0,
        };
        let props = |style: Option<&str>| {
            let mut props = HashMap::from([
                (
                    "items".to_string(),
                    list_value_raw(vec![map_value_raw(vec![
                        ("id", number_value(1.0)),
                        ("lane", number_value(0.0)),
                        ("start", number_value(4.0)),
                        ("end", number_value(12.0)),
                    ])]),
                ),
                (
                    "item-color".to_string(),
                    list_value_raw(vec![
                        number_value(CLIP.r as f64),
                        number_value(CLIP.g as f64),
                        number_value(CLIP.b as f64),
                    ]),
                ),
                ("title-bar-height".to_string(), number_value(1.0)),
                ("view-start".to_string(), number_value(0.0)),
                ("view-duration".to_string(), number_value(16.0)),
                ("header-height".to_string(), number_value(0.0)),
                (
                    "selection-rect".to_string(),
                    map_value_raw(vec![
                        ("time-a", number_value(0.0)),
                        ("time-b", number_value(8.0)),
                        ("lane-a", number_value(0.0)),
                        ("lane-b", number_value(0.0)),
                    ]),
                ),
            ]);
            if let Some(style) = style {
                props.insert("selection-rect-style".to_string(), keyword_value(style));
            }
            props
        };
        let rect = Rect {
            row: 0.0,
            col: 0.0,
            width: 160.0,
            height: 4.0,
        };
        let viewport = WidgetViewport {
            cell_w: 10.0,
            cell_h: 20.0,
            vp_w: 1920.0,
            vp_h: 1080.0,
            time_seconds: 0.0,
            focused_widget_id: None,
            focused_branch: false,
            overlay_viewport_bottom: 12.0,
            scroll_top: 0.0,
            scroll_left: 0.0,
            inherited_hover: false,
        };
        let build = |style: Option<&str>| {
            let node = LayoutNode {
                widget_id: 1,
                stable_widget_id: None,
                subtree_root_id: None,
                parent_subtree_root_id: None,
                stable_key: None,
                widget_type: "timeline".to_string(),
                rect,
                props: props(style),
                children: Vec::new(),
                focusable: false,
                animation: Default::default(),
            };
            build_primitives(&node, viewport)
        };
        // Last quad of a given colour covering a point — i.e. what the eye
        // actually sees there once everything has been painted.
        let top_color_at = |primitives: &[GpuPrimitive], x: f32, y: f32| {
            primitives
                .iter()
                .filter_map(|primitive| match primitive {
                    GpuPrimitive::Quad(quad)
                        if quad.color.a >= 0.999
                            && x >= quad.x
                            && x < quad.x + quad.width
                            && y >= quad.y
                            && y < quad.y + quad.height =>
                    {
                        Some(quad.color)
                    }
                    _ => None,
                })
                .next_back()
        };
        let marquee_blue = |primitives: &[GpuPrimitive]| {
            primitives.iter().any(|primitive| {
                matches!(primitive, GpuPrimitive::Quad(quad)
                    if (quad.color.r - 0.38).abs() < 0.001
                        && (quad.color.g - 0.68).abs() < 0.001
                        && (quad.color.b - 0.92).abs() < 0.001)
            })
        };

        // Beats: the region covers 0..8, the clip covers 4..12, so beat 2 is
        // bare lane inside the region, beat 6 is clip inside it, and beat 10
        // is clip outside it.
        let x_at = |beat: f32| rect.col + rect.width * (beat / 16.0);
        let bar_y = 0.5;
        let body_y = 3.0;

        let region = build(Some("region"));
        assert!(
            !marquee_blue(&region),
            "the region style must not wash the blue marquee over the lane"
        );
        assert_eq!(
            top_color_at(&region, x_at(2.0), body_y),
            Some(SELECTED_ITEM_BODY_COLOR),
            "bare lane inside the region lights up"
        );
        assert_eq!(
            top_color_at(&region, x_at(2.0), bar_y),
            Some(SELECTED_ITEM_BODY_COLOR),
            "with no clip there, the lit band is full lane height"
        );
        assert_eq!(
            top_color_at(&region, x_at(6.0), body_y),
            Some(SELECTED_ITEM_BODY_COLOR),
            "a covered clip's BODY lights up in the same colour"
        );
        assert_eq!(
            top_color_at(&region, x_at(6.0), bar_y),
            Some(CLIP),
            "but its title bar keeps the clip colour"
        );
        assert_eq!(
            top_color_at(&region, x_at(10.0), body_y),
            Some(CLIP),
            "the part of the clip outside the region is untouched"
        );

        // The opaque fill would swallow the lane's grid, so the grid is
        // redrawn over it: bar lines stay legible inside the selection, in
        // the same dark wash a clip body uses for its own grid continuation.
        let grid_over_region = region.iter().any(|primitive| {
            matches!(primitive, GpuPrimitive::Quad(quad)
                if quad.width < 0.2
                    && quad.color.a < 0.5
                    && quad.color.r < 0.05
                    && quad.x > x_at(0.0)
                    && quad.x < x_at(8.0))
        });
        assert!(
            grid_over_region,
            "grid lines must be redrawn on top of the region fill"
        );

        // Default style (piano roll, scene lane) is unchanged: a translucent
        // blue wash with an outline, and no body relighting.
        let marquee = build(None);
        assert!(
            marquee_blue(&marquee),
            "the default style keeps the marquee"
        );
        assert_eq!(
            top_color_at(&marquee, x_at(6.0), body_y),
            Some(CLIP),
            "the marquee style never repaints a clip body"
        );
    }

    /// Ableton-style collapsed lane (`:collapsed true`): each clip is a
    /// label-only strip filling the lane, with no inner MIDI/waveform body,
    /// and the whole strip acts as the title bar.
    #[test]
    fn collapsed_lane_draws_clip_labels_without_inner_content() {
        let props_for = |collapsed: bool| {
            HashMap::from([
                (
                    "items".to_string(),
                    list_value_raw(vec![map_value_raw(vec![
                        ("id", number_value(1.0)),
                        ("lane", number_value(0.0)),
                        ("start", number_value(4.0)),
                        ("end", number_value(12.0)),
                        ("label", Value::String("Verse".into())),
                        (
                            "content",
                            map_value_raw(vec![
                                (
                                    "dots",
                                    list_value_raw(vec![map_value_raw(vec![
                                        ("offset", number_value(0.25)),
                                        ("value", number_value(0.5)),
                                    ])]),
                                ),
                                ("cycle", number_value(1.0)),
                            ]),
                        ),
                    ])]),
                ),
                ("title-bar-height".to_string(), number_value(1.0)),
                ("collapsed".to_string(), Value::Bool(collapsed)),
                ("view-start".to_string(), number_value(0.0)),
                ("view-duration".to_string(), number_value(16.0)),
                ("header-height".to_string(), number_value(0.0)),
            ])
        };
        let rect = Rect { row: 0.0, col: 0.0, width: 160.0, height: 1.75 };
        let viewport = WidgetViewport {
            cell_w: 10.0,
            cell_h: 20.0,
            vp_w: 1920.0,
            vp_h: 1080.0,
            time_seconds: 0.0,
            focused_widget_id: None,
            focused_branch: false,
            overlay_viewport_bottom: 12.0,
            scroll_top: 0.0,
            scroll_left: 0.0,
            inherited_hover: false,
        };
        let render = |collapsed: bool| {
            let node = LayoutNode {
                widget_id: 1,
                stable_widget_id: None,
                subtree_root_id: None,
                parent_subtree_root_id: None,
                stable_key: None,
                widget_type: "timeline".to_string(),
                rect,
                props: props_for(collapsed),
                children: Vec::new(),
                focusable: false,
                animation: Default::default(),
            };
            build_primitives(&node, viewport)
        };
        let dots = |primitives: &[GpuPrimitive]| {
            primitives
                .iter()
                .filter(|p| matches!(p, GpuPrimitive::Quad(q)
                    if (q.color.a - 0.78).abs() < f32::EPSILON
                        && (q.color.r - 0.02).abs() < f32::EPSILON))
                .count()
        };
        let label_rows = |primitives: &[GpuPrimitive]| {
            primitives
                .iter()
                .filter_map(|p| match p {
                    GpuPrimitive::ProportionalText(t) if t.text == "Verse" => Some(t.row),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };

        let expanded = render(false);
        assert_eq!(dots(&expanded), 1, "an expanded lane draws the clip's notes");
        let collapsed = render(true);
        assert_eq!(dots(&collapsed), 0, "a collapsed lane hides the clip's notes");
        let rows = label_rows(&collapsed);
        assert_eq!(rows.len(), 1, "a collapsed clip still shows its label");
        assert!(rows[0] > 0.2, "the label centers in the full collapsed strip, got row {}", rows[0]);

        let view = TimelineView::from_props(&props_for(true), rect);
        let item_rect = Rect { row: 0.0, col: 40.0, width: 80.0, height: 1.75 };
        assert_eq!(view.item_title_bar_bottom(&item_rect), Some(1.75),
            "the whole collapsed strip moves/trims like a title bar");
    }

    /// A take stretched past its source end (`:wrap false`, cycle < 1 —
    /// e.g. the grow-resize ghost) must read as GROWTH: one pass of dots,
    /// no tiled repeats, no loop-boundary segmentation.
    #[test]
    fn non_wrapping_take_content_never_tiles_dots_or_loop_segments() {
        let props = HashMap::from([
            (
                "items".to_string(),
                list_value_raw(vec![map_value_raw(vec![
                    ("id", number_value(1.0)),
                    ("lane", number_value(0.0)),
                    ("start", number_value(4.0)),
                    ("end", number_value(12.0)),
                    (
                        "content",
                        map_value_raw(vec![
                            (
                                "dots",
                                list_value_raw(vec![map_value_raw(vec![
                                    ("offset", number_value(0.25)),
                                    ("value", number_value(0.5)),
                                ])]),
                            ),
                            ("cycle", number_value(0.5)),
                            ("wrap", Value::Bool(false)),
                        ]),
                    ),
                ])]),
            ),
            ("title-bar-height".to_string(), number_value(1.0)),
            ("item-corner-radius".to_string(), number_value(0.4)),
            ("view-start".to_string(), number_value(0.0)),
            ("view-duration".to_string(), number_value(16.0)),
            ("header-height".to_string(), number_value(0.0)),
        ]);
        let rect = Rect {
            row: 0.0,
            col: 0.0,
            width: 160.0,
            height: 4.0,
        };
        let viewport = WidgetViewport {
            cell_w: 10.0,
            cell_h: 20.0,
            vp_w: 1920.0,
            vp_h: 1080.0,
            time_seconds: 0.0,
            focused_widget_id: None,
            focused_branch: false,
            overlay_viewport_bottom: 12.0,
            scroll_top: 0.0,
            scroll_left: 0.0,
            inherited_hover: false,
        };
        let node = LayoutNode {
            widget_id: 1,
            stable_widget_id: None,
            subtree_root_id: None,
            parent_subtree_root_id: None,
            stable_key: None,
            widget_type: "timeline".to_string(),
            rect,
            props: props.clone(),
            children: Vec::new(),
            focusable: false,
            animation: Default::default(),
        };

        let view = TimelineView::from_props(&node.props, rect);
        assert!(
            item_cycle_separator_xs(&view, &view.items[0], viewport).is_empty(),
            "a non-wrapping item has no repeat play-throughs to cue"
        );

        let primitives = build_primitives(&node, viewport);
        let dot_quads: Vec<_> = primitives
            .iter()
            .filter_map(|primitive| match primitive {
                GpuPrimitive::Quad(quad)
                    if (quad.color.a - 0.78).abs() < f32::EPSILON
                        && (quad.color.r - 0.02).abs() < f32::EPSILON =>
                {
                    Some(quad)
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            dot_quads.len(),
            1,
            "one source pass only — a second tiled copy would read as looping"
        );
        // The single pass lands at source offset 0.25 of the first (and
        // only) cycle: item offset 0.125 → beat 5 → x 50.
        assert!(
            (dot_quads[0].x - 50.0).abs() < 1.0,
            "the dot stays at its absolute source position, got x {}",
            dot_quads[0].x
        );
    }

    #[test]
    fn title_barred_loop_clip_uses_abutting_rounded_fill_segments() {
        const CLIP: crate::backend::Color = crate::backend::Color {
            r: 0.9,
            g: 0.45,
            b: 0.15,
            a: 1.0,
        };
        let props = HashMap::from([
            (
                "items".to_string(),
                list_value_raw(vec![map_value_raw(vec![
                    ("id", number_value(1.0)),
                    ("lane", number_value(0.0)),
                    ("start", number_value(4.0)),
                    ("end", number_value(12.0)),
                    (
                        "content",
                        map_value_raw(vec![
                            ("dots", list_value_raw(Vec::new())),
                            ("cycle", number_value(0.25)),
                        ]),
                    ),
                ])]),
            ),
            (
                "item-color".to_string(),
                list_value_raw(vec![
                    number_value(CLIP.r as f64),
                    number_value(CLIP.g as f64),
                    number_value(CLIP.b as f64),
                ]),
            ),
            ("title-bar-height".to_string(), number_value(1.0)),
            ("item-corner-radius".to_string(), number_value(0.4)),
            ("view-start".to_string(), number_value(0.0)),
            ("view-duration".to_string(), number_value(16.0)),
            ("header-height".to_string(), number_value(0.0)),
        ]);
        let rect = Rect {
            row: 0.0,
            col: 0.0,
            width: 160.0,
            height: 4.0,
        };
        let viewport = WidgetViewport {
            cell_w: 10.0,
            cell_h: 20.0,
            vp_w: 1920.0,
            vp_h: 1080.0,
            time_seconds: 0.0,
            focused_widget_id: None,
            focused_branch: false,
            overlay_viewport_bottom: 12.0,
            scroll_top: 0.0,
            scroll_left: 0.0,
            inherited_hover: false,
        };
        let node = LayoutNode {
            widget_id: 1,
            stable_widget_id: None,
            subtree_root_id: None,
            parent_subtree_root_id: None,
            stable_key: None,
            widget_type: "timeline".to_string(),
            rect,
            props,
            children: Vec::new(),
            focusable: false,
            animation: Default::default(),
        };

        let primitives = build_primitives(&node, viewport);
        let clip_grid_lines: Vec<_> = primitives
            .iter()
            .filter_map(|primitive| match primitive {
                GpuPrimitive::Quad(quad)
                    if (quad.width * viewport.cell_w - 1.0).abs() < 1e-4
                        && (quad.color.r - 0.02).abs() < f32::EPSILON
                        && (quad.color.g - 0.025).abs() < f32::EPSILON
                        && (quad.color.b - 0.03).abs() < f32::EPSILON
                        && ((quad.color.a - 0.22).abs() < 1e-4
                            || (quad.color.a - 0.10).abs() < 1e-4) =>
                {
                    Some(quad)
                }
                _ => None,
            })
            .collect();

        assert!(
            !clip_grid_lines.is_empty(),
            "the clip should contain at least one continued grid line"
        );
        assert!(
            clip_grid_lines
                .iter()
                .all(|line| line.y == 1.0 && line.height == 3.0),
            "continued grid lines must cover only the body below the one-cell title bar"
        );
        let clip_fill_covers = |primitives: &[GpuPrimitive], x: f32, y: f32| {
            primitives.iter().any(|primitive| {
                matches!(primitive, GpuPrimitive::Quad(quad)
                    if quad.color == CLIP
                        && x >= quad.x
                        && x < quad.x + quad.width
                        && y >= quad.y
                        && y < quad.y + quad.height)
            })
        };
        // The first repeat boundary is beat 6 => x 60 in this ten-cells/beat
        // fixture. The two fills have the exact same x edge: their rounded
        // corners expose the continuous dark outline only at top and bottom,
        // while their straight middle spans meet without a gap or separator.
        assert!(
            !clip_fill_covers(&primitives, 60.0, 0.10),
            "the adjacent top corners must reveal the loop boundary"
        );
        assert!(
            clip_fill_covers(&primitives, 59.99, 2.0) && clip_fill_covers(&primitives, 60.0, 2.0),
            "abutting segment fills must meet continuously through the clip body"
        );
        assert!(
            clip_fill_covers(&primitives, 60.8, 0.20),
            "the title bar must remain filled beside the rounded corner"
        );
        assert!(
            !clip_fill_covers(&primitives, 60.0, 3.90),
            "the adjacent bottom corners must reveal the same loop boundary"
        );
        assert!(
            !primitives.iter().any(|primitive| {
                matches!(primitive, GpuPrimitive::Quad(quad)
                    if (quad.width * viewport.cell_w - 1.0).abs() < 1e-4
                        && (quad.color.a - 0.42).abs() < f32::EPSILON)
            }),
            "rounded fill segments replace the explicit repeat rule"
        );
        assert!(
            primitives.len() < 1_000,
            "four ordinary rounded segments should stay a small fixed set of quads, got {}",
            primitives.len()
        );

        // At a sufficiently far zoom-out each source cycle is below the
        // existing 5px legibility threshold. The clip then becomes one
        // ordinary rounded fill instead of producing hundreds of tiny arcs.
        let zoomed_out_rect = Rect { width: 3.0, ..rect };
        let zoomed_out_view = TimelineView::from_props(&node.props, zoomed_out_rect);
        assert!(
            item_cycle_separator_xs(&zoomed_out_view, &zoomed_out_view.items[0], viewport)
                .is_empty(),
            "sub-5px loop cycles must collapse to one continuous fill"
        );
    }

    /// Tinted items read on dark and light lanes alike, whatever the color,
    /// and stay on the lane's side: deep on a dark lane, pale on a light one.
    #[test]
    fn tinted_item_ink_reads_on_its_fill() {
        use crate::backend::Color;
        let hues = [
            (0.93, 0.36, 0.58), (0.97, 0.89, 0.36), (0.46, 0.88, 0.46), (0.38, 0.52, 0.96),
            (0.52, 0.56, 0.62), (0.1, 0.1, 0.4), (1.0, 1.0, 1.0), (0.0, 0.0, 0.0),
        ];
        for lane in [Color::rgb(0.113, 0.113, 0.126), Color::rgb(0.99, 0.99, 0.99)] {
            for (r, g, b) in hues {
                let hue = Color::rgb(r, g, b);
                let (fill, ink) = item_tint(hue, lane, false, false);
                assert!(contrast_ratio(ink, fill) >= ITEM_INK_CONTRAST, "{hue:?} on {lane:?}");
                assert_eq!(fill.luma() < 0.5, lane.luma() < 0.5, "{hue:?} on {lane:?}: {fill:?}");
                let (dim_fill, dim_ink) = item_tint(hue, lane, true, false);
                assert!(contrast_ratio(dim_ink, dim_fill) < contrast_ratio(ink, fill));
                // Swapped, the clip is the color itself and its ink a shade
                // of it, readable unless the color is itself near black.
                let (fill, ink) = item_tint(hue, lane, false, true);
                assert_eq!(fill, hue);
                assert!(ink.luma() <= fill.luma());
                if relative_luminance(hue) > 0.17 {
                    assert!(contrast_ratio(ink, fill) >= ITEM_INK_CONTRAST, "{hue:?}: {ink:?}");
                }
            }
        }
        // A bright color is its own ink on a dark lane.
        let yellow = Color::rgb(0.97, 0.89, 0.36);
        assert_eq!(item_tint(yellow, Color::rgb(0.113, 0.113, 0.126), false, false).1, yellow);
    }

    /// A region lights part of a tinted clip: the notes inside it are drawn
    /// in an ink that reads on the light body, the rest in the clip's own.
    #[test]
    fn a_region_over_a_tinted_clip_switches_the_notes_ink_inside_it() {
        let number = |v: f64| number_value(v);
        let props = HashMap::from([
            (
                "items".to_string(),
                list_value_raw(vec![map_value_raw(vec![
                    ("id", number(1.0)),
                    ("lane", number(0.0)),
                    ("start", number(0.0)),
                    ("end", number(16.0)),
                    ("color", list_value_raw(vec![number(0.93), number(0.36), number(0.58)])),
                    ("content", map_value_raw(vec![(
                        "dots",
                        list_value_raw(vec![map_value_raw(vec![
                            ("offset", number(0.25)), ("value", number(0.5)), ("width", number(0.5)),
                        ])]),
                    )])),
                ])]),
            ),
            ("item-tint".to_string(), bool_value(true)),
            ("title-bar-height".to_string(), number(1.0)),
            ("header-height".to_string(), number(0.0)),
            ("view-start".to_string(), number(0.0)),
            ("view-duration".to_string(), number(16.0)),
            ("selection-rect-style".to_string(), keyword_value("region")),
            ("selection-rect".to_string(), map_value_raw(vec![
                ("time-a", number(8.0)), ("time-b", number(16.0)), ("lane-a", number(0.0)), ("lane-b", number(0.0)),
            ])),
        ]);
        let node = LayoutNode {
            widget_id: 1,
            stable_widget_id: None,
            subtree_root_id: None,
            parent_subtree_root_id: None,
            stable_key: None,
            widget_type: "timeline".to_string(),
            rect: Rect { row: 0.0, col: 0.0, width: 160.0, height: 5.0 },
            props,
            children: Vec::new(),
            focusable: false,
            animation: Default::default(),
        };
        let viewport = WidgetViewport {
            cell_w: 10.0,
            cell_h: 20.0,
            vp_w: 1920.0,
            vp_h: 1080.0,
            time_seconds: 0.0,
            focused_widget_id: None,
            focused_branch: false,
            overlay_viewport_bottom: 12.0,
            scroll_top: 0.0,
            scroll_left: 0.0,
            inherited_hover: false,
        };
        let hue = crate::backend::Color::rgb(0.93, 0.36, 0.58);
        let lit = readable_ink(hue, SELECTED_ITEM_BODY_COLOR, SELECTED_ITEM_BODY_COLOR);
        assert_ne!(lit, hue);
        let (mut clip, mut notes) = (None, Vec::new());
        for primitive in build_primitives(&node, viewport) {
            match primitive {
                GpuPrimitive::PushClipRect(rect) => clip = Some((rect.col, rect.col + rect.width)),
                GpuPrimitive::PopClipRect => clip = None,
                GpuPrimitive::Quad(quad) if quad.color == lit || quad.color == hue => {
                    notes.push((quad.color == lit, clip));
                }
                _ => {}
            }
        }
        assert_eq!(notes, vec![(false, Some((0.0, 80.0))), (true, Some((80.0, 160.0)))]);
    }

    /// A selected collapsed item is lit from edge to edge: its name takes
    /// the ink that reads on that, not the tint's.
    #[test]
    fn a_selected_collapsed_tinted_item_keeps_a_readable_name() {
        let item = map_value_raw(vec![
            ("id", number_value(1.0)),
            ("lane", number_value(0.0)),
            ("start", number_value(0.0)),
            ("end", number_value(16.0)),
            ("selected", bool_value(true)),
            ("label", Value::String("Drop".to_string())),
            ("color", list_value_raw(vec![number_value(0.55), number_value(0.6), number_value(0.7)])),
        ]);
        let props = HashMap::from([
            ("items".to_string(), list_value_raw(vec![item])),
            ("item-tint".to_string(), bool_value(true)),
            ("collapsed".to_string(), bool_value(true)),
            ("title-bar-height".to_string(), number_value(1.0)),
            ("header-height".to_string(), number_value(0.0)),
            ("view-start".to_string(), number_value(0.0)),
            ("view-duration".to_string(), number_value(16.0)),
        ]);
        let node = LayoutNode {
            widget_id: 1,
            stable_widget_id: None,
            subtree_root_id: None,
            parent_subtree_root_id: None,
            stable_key: None,
            widget_type: "timeline".to_string(),
            rect: Rect { row: 0.0, col: 0.0, width: 160.0, height: 1.15 },
            props,
            children: Vec::new(),
            focusable: false,
            animation: Default::default(),
        };
        let viewport = WidgetViewport {
            cell_w: 10.0,
            cell_h: 20.0,
            vp_w: 1920.0,
            vp_h: 1080.0,
            time_seconds: 0.0,
            focused_widget_id: None,
            focused_branch: false,
            overlay_viewport_bottom: 12.0,
            scroll_top: 0.0,
            scroll_left: 0.0,
            inherited_hover: false,
        };
        let ink = build_primitives(&node, viewport)
            .into_iter()
            .find_map(|primitive| match primitive {
                GpuPrimitive::ProportionalText(text) if text.text == "Drop" => Some(text.fg),
                _ => None,
            })
            .expect("the item's name");
        assert!(contrast_ratio(ink, SELECTED_ITEM_BODY_COLOR) >= ITEM_INK_CONTRAST);
    }

    #[test]
    fn item_label_is_scissored_to_its_visible_title_bar() {
        let props = HashMap::from([
            (
                "items".to_string(),
                list_value_raw(vec![map_value_raw(vec![
                    ("id", number_value(1.0)),
                    ("lane", number_value(0.0)),
                    ("start", number_value(4.0)),
                    ("end", number_value(4.5)),
                    ("label", Value::String("Pattern 123456789".to_string())),
                ])]),
            ),
            (
                "item-label-color".to_string(),
                list_value_raw(vec![
                    number_value(0.1),
                    number_value(0.2),
                    number_value(0.3),
                ]),
            ),
            ("item-label-font-size".to_string(), number_value(13.0)),
            ("title-bar-height".to_string(), number_value(1.0)),
            ("view-start".to_string(), number_value(0.0)),
            ("view-duration".to_string(), number_value(16.0)),
            ("header-height".to_string(), number_value(0.0)),
        ]);
        let rect = Rect {
            row: 0.0,
            col: 0.0,
            width: 160.0,
            height: 4.0,
        };
        let viewport = WidgetViewport {
            cell_w: 10.0,
            cell_h: 20.0,
            vp_w: 1920.0,
            vp_h: 1080.0,
            time_seconds: 0.0,
            focused_widget_id: None,
            focused_branch: false,
            overlay_viewport_bottom: 12.0,
            scroll_top: 0.0,
            scroll_left: 0.0,
            inherited_hover: false,
        };
        let node = LayoutNode {
            widget_id: 1,
            stable_widget_id: None,
            subtree_root_id: None,
            parent_subtree_root_id: None,
            stable_key: None,
            widget_type: "timeline".to_string(),
            rect,
            props,
            children: Vec::new(),
            focusable: false,
            animation: Default::default(),
        };

        let primitives = build_primitives(&node, viewport);
        let label_run = primitives
            .windows(3)
            .find_map(|window| match window {
                [
                    GpuPrimitive::PushClipRect(clip),
                    GpuPrimitive::ProportionalText(text),
                    GpuPrimitive::PopClipRect,
                ] if text.text == "Pattern 123456789" => Some((*clip, text)),
                _ => None,
            })
            .expect("label bracketed by a clip rect");

        // At 10 cells/beat, this half-beat clip is only five cells wide,
        // much narrower than its label. The scissor is exactly the visible
        // title bar, so the backend cuts the glyph run at the clip edge.
        assert_eq!(
            label_run.0,
            Rect {
                row: 0.0,
                col: 40.0,
                width: 5.0,
                height: 1.0,
            }
        );
        assert_eq!(label_run.1.font_size, 13.0);
        assert_eq!(
            label_run.1.fg,
            crate::backend::Color {
                r: 0.1,
                g: 0.2,
                b: 0.3,
                a: 1.0,
            }
        );
        assert!(
            TIMELINE_WIDGET
                .bindable_props()
                .contains(&"item-label-font-size")
        );
        assert!(
            TIMELINE_WIDGET
                .bindable_props()
                .contains(&"item-label-color")
        );
    }

    #[test]
    fn background_color_prop_styles_the_timeline_lane() {
        let color = crate::backend::Color {
            r: 0.12,
            g: 0.16,
            b: 0.22,
            a: 1.0,
        };
        let props = HashMap::from([
            (
                "background-color".to_string(),
                list_value_raw(vec![
                    number_value(color.r as f64),
                    number_value(color.g as f64),
                    number_value(color.b as f64),
                ]),
            ),
            ("header-height".to_string(), number_value(0.0)),
        ]);
        let rect = Rect {
            row: 0.0,
            col: 0.0,
            width: 12.0,
            height: 4.0,
        };
        let node = LayoutNode {
            widget_id: 1,
            stable_widget_id: None,
            subtree_root_id: None,
            parent_subtree_root_id: None,
            stable_key: None,
            widget_type: "timeline".to_string(),
            rect,
            props,
            children: Vec::new(),
            focusable: false,
            animation: Default::default(),
        };
        let viewport = WidgetViewport {
            cell_w: 10.0,
            cell_h: 20.0,
            vp_w: 1920.0,
            vp_h: 1080.0,
            time_seconds: 0.0,
            focused_widget_id: None,
            focused_branch: false,
            overlay_viewport_bottom: 12.0,
            scroll_top: 0.0,
            scroll_left: 0.0,
            inherited_hover: false,
        };

        let primitives = build_primitives(&node, viewport);
        assert!(primitives.iter().any(|primitive| {
            matches!(primitive, GpuPrimitive::Quad(quad)
                if quad.x == rect.col
                    && quad.y == rect.row
                    && quad.width == rect.width
                    && quad.height == rect.height
                    && quad.color == color)
        }));
        assert!(
            TIMELINE_WIDGET
                .bindable_props()
                .contains(&"background-color")
        );
    }

    #[test]
    fn dot_content_phase_keeps_partial_cycle_notes_aligned() {
        let dots = list_value_raw(vec![
            map_value_raw(vec![
                ("offset", number_value(0.0)),
                ("value", number_value(0.1)),
            ]),
            map_value_raw(vec![
                ("offset", number_value(0.25)),
                ("value", number_value(0.2)),
            ]),
            map_value_raw(vec![
                ("offset", number_value(0.5)),
                ("value", number_value(0.7)),
            ]),
            map_value_raw(vec![
                ("offset", number_value(0.75)),
                ("value", number_value(0.8)),
            ]),
        ]);
        let props = HashMap::from([
            (
                "items".to_string(),
                list_value_raw(vec![map_value_raw(vec![
                    ("id", number_value(1.0)),
                    ("lane", number_value(0.0)),
                    ("start", number_value(0.0)),
                    ("end", number_value(2.0)),
                    (
                        "content",
                        map_value_raw(vec![
                            ("dots", dots),
                            // A four-beat pattern inside a two-beat clip.
                            ("cycle", number_value(2.0)),
                            // The clip starts at source step 12 of 16.
                            ("phase", number_value(0.75)),
                        ]),
                    ),
                ])]),
            ),
            ("header-height".to_string(), number_value(0.0)),
            ("view-start".to_string(), number_value(0.0)),
            ("view-duration".to_string(), number_value(4.0)),
        ]);
        let rect = Rect {
            row: 0.0,
            col: 0.0,
            width: 40.0,
            height: 4.0,
        };
        let node = LayoutNode {
            widget_id: 1,
            stable_widget_id: None,
            parent_subtree_root_id: None,
            subtree_root_id: None,
            stable_key: None,
            widget_type: "timeline".to_string(),
            rect,
            props,
            children: Vec::new(),
            focusable: false,
            animation: Default::default(),
        };
        let viewport = WidgetViewport {
            cell_w: 10.0,
            cell_h: 20.0,
            vp_w: 1920.0,
            vp_h: 1080.0,
            time_seconds: 0.0,
            focused_widget_id: None,
            focused_branch: false,
            overlay_viewport_bottom: 12.0,
            scroll_top: 0.0,
            scroll_left: 0.0,
            inherited_hover: false,
        };

        let primitives = build_primitives(&node, viewport);
        let dot_color = crate::backend::Color {
            r: 0.02,
            g: 0.025,
            b: 0.03,
            a: 0.78,
        };
        let rendered = primitives
            .iter()
            .filter_map(|primitive| match primitive {
                GpuPrimitive::Quad(quad) if quad.color == dot_color => Some((quad.x, quad.y)),
                _ => None,
            })
            .collect::<Vec<_>>();

        assert_eq!(
            rendered.len(),
            2,
            "only the played source window is visible"
        );
        assert!((rendered[0].0 - 0.0).abs() < 0.001);
        assert!((rendered[0].1 - 0.77).abs() < 0.001);
        assert!((rendered[1].0 - 10.0).abs() < 0.001);
        assert!((rendered[1].1 - 3.465).abs() < 0.001);
    }

    #[test]
    fn metal_cursor_marker_starts_below_ruler_with_antialiased_marker() {
        let props = HashMap::from([
            ("cursor-time".to_string(), number_value(4.0)),
            ("header-height".to_string(), number_value(2.0)),
            ("view-start".to_string(), number_value(0.0)),
            ("view-duration".to_string(), number_value(8.0)),
        ]);
        let rect = Rect {
            row: 0.0,
            col: 0.0,
            width: 192.0,
            height: 12.0,
        };
        let viewport = WidgetViewport {
            cell_w: 10.0,
            cell_h: 20.0,
            vp_w: 1920.0,
            vp_h: 1080.0,
            time_seconds: 0.0,
            focused_widget_id: None,
            focused_branch: false,
            overlay_viewport_bottom: 12.0,
            scroll_top: 0.0,
            scroll_left: 0.0,
            inherited_hover: false,
        };
        let node = LayoutNode {
            widget_id: 1,
            stable_widget_id: None,
            subtree_root_id: None,
            parent_subtree_root_id: None,
            stable_key: None,
            widget_type: "timeline".to_string(),
            rect,
            props,
            children: Vec::new(),
            focusable: false,
            animation: Default::default(),
        };

        let primitives = build_primitives(&node, viewport);
        let marker = cursor_marker_instance(&primitives).expect("cursor marker");
        assert_eq!(marker.color_a, theme::CURSOR().to_rgba());
        assert_eq!(marker.uniform_a[2], 8.0, "pixel-aligned marker width");
        assert_eq!(marker.uniform_a[3], 6.0, "pixel-aligned marker height");
        let marker_top_px = (1.0 - marker.ndc_min[1]) * viewport.vp_h * 0.5 + marker.uniform_b[0];
        let marker_tip_row = (marker_top_px + marker.uniform_a[3]) / viewport.cell_h;
        assert!((marker_top_px - 40.0).abs() < 0.001);

        let line = primitives
            .iter()
            .find_map(|primitive| match primitive {
                GpuPrimitive::Quad(quad)
                    if quad.color == theme::CURSOR() && (quad.y - marker_tip_row).abs() < 0.001 =>
                {
                    Some(*quad)
                }
                _ => None,
            })
            .expect("cursor line");
        assert!(line.y > 2.0, "line should start below marker tip");
        assert!(
            line.height < rect.height - 2.0,
            "line should not extend into the ruler"
        );
    }

    #[test]
    fn metal_cursor_marker_and_line_can_render_independently_with_scaled_sdf_marker() {
        let props = HashMap::from([
            ("cursor-time".to_string(), number_value(4.0)),
            ("cursor-marker-visible".to_string(), bool_value(true)),
            ("cursor-line-visible".to_string(), bool_value(false)),
            ("cursor-marker-scale".to_string(), number_value(1.6)),
            ("cursor-marker-width-scale".to_string(), number_value(1.5)),
            ("cursor-marker-height-scale".to_string(), number_value(0.7)),
            ("header-height".to_string(), number_value(2.0)),
            ("header-bottom-gutter".to_string(), number_value(1.0)),
            ("view-start".to_string(), number_value(0.0)),
            ("view-duration".to_string(), number_value(8.0)),
        ]);
        let rect = Rect {
            row: 0.0,
            col: 0.0,
            width: 192.0,
            height: 12.0,
        };
        let viewport = WidgetViewport {
            cell_w: 10.0,
            cell_h: 20.0,
            vp_w: 1920.0,
            vp_h: 1080.0,
            time_seconds: 0.0,
            focused_widget_id: None,
            focused_branch: false,
            overlay_viewport_bottom: 12.0,
            scroll_top: 0.0,
            scroll_left: 0.0,
            inherited_hover: false,
        };
        let mut node = LayoutNode {
            widget_id: 1,
            stable_widget_id: None,
            subtree_root_id: None,
            parent_subtree_root_id: None,
            stable_key: None,
            widget_type: "timeline".to_string(),
            rect,
            props,
            children: Vec::new(),
            focusable: false,
            animation: Default::default(),
        };

        let marker_only = build_primitives(&node, viewport);
        let marker = cursor_marker_instance(&marker_only).expect("scaled cursor marker");
        assert_eq!(marker.uniform_a[2], 19.0, "80%-scaled, pixel-aligned width");
        assert_eq!(
            marker.uniform_a[3], 6.0,
            "80% overall scale plus 30% height reduction"
        );
        let marker_top_px = (1.0 - marker.ndc_min[1]) * viewport.vp_h * 0.5 + marker.uniform_b[0];
        let marker_tip_row = (marker_top_px + marker.uniform_a[3]) / viewport.cell_h;
        assert!((marker_top_px / viewport.cell_h - 1.35).abs() < 0.001);
        assert!(
            marker_tip_row < 2.0,
            "the gutter keeps the marker above scene content"
        );
        assert!(
            !marker_only.iter().any(|primitive| matches!(
                primitive,
                GpuPrimitive::Quad(quad) if quad.color == theme::CURSOR()
            )),
            "marker-only mode must not draw a cursor line"
        );

        node.props
            .insert("cursor-marker-visible".to_string(), bool_value(false));
        node.props
            .insert("cursor-line-visible".to_string(), bool_value(true));
        let line_only = build_primitives(&node, viewport);
        assert!(
            cursor_marker_instance(&line_only).is_none(),
            "line-only mode must not draw a cursor marker"
        );
        let line = line_only
            .iter()
            .find_map(|primitive| match primitive {
                GpuPrimitive::Quad(quad) if quad.color == theme::CURSOR() => Some(*quad),
                _ => None,
            })
            .expect("cursor line");
        assert_eq!(line.y, 2.0);
        assert_eq!(line.height, 10.0);
    }

    #[test]
    fn timeline_copy_and_paste_keys_emit_item_clipboard_actions() {
        let props = HashMap::from([
            ("tool".to_string(), keyword_value("pointer")),
            (
                "items".to_string(),
                list_value_raw(vec![map_value_raw(vec![
                    ("id", number_value(10.0)),
                    ("lane", number_value(0.0)),
                    ("start", number_value(4.0)),
                    ("end", number_value(5.0)),
                    ("selected", bool_value(true)),
                ])]),
            ),
            (
                "selection".to_string(),
                list_value_raw(vec![number_value(10.0)]),
            ),
            ("cursor-time".to_string(), number_value(6.5)),
            ("view-start".to_string(), number_value(0.0)),
            ("view-duration".to_string(), number_value(16.0)),
        ]);

        let view = TimelineView::from_props(
            &props,
            Rect {
                row: 0.0,
                col: 0.0,
                width: 32.0,
                height: 8.0,
            },
        );

        let action = view
            .handle_key(WidgetKeyEvent {
                code: KeyCode::Char('c'),
                modifiers: KeyModifiers::SUPER,
            })
            .expect("copy action");
        let Value::Map(map) = action else {
            panic!("expected action map");
        };
        assert_eq!(
            map.get("type").map(|value| value.borrow().clone()),
            Some(Value::Keyword("copy-items".to_string()))
        );

        let action = view
            .handle_key(WidgetKeyEvent {
                code: KeyCode::Char('v'),
                modifiers: KeyModifiers::SUPER,
            })
            .expect("paste action");
        let Value::Map(map) = action else {
            panic!("expected action map");
        };
        assert_eq!(
            map.get("type").map(|value| value.borrow().clone()),
            Some(Value::Keyword("paste-items".to_string()))
        );
        assert_eq!(
            map.get("time").map(|value| value.borrow().clone()),
            Some(Value::Number(6.5))
        );
    }

    #[test]
    fn chorded_tool_letters_fall_through_to_the_buffer_mode() {
        let props = HashMap::from([
            ("view-start".to_string(), number_value(0.0)),
            ("view-duration".to_string(), number_value(16.0)),
        ]);
        let view = TimelineView::from_props(
            &props,
            Rect { row: 0.0, col: 0.0, width: 32.0, height: 8.0 },
        );
        let tool_of = |action: Option<Value>| {
            let Some(Value::Map(map)) = action else { return None };
            map.get("tool").map(|value| value.borrow().clone())
        };

        // Bare `d` still picks the draw tool.
        assert_eq!(
            tool_of(view.handle_key(WidgetKeyEvent {
                code: KeyCode::Char('d'),
                modifiers: KeyModifiers::NONE,
            })),
            Some(Value::Keyword("draw".to_string()))
        );
        // Cmd+D / Ctrl+D are the arrangement's duplicate chord: the lane
        // must not eat them as "set tool".
        for modifiers in [KeyModifiers::SUPER, KeyModifiers::CONTROL, KeyModifiers::ALT] {
            for code in ['d', 'p', 'e', '-', '='] {
                assert!(
                    view.handle_key(WidgetKeyEvent { code: KeyCode::Char(code), modifiers })
                        .is_none(),
                    "{code:?} with {modifiers:?} must fall through"
                );
            }
        }
    }

    #[test]
    fn right_edge_resize_hit_allows_slightly_outside_note() {
        let props = HashMap::from([
            ("tool".to_string(), keyword_value("pointer")),
            (
                "lanes".to_string(),
                list_value_raw(vec![map_value_raw(vec![
                    ("id", number_value(0.0)),
                    ("label", Value::String("L0".to_string())),
                ])]),
            ),
            (
                "items".to_string(),
                list_value_raw(vec![map_value_raw(vec![
                    ("id", number_value(10.0)),
                    ("lane", number_value(0.0)),
                    ("start", number_value(4.0)),
                    ("end", number_value(8.0)),
                ])]),
            ),
            ("view-start".to_string(), number_value(0.0)),
            ("view-duration".to_string(), number_value(16.0)),
        ]);

        let view = TimelineView::from_props(
            &props,
            Rect {
                row: 0.0,
                col: 0.0,
                width: 32.0,
                height: 8.0,
            },
        );

        let gesture = view.begin_gesture(16.4, 2.0).expect("gesture");
        let Value::Map(map) = gesture else {
            panic!("expected gesture map");
        };
        assert_eq!(
            map.get("kind").map(|value| value.borrow().clone()),
            Some(Value::Keyword("resize-end".to_string()))
        );
    }

    #[test]
    fn left_edge_click_starts_move_not_resize() {
        let props = HashMap::from([
            ("tool".to_string(), keyword_value("pointer")),
            (
                "lanes".to_string(),
                list_value_raw(vec![map_value_raw(vec![
                    ("id", number_value(0.0)),
                    ("label", Value::String("L0".to_string())),
                ])]),
            ),
            (
                "items".to_string(),
                list_value_raw(vec![map_value_raw(vec![
                    ("id", number_value(10.0)),
                    ("lane", number_value(0.0)),
                    ("start", number_value(4.0)),
                    ("end", number_value(8.0)),
                ])]),
            ),
            ("view-start".to_string(), number_value(0.0)),
            ("view-duration".to_string(), number_value(16.0)),
        ]);

        let view = TimelineView::from_props(
            &props,
            Rect {
                row: 0.0,
                col: 0.0,
                width: 32.0,
                height: 8.0,
            },
        );

        let gesture = view.begin_gesture(8.2, 2.0).expect("gesture");
        let Value::Map(map) = gesture else {
            panic!("expected gesture map");
        };
        assert_eq!(
            map.get("kind").map(|value| value.borrow().clone()),
            Some(Value::Keyword("move".to_string()))
        );
    }

    #[test]
    fn resize_drag_uses_resize_snap_independent_from_move_snap() {
        let props = HashMap::from([
            ("tool".to_string(), keyword_value("pointer")),
            (
                "lanes".to_string(),
                list_value_raw(vec![map_value_raw(vec![
                    ("id", number_value(0.0)),
                    ("label", Value::String("L0".to_string())),
                ])]),
            ),
            (
                "items".to_string(),
                list_value_raw(vec![map_value_raw(vec![
                    ("id", number_value(10.0)),
                    ("lane", number_value(0.0)),
                    ("start", number_value(4.0)),
                    ("end", number_value(8.0)),
                ])]),
            ),
            ("view-start".to_string(), number_value(0.0)),
            ("view-duration".to_string(), number_value(16.0)),
            ("snap".to_string(), number_value(1.0)),
            ("resize-snap".to_string(), number_value(0.5)),
            ("snap-mode".to_string(), keyword_value("floor")),
        ]);

        let view = TimelineView::from_props(
            &props,
            Rect {
                row: 0.0,
                col: 0.0,
                width: 32.0,
                height: 8.0,
            },
        );

        let gesture = view.begin_gesture(16.0, 2.0).expect("gesture");
        let action = view
            .handle_pointer_drag(17.5, 2.0, Some(&gesture))
            .expect("resize action");
        let Value::Map(map) = action else {
            panic!("expected action map");
        };
        assert_eq!(
            map.get("type").map(|value| value.borrow().clone()),
            Some(Value::Keyword("resize-item-absolute".to_string()))
        );
        assert_eq!(
            map.get("time").map(|value| value.borrow().clone()),
            Some(Value::Number(8.5))
        );
    }

    #[test]
    fn resize_selected_item_sends_selection_ids_and_duration_delta() {
        let props = HashMap::from([
            ("tool".to_string(), keyword_value("pointer")),
            (
                "lanes".to_string(),
                list_value_raw(vec![map_value_raw(vec![
                    ("id", number_value(0.0)),
                    ("label", Value::String("L0".to_string())),
                ])]),
            ),
            (
                "items".to_string(),
                list_value_raw(vec![
                    map_value_raw(vec![
                        ("id", number_value(10.0)),
                        ("lane", number_value(0.0)),
                        ("start", number_value(4.0)),
                        ("end", number_value(8.0)),
                        ("selected", bool_value(true)),
                    ]),
                    map_value_raw(vec![
                        ("id", number_value(11.0)),
                        ("lane", number_value(0.0)),
                        ("start", number_value(9.0)),
                        ("end", number_value(12.0)),
                        ("selected", bool_value(true)),
                    ]),
                ]),
            ),
            (
                "selection".to_string(),
                list_value_raw(vec![number_value(10.0), number_value(11.0)]),
            ),
            ("view-start".to_string(), number_value(0.0)),
            ("view-duration".to_string(), number_value(16.0)),
            ("snap".to_string(), number_value(1.0)),
        ]);

        let view = TimelineView::from_props(
            &props,
            Rect {
                row: 0.0,
                col: 0.0,
                width: 32.0,
                height: 8.0,
            },
        );

        let gesture = view.begin_gesture(16.0, 2.0).expect("gesture");
        let action = view
            .handle_pointer_drag(18.0, 2.0, Some(&gesture))
            .expect("resize action");
        let Value::Map(map) = action else {
            panic!("expected action map");
        };
        assert_eq!(
            map.get("type").map(|value| value.borrow().clone()),
            Some(Value::Keyword("resize-item-absolute".to_string()))
        );
        assert_eq!(
            map.get("duration-delta")
                .map(|value| value.borrow().clone()),
            Some(Value::Number(1.0))
        );
        assert_eq!(
            map.get("duration").map(|value| value.borrow().clone()),
            Some(Value::Number(5.0))
        );
        let ids = map.get("ids").expect("ids");
        let Value::List(ids) = &*ids.borrow() else {
            panic!("expected ids list");
        };
        assert_eq!(ids.len(), 2);
    }

    #[test]
    fn resize_snap_rounds_to_nearest_boundary_when_configured() {
        let props = HashMap::from([
            ("tool".to_string(), keyword_value("pointer")),
            (
                "lanes".to_string(),
                list_value_raw(vec![map_value_raw(vec![
                    ("id", number_value(0.0)),
                    ("label", Value::String("L0".to_string())),
                ])]),
            ),
            (
                "items".to_string(),
                list_value_raw(vec![map_value_raw(vec![
                    ("id", number_value(10.0)),
                    ("lane", number_value(0.0)),
                    ("start", number_value(4.0)),
                    ("end", number_value(8.0)),
                ])]),
            ),
            ("view-start".to_string(), number_value(0.0)),
            ("view-duration".to_string(), number_value(16.0)),
            ("snap".to_string(), number_value(1.0)),
            ("resize-snap".to_string(), number_value(0.5)),
            ("snap-mode".to_string(), keyword_value("floor")),
            ("resize-snap-mode".to_string(), keyword_value("round")),
        ]);

        let view = TimelineView::from_props(
            &props,
            Rect {
                row: 0.0,
                col: 0.0,
                width: 32.0,
                height: 8.0,
            },
        );

        let gesture = view.begin_gesture(16.0, 2.0).expect("gesture");
        let action = view
            .handle_pointer_drag(17.4, 2.0, Some(&gesture))
            .expect("resize action");
        let Value::Map(map) = action else {
            panic!("expected action map");
        };
        assert_eq!(
            map.get("time").map(|value| value.borrow().clone()),
            Some(Value::Number(8.5))
        );

        let action = view
            .handle_pointer_drag(17.6, 2.0, Some(&gesture))
            .expect("resize action");
        let Value::Map(map) = action else {
            panic!("expected action map");
        };
        assert_eq!(
            map.get("time").map(|value| value.borrow().clone()),
            Some(Value::Number(9.0))
        );
    }

    #[test]
    fn resize_alignment_helper_edits_fractional_end_until_next_grid_line() {
        let props = HashMap::from([
            ("tool".to_string(), keyword_value("pointer")),
            (
                "lanes".to_string(),
                list_value_raw(vec![map_value_raw(vec![
                    ("id", number_value(0.0)),
                    ("label", Value::String("L0".to_string())),
                ])]),
            ),
            (
                "items".to_string(),
                list_value_raw(vec![map_value_raw(vec![
                    ("id", number_value(10.0)),
                    ("lane", number_value(0.0)),
                    ("start", number_value(4.0)),
                    ("end", number_value(5.0)),
                ])]),
            ),
            ("view-start".to_string(), number_value(0.0)),
            ("view-duration".to_string(), number_value(16.0)),
            ("snap".to_string(), number_value(1.0)),
            ("resize-snap".to_string(), number_value(1.0)),
            (
                "resize-snap-mode".to_string(),
                keyword_value("alignment-helper"),
            ),
        ]);

        // 8 cells per unit so the promoted shared grid stays at step 1.0.
        let view = TimelineView::from_props(
            &props,
            Rect {
                row: 0.0,
                col: 0.0,
                width: 128.0,
                height: 8.0,
            },
        );

        let gesture = view.begin_gesture(40.0, 2.0).expect("gesture");
        let action = view
            .handle_pointer_drag(43.2, 2.0, Some(&gesture))
            .expect("fractional resize action");
        let Value::Map(map) = action else {
            panic!("expected action map");
        };
        let Some(Value::Number(time)) = map.get("time").map(|value| value.borrow().clone()) else {
            panic!("expected fractional resize time");
        };
        assert!((time - 5.4).abs() < 0.0001, "time was {time}");

        let action = view
            .handle_pointer_drag(48.8, 2.0, Some(&gesture))
            .expect("snapped resize action");
        let Value::Map(map) = action else {
            panic!("expected action map");
        };
        assert_eq!(
            map.get("time").map(|value| value.borrow().clone()),
            Some(Value::Number(6.0))
        );

        let action = view
            .handle_pointer_drag(43.2, 2.0, Some(&gesture))
            .expect("latched snapped resize action");
        let Value::Map(map) = action else {
            panic!("expected action map");
        };
        assert_eq!(
            map.get("time").map(|value| value.borrow().clone()),
            Some(Value::Number(5.0))
        );
    }

    #[test]
    fn resize_alignment_helper_sticks_to_current_grid_when_delayed_end_moves_backwards() {
        let props = HashMap::from([
            ("tool".to_string(), keyword_value("pointer")),
            (
                "lanes".to_string(),
                list_value_raw(vec![map_value_raw(vec![
                    ("id", number_value(0.0)),
                    ("label", Value::String("L0".to_string())),
                ])]),
            ),
            (
                "items".to_string(),
                list_value_raw(vec![map_value_raw(vec![
                    ("id", number_value(10.0)),
                    ("lane", number_value(0.0)),
                    ("start", number_value(3.0)),
                    ("end", number_value(5.25)),
                ])]),
            ),
            ("view-start".to_string(), number_value(0.0)),
            ("view-duration".to_string(), number_value(16.0)),
            ("snap".to_string(), number_value(1.0)),
            ("resize-snap".to_string(), number_value(1.0)),
            (
                "resize-snap-mode".to_string(),
                keyword_value("alignment-helper"),
            ),
        ]);

        // 8 cells per unit so the promoted shared grid stays at step 1.0.
        let view = TimelineView::from_props(
            &props,
            Rect {
                row: 0.0,
                col: 0.0,
                width: 128.0,
                height: 8.0,
            },
        );

        let gesture = view.begin_gesture(40.0, 2.0).expect("gesture");
        let action = view
            .handle_pointer_drag(38.8, 2.0, Some(&gesture))
            .expect("fractional resize action");
        let Value::Map(map) = action else {
            panic!("expected action map");
        };
        let Some(Value::Number(time)) = map.get("time").map(|value| value.borrow().clone()) else {
            panic!("expected fractional resize time");
        };
        assert!((time - 5.1).abs() < 0.0001, "time was {time}");

        let action = view
            .handle_pointer_drag(37.6, 2.0, Some(&gesture))
            .expect("current-grid snapped resize action");
        let Value::Map(map) = action else {
            panic!("expected action map");
        };
        assert_eq!(
            map.get("time").map(|value| value.borrow().clone()),
            Some(Value::Number(5.0))
        );

        let action = view
            .handle_pointer_drag(34.4, 2.0, Some(&gesture))
            .expect("current-grid sticky resize action");
        let Value::Map(map) = action else {
            panic!("expected action map");
        };
        assert_eq!(
            map.get("time").map(|value| value.borrow().clone()),
            Some(Value::Number(5.0))
        );

        let action = view
            .handle_pointer_drag(31.2, 2.0, Some(&gesture))
            .expect("previous-grid snapped resize action");
        let Value::Map(map) = action else {
            panic!("expected action map");
        };
        assert_eq!(
            map.get("time").map(|value| value.borrow().clone()),
            Some(Value::Number(4.0))
        );
    }

    fn direction_lock_view() -> TimelineView {
        let props = HashMap::from([
            ("tool".to_string(), keyword_value("pointer")),
            (
                "lanes".to_string(),
                list_value_raw(vec![map_value_raw(vec![
                    ("id", number_value(0.0)),
                    ("label", Value::String("L0".to_string())),
                ])]),
            ),
            (
                "items".to_string(),
                list_value_raw(vec![map_value_raw(vec![
                    ("id", number_value(10.0)),
                    ("lane", number_value(0.0)),
                    ("start", number_value(4.0)),
                    ("end", number_value(5.0)),
                ])]),
            ),
            ("view-start".to_string(), number_value(0.0)),
            ("view-duration".to_string(), number_value(16.0)),
            ("snap".to_string(), number_value(1.0)),
            ("resize-snap".to_string(), number_value(1.0)),
            ("min-duration".to_string(), number_value(0.03125)),
            (
                "resize-snap-mode".to_string(),
                keyword_value("alignment-helper"),
            ),
            ("resize-direction-lock".to_string(), Value::Bool(true)),
        ]);
        // 8 cells per unit so the promoted shared grid stays at step 1.0.
        TimelineView::from_props(
            &props,
            Rect {
                row: 0.0,
                col: 0.0,
                width: 128.0,
                height: 8.0,
            },
        )
    }

    fn drag_resize_time(view: &TimelineView, col: f32, gesture: &Value) -> f64 {
        let Some(Value::Map(map)) = view.handle_pointer_drag(col, 2.0, Some(gesture)) else {
            panic!("expected resize action map");
        };
        let Some(Value::Number(time)) = map.get("time").map(|value| value.borrow().clone()) else {
            panic!("expected resize time");
        };
        time
    }

    #[test]
    fn direction_lock_grow_snaps_to_grid_and_never_shrinks_below_original() {
        let view = direction_lock_view();
        let gesture = view.begin_gesture(40.0, 2.0).expect("gesture");
        // Right first: grow. Short of the next grid step stays put.
        assert_eq!(drag_resize_time(&view, 43.2, &gesture), 5.0);
        assert_eq!(drag_resize_time(&view, 48.8, &gesture), 6.0);
        // Back left past the note's own grid line: the original length, not
        // the old floor-to-cell collapse to :min-duration (4.03125).
        assert_eq!(drag_resize_time(&view, 33.6, &gesture), 5.0);
        assert_eq!(drag_resize_time(&view, 56.8, &gesture), 7.0);
    }

    #[test]
    fn direction_lock_shrink_follows_pointer_unsnapped_both_ways() {
        let view = direction_lock_view();
        let gesture = view.begin_gesture(40.0, 2.0).expect("gesture");
        // Left first: shrink, unsnapped.
        assert!((drag_resize_time(&view, 36.0, &gesture) - 4.5).abs() < 1e-4);
        // Back right in the same gesture: still unsnapped.
        assert!((drag_resize_time(&view, 44.0, &gesture) - 5.5).abs() < 1e-4);
        // Clamped at :min-duration.
        assert!((drag_resize_time(&view, 20.0, &gesture) - 4.03125).abs() < 1e-4);
    }

    #[test]
    fn direction_lock_ignores_sub_threshold_jitter_before_picking() {
        let view = direction_lock_view();
        let gesture = view.begin_gesture(40.0, 2.0).expect("gesture");
        assert_eq!(drag_resize_time(&view, 39.9, &gesture), 5.0);
        // The jitter did not lock shrink: moving right now grows by grid.
        assert_eq!(drag_resize_time(&view, 48.8, &gesture), 6.0);
    }

    #[test]
    fn lane_center_centers_in_rendered_height_not_scroll_viewport_height() {
        let lanes: Vec<Value> = (0..40)
            .map(|i| map_value_raw(vec![("id", number_value(i as f64))]))
            .collect();
        let view_for = |center: f64| {
            TimelineView::from_props(
                &HashMap::from([
                    ("lanes".to_string(), list_value_raw(lanes.clone())),
                    ("lane-height".to_string(), number_value(0.5)),
                    ("lane-scroll".to_string(), number_value(3.0)),
                    ("lane-center".to_string(), number_value(center)),
                    // Sized for a smaller pane than the one rendered.
                    ("scroll-viewport-height".to_string(), number_value(4.0)),
                ]),
                Rect {
                    row: 0.0,
                    col: 0.0,
                    width: 64.0,
                    height: 8.0,
                },
            )
        };
        // 7 content rows (1-row header) / 0.5 = 14 visible lanes.
        assert_eq!(view_for(20.0).lane_scroll, 13.0);
        assert_eq!(view_for(2.0).lane_scroll, 0.0);
        assert_eq!(view_for(39.0).lane_scroll, 26.0);
    }

    #[test]
    fn pointer_up_emits_move_and_resize_completion_actions() {
        let view = TimelineView::from_props(
            &HashMap::new(),
            Rect {
                row: 0.0,
                col: 0.0,
                width: 32.0,
                height: 8.0,
            },
        );
        let move_gesture = map_value_raw(vec![
            ("kind", keyword_value("move")),
            ("ids", list_value_raw(vec![number_value(7.0)])),
            ("anchor-id", number_value(7.0)),
        ]);
        let resize_gesture = map_value_raw(vec![
            ("kind", keyword_value("resize-end")),
            ("ids", list_value_raw(vec![number_value(7.0)])),
            ("id", number_value(7.0)),
        ]);

        for (gesture, expected) in [
            (move_gesture, "finish-move-items"),
            (resize_gesture, "finish-resize-items"),
        ] {
            let Value::Map(action) = view
                .handle_pointer_up(8.0, 2.0, Some(&gesture))
                .expect("gesture completion action")
            else {
                panic!("expected action map");
            };
            assert_eq!(
                action.get("type").map(|value| value.borrow().clone()),
                Some(Value::Keyword(expected.to_string())),
            );
        }
    }

    #[test]
    fn draw_create_clamps_to_minimum_snap_duration() {
        let props = HashMap::from([
            ("tool".to_string(), keyword_value("draw")),
            ("view-start".to_string(), number_value(0.0)),
            ("view-duration".to_string(), number_value(16.0)),
            ("snap".to_string(), number_value(1.0)),
            ("resize-snap".to_string(), number_value(0.25)),
            (
                "lanes".to_string(),
                list_value_raw(vec![map_value_raw(vec![
                    ("id", number_value(0.0)),
                    ("label", Value::String("L0".to_string())),
                ])]),
            ),
        ]);
        let view = TimelineView::from_props(
            &props,
            Rect {
                row: 0.0,
                col: 0.0,
                width: 32.0,
                height: 8.0,
            },
        );
        let gesture = map_value_raw(vec![
            ("kind", keyword_value("draw")),
            ("time", number_value(4.0)),
            ("lane", number_value(0.0)),
        ]);
        let action = view
            .handle_pointer_up(8.0, 2.0, Some(&gesture))
            .expect("finish action");
        let Value::Map(map) = action else {
            panic!("expected action map");
        };
        assert_eq!(
            map.get("start").map(|value| value.borrow().clone()),
            Some(Value::Number(4.0))
        );
        assert_eq!(
            map.get("end").map(|value| value.borrow().clone()),
            Some(Value::Number(4.25))
        );
    }

    #[test]
    fn double_click_create_uses_configured_create_duration() {
        let props = HashMap::from([
            ("tool".to_string(), keyword_value("pointer")),
            ("view-start".to_string(), number_value(0.0)),
            ("view-duration".to_string(), number_value(16.0)),
            ("snap".to_string(), number_value(1.0)),
            ("resize-snap".to_string(), number_value(0.25)),
            ("create-duration".to_string(), number_value(2.5)),
            (
                "lanes".to_string(),
                list_value_raw(vec![map_value_raw(vec![
                    ("id", number_value(0.0)),
                    ("label", Value::String("L0".to_string())),
                ])]),
            ),
        ]);
        let view = TimelineView::from_props(
            &props,
            Rect {
                row: 0.0,
                col: 0.0,
                width: 32.0,
                height: 8.0,
            },
        );
        let action = view.handle_double_click(8.0, 2.0).expect("create action");
        let Value::Map(map) = action else {
            panic!("expected action map");
        };
        assert_eq!(
            map.get("start").map(|value| value.borrow().clone()),
            Some(Value::Number(4.0))
        );
        assert_eq!(
            map.get("end").map(|value| value.borrow().clone()),
            Some(Value::Number(6.5))
        );
    }

    /// Clip-edit-target spec 5.1: with band-slide enabled, a drag starting
    /// inside the loop band slides the window — the drag frames report the
    /// running delta and the release carries the TOTAL delta for the host's
    /// single undoable phase edit. Without the prop, the header still scrubs.
    #[test]
    fn band_slide_gesture_reports_running_and_total_delta() {
        let props = HashMap::from([
            ("tool".to_string(), keyword_value("pointer")),
            ("view-start".to_string(), number_value(0.0)),
            ("view-duration".to_string(), number_value(16.0)),
            ("header-height".to_string(), number_value(2.0)),
            ("content-length".to_string(), number_value(16.0)),
            ("band-slide".to_string(), Value::Bool(true)),
            (
                "lanes".to_string(),
                list_value_raw(vec![map_value_raw(vec![
                    ("id", number_value(0.0)),
                    ("label", Value::String("L0".to_string())),
                ])]),
            ),
        ]);
        let rect = Rect {
            row: 0.0,
            col: 0.0,
            width: 32.0,
            height: 8.0,
        };
        let view = TimelineView::from_props(&props, rect);
        // With header-height 2 the band occupies rows [1.1, 1.92): press
        // INSIDE the band body at time 4 (col 8).
        let gesture = view.begin_gesture(8.0, 1.5).expect("band gesture begins");
        let Value::Map(map) = &gesture else {
            panic!("expected gesture map");
        };
        assert_eq!(
            map.get("kind").map(|value| value.borrow().clone()),
            Some(Value::Keyword("slide-band".to_string()))
        );
        assert_eq!(
            map.get("anchor-time").map(|value| value.borrow().clone()),
            Some(Value::Number(4.0))
        );

        let action = view
            .handle_pointer_drag(14.0, 1.5, Some(&gesture))
            .expect("drag reports delta");
        let Value::Map(map) = action else {
            panic!("expected action map");
        };
        assert_eq!(
            map.get("type").map(|value| value.borrow().clone()),
            Some(Value::Keyword("slide-band".to_string()))
        );
        assert_eq!(
            map.get("delta-time").map(|value| value.borrow().clone()),
            Some(Value::Number(3.0))
        );

        let action = view
            .handle_pointer_up(14.0, 1.5, Some(&gesture))
            .expect("release reports total delta");
        let Value::Map(map) = action else {
            panic!("expected action map");
        };
        assert_eq!(
            map.get("type").map(|value| value.borrow().clone()),
            Some(Value::Keyword("finish-slide-band".to_string()))
        );
        assert_eq!(
            map.get("delta-time").map(|value| value.borrow().clone()),
            Some(Value::Number(3.0))
        );

        // The RULER rows above the band keep scrubbing even with the prop
        // on (spec 5.1: band-BODY drag, not the whole header).
        let gesture = view.begin_gesture(8.0, 0.5).expect("ruler press begins");
        let Value::Map(map) = &gesture else {
            panic!("expected gesture map");
        };
        assert_eq!(
            map.get("kind").map(|value| value.borrow().clone()),
            Some(Value::Keyword("scrub".to_string()))
        );

        // Without the prop, a band-body press scrubs as before.
        let mut plain = props.clone();
        plain.remove("band-slide");
        let view = TimelineView::from_props(&plain, rect);
        let gesture = view.begin_gesture(8.0, 1.5).expect("scrub begins");
        let Value::Map(map) = &gesture else {
            panic!("expected gesture map");
        };
        assert_eq!(
            map.get("kind").map(|value| value.borrow().clone()),
            Some(Value::Keyword("scrub".to_string()))
        );
    }

    /// Clip-edit-target spec 4 (locked decision 5): a double-click on an
    /// item's TITLE BAR emits :double-click-item; the body stays inert so a
    /// body double-click starts nothing surprising.
    #[test]
    fn double_click_on_item_title_bar_emits_double_click_item() {
        let props = HashMap::from([
            ("tool".to_string(), keyword_value("pointer")),
            ("view-start".to_string(), number_value(0.0)),
            ("view-duration".to_string(), number_value(16.0)),
            ("snap".to_string(), number_value(1.0)),
            ("title-bar-height".to_string(), number_value(0.9)),
            ("double-click-items".to_string(), Value::Bool(true)),
            ("header-height".to_string(), number_value(0.0)),
            ("lane-height".to_string(), number_value(3.0)),
            (
                "lanes".to_string(),
                list_value_raw(vec![map_value_raw(vec![
                    ("id", number_value(0.0)),
                    ("label", Value::String("L0".to_string())),
                ])]),
            ),
            (
                "items".to_string(),
                list_value_raw(vec![map_value_raw(vec![
                    ("id", number_value(7.0)),
                    ("lane", number_value(0.0)),
                    ("start", number_value(4.0)),
                    ("end", number_value(12.0)),
                ])]),
            ),
        ]);
        let view = TimelineView::from_props(
            &props,
            Rect {
                row: 0.0,
                col: 0.0,
                width: 32.0,
                height: 8.0,
            },
        );
        // The item spans cols 8..24; col 16 is well clear of both edge
        // handles. Row 0.2 is inside the 0.9-row title bar.
        let action = view
            .handle_double_click(16.0, 0.2)
            .expect("title-bar double-click emits an action");
        let Value::Map(map) = action else {
            panic!("expected action map");
        };
        assert_eq!(
            map.get("type").map(|value| value.borrow().clone()),
            Some(Value::Keyword("double-click-item".to_string()))
        );
        let Some(ids) = map.get("ids").map(|value| value.borrow().clone()) else {
            panic!("expected ids");
        };
        let Value::List(ids) = ids else {
            panic!("expected id list");
        };
        assert_eq!(ids.len(), 1);
        assert_eq!(*ids[0].borrow(), Value::Number(7.0));

        // The BODY (below the title bar) still returns no action.
        assert!(view.handle_double_click(16.0, 2.0).is_none());
    }

    #[test]
    fn draw_click_create_uses_configured_create_duration() {
        let props = HashMap::from([
            ("tool".to_string(), keyword_value("draw")),
            ("view-start".to_string(), number_value(0.0)),
            ("view-duration".to_string(), number_value(16.0)),
            ("snap".to_string(), number_value(1.0)),
            ("resize-snap".to_string(), number_value(0.25)),
            ("create-duration".to_string(), number_value(2.5)),
            (
                "lanes".to_string(),
                list_value_raw(vec![map_value_raw(vec![
                    ("id", number_value(0.0)),
                    ("label", Value::String("L0".to_string())),
                ])]),
            ),
        ]);
        let view = TimelineView::from_props(
            &props,
            Rect {
                row: 0.0,
                col: 0.0,
                width: 32.0,
                height: 8.0,
            },
        );
        let gesture = map_value_raw(vec![
            ("kind", keyword_value("draw")),
            ("time", number_value(4.0)),
            ("lane", number_value(0.0)),
        ]);
        let action = view
            .handle_pointer_up(8.0, 2.0, Some(&gesture))
            .expect("finish action");
        let Value::Map(map) = action else {
            panic!("expected action map");
        };
        assert_eq!(
            map.get("end").map(|value| value.borrow().clone()),
            Some(Value::Number(6.5))
        );
    }

    #[test]
    fn grid_resize_snap_follows_zoomed_ruler_resolution() {
        let props = HashMap::from([
            ("tool".to_string(), keyword_value("pointer")),
            (
                "lanes".to_string(),
                list_value_raw(vec![map_value_raw(vec![
                    ("id", number_value(0.0)),
                    ("label", Value::String("L0".to_string())),
                ])]),
            ),
            (
                "items".to_string(),
                list_value_raw(vec![map_value_raw(vec![
                    ("id", number_value(10.0)),
                    ("lane", number_value(0.0)),
                    ("start", number_value(4.0)),
                    ("end", number_value(8.0)),
                ])]),
            ),
            ("view-start".to_string(), number_value(0.0)),
            ("view-duration".to_string(), number_value(4.0)),
            ("resize-snap".to_string(), keyword_value("grid")),
            ("resize-snap-mode".to_string(), keyword_value("round")),
            (
                "time-ruler".to_string(),
                map_value_raw(vec![
                    ("mode", keyword_value("bars-beats")),
                    ("beats-per-bar", number_value(4.0)),
                ]),
            ),
        ]);

        let view = TimelineView::from_props(
            &props,
            Rect {
                row: 0.0,
                col: 0.0,
                width: 128.0,
                height: 8.0,
            },
        );

        assert_eq!(view.effective_resize_snap(), 0.5);
        assert_eq!(view.snap_resize_time(3.4), 3.5);
    }

    #[test]
    fn endpoint_resize_mode_quantizes_end_point_to_grid_and_ignores_click_jitter() {
        let make_view = |start: f64, end: f64| {
            let props = HashMap::from([
                ("tool".to_string(), keyword_value("pointer")),
                (
                    "lanes".to_string(),
                    list_value_raw(vec![map_value_raw(vec![
                        ("id", number_value(0.0)),
                        ("label", Value::String("C4".to_string())),
                    ])]),
                ),
                (
                    "items".to_string(),
                    list_value_raw(vec![map_value_raw(vec![
                        ("id", number_value(1.0)),
                        ("lane", number_value(0.0)),
                        ("start", number_value(start)),
                        ("end", number_value(end)),
                    ])]),
                ),
                ("view-start".to_string(), number_value(0.0)),
                ("view-duration".to_string(), number_value(16.0)),
                ("snap".to_string(), number_value(1.0)),
                ("resize-snap".to_string(), keyword_value("grid")),
                ("resize-snap-mode".to_string(), keyword_value("endpoint")),
                ("min-duration".to_string(), number_value(0.03125)),
                (
                    "time-ruler".to_string(),
                    map_value_raw(vec![
                        ("mode", keyword_value("bars-beats")),
                        ("beats-per-bar", number_value(4.0)),
                    ]),
                ),
            ]);
            // 128 cols over 16 beats -> 8 cols/beat, grid_step = 1.0 beat.
            TimelineView::from_props(
                &props,
                Rect {
                    row: 0.0,
                    col: 0.0,
                    width: 128.0,
                    height: 8.0,
                },
            )
        };

        // 1) On-grid note (4.0..6.0): grows/shrinks to gridlines, Cmd drags freely.
        let view = make_view(4.0, 6.0);
        assert_eq!(view.effective_resize_snap(), 1.0);
        let gesture = view.begin_gesture(48.0, 2.0).expect("resize-end gesture");
        // Micro-jitter inside click deadzone (< 0.25 cols) emits nothing.
        assert!(view.handle_pointer_drag(48.1, 2.0, Some(&gesture)).is_none());
        // Growing without Cmd snaps end point to nearest gridline.
        assert_eq!(drag_resize_time(&view, 53.6, &gesture), 7.0); // raw end 6.7 -> 7.0
        // Shrinking without Cmd snaps end point to gridline (min gridline > start).
        assert_eq!(drag_resize_time(&view, 42.4, &gesture), 5.0); // raw end 5.3 -> 5.0
        // Dragging further left stays clamped at 5.0 (deduplicated -> None).
        assert!(view.handle_pointer_drag(33.6, 2.0, Some(&gesture)).is_none());

        // Holding Cmd bypasses snapping completely (free resize down to min-duration).
        let free = view
            .handle_pointer_drag_with_modifiers(42.4, 2.0, Some(&gesture), KeyModifiers::SUPER)
            .expect("free resize");
        let Value::Map(free_map) = free else {
            panic!("expected action map");
        };
        let Some(Value::Number(free_time)) =
            free_map.get("time").map(|value| value.borrow().clone())
        else {
            panic!("expected resize time");
        };
        assert!((free_time - 5.3).abs() < 1e-4, "Cmd drag should be free: {free_time}");

        let tiny = view
            .handle_pointer_drag_with_modifiers(33.6, 2.0, Some(&gesture), KeyModifiers::SUPER)
            .expect("tiny free resize");
        let Value::Map(tiny_map) = tiny else {
            panic!("expected action map");
        };
        let Some(Value::Number(tiny_time)) =
            tiny_map.get("time").map(|value| value.borrow().clone())
        else {
            panic!("expected resize time");
        };
        assert!((tiny_time - 4.2).abs() < 1e-4, "Cmd drag should allow sub-grid duration: {tiny_time}");
        // Releasing Cmd resumes snapping cleanly to gridlines.
        assert_eq!(drag_resize_time(&view, 48.0, &gesture), 6.0);

        // 2) Tiny note (4.0..4.25): clicking or slight drag never instantly snaps.
        let tiny_view = make_view(4.0, 4.25);
        let tiny_gesture = tiny_view.begin_gesture(34.0, 2.0).expect("tiny resize gesture");
        assert!(tiny_view.handle_pointer_drag(34.1, 2.0, Some(&tiny_gesture)).is_none());
        // Small drag right (raw end 4.4) still hasn't reached 5.0's capture zone.
        assert!(tiny_view.handle_pointer_drag(35.2, 2.0, Some(&tiny_gesture)).is_none());
        // Dragging left never jumps right to 5.0.
        assert!(tiny_view.handle_pointer_drag(32.8, 2.0, Some(&tiny_gesture)).is_none());
        // Dragging right into 5.0's capture zone (raw end 4.6) snaps to gridline 5.0.
        assert_eq!(drag_resize_time(&tiny_view, 36.8, &tiny_gesture), 5.0);

        // 3) Off-grid start note (3.7..4.2): end point quantizes to gridlines 4.0 and 5.0,
        // NOT to start + k * grid (4.7, 5.7).
        let off_grid = make_view(3.7, 4.2);
        // End is at beat 4.2 -> col 33.6.
        let left_gesture = off_grid.begin_gesture(33.6, 2.0).expect("off-grid left gesture");
        assert!(off_grid.handle_pointer_drag(33.5, 2.0, Some(&left_gesture)).is_none());
        // Dragging left past deadzone snaps end point onto gridline 4.0.
        assert_eq!(drag_resize_time(&off_grid, 32.8, &left_gesture), 4.0);

        let right_gesture = off_grid.begin_gesture(33.6, 2.0).expect("off-grid right gesture");
        // Dragging slightly right (raw end 4.3) does NOT jump backward to 4.0.
        assert!(off_grid.handle_pointer_drag(34.4, 2.0, Some(&right_gesture)).is_none());
        // Dragging right into 5.0's capture zone (raw end 4.6) snaps onto gridline 5.0.
        assert_eq!(drag_resize_time(&off_grid, 36.8, &right_gesture), 5.0);
        // And next gridline is 6.0 (never 5.7).
        assert_eq!(drag_resize_time(&off_grid, 44.8, &right_gesture), 6.0);
    }

    #[test]
    fn snap_subdivide_refines_snapping_past_drawn_gridlines() {
        let props = HashMap::from([
            ("tool".to_string(), keyword_value("pointer")),
            (
                "lanes".to_string(),
                list_value_raw(vec![map_value_raw(vec![
                    ("id", number_value(0.0)),
                    ("label", Value::String("C4".to_string())),
                ])]),
            ),
            ("view-start".to_string(), number_value(0.0)),
            ("view-duration".to_string(), number_value(16.0)),
            ("snap".to_string(), number_value(1.0)),
            ("grid-subdivide".to_string(), number_value(4.0)),
            ("snap-subdivide".to_string(), number_value(2.0)),
            ("resize-snap".to_string(), keyword_value("grid")),
            ("resize-snap-mode".to_string(), keyword_value("endpoint")),
            ("move-snap-mode".to_string(), keyword_value("mouse-delta")),
            (
                "time-ruler".to_string(),
                map_value_raw(vec![
                    ("mode", keyword_value("bars-beats")),
                    ("beats-per-bar", number_value(4.0)),
                ]),
            ),
        ]);
        // 128 cols over 16 beats -> readable grid is 1.0 beat.
        // :grid-subdivide 4 draws lines every 0.25 beats.
        // :snap-subdivide 2 snaps every 0.125 beats (2x drawn gridline resolution).
        let view = TimelineView::from_props(
            &props,
            Rect {
                row: 0.0,
                col: 0.0,
                width: 128.0,
                height: 8.0,
            },
        );
        assert_eq!(view.drawn_grid_step(), 0.25);
        assert_eq!(view.alignment_helper_grid_step(), 0.125);
        assert_eq!(view.effective_resize_snap(), 0.125);
        // Cursor clicks snap to the visible drawn 0.25 gridlines (NOT 0.125).
        assert_eq!(view.cursor_snap_time(1.13), 1.25);
        assert_eq!(view.cursor_snap_time(1.10), 1.0);
        // Double-click note insert floors to the visible drawn gridline cell
        // (0.25), NOT the 2x subdivided 0.125 snap grid: time 1.2 -> col 9.6 -> 1.0.
        let created = view
            .handle_double_click(9.6, 2.0)
            .expect("double click should create note");
        let Value::Map(created_map) = created else {
            panic!("expected action map");
        };
        assert_eq!(
            created_map.get("start").map(|value| value.borrow().clone()),
            Some(Value::Number(1.0))
        );
    }

    #[test]
    fn double_click_create_floors_to_zoomed_grid_cell() {
        let props = HashMap::from([
            ("tool".to_string(), keyword_value("pointer")),
            (
                "lanes".to_string(),
                list_value_raw(vec![map_value_raw(vec![
                    ("id", number_value(0.0)),
                    ("label", Value::String("L0".to_string())),
                ])]),
            ),
            ("view-start".to_string(), number_value(0.0)),
            ("view-duration".to_string(), number_value(4.0)),
            ("snap".to_string(), number_value(1.0)),
            ("resize-snap".to_string(), keyword_value("grid")),
            ("resize-snap-mode".to_string(), keyword_value("round")),
            // Simulate first click having already parked the cursor at the
            // rounded grid line (2.5) for a click at 2.4.
            ("cursor-time".to_string(), number_value(2.5)),
            (
                "time-ruler".to_string(),
                map_value_raw(vec![
                    ("mode", keyword_value("bars-beats")),
                    ("beats-per-bar", number_value(4.0)),
                ]),
            ),
        ]);
        let view = TimelineView::from_props(
            &props,
            Rect {
                row: 0.0,
                col: 0.0,
                width: 128.0,
                height: 8.0,
            },
        );

        // Single click at 2.4 (col 76.8) rounds cursor to 2.5.
        let down = view
            .handle_pointer_down(76.8, 2.0)
            .expect("single click should set cursor");
        let Value::Map(down_map) = down else {
            panic!("expected action map");
        };
        assert_eq!(
            down_map.get("time").map(|value| value.borrow().clone()),
            Some(Value::Number(2.5))
        );

        // Double click at the same spot (2.4) floors to the cell start (2.0).
        let action = view
            .handle_double_click(76.8, 2.0)
            .expect("double click should create");
        let Value::Map(map) = action else {
            panic!("expected action map");
        };
        assert_eq!(
            map.get("start").map(|value| value.borrow().clone()),
            Some(Value::Number(2.0))
        );
        assert_eq!(
            map.get("end").map(|value| value.borrow().clone()),
            Some(Value::Number(2.5))
        );
    }

    #[test]
    fn marquee_selection_uses_raw_pointer_times() {
        let props = HashMap::from([
            ("tool".to_string(), keyword_value("pointer")),
            (
                "lanes".to_string(),
                list_value_raw(vec![map_value_raw(vec![
                    ("id", number_value(0.0)),
                    ("label", Value::String("L0".to_string())),
                ])]),
            ),
            ("view-start".to_string(), number_value(0.0)),
            ("view-duration".to_string(), number_value(4.0)),
            ("snap".to_string(), number_value(1.0)),
            ("resize-snap".to_string(), keyword_value("grid")),
            ("resize-snap-mode".to_string(), keyword_value("round")),
            (
                "time-ruler".to_string(),
                map_value_raw(vec![
                    ("mode", keyword_value("bars-beats")),
                    ("beats-per-bar", number_value(4.0)),
                ]),
            ),
        ]);
        let view = TimelineView::from_props(
            &props,
            Rect {
                row: 0.0,
                col: 0.0,
                width: 128.0,
                height: 8.0,
            },
        );

        let gesture = view.begin_gesture(76.8, 2.0).expect("marquee gesture");
        let action = view
            .handle_pointer_drag(108.8, 2.0, Some(&gesture))
            .expect("marquee action");
        let Value::Map(map) = action else {
            panic!("expected action map");
        };
        let time_a = map
            .get("time-a")
            .and_then(|value| as_number(&value.borrow()))
            .expect("time-a");
        let time_b = map
            .get("time-b")
            .and_then(|value| as_number(&value.borrow()))
            .expect("time-b");
        assert!((time_a - 2.4).abs() < 0.0001);
        assert!((time_b - 3.4).abs() < 0.0001);
    }

    /// A single-lane instance (one arrangement track lane) reports vertical
    /// travel as `row-delta` in cells, signed and unclamped: drag capture
    /// keeps every event in the originating lane, so the host reconstructs the
    /// track span from this (region spec 4.2). `lane-a`/`lane-b` stay pinned
    /// at 0 because the instance has exactly one lane.
    fn single_lane_marquee_view(extra: Vec<(&str, Value)>) -> TimelineView {
        let mut props = HashMap::from([
            ("tool".to_string(), keyword_value("pointer")),
            (
                "lanes".to_string(),
                list_value_raw(vec![map_value_raw(vec![
                    ("id", number_value(0.0)),
                    ("label", Value::String("L0".to_string())),
                ])]),
            ),
            ("view-start".to_string(), number_value(0.0)),
            ("view-duration".to_string(), number_value(4.0)),
            ("header-height".to_string(), number_value(0.0)),
            ("sidebar-width".to_string(), number_value(0.0)),
            (
                "time-ruler".to_string(),
                map_value_raw(vec![
                    ("mode", keyword_value("bars-beats")),
                    ("beats-per-bar", number_value(4.0)),
                ]),
            ),
        ]);
        for (key, value) in extra {
            props.insert(key.to_string(), value);
        }
        TimelineView::from_props(
            &props,
            Rect {
                row: 0.0,
                col: 0.0,
                width: 128.0,
                height: 3.0,
            },
        )
    }

    fn action_number(action: &Value, key: &str) -> f64 {
        let Value::Map(map) = action else {
            panic!("expected action map, got {action:?}");
        };
        map.get(key)
            .and_then(|value| as_number(&value.borrow()))
            .unwrap_or_else(|| panic!("action has no numeric :{key}"))
    }

    /// `:marquee-snap :item-start` (Capture MIDI): a marquee pressed on a
    /// note starts at the note, wherever on it the pointer landed; a click
    /// parks the cursor there; a press on empty lane keeps the pointer time.
    #[test]
    fn marquee_snap_item_start_anchors_the_span_on_the_pressed_item() {
        let view = single_lane_marquee_view(vec![
            ("tool", keyword_value("marquee")),
            ("marquee-snap", keyword_value("item-start")),
            (
                "items",
                list_value_raw(vec![map_value_raw(vec![
                    ("id", number_value(7.0)),
                    ("lane", number_value(0.0)),
                    ("start", number_value(1.0)),
                    ("end", number_value(1.25)),
                ])]),
            ),
        ]);
        // 32 cells per time unit: the note spans cols 32..40.
        let gesture = view.begin_gesture(37.0, 1.0).expect("marquee gesture");
        assert!(view.handle_pointer_drag(37.0, 1.0, Some(&gesture)).is_none());
        let action = view.handle_pointer_drag(96.0, 1.0, Some(&gesture)).expect("marquee action");
        assert!((action_number(&action, "time-a") - 1.0).abs() < 1e-9);
        assert!((action_number(&action, "time-b") - 3.0).abs() < 1e-9);

        let click = view.handle_pointer_up(37.0, 1.0, Some(&gesture)).expect("click action");
        let Value::Map(map) = &click else { panic!("expected action map") };
        let kind = map.get("type").map(|value| value.borrow().clone());
        assert!(matches!(&kind, Some(Value::Keyword(kind)) if kind == "set-cursor"), "{kind:?}");
        assert!((action_number(&click, "time") - 1.0).abs() < 1e-9);

        let empty = view.begin_gesture(80.0, 1.0).expect("marquee gesture");
        let action = view.handle_pointer_drag(96.0, 1.0, Some(&empty)).expect("marquee action");
        assert!((action_number(&action, "time-a") - 2.5).abs() < 1e-9);
    }

    /// A lane label longer than the gutter ends in an ellipsis inside it.
    #[test]
    fn sidebar_label_is_cut_to_the_gutter_width() {
        let width = |text: &str| crate::widget_render::dropdown::render_text_width_cells(text, SIDEBAR_LABEL_FONT_SIZE, 9.0);
        assert_eq!(sidebar_label_fitted("Kick", 14.0, 9.0), "Kick");
        let long = "Latent Hat (1078 v1 lite) Morph · v1 D#4";
        let fitted = sidebar_label_fitted(long, 14.0, 9.0);
        assert!(fitted.ends_with('…') && fitted.starts_with("Latent Hat"), "{fitted}");
        assert!(width(&fitted) <= 14.0, "{fitted}");
    }

    #[test]
    fn marquee_reports_signed_unclamped_row_delta() {
        let view = single_lane_marquee_view(vec![]);
        let gesture = view.begin_gesture(32.0, 1.5).expect("marquee gesture");

        // Downward drag, far past the instance's 3-row rect.
        let down = view
            .handle_pointer_drag(64.0, 9.5, Some(&gesture))
            .expect("marquee action");
        assert!((action_number(&down, "row-delta") - 8.0).abs() < 1e-9);
        // One lane: the lane span cannot express the travel, only row-delta.
        assert_eq!(action_number(&down, "lane-a"), 0.0);
        assert_eq!(action_number(&down, "lane-b"), 0.0);

        // Upward drag, above the top of the rect: negative and unclamped.
        let up = view
            .handle_pointer_drag(64.0, -4.5, Some(&gesture))
            .expect("marquee action");
        assert!((action_number(&up, "row-delta") + 6.0).abs() < 1e-9);

        // The release payload carries the same travel.
        let finish = view
            .handle_pointer_up(64.0, 9.5, Some(&gesture))
            .expect("finish marquee action");
        assert!((action_number(&finish, "row-delta") - 8.0).abs() < 1e-9);
    }

    /// `:marquee-snap :grid` (region spec 4.3): each edge snaps to the
    /// nearest line of the zoom-adaptive ladder. Hosts that pass nothing —
    /// the piano roll — keep the raw pointer times.
    #[test]
    fn marquee_snap_grid_rounds_each_edge_to_the_nearest_line() {
        let snapped = single_lane_marquee_view(vec![("marquee-snap", keyword_value("grid"))]);
        let grid = snapped.alignment_helper_grid_step();
        assert_eq!(grid, 0.5, "fixture must sit on a known grid rung");

        // 76.8 cells -> beat 2.4, 108.8 -> beat 3.4: neither is on a grid
        // line; 2.4 is nearer 2.5 than 2.0, 3.4 nearer 3.5 than 3.0.
        let gesture = snapped.begin_gesture(76.8, 1.0).expect("marquee gesture");
        let action = snapped
            .handle_pointer_drag(108.8, 1.0, Some(&gesture))
            .expect("marquee action");
        assert!((action_number(&action, "time-a") - 2.5).abs() < 1e-9);
        assert!((action_number(&action, "time-b") - 3.5).abs() < 1e-9);

        // Dragging right-to-left snaps the same span: order is normalized
        // before quantization.
        let back = snapped.begin_gesture(108.8, 1.0).expect("marquee gesture");
        let action = snapped
            .handle_pointer_drag(76.8, 1.0, Some(&back))
            .expect("marquee action");
        assert!((action_number(&action, "time-a") - 2.5).abs() < 1e-9);
        assert!((action_number(&action, "time-b") - 3.5).abs() < 1e-9);

        // A vertical-only drag (no horizontal travel) would quantize to an
        // empty span; it widens to the one cell the pointer is in.
        let vertical = snapped.begin_gesture(64.0, 1.0).expect("marquee gesture");
        let action = snapped
            .handle_pointer_drag(64.0, 8.0, Some(&vertical))
            .expect("marquee action");
        assert!((action_number(&action, "time-a") - 2.0).abs() < 1e-9);
        assert!((action_number(&action, "time-b") - 2.5).abs() < 1e-9);

        // Without the prop, raw pointer times survive unchanged.
        let raw = single_lane_marquee_view(vec![]);
        let gesture = raw.begin_gesture(76.8, 1.0).expect("marquee gesture");
        let action = raw
            .handle_pointer_drag(108.8, 1.0, Some(&gesture))
            .expect("marquee action");
        assert!((action_number(&action, "time-a") - 2.4).abs() < 1e-4);
        assert!((action_number(&action, "time-b") - 3.4).abs() < 1e-4);
    }

    #[test]
    fn content_length_marks_unavailable_region() {
        let props = HashMap::from([
            ("view-start".to_string(), number_value(12.0)),
            ("view-duration".to_string(), number_value(8.0)),
            ("content-length".to_string(), number_value(16.0)),
        ]);
        let view = TimelineView::from_props(
            &props,
            Rect {
                row: 0.0,
                col: 0.0,
                width: 100.0,
                height: 8.0,
            },
        );

        assert_eq!(view.unavailable_rect(), Some((50.0, 0.0, 50.0, 8.0)));
    }

    #[test]
    fn selection_prop_marks_matching_item_selected() {
        let props = HashMap::from([
            (
                "items".to_string(),
                list_value_raw(vec![map_value_raw(vec![
                    ("id", number_value(10.0)),
                    ("lane", number_value(0.0)),
                    ("start", number_value(4.0)),
                    ("end", number_value(8.0)),
                    ("selected", bool_value(false)),
                ])]),
            ),
            (
                "selection".to_string(),
                list_value_raw(vec![number_value(10.0)]),
            ),
        ]);
        let view = TimelineView::from_props(
            &props,
            Rect {
                row: 0.0,
                col: 0.0,
                width: 32.0,
                height: 8.0,
            },
        );

        assert!(view.item_selected(&view.items[0]));
    }

    #[test]
    fn header_scroll_up_emits_zoom_view_action() {
        let props = HashMap::from([
            ("tool".to_string(), keyword_value("pointer")),
            ("view-start".to_string(), number_value(0.0)),
            ("view-duration".to_string(), number_value(16.0)),
        ]);
        let view = TimelineView::from_props(
            &props,
            Rect {
                row: 0.0,
                col: 0.0,
                width: 32.0,
                height: 8.0,
            },
        );
        let action = view
            .handle_scroll(MouseEventKind::ScrollUp, 10.0, 0.0)
            .expect("zoom action");
        let Value::Map(map) = action else {
            panic!("expected action map");
        };
        assert_eq!(
            map.get("type").map(|value| value.borrow().clone()),
            Some(Value::Keyword("zoom-view".to_string()))
        );
        assert!(matches!(
            map.get("factor").map(|value| value.borrow().clone()),
            Some(Value::Number(factor)) if factor > 1.0
        ));
    }

    /// A press on the lane gutter (a piano key) is a held gesture: the press
    /// names its lane, a glide along the gutter names each lane it reaches,
    /// and the release ends the press on the lane it began on. Gliding off
    /// the gutter over a note must not erase it.
    #[test]
    fn sidebar_press_glides_and_releases_without_erasing_notes() {
        let rect = Rect { row: 0.0, col: 0.0, width: 32.0, height: 8.0 };
        let base = |items: Vec<Value>| {
            HashMap::from([
                ("tool".to_string(), keyword_value("pointer")),
                ("sidebar-width".to_string(), number_value(4.0)),
                ("lane-scroll".to_string(), number_value(10.0)),
                ("lane-height".to_string(), number_value(2.0)),
                ("lanes".to_string(), lanes_value(24)),
                ("view-start".to_string(), number_value(0.0)),
                ("view-duration".to_string(), number_value(28.0)),
                ("items".to_string(), list_value_raw(items)),
            ])
        };
        let probe = TimelineView::from_props(&base(Vec::new()), rect);
        let press_lane = probe.lane_at_row(1.0) as f64;
        let glide_lane = probe.lane_at_row(5.0) as f64;
        assert_ne!(press_lane, glide_lane);
        let note = map_value_raw(vec![
            ("id", number_value(7.0)),
            ("lane", number_value(glide_lane)),
            ("start", number_value(0.0)),
            ("end", number_value(28.0)),
        ]);
        let view = TimelineView::from_props(&base(vec![note]), rect);
        let field = |action: &Value, key: &str| match action {
            Value::Map(map) => map.get(key).map(|value| value.borrow().clone()),
            _ => panic!("expected action map"),
        };

        let press = view.handle_pointer_down(1.0, 1.0).expect("press action");
        assert_eq!(field(&press, "type"), Some(Value::Keyword("set-cursor".to_string())));
        assert_eq!(field(&press, "lane"), Some(Value::Number(press_lane)));
        assert_eq!(field(&press, "sidebar"), Some(Value::Bool(true)));

        let gesture = view.begin_gesture(1.0, 1.0).expect("sidebar gesture");
        let glide = view
            .handle_pointer_drag(1.0, 5.0, Some(&gesture))
            .expect("glide action");
        assert_eq!(field(&glide, "type"), Some(Value::Keyword("drag-sidebar".to_string())));
        assert_eq!(field(&glide, "lane"), Some(Value::Number(glide_lane)));
        assert_eq!(
            view.handle_pointer_drag(20.0, 5.0, Some(&gesture)),
            None,
            "off the gutter, over a note: no erase"
        );

        let release = view
            .handle_pointer_up(20.0, 5.0, Some(&gesture))
            .expect("release action");
        assert_eq!(field(&release, "type"), Some(Value::Keyword("release-sidebar".to_string())));
    }

    #[test]
    fn sidebar_scroll_up_emits_lane_zoom_action() {
        let props = HashMap::from([
            ("tool".to_string(), keyword_value("pointer")),
            ("sidebar-width".to_string(), number_value(4.0)),
            ("lane-scroll".to_string(), number_value(10.0)),
            ("lane-height".to_string(), number_value(2.0)),
            ("lanes".to_string(), lanes_value(24)),
        ]);
        let view = TimelineView::from_props(
            &props,
            Rect {
                row: 0.0,
                col: 0.0,
                width: 32.0,
                height: 8.0,
            },
        );
        let action = view
            .handle_scroll(MouseEventKind::ScrollUp, 1.0, 2.0)
            .expect("lane zoom action");
        let Value::Map(map) = action else {
            panic!("expected action map");
        };
        assert_eq!(
            map.get("type").map(|value| value.borrow().clone()),
            Some(Value::Keyword("zoom-lanes".to_string()))
        );
        assert_eq!(
            map.get("anchor-lane").map(|value| value.borrow().clone()),
            Some(Value::Number(10.5))
        );
        assert!(matches!(
            map.get("factor").map(|value| value.borrow().clone()),
            Some(Value::Number(factor)) if factor > 1.0
        ));
    }

    #[test]
    fn sidebar_header_intersection_scroll_emits_lane_zoom_action() {
        let props = HashMap::from([
            ("tool".to_string(), keyword_value("pointer")),
            ("header-height".to_string(), number_value(1.0)),
            ("sidebar-width".to_string(), number_value(4.0)),
            ("lane-scroll".to_string(), number_value(10.0)),
            ("lane-height".to_string(), number_value(2.0)),
            ("lanes".to_string(), lanes_value(24)),
        ]);
        let view = TimelineView::from_props(
            &props,
            Rect {
                row: 0.0,
                col: 0.0,
                width: 32.0,
                height: 8.0,
            },
        );
        let action = view
            .handle_scroll(MouseEventKind::ScrollUp, 1.0, 0.5)
            .expect("lane zoom action");
        let Value::Map(map) = action else {
            panic!("expected action map");
        };
        assert_eq!(
            map.get("type").map(|value| value.borrow().clone()),
            Some(Value::Keyword("zoom-lanes".to_string()))
        );
    }

    #[test]
    fn sidebar_touchpad_scroll_emits_lane_zoom_action() {
        let props = HashMap::from([
            ("tool".to_string(), keyword_value("pointer")),
            ("sidebar-width".to_string(), number_value(4.0)),
            ("lane-scroll".to_string(), number_value(10.0)),
            ("lane-height".to_string(), number_value(2.0)),
            ("lanes".to_string(), lanes_value(24)),
        ]);
        let view = TimelineView::from_props(
            &props,
            Rect {
                row: 0.0,
                col: 0.0,
                width: 32.0,
                height: 8.0,
            },
        );
        let action = view
            .handle_touchpad_scroll(1.0, 2.0, 0.0, 24.0)
            .expect("lane zoom action");
        let Value::Map(map) = action else {
            panic!("expected action map");
        };
        assert_eq!(
            map.get("type").map(|value| value.borrow().clone()),
            Some(Value::Keyword("zoom-lanes".to_string()))
        );
        assert_eq!(
            map.get("anchor-lane").map(|value| value.borrow().clone()),
            Some(Value::Number(10.5))
        );
    }

    #[test]
    fn sidebar_magnify_emits_lane_zoom_action() {
        let props = HashMap::from([
            ("tool".to_string(), keyword_value("pointer")),
            ("sidebar-width".to_string(), number_value(4.0)),
            ("lane-scroll".to_string(), number_value(10.0)),
            ("lane-height".to_string(), number_value(2.0)),
            ("lanes".to_string(), lanes_value(24)),
        ]);
        let view = TimelineView::from_props(
            &props,
            Rect {
                row: 0.0,
                col: 0.0,
                width: 32.0,
                height: 8.0,
            },
        );
        let action = view
            .handle_magnify(1.0, 2.0, 0.25)
            .expect("lane zoom action");
        let Value::Map(map) = action else {
            panic!("expected action map");
        };
        assert_eq!(
            map.get("type").map(|value| value.borrow().clone()),
            Some(Value::Keyword("zoom-lanes".to_string()))
        );
        assert_eq!(
            map.get("anchor-lane").map(|value| value.borrow().clone()),
            Some(Value::Number(10.5))
        );
    }

    #[test]
    fn bars_beats_time_ruler_formats_header_labels() {
        let props = HashMap::from([
            ("view-start".to_string(), number_value(0.0)),
            ("view-duration".to_string(), number_value(16.0)),
            (
                "time-ruler".to_string(),
                map_value_raw(vec![
                    ("mode", keyword_value("bars-beats")),
                    ("beats-per-bar", number_value(4.0)),
                ]),
            ),
        ]);
        let view = TimelineView::from_props(
            &props,
            Rect {
                row: 0.0,
                col: 0.0,
                width: 129.0,
                height: 8.0,
            },
        );
        let labels: Vec<String> = view
            .time_ruler_labels()
            .into_iter()
            .map(|(_, label)| label)
            .collect();
        assert!(labels.iter().any(|label| label == "1"));
        assert!(labels.iter().any(|label| label == "1.2"));
        assert!(labels.iter().any(|label| label == "1.3"));
        assert!(labels.iter().any(|label| label == "1.4"));
        assert!(labels.iter().any(|label| label == "2"));
    }

    #[test]
    fn header_scroll_zoom_uses_unsnapped_anchor_time() {
        let props = HashMap::from([
            ("tool".to_string(), keyword_value("pointer")),
            ("view-start".to_string(), number_value(0.0)),
            ("view-duration".to_string(), number_value(16.0)),
            ("snap".to_string(), number_value(1.0)),
        ]);
        let view = TimelineView::from_props(
            &props,
            Rect {
                row: 0.0,
                col: 0.0,
                width: 18.0,
                height: 8.0,
            },
        );
        let action = view
            .handle_scroll(MouseEventKind::ScrollUp, 9.5, 0.0)
            .expect("zoom action");
        let Value::Map(map) = action else {
            panic!("expected action map");
        };
        assert!(matches!(
            map.get("anchor-time").map(|value| value.borrow().clone()),
            Some(Value::Number(anchor)) if (anchor.fract()).abs() > f64::EPSILON
        ));
    }

    #[test]
    fn magnify_emits_zoom_view_action_with_pointer_anchor() {
        let props = HashMap::from([
            ("tool".to_string(), keyword_value("pointer")),
            ("view-start".to_string(), number_value(0.0)),
            ("view-duration".to_string(), number_value(16.0)),
            (
                "lanes".to_string(),
                list_value_raw(vec![map_value_raw(vec![
                    ("id", number_value(0.0)),
                    ("label", Value::String("L0".to_string())),
                ])]),
            ),
        ]);
        let view = TimelineView::from_props(
            &props,
            Rect {
                row: 0.0,
                col: 0.0,
                width: 32.0,
                height: 8.0,
            },
        );
        let action = view
            .handle_magnify(10.5, 2.0, 0.2)
            .expect("magnify zoom action");
        let Value::Map(map) = action else {
            panic!("expected action map");
        };
        assert_eq!(
            map.get("type").map(|value| value.borrow().clone()),
            Some(Value::Keyword("zoom-view".to_string()))
        );
        assert!(matches!(
            map.get("factor").map(|value| value.borrow().clone()),
            Some(Value::Number(factor)) if factor > 1.0
        ));
        assert!(matches!(
            map.get("anchor-time").map(|value| value.borrow().clone()),
            Some(Value::Number(anchor)) if anchor > 0.0
        ));
    }

    #[test]
    fn touchpad_scroll_locks_to_dominant_axis() {
        let props = HashMap::from([
            ("tool".to_string(), keyword_value("pointer")),
            ("view-start".to_string(), number_value(4.0)),
            ("view-duration".to_string(), number_value(16.0)),
            ("lane-scroll".to_string(), number_value(8.0)),
            ("lane-height".to_string(), number_value(1.0)),
            ("lanes".to_string(), lanes_value(24)),
        ]);
        let view = TimelineView::from_props(
            &props,
            Rect {
                row: 0.0,
                col: 0.0,
                width: 32.0,
                height: 8.0,
            },
        );
        let action = view
            .handle_touchpad_scroll(10.0, 2.0, 12.0, 8.0)
            .expect("touchpad scroll action");
        let Value::Map(map) = action else {
            panic!("expected action map");
        };
        assert_eq!(
            map.get("type").map(|value| value.borrow().clone()),
            Some(Value::Keyword("scroll-view".to_string()))
        );
        assert!(matches!(
            map.get("delta-time").map(|value| value.borrow().clone()),
            Some(Value::Number(delta)) if delta < 0.0 && delta > -16.0
        ));
        assert_eq!(
            map.get("delta-lanes").map(|value| value.borrow().clone()),
            Some(Value::Number(0.0))
        );

        let action = view
            .handle_touchpad_scroll(10.0, 2.0, 8.0, 12.0)
            .expect("touchpad scroll action");
        let Value::Map(map) = action else {
            panic!("expected action map");
        };
        assert_eq!(
            map.get("delta-time").map(|value| value.borrow().clone()),
            Some(Value::Number(0.0))
        );
        assert!(matches!(
            map.get("delta-lanes").map(|value| value.borrow().clone()),
            Some(Value::Number(delta)) if delta < 0.0 && delta > -8.0
        ));
    }

    #[test]
    fn metal_lane_rect_supports_fractional_clipping() {
        let props = HashMap::from([
            ("view-start".to_string(), number_value(0.0)),
            ("view-duration".to_string(), number_value(16.0)),
            ("lane-scroll".to_string(), number_value(0.25)),
            ("lane-height".to_string(), number_value(2.0)),
            ("lanes".to_string(), lanes_value(8)),
        ]);
        let view = TimelineView::from_props(
            &props,
            Rect {
                row: 0.0,
                col: 0.0,
                width: 32.0,
                height: 8.0,
            },
        );
        let (y, height) = view.metal_lane_rect(0).expect("partially visible top lane");
        assert!(y >= 1.0, "top lane should be clipped to the content top");
        assert!(height < 1.75, "top lane height should be partially clipped");
    }

    #[test]
    fn header_scroll_up_at_zoom_min_emits_no_action() {
        let props = HashMap::from([
            ("tool".to_string(), keyword_value("pointer")),
            ("view-start".to_string(), number_value(0.0)),
            ("view-duration".to_string(), number_value(8.0)),
            ("zoom-min-duration".to_string(), number_value(8.0)),
            ("zoom-max-duration".to_string(), number_value(128.0)),
        ]);
        let view = TimelineView::from_props(
            &props,
            Rect {
                row: 0.0,
                col: 0.0,
                width: 32.0,
                height: 8.0,
            },
        );
        assert!(
            view.handle_scroll(MouseEventKind::ScrollUp, 10.0, 0.0)
                .is_none()
        );
    }

    #[test]
    fn header_scroll_down_at_zoom_max_emits_no_action() {
        let props = HashMap::from([
            ("tool".to_string(), keyword_value("pointer")),
            ("view-start".to_string(), number_value(0.0)),
            ("view-duration".to_string(), number_value(128.0)),
            ("zoom-min-duration".to_string(), number_value(8.0)),
            ("zoom-max-duration".to_string(), number_value(128.0)),
        ]);
        let view = TimelineView::from_props(
            &props,
            Rect {
                row: 0.0,
                col: 0.0,
                width: 32.0,
                height: 8.0,
            },
        );
        assert!(
            view.handle_scroll(MouseEventKind::ScrollDown, 10.0, 0.0)
                .is_none()
        );
    }

    #[test]
    fn lane_scroll_prop_clamps_to_last_full_view() {
        let props = HashMap::from([
            ("view-start".to_string(), number_value(0.0)),
            ("view-duration".to_string(), number_value(16.0)),
            ("header-height".to_string(), number_value(1.0)),
            ("lane-scroll".to_string(), number_value(42.0)),
            ("lane-height".to_string(), number_value(1.0)),
            ("lanes".to_string(), lanes_value(16)),
        ]);
        let view = TimelineView::from_props(
            &props,
            Rect {
                row: 0.0,
                col: 0.0,
                width: 32.0,
                height: 8.0,
            },
        );
        assert_eq!(view.lane_scroll, 9.0);
    }

    #[test]
    fn content_scroll_down_at_lane_bottom_emits_no_action() {
        let props = HashMap::from([
            ("tool".to_string(), keyword_value("pointer")),
            ("view-start".to_string(), number_value(0.0)),
            ("view-duration".to_string(), number_value(16.0)),
            ("header-height".to_string(), number_value(1.0)),
            ("lane-scroll".to_string(), number_value(9.0)),
            ("lane-height".to_string(), number_value(1.0)),
            ("lanes".to_string(), lanes_value(16)),
        ]);
        let view = TimelineView::from_props(
            &props,
            Rect {
                row: 0.0,
                col: 0.0,
                width: 32.0,
                height: 8.0,
            },
        );
        assert!(
            view.handle_scroll(MouseEventKind::ScrollDown, 10.0, 2.0)
                .is_none()
        );
    }

    #[test]
    fn lane_scroll_clamps_to_scroll_viewport_height_when_content_is_taller() {
        let props = HashMap::from([
            ("view-start".to_string(), number_value(0.0)),
            ("view-duration".to_string(), number_value(16.0)),
            ("header-height".to_string(), number_value(2.0)),
            ("lane-scroll".to_string(), number_value(96.0)),
            ("lane-height".to_string(), number_value(0.5)),
            ("scroll-viewport-height".to_string(), number_value(11.5)),
            ("lanes".to_string(), lanes_value(97)),
        ]);
        let view = TimelineView::from_props(
            &props,
            Rect {
                row: 0.0,
                col: 0.0,
                width: 32.0,
                height: 35.0,
            },
        );
        assert_eq!(view.lane_scroll, 78.0);
    }

    #[test]
    fn content_scroll_down_emits_lane_scroll_action() {
        let props = HashMap::from([
            ("tool".to_string(), keyword_value("pointer")),
            ("view-start".to_string(), number_value(0.0)),
            ("view-duration".to_string(), number_value(16.0)),
            ("lane-height".to_string(), number_value(1.0)),
            ("lanes".to_string(), lanes_value(16)),
        ]);
        let view = TimelineView::from_props(
            &props,
            Rect {
                row: 0.0,
                col: 0.0,
                width: 32.0,
                height: 8.0,
            },
        );
        let action = view
            .handle_scroll(MouseEventKind::ScrollDown, 10.0, 2.0)
            .expect("scroll action");
        let Value::Map(map) = action else {
            panic!("expected action map");
        };
        assert_eq!(
            map.get("type").map(|value| value.borrow().clone()),
            Some(Value::Keyword("scroll-view".to_string()))
        );
        assert_eq!(
            map.get("delta-time").map(|value| value.borrow().clone()),
            Some(Value::Number(0.0))
        );
        assert_eq!(
            map.get("delta-lanes").map(|value| value.borrow().clone()),
            Some(Value::Number(1.0))
        );
        assert_eq!(
            map.get("lane-scroll").map(|value| value.borrow().clone()),
            Some(Value::Number(1.0))
        );
    }

    #[test]
    fn content_scroll_right_emits_time_scroll_action() {
        let props = HashMap::from([
            ("tool".to_string(), keyword_value("pointer")),
            ("view-start".to_string(), number_value(0.0)),
            ("view-duration".to_string(), number_value(16.0)),
            (
                "lanes".to_string(),
                list_value_raw(vec![map_value_raw(vec![
                    ("id", number_value(0.0)),
                    ("label", Value::String("L0".to_string())),
                ])]),
            ),
        ]);
        let view = TimelineView::from_props(
            &props,
            Rect {
                row: 0.0,
                col: 0.0,
                width: 32.0,
                height: 8.0,
            },
        );
        let action = view
            .handle_scroll(MouseEventKind::ScrollRight, 10.0, 2.0)
            .expect("time scroll action");
        let Value::Map(map) = action else {
            panic!("expected action map");
        };
        assert_eq!(
            map.get("type").map(|value| value.borrow().clone()),
            Some(Value::Keyword("scroll-view".to_string()))
        );
        assert_eq!(
            map.get("delta-lanes").map(|value| value.borrow().clone()),
            Some(Value::Number(0.0))
        );
        assert!(matches!(
            map.get("delta-time").map(|value| value.borrow().clone()),
            Some(Value::Number(delta)) if delta > 0.0
        ));
    }

    #[test]
    fn content_scroll_left_at_zero_emits_no_action() {
        let props = HashMap::from([
            ("tool".to_string(), keyword_value("pointer")),
            ("view-start".to_string(), number_value(0.0)),
            ("view-duration".to_string(), number_value(16.0)),
            (
                "lanes".to_string(),
                list_value_raw(vec![map_value_raw(vec![
                    ("id", number_value(0.0)),
                    ("label", Value::String("L0".to_string())),
                ])]),
            ),
        ]);
        let view = TimelineView::from_props(
            &props,
            Rect {
                row: 0.0,
                col: 0.0,
                width: 32.0,
                height: 8.0,
            },
        );
        assert!(
            view.handle_scroll(MouseEventKind::ScrollLeft, 10.0, 2.0)
                .is_none(),
            "scrolling past time zero should not emit a no-op action"
        );
    }

    #[test]
    fn draw_pointer_up_emits_finish_create_item_action() {
        let props = HashMap::from([
            ("tool".to_string(), keyword_value("draw")),
            ("view-start".to_string(), number_value(0.0)),
            ("view-duration".to_string(), number_value(16.0)),
            ("snap".to_string(), number_value(1.0)),
            (
                "lanes".to_string(),
                list_value_raw(vec![map_value_raw(vec![
                    ("id", number_value(0.0)),
                    ("label", Value::String("L0".to_string())),
                ])]),
            ),
        ]);
        let view = TimelineView::from_props(
            &props,
            Rect {
                row: 0.0,
                col: 0.0,
                width: 32.0,
                height: 8.0,
            },
        );
        let gesture = view.begin_gesture(6.0, 2.0).expect("gesture");
        let action = view
            .handle_pointer_up(12.0, 2.0, Some(&gesture))
            .expect("finish action");
        let Value::Map(map) = action else {
            panic!("expected action map");
        };
        assert_eq!(
            map.get("type").map(|value| value.borrow().clone()),
            Some(Value::Keyword("finish-create-item".to_string()))
        );
    }

    #[test]
    fn background_click_finishes_as_clear_selection() {
        let props = HashMap::from([
            ("tool".to_string(), keyword_value("pointer")),
            ("view-start".to_string(), number_value(0.0)),
            ("view-duration".to_string(), number_value(16.0)),
            ("snap".to_string(), number_value(1.0)),
            (
                "lanes".to_string(),
                list_value_raw(vec![map_value_raw(vec![
                    ("id", number_value(0.0)),
                    ("label", Value::String("L0".to_string())),
                ])]),
            ),
        ]);
        let view = TimelineView::from_props(
            &props,
            Rect {
                row: 0.0,
                col: 0.0,
                width: 32.0,
                height: 8.0,
            },
        );
        let gesture = view.begin_gesture(10.0, 2.0).expect("gesture");
        let action = view
            .handle_pointer_up(10.0, 2.0, Some(&gesture))
            .expect("clear action");
        let Value::Map(map) = action else {
            panic!("expected action map");
        };
        assert_eq!(
            map.get("type").map(|value| value.borrow().clone()),
            Some(Value::Keyword("clear-selection".to_string()))
        );
    }

    #[test]
    fn right_arrow_emits_nudge_selection_action() {
        let props = HashMap::from([
            (
                "items".to_string(),
                list_value_raw(vec![map_value_raw(vec![
                    ("id", number_value(10.0)),
                    ("lane", number_value(0.0)),
                    ("start", number_value(4.0)),
                    ("end", number_value(8.0)),
                    ("selected", bool_value(true)),
                ])]),
            ),
            ("snap".to_string(), number_value(1.0)),
            ("view-start".to_string(), number_value(0.0)),
            ("view-duration".to_string(), number_value(16.0)),
        ]);
        let view = TimelineView::from_props(
            &props,
            Rect {
                row: 0.0,
                col: 0.0,
                width: 32.0,
                height: 8.0,
            },
        );
        let action = view
            .handle_key(WidgetKeyEvent {
                code: KeyCode::Right,
                modifiers: KeyModifiers::NONE,
            })
            .expect("nudge action");
        let Value::Map(map) = action else {
            panic!("expected action map");
        };
        assert_eq!(
            map.get("type").map(|value| value.borrow().clone()),
            Some(Value::Keyword("nudge-selection".to_string()))
        );
    }

    #[test]
    fn arrow_nudge_follows_zoomed_drawn_grid_step() {
        let make_view = |view_duration: f64| {
            let props = HashMap::from([
                (
                    "items".to_string(),
                    list_value_raw(vec![map_value_raw(vec![
                        ("id", number_value(10.0)),
                        ("lane", number_value(0.0)),
                        ("start", number_value(4.0)),
                        ("end", number_value(5.0)),
                        ("selected", bool_value(true)),
                    ])]),
                ),
                ("snap".to_string(), number_value(1.0)),
                ("grid-subdivide".to_string(), number_value(4.0)),
                ("snap-subdivide".to_string(), number_value(2.0)),
                ("view-start".to_string(), number_value(0.0)),
                ("view-duration".to_string(), number_value(view_duration)),
                (
                    "time-ruler".to_string(),
                    map_value_raw(vec![
                        ("mode", keyword_value("bars-beats")),
                        ("beats-per-bar", number_value(4.0)),
                    ]),
                ),
            ]);
            TimelineView::from_props(
                &props,
                Rect {
                    row: 0.0,
                    col: 0.0,
                    width: 128.0,
                    height: 8.0,
                },
            )
        };
        let delta_of = |view: &TimelineView, code: KeyCode, modifiers: KeyModifiers| -> f64 {
            let action = view
                .handle_key(WidgetKeyEvent { code, modifiers })
                .expect("nudge action");
            let Value::Map(map) = action else {
                panic!("expected action map");
            };
            as_number(&map.get("delta-time").unwrap().borrow()).unwrap()
        };

        // 128 cols / 16 beats -> readable 1.0, drawn grid = 0.25.
        let zoomed_in = make_view(16.0);
        assert_eq!(delta_of(&zoomed_in, KeyCode::Right, KeyModifiers::NONE), 0.25);
        assert_eq!(delta_of(&zoomed_in, KeyCode::Left, KeyModifiers::NONE), -0.25);
        assert_eq!(delta_of(&zoomed_in, KeyCode::Right, KeyModifiers::SHIFT), 1.0);

        // 128 cols / 64 beats -> readable 4.0, drawn grid = 1.0.
        let zoomed_out = make_view(64.0);
        assert_eq!(delta_of(&zoomed_out, KeyCode::Right, KeyModifiers::NONE), 1.0);
        assert_eq!(delta_of(&zoomed_out, KeyCode::Left, KeyModifiers::NONE), -1.0);
        assert_eq!(delta_of(&zoomed_out, KeyCode::Right, KeyModifiers::SHIFT), 4.0);
    }

    #[test]
    fn resizing_one_of_multiple_selected_notes_preserves_multi_selection() {
        let props = HashMap::from([
            ("tool".to_string(), keyword_value("pointer")),
            (
                "lanes".to_string(),
                list_value_raw(vec![map_value_raw(vec![
                    ("id", number_value(0.0)),
                    ("label", Value::String("C4".to_string())),
                ])]),
            ),
            (
                "items".to_string(),
                list_value_raw(vec![
                    map_value_raw(vec![
                        ("id", number_value(1.0)),
                        ("lane", number_value(0.0)),
                        ("start", number_value(2.0)),
                        ("end", number_value(4.0)),
                        ("selected", bool_value(true)),
                    ]),
                    map_value_raw(vec![
                        ("id", number_value(2.0)),
                        ("lane", number_value(0.0)),
                        ("start", number_value(6.0)),
                        ("end", number_value(8.0)),
                        ("selected", bool_value(true)),
                    ]),
                ]),
            ),
            ("view-start".to_string(), number_value(0.0)),
            ("view-duration".to_string(), number_value(16.0)),
        ]);
        let view = TimelineView::from_props(
            &props,
            Rect {
                row: 0.0,
                col: 0.0,
                width: 128.0,
                height: 8.0,
            },
        );
        // Pressing on the resize edge of selected note 1 (end = beat 4 -> col 32)
        // must NOT replace the multi-selection with [1].
        let down = view
            .handle_pointer_down(32.0, 2.0)
            .expect("pointer down action");
        let Value::Map(down_map) = down else {
            panic!("expected action map");
        };
        assert_eq!(
            down_map.get("type").map(|v| v.borrow().clone()),
            Some(Value::Keyword("set-cursor".to_string()))
        );
        // Resize gesture captures both selected ids and finishing does not narrow selection.
        let resize_gesture = view.begin_gesture(32.0, 2.0).expect("resize gesture");
        let up = view
            .handle_pointer_up(32.0, 2.0, Some(&resize_gesture))
            .expect("finish resize");
        let Value::Map(up_map) = up else {
            panic!("expected action map");
        };
        assert_eq!(
            up_map.get("type").map(|v| v.borrow().clone()),
            Some(Value::Keyword("finish-resize-items".to_string()))
        );

        // Plain click without dragging on a multi-selected note body narrows selection on release.
        let body_down = view
            .handle_pointer_down(20.0, 2.0)
            .expect("body down action");
        let Value::Map(body_down_map) = body_down else {
            panic!("expected action map");
        };
        assert_eq!(
            body_down_map.get("type").map(|v| v.borrow().clone()),
            Some(Value::Keyword("set-cursor".to_string()))
        );
        let move_gesture = view.begin_gesture(20.0, 2.0).expect("move gesture");
        let body_up = view
            .handle_pointer_up(20.0, 2.0, Some(&move_gesture))
            .expect("click narrows selection");
        let Value::Map(body_up_map) = body_up else {
            panic!("expected action map");
        };
        assert_eq!(
            body_up_map.get("type").map(|v| v.borrow().clone()),
            Some(Value::Keyword("select".to_string()))
        );
    }

    #[test]
    fn ruler_draws_tall_ticks_for_every_numbered_label() {
        let props = HashMap::from([
            ("header-height".to_string(), number_value(2.0)),
            ("sidebar-width".to_string(), number_value(0.0)),
            ("view-start".to_string(), number_value(0.0)),
            ("view-duration".to_string(), number_value(16.0)),
            ("grid-subdivide".to_string(), number_value(4.0)),
            ("content-length".to_string(), number_value(16.0)),
            (
                "time-ruler".to_string(),
                map_value_raw(vec![
                    ("mode", keyword_value("bars-beats")),
                    ("beats-per-bar", number_value(4.0)),
                ]),
            ),
        ]);
        let node = LayoutNode {
            widget_id: 99,
            stable_widget_id: None,
            subtree_root_id: None,
            parent_subtree_root_id: None,
            stable_key: None,
            widget_type: "timeline".to_string(),
            rect: Rect {
                row: 0.0,
                col: 0.0,
                width: 96.0,
                height: 10.0,
            },
            props,
            children: Vec::new(),
            focusable: false,
            animation: crate::layout::LayoutAnimationHints::default(),
        };
        let viewport = WidgetViewport {
            cell_w: 8.0,
            cell_h: 16.0,
            vp_w: 1200.0,
            vp_h: 600.0,
            time_seconds: 0.0,
            focused_widget_id: None,
            focused_branch: false,
            overlay_viewport_bottom: 30.0,
            scroll_top: 0.0,
            scroll_left: 0.0,
            inherited_hover: false,
        };
        let view = TimelineView::from_node(&node);
        let labels = view.metal_time_ruler_labels();
        // At 96 cols / 16 beats (6 cols/beat), beat labels like "1.3" appear alongside bars.
        let beat_label = labels
            .iter()
            .find(|(_, text)| text.contains('.'))
            .expect("expected a numbered beat label like 1.2 or 1.3");
        let prims = TIMELINE_WIDGET.build_primitives("timeline", &node, viewport);
        let ruler_ticks: Vec<&GpuQuadPrimitive> = prims
            .iter()
            .filter_map(|p| match p {
                GpuPrimitive::Quad(q) if q.y < 2.0 && q.width < 0.5 && q.height > 0.05 => Some(q),
                _ => None,
            })
            .collect();
        let (expected_x, _) = viewport.snap_vline(beat_label.0, 1.0);
        let beat_tick = ruler_ticks
            .iter()
            .find(|q| (q.x - expected_x).abs() < 0.02)
            .expect("tick at numbered beat label");
        let bar_x = viewport.snap_vline(labels[0].0, 1.0).0;
        let bar_tick = ruler_ticks
            .iter()
            .find(|q| (q.x - bar_x).abs() < 0.02)
            .expect("tick at bar label");
        assert!(
            (beat_tick.height - bar_tick.height).abs() < 1e-5,
            "numbered beat tick height ({}) should match bar tick height ({})",
            beat_tick.height,
            bar_tick.height
        );
        assert_eq!(beat_tick.color, bar_tick.color);
        // Unlabelled subdivision ticks remain shorter.
        let short_tick = ruler_ticks
            .iter()
            .find(|q| q.height < bar_tick.height * 0.5)
            .expect("expected shorter unlabelled subdivision ticks");
        assert!(short_tick.height < beat_tick.height * 0.5);
    }

    #[test]
    fn selection_stretch_markers_appear_for_multi_select_and_emit_stretch_actions() {
        let props = HashMap::from([
            ("tool".to_string(), keyword_value("pointer")),
            ("header-height".to_string(), number_value(2.9)),
            ("header-bottom-gutter".to_string(), number_value(0.9)),
            ("selection-stretch".to_string(), bool_value(true)),
            ("view-start".to_string(), number_value(0.0)),
            ("view-duration".to_string(), number_value(16.0)),
            ("resize-snap".to_string(), keyword_value("grid")),
            (
                "time-ruler".to_string(),
                map_value_raw(vec![
                    ("mode", keyword_value("bars-beats")),
                    ("beats-per-bar", number_value(4.0)),
                ]),
            ),
            (
                "items".to_string(),
                list_value_raw(vec![
                    map_value_raw(vec![
                        ("id", number_value(1.0)),
                        ("lane", number_value(0.0)),
                        ("start", number_value(2.0)),
                        ("end", number_value(3.0)),
                        ("selected", bool_value(true)),
                    ]),
                    map_value_raw(vec![
                        ("id", number_value(2.0)),
                        ("lane", number_value(0.0)),
                        ("start", number_value(4.0)),
                        ("end", number_value(5.0)),
                        ("selected", bool_value(true)),
                    ]),
                    map_value_raw(vec![
                        ("id", number_value(3.0)),
                        ("lane", number_value(0.0)),
                        ("start", number_value(6.0)),
                        ("end", number_value(7.0)),
                        ("selected", bool_value(true)),
                    ]),
                ]),
            ),
        ]);
        // 128 cols / 16 beats -> 8 cols/beat, grid_step = 1.0 beat.
        let view = TimelineView::from_props(
            &props,
            Rect {
                row: 0.0,
                col: 0.0,
                width: 128.0,
                height: 10.0,
            },
        );
        // Strip spans rows [2.0, 2.9); markers sit at min_start=2.0 (col 16) and max_start=6.0 (col 48).
        let span = view.selection_stretch_span().expect("stretch span");
        assert_eq!(span.bar_start, 2.0);
        assert_eq!(span.bar_end, 7.0);
        assert_eq!(span.left_marker, 2.0);
        assert_eq!(span.right_marker, 6.0);

        assert!(matches!(
            view.hit_test(16.0, 2.4),
            Some(HitRegion::StretchMarker { edge: HoverEdge::Start })
        ));
        assert!(matches!(
            view.hit_test(48.0, 2.4),
            Some(HitRegion::StretchMarker { edge: HoverEdge::End })
        ));
        // Grabbing a stretch marker must NOT clear selection.
        assert!(view.handle_pointer_down(48.0, 2.4).is_none());

        // Drag right marker from beat 6.0 (col 48) to beat 10.0 (col 80) -> anchor 2.0, scale = 2.0.
        let right_gesture = view.begin_gesture(48.0, 2.4).expect("stretch right gesture");
        let action = view
            .handle_pointer_drag(80.0, 2.4, Some(&right_gesture))
            .expect("stretch action");
        let Value::Map(map) = action else {
            panic!("expected action map");
        };
        assert_eq!(
            map.get("type").map(|v| v.borrow().clone()),
            Some(Value::Keyword("stretch-items".to_string()))
        );
        assert_eq!(
            map.get("anchor").map(|v| v.borrow().clone()),
            Some(Value::Number(2.0))
        );
        assert_eq!(
            map.get("scale").map(|v| v.borrow().clone()),
            Some(Value::Number(2.0))
        );
        let finish = view
            .handle_pointer_up(80.0, 2.4, Some(&right_gesture))
            .expect("finish stretch");
        let Value::Map(finish_map) = finish else {
            panic!("expected action map");
        };
        assert_eq!(
            finish_map.get("type").map(|v| v.borrow().clone()),
            Some(Value::Keyword("finish-stretch-items".to_string()))
        );

        // Drag left marker from beat 2.0 (col 16) to beat 4.0 (col 32) -> anchor 6.0, scale = 0.5.
        let left_gesture = view.begin_gesture(16.0, 2.4).expect("stretch left gesture");
        let action = view
            .handle_pointer_drag(32.0, 2.4, Some(&left_gesture))
            .expect("stretch left action");
        let Value::Map(map) = action else {
            panic!("expected action map");
        };
        assert_eq!(
            map.get("anchor").map(|v| v.borrow().clone()),
            Some(Value::Number(6.0))
        );
        assert_eq!(
            map.get("scale").map(|v| v.borrow().clone()),
            Some(Value::Number(0.5))
        );
    }

    #[test]
    fn cursor_blink_pulses_between_base_color_and_white_without_disappearing() {
        let mut props = HashMap::from([
            ("header-height".to_string(), number_value(2.0)),
            ("sidebar-width".to_string(), number_value(0.0)),
            ("view-start".to_string(), number_value(0.0)),
            ("view-duration".to_string(), number_value(16.0)),
            ("cursor-time".to_string(), number_value(4.0)),
            ("cursor-blink".to_string(), bool_value(true)),
            ("cursor-marker-width-scale".to_string(), number_value(1.5)),
        ]);
        let make_node = |props: HashMap<String, Value>| LayoutNode {
            widget_id: 777,
            stable_widget_id: None,
            subtree_root_id: None,
            parent_subtree_root_id: None,
            stable_key: None,
            widget_type: "timeline".to_string(),
            rect: Rect {
                row: 0.0,
                col: 0.0,
                width: 64.0,
                height: 10.0,
            },
            props,
            children: Vec::new(),
            focusable: false,
            animation: crate::layout::LayoutAnimationHints::default(),
        };
        let make_vp = |t: f32| WidgetViewport {
            cell_w: 8.0,
            cell_h: 16.0,
            vp_w: 800.0,
            vp_h: 600.0,
            time_seconds: t,
            focused_widget_id: None,
            focused_branch: false,
            overlay_viewport_bottom: 30.0,
            scroll_top: 0.0,
            scroll_left: 0.0,
            inherited_hover: false,
        };
        let cursor_marker = |prims: &[GpuPrimitive]| {
            prims.iter().find_map(|p| match p {
                GpuPrimitive::WidgetInstance {
                    widget_type,
                    instance,
                    ..
                } if widget_type == "timeline-cursor-marker" => {
                    Some((instance.uniform_a[2], instance.color_a))
                }
                _ => None,
            })
        };
        let cursor_line_color = |prims: &[GpuPrimitive], expected_x: f32| {
            prims.iter().rev().find_map(|p| match p {
                GpuPrimitive::Quad(q)
                    if (q.width - 0.125).abs() < 0.01
                        && q.height > 1.0
                        && ((q.x + q.width * 0.5) - expected_x).abs() < 0.1 =>
                {
                    Some(q.color)
                }
                _ => None,
            })
        };
        let base = theme::CURSOR();
        let approx_eq = |a: [f32; 4], b: [f32; 4]| {
            (0..4).all(|i| (a[i] - b[i]).abs() < 1e-3)
        };

        let node = make_node(props.clone());
        assert!(TIMELINE_WIDGET.wants_animation_frames(&node));

        // t = 0.0 -> starts at base color (bright blue), widened 12px triangle.
        let p_start = TIMELINE_WIDGET.build_primitives("timeline", &node, make_vp(0.0));
        let (w0, c0) = cursor_marker(&p_start).expect("marker at start");
        assert_eq!(w0, 12.0);
        assert!(approx_eq(c0, base.to_rgba()));
        assert!(approx_eq(
            cursor_line_color(&p_start, 16.0).expect("line at start").to_rgba(),
            base.to_rgba()
        ));

        // t = period / 4 -> halfway blend between base color and white.
        let p_mid = TIMELINE_WIDGET.build_primitives(
            "timeline",
            &node,
            make_vp(CURSOR_BLINK_PERIOD_SECS * 0.25),
        );
        let mid_expected = [
            base.r + (1.0 - base.r) * 0.5,
            base.g + (1.0 - base.g) * 0.5,
            base.b + (1.0 - base.b) * 0.5,
            base.a,
        ];
        assert!(approx_eq(
            cursor_line_color(&p_mid, 16.0).expect("line at quarter").to_rgba(),
            mid_expected
        ));

        // t = period / 2 -> reaches pure white (never disappears).
        let p_white = TIMELINE_WIDGET.build_primitives(
            "timeline",
            &node,
            make_vp(CURSOR_BLINK_PERIOD_SECS * 0.5),
        );
        let white = [1.0, 1.0, 1.0, base.a];
        assert!(approx_eq(cursor_marker(&p_white).expect("marker at half").1, white));
        assert!(approx_eq(
            cursor_line_color(&p_white, 16.0).expect("line at half").to_rgba(),
            white
        ));

        // t = period -> returns smoothly to base color.
        let p_back = TIMELINE_WIDGET.build_primitives(
            "timeline",
            &node,
            make_vp(CURSOR_BLINK_PERIOD_SECS),
        );
        assert!(approx_eq(
            cursor_line_color(&p_back, 16.0).expect("line at full").to_rgba(),
            base.to_rgba()
        ));

        // Moving the cursor at peak white resets phase immediately back to base color.
        props.insert("cursor-time".to_string(), number_value(8.0));
        let moved_node = make_node(props);
        let p_moved = TIMELINE_WIDGET.build_primitives(
            "timeline",
            &moved_node,
            make_vp(CURSOR_BLINK_PERIOD_SECS * 0.5),
        );
        assert!(approx_eq(
            cursor_line_color(&p_moved, 32.0).expect("line after move").to_rgba(),
            base.to_rgba()
        ));

        // Past the blink window an idle cursor rests on its base color, even
        // mid-period where it would otherwise be white.
        let p_idle = TIMELINE_WIDGET.build_primitives(
            "timeline",
            &moved_node,
            make_vp(CURSOR_BLINK_PERIOD_SECS * (CURSOR_BLINK_PERIODS + 1.0)),
        );
        assert!(approx_eq(
            cursor_line_color(&p_idle, 32.0).expect("line when idle").to_rgba(),
            base.to_rgba()
        ));
    }

    #[test]
    fn move_action_clamps_group_start_at_zero() {
        let props = HashMap::from([
            ("tool".to_string(), keyword_value("pointer")),
            (
                "lanes".to_string(),
                list_value_raw(vec![map_value_raw(vec![
                    ("id", number_value(0.0)),
                    ("label", Value::String("L0".to_string())),
                ])]),
            ),
            (
                "items".to_string(),
                list_value_raw(vec![
                    map_value_raw(vec![
                        ("id", number_value(10.0)),
                        ("lane", number_value(0.0)),
                        ("start", number_value(1.0)),
                        ("end", number_value(4.0)),
                        ("selected", bool_value(true)),
                    ]),
                    map_value_raw(vec![
                        ("id", number_value(11.0)),
                        ("lane", number_value(0.0)),
                        ("start", number_value(5.0)),
                        ("end", number_value(8.0)),
                        ("selected", bool_value(true)),
                    ]),
                ]),
            ),
            ("view-start".to_string(), number_value(0.0)),
            ("view-duration".to_string(), number_value(16.0)),
            ("snap".to_string(), number_value(1.0)),
        ]);
        let view = TimelineView::from_props(
            &props,
            Rect {
                row: 0.0,
                col: 0.0,
                width: 32.0,
                height: 8.0,
            },
        );
        let gesture = map_value_raw(vec![
            ("kind", keyword_value("move")),
            (
                "ids",
                list_value_raw(vec![number_value(10.0), number_value(11.0)]),
            ),
            ("anchor-id", number_value(10.0)),
            ("time-offset", number_value(3.0)),
            ("lane-offset", number_value(0.0)),
        ]);
        let action = view
            .handle_pointer_drag(0.0, 2.0, Some(&gesture))
            .expect("move action");
        let Value::Map(map) = action else {
            panic!("expected action map");
        };
        assert_eq!(
            map.get("start").map(|value| value.borrow().clone()),
            Some(Value::Number(0.0))
        );
    }

    #[test]
    fn left_nudge_clamps_at_zero() {
        let props = HashMap::from([
            (
                "items".to_string(),
                list_value_raw(vec![map_value_raw(vec![
                    ("id", number_value(10.0)),
                    ("lane", number_value(0.0)),
                    ("start", number_value(0.0)),
                    ("end", number_value(3.0)),
                    ("selected", bool_value(true)),
                ])]),
            ),
            ("snap".to_string(), number_value(1.0)),
            ("view-start".to_string(), number_value(0.0)),
            ("view-duration".to_string(), number_value(16.0)),
        ]);
        let view = TimelineView::from_props(
            &props,
            Rect {
                row: 0.0,
                col: 0.0,
                width: 32.0,
                height: 8.0,
            },
        );
        let action = view
            .handle_key(WidgetKeyEvent {
                code: KeyCode::Left,
                modifiers: KeyModifiers::NONE,
            })
            .expect("nudge action");
        let Value::Map(map) = action else {
            panic!("expected action map");
        };
        assert_eq!(
            map.get("delta-time").map(|value| value.borrow().clone()),
            Some(Value::Number(0.0))
        );
    }

    #[test]
    fn playhead_time_maps_to_visible_column() {
        let props = HashMap::from([
            ("view-start".to_string(), number_value(0.0)),
            ("view-duration".to_string(), number_value(16.0)),
            ("playhead-time".to_string(), number_value(8.0)),
        ]);
        let view = TimelineView::from_props(
            &props,
            Rect {
                row: 0.0,
                col: 0.0,
                width: 17.0,
                height: 8.0,
            },
        );
        assert_eq!(view.playhead_col(), Some(8));
    }

    #[test]
    fn snapped_item_start_matches_grid_column() {
        let props = HashMap::from([
            (
                "items".to_string(),
                list_value_raw(vec![map_value_raw(vec![
                    ("id", number_value(10.0)),
                    ("lane", number_value(0.0)),
                    ("start", number_value(8.0)),
                    ("end", number_value(12.0)),
                    ("selected", bool_value(false)),
                ])]),
            ),
            ("view-start".to_string(), number_value(0.0)),
            ("view-duration".to_string(), number_value(16.0)),
        ]);
        let view = TimelineView::from_props(
            &props,
            Rect {
                row: 0.0,
                col: 0.0,
                width: 17.0,
                height: 8.0,
            },
        );
        let grid_col = view
            .grid_columns()
            .into_iter()
            .find_map(|(col, _)| (col == 8).then_some(col))
            .expect("grid line at beat 8");
        let item = view.items.first().expect("item");
        let rect = view.item_rect(item).expect("item rect");
        assert_eq!(rect.col.round() as u16, grid_col);
    }
    // ── Clip anatomy (docs/arrangement-region-editing-spec.md 3.1) ─────────

    /// One 8-beat item over a 16-beat view in a 20-row-tall lane, optionally
    /// with a title bar.
    fn title_bar_view(title_bar_height: Option<f64>) -> TimelineView {
        let mut props = HashMap::from([
            (
                "items".to_string(),
                list_value_raw(vec![map_value_raw(vec![
                    ("id", number_value(1.0)),
                    ("lane", number_value(0.0)),
                    ("start", number_value(4.0)),
                    ("end", number_value(12.0)),
                ])]),
            ),
            ("view-start".to_string(), number_value(0.0)),
            ("view-duration".to_string(), number_value(16.0)),
            ("header-height".to_string(), number_value(0.0)),
        ]);
        if let Some(height) = title_bar_height {
            props.insert("title-bar-height".to_string(), number_value(height));
        }
        TimelineView::from_props(
            &props,
            Rect {
                row: 0.0,
                col: 0.0,
                width: 16.0,
                height: 8.0,
            },
        )
    }

    fn hit_name(view: &TimelineView, col: f32, row: f32) -> &'static str {
        match view.hit_test(col, row) {
            Some(HitRegion::ItemTitleBar { .. }) => "title-bar",
            Some(HitRegion::ItemEdgeStart { .. }) => "edge-start",
            Some(HitRegion::ItemEdgeEnd { .. }) => "edge-end",
            Some(HitRegion::ItemBody { .. }) => "body",
            Some(HitRegion::Background { .. }) => "background",
            Some(HitRegion::Header) => "header",
            Some(HitRegion::Sidebar { .. }) => "sidebar",
            Some(HitRegion::ContentLengthEnd) => "content-length-end",
            Some(HitRegion::ContentLengthStart) => "content-length-start",
            Some(HitRegion::LoopBrace(_)) => "loop-brace",
            Some(HitRegion::StretchMarker { .. }) => "stretch-marker",
            None => "none",
        }
    }

    /// With no title bar (the piano-roll default) the item is exactly what it
    /// has always been: an end handle spanning the full height and body
    /// everywhere else, with no start handle anywhere.
    /// `:magnify-sensitivity` scales one pinch event's zoom factor.
    #[test]
    fn magnify_sensitivity_scales_a_pinch() {
        let factor = |sensitivity: Option<f64>| {
            let mut props = HashMap::from([
                ("view-start".to_string(), number_value(0.0)),
                ("view-duration".to_string(), number_value(16.0)),
                ("header-height".to_string(), number_value(0.0)),
            ]);
            if let Some(sensitivity) = sensitivity {
                props.insert("magnify-sensitivity".to_string(), number_value(sensitivity));
            }
            let view = TimelineView::from_props(&props, Rect { row: 0.0, col: 0.0, width: 16.0, height: 8.0 });
            let action = view.handle_magnify(8.0, 4.0, 0.05).expect("a zoom");
            get_map(&action).unwrap().get("factor").and_then(as_number).unwrap()
        };
        assert!((factor(None) - 2f64.powf(0.05)).abs() < 1e-9, "stock rate");
        assert!((factor(Some(8.0)) - 2f64.powf(0.4)).abs() < 1e-9, "eight times the zoom per event");
    }

    /// A host's multi-selection (`:selected` items) joins the bound
    /// `:selected-id`, so a title-bar drag carries every selected clip.
    #[test]
    fn a_title_bar_drag_carries_every_selected_item() {
        let props = HashMap::from([
            (
                "items".to_string(),
                list_value_raw(vec![
                    map_value_raw(vec![
                        ("id", number_value(1.0)),
                        ("start", number_value(0.0)),
                        ("end", number_value(4.0)),
                        ("selected", bool_value(true)),
                    ]),
                    map_value_raw(vec![
                        ("id", number_value(2.0)),
                        ("start", number_value(8.0)),
                        ("end", number_value(12.0)),
                        ("selected", bool_value(true)),
                    ]),
                ]),
            ),
            ("selected-id".to_string(), number_value(2.0)),
            ("view-start".to_string(), number_value(0.0)),
            ("view-duration".to_string(), number_value(16.0)),
            ("header-height".to_string(), number_value(0.0)),
            ("title-bar-height".to_string(), number_value(2.0)),
        ]);
        let view = TimelineView::from_props(&props, Rect { row: 0.0, col: 0.0, width: 16.0, height: 8.0 });
        let gesture = view.begin_gesture(10.0, 1.0).expect("a move");
        let ids = get_map(&gesture).unwrap().get("ids").cloned().unwrap();
        let Value::List(ids) = ids else { panic!("ids list") };
        let mut ids: Vec<f64> = ids.iter().filter_map(|id| as_number(&id.borrow())).collect();
        ids.sort_by(f64::total_cmp);
        assert_eq!(ids, vec![1.0, 2.0]);
        assert!(view.shift_toggle_target(10.0, 1.0).is_some(), "a title bar toggles");
        assert!(view.shift_toggle_target(10.0, 5.0).is_none(), "a body does not");
    }

    #[test]
    fn hit_test_without_a_title_bar_is_unchanged() {
        let view = title_bar_view(None);
        // Item spans cols 4..12 (1 cell per beat).
        for row in [0.1_f32, 4.0, 7.9] {
            assert_eq!(hit_name(&view, 4.2, row), "body", "row {row}");
            assert_eq!(hit_name(&view, 8.0, row), "body", "row {row}");
            assert_eq!(hit_name(&view, 11.8, row), "edge-end", "row {row}");
            // The start edge is a title-bar-only affordance.
            assert_eq!(hit_name(&view, 3.5, row), "background", "row {row}");
        }
    }

    /// With a title bar the handles and the move zone live on the bar only;
    /// everything below it is body (the region-selection surface).
    #[test]
    fn hit_test_splits_the_item_at_the_title_bar() {
        let view = title_bar_view(Some(2.0));
        // Bar rows [0, 2): start handle, middle, end handle.
        for row in [0.1_f32, 1.9] {
            assert_eq!(hit_name(&view, 3.5, row), "edge-start", "row {row}");
            assert_eq!(hit_name(&view, 4.2, row), "edge-start", "row {row}");
            assert_eq!(hit_name(&view, 8.0, row), "title-bar", "row {row}");
            assert_eq!(hit_name(&view, 11.8, row), "edge-end", "row {row}");
        }
        // Body rows [2, 8): no handles at all, including at both edges.
        for row in [2.1_f32, 5.0, 7.9] {
            assert_eq!(hit_name(&view, 4.2, row), "body", "row {row}");
            assert_eq!(hit_name(&view, 8.0, row), "body", "row {row}");
            assert_eq!(hit_name(&view, 11.8, row), "body", "row {row}");
            assert_eq!(hit_name(&view, 3.5, row), "background", "row {row}");
        }
    }

    /// Bar-less notes devote at most 20% of their interior (capped at 2.0
    /// cells) to the end resize handle, while title-barred clips tighten to
    /// 1.25 cells on the title bar.
    #[test]
    fn hit_test_without_a_title_bar_caps_interior_grip_at_twenty_percent() {
        let view = title_bar_view(None);
        // 8-cell note spanning cols 4..12 -> handle_width = 8 * 0.20 = 1.6 (cols 10.4..12).
        assert_eq!(hit_name(&view, 10.3, 4.0), "body");
        assert_eq!(hit_name(&view, 10.5, 4.0), "edge-end");
        assert_eq!(hit_name(&view, 12.5, 4.0), "edge-end");
        // The title-barred variant of the same item tightens to 1.25 cells.
        let clip_view = title_bar_view(Some(2.0));
        assert_eq!(hit_name(&clip_view, 10.5, 0.5), "title-bar");
        assert_eq!(hit_name(&clip_view, 11.5, 0.5), "edge-end");
    }

    /// Even a small or tiny bar-less note keeps at least 80% of its width as
    /// move/select body (max 20% interior resize), while the space just to its
    /// right acts as the forgiving resize hit zone (unless an adjacent note
    /// occupies that space).
    #[test]
    fn hit_test_tiny_note_without_a_title_bar_keeps_body_and_uses_right_slop() {
        let props = HashMap::from([
            (
                "items".to_string(),
                list_value_raw(vec![
                    map_value_raw(vec![
                        ("id", number_value(1.0)),
                        ("lane", number_value(0.0)),
                        ("start", number_value(4.0)),
                        ("end", number_value(6.0)),
                    ]),
                    map_value_raw(vec![
                        ("id", number_value(2.0)),
                        ("lane", number_value(0.0)),
                        ("start", number_value(10.0)),
                        ("end", number_value(10.25)),
                    ]),
                    // Immediately abutting note right of a third note: its body
                    // must beat the previous note's outside-right slop.
                    map_value_raw(vec![
                        ("id", number_value(3.0)),
                        ("lane", number_value(0.0)),
                        ("start", number_value(12.0)),
                        ("end", number_value(13.0)),
                    ]),
                    map_value_raw(vec![
                        ("id", number_value(4.0)),
                        ("lane", number_value(0.0)),
                        ("start", number_value(13.0)),
                        ("end", number_value(15.0)),
                    ]),
                ]),
            ),
            ("view-start".to_string(), number_value(0.0)),
            ("view-duration".to_string(), number_value(16.0)),
            ("header-height".to_string(), number_value(0.0)),
        ]);
        let view = TimelineView::from_props(
            &props,
            Rect {
                row: 0.0,
                col: 0.0,
                width: 16.0,
                height: 8.0,
            },
        );
        // 2-cell note (cols 4..6): interior resize is only the right 20% (5.6..6.0).
        for row in [0.1_f32, 4.0, 7.9] {
            assert_eq!(hit_name(&view, 4.1, row), "body", "row {row}");
            assert_eq!(hit_name(&view, 5.0, row), "body", "row {row}");
            assert_eq!(hit_name(&view, 5.55, row), "body", "row {row}");
            assert_eq!(hit_name(&view, 5.65, row), "edge-end", "row {row}");
            assert_eq!(hit_name(&view, 5.95, row), "edge-end", "row {row}");
            // Space just to the right (6.0..6.75) catches resize.
            assert_eq!(hit_name(&view, 6.4, row), "edge-end", "row {row}");
            assert_eq!(hit_name(&view, 6.9, row), "background", "row {row}");
        }
        // Tiny 0.25-cell note (cols 10.0..10.25): left 80% (10.0..10.20) stays body;
        // right 20% (10.20..10.25) and outside-right slop (10.25..11.0) are resize.
        assert_eq!(hit_name(&view, 10.05, 4.0), "body");
        assert_eq!(hit_name(&view, 10.18, 4.0), "body");
        assert_eq!(hit_name(&view, 10.22, 4.0), "edge-end");
        assert_eq!(hit_name(&view, 10.6, 4.0), "edge-end");
        assert_eq!(hit_name(&view, 11.1, 4.0), "background");
        // Abutting note 4 (cols 13..15) wins over note 3's outside-right slop.
        assert_eq!(hit_name(&view, 12.9, 4.0), "edge-end");
        assert_eq!(hit_name(&view, 13.1, 4.0), "body");
    }

    /// A clip that begins left of the view has its rect clamped to the
    /// content's left edge, so that edge is NOT the clip's start. Offering a
    /// start grip there would trim an off-screen boundary on what looks like
    /// a plain title-bar drag, so the bar stays a move surface.
    #[test]
    fn scrolled_off_clip_start_offers_no_start_handle() {
        let props = HashMap::from([
            (
                "items".to_string(),
                list_value_raw(vec![map_value_raw(vec![
                    ("id", number_value(1.0)),
                    ("lane", number_value(0.0)),
                    ("start", number_value(4.0)),
                    ("end", number_value(20.0)),
                ])]),
            ),
            ("view-start".to_string(), number_value(8.0)),
            ("view-duration".to_string(), number_value(16.0)),
            ("header-height".to_string(), number_value(0.0)),
            ("title-bar-height".to_string(), number_value(2.0)),
        ]);
        let view = TimelineView::from_props(
            &props,
            Rect {
                row: 0.0,
                col: 0.0,
                width: 16.0,
                height: 8.0,
            },
        );
        // Left edge of the content, on the title bar: a move, not a resize.
        assert_eq!(hit_name(&view, 0.1, 0.5), "title-bar");
        assert_eq!(hit_name(&view, 1.0, 0.5), "title-bar");
        // The end edge IS on screen (beat 20 -> col 12), so it keeps its grip.
        assert_eq!(hit_name(&view, 11.8, 0.5), "edge-end");
    }

    /// Back-to-back clips share one boundary, and each wants a handle there.
    /// The point decides: left of the boundary is the LEFT clip's end handle,
    /// right of it the RIGHT clip's start handle — never the other way round,
    /// whatever the draw order. (The bug this pins: a fat handle plus
    /// symmetric outside-slop made the zones overlap, so approaching a clip's
    /// end edge flipped to resizing the next clip's start.)
    #[test]
    fn abutting_clips_split_their_shared_boundary_by_side() {
        let props = HashMap::from([
            (
                "items".to_string(),
                list_value_raw(vec![
                    map_value_raw(vec![
                        ("id", number_value(1.0)),
                        ("lane", number_value(0.0)),
                        ("start", number_value(0.0)),
                        ("end", number_value(8.0)),
                    ]),
                    map_value_raw(vec![
                        ("id", number_value(2.0)),
                        ("lane", number_value(0.0)),
                        ("start", number_value(8.0)),
                        ("end", number_value(16.0)),
                    ]),
                ]),
            ),
            ("view-start".to_string(), number_value(0.0)),
            ("view-duration".to_string(), number_value(16.0)),
            ("header-height".to_string(), number_value(0.0)),
            ("title-bar-height".to_string(), number_value(2.0)),
        ]);
        let view = TimelineView::from_props(
            &props,
            Rect {
                row: 0.0,
                col: 0.0,
                width: 16.0,
                height: 8.0,
            },
        );
        let item_at = |col: f32| match view.hit_test(col, 1.0) {
            Some(HitRegion::ItemEdgeEnd { item }) | Some(HitRegion::ItemEdgeStart { item }) => {
                match item.id {
                    Value::Number(id) => id,
                    other => panic!("expected a numeric item id, got {other:?}"),
                }
            }
            _ => panic!("expected an edge handle at {col}"),
        };
        // Boundary at col 8. Just inside the left clip: its end handle.
        assert_eq!(hit_name(&view, 7.9, 1.0), "edge-end");
        assert_eq!(item_at(7.9), 1.0);
        // Just inside the right clip: its start handle.
        assert_eq!(hit_name(&view, 8.0, 1.0), "edge-start");
        assert_eq!(item_at(8.0), 2.0);

        // And the handles stay narrow: a long clip is mostly title bar, not
        // grip. Half a beat in from either edge is already the move zone.
        assert_eq!(hit_name(&view, 1.5, 1.0), "title-bar");
        assert_eq!(hit_name(&view, 6.5, 1.0), "title-bar");
    }

    /// The bar never swallows the whole clip: a title bar taller than the
    /// lane still leaves a body row to select in.
    #[test]
    fn title_bar_never_consumes_the_whole_item() {
        let view = title_bar_view(Some(64.0));
        assert_eq!(hit_name(&view, 8.0, 0.5), "title-bar");
        assert_eq!(hit_name(&view, 8.0, 7.5), "body");
    }

    /// Cursors: move over the bar, resize over both handles, default in the
    /// body — and nothing but default anywhere without a title bar.
    #[test]
    fn title_bar_zones_report_their_cursors() {
        let with_bar = title_bar_view(Some(2.0));
        assert_eq!(
            cursor_for_hit(with_bar.hit_test(8.0, 1.0)),
            super::super::WidgetCursor::Grab
        );
        assert_eq!(
            cursor_for_hit(with_bar.hit_test(4.2, 1.0)),
            super::super::WidgetCursor::EwResize
        );
        assert_eq!(
            cursor_for_hit(with_bar.hit_test(11.8, 1.0)),
            super::super::WidgetCursor::EwResize
        );
        assert_eq!(
            cursor_for_hit(with_bar.hit_test(8.0, 5.0)),
            super::super::WidgetCursor::Default
        );
    }

    /// Mirror of `TimelineWidget::cursor`'s mapping, driven straight off a
    /// hit region so the test needs no `LayoutNode`.
    fn cursor_for_hit(hit: Option<HitRegion>) -> super::super::WidgetCursor {
        match hit {
            Some(HitRegion::ItemEdgeEnd { .. })
            | Some(HitRegion::ItemEdgeStart { .. })
            | Some(HitRegion::ContentLengthEnd) => super::super::WidgetCursor::EwResize,
            Some(HitRegion::ItemTitleBar { .. }) => super::super::WidgetCursor::Grab,
            _ => super::super::WidgetCursor::Default,
        }
    }

    /// Gestures follow the zones: the bar moves, the body marquees (tagged
    /// so a zero-movement release does not clear the selection), and the
    /// start handle opens a `:resize-start`.
    #[test]
    fn title_bar_zones_begin_their_gestures() {
        let gesture_kind = |value: &Value| {
            let map = get_map(value).expect("gesture map");
            match map.get("kind") {
                Some(Value::Keyword(kind)) => kind.clone(),
                other => panic!("expected a gesture kind, got {other:?}"),
            }
        };
        let with_bar = title_bar_view(Some(2.0));
        assert_eq!(
            gesture_kind(&with_bar.begin_gesture(8.0, 1.0).expect("bar gesture")),
            "move"
        );
        assert_eq!(
            gesture_kind(&with_bar.begin_gesture(4.2, 1.0).expect("start gesture")),
            "resize-start"
        );
        assert_eq!(
            gesture_kind(&with_bar.begin_gesture(11.8, 1.0).expect("end gesture")),
            "resize-end"
        );
        let body = with_bar.begin_gesture(8.0, 5.0).expect("body gesture");
        assert_eq!(gesture_kind(&body), "marquee");
        assert!(marquee_from_item_body(
            &get_map(&body).expect("gesture map")
        ));

        // Without a title bar the body still starts a move, as it always has.
        let without_bar = title_bar_view(None);
        assert_eq!(
            gesture_kind(&without_bar.begin_gesture(8.0, 5.0).expect("body gesture")),
            "move"
        );
    }

    /// Pointer-down follows the same split: only the TITLE BAR selects the
    /// clip. Pressing the body starts a region instead, so it must behave
    /// like pressing empty lane space — clear the selection and park the edit
    /// cursor — rather than selecting the whole clip out from under the drag
    /// that is about to start (region spec 3.1/4.4). The action still names
    /// the body clip so a host's explicit clip-editor mode can select it.
    #[test]
    fn title_bar_selects_the_clip_but_the_body_clears_and_places_the_cursor() {
        let action_type = |value: &Value| {
            let Value::Map(map) = value else {
                panic!("expected action map, got {value:?}");
            };
            match map.get("type").map(|cell| cell.borrow().clone()) {
                Some(Value::Keyword(kind)) => kind,
                other => panic!("expected an action type, got {other:?}"),
            }
        };
        let with_bar = title_bar_view(Some(2.0));
        assert_eq!(
            action_type(&with_bar.handle_pointer_down(8.0, 1.0).expect("bar press")),
            "select",
            "the title bar is the clip-selection zone"
        );
        let body = with_bar.handle_pointer_down(8.0, 5.0).expect("body press");
        assert_eq!(
            action_type(&body),
            "clear-selection",
            "the body is a region surface: pressing it never selects the clip"
        );
        let Value::Map(map) = &body else {
            panic!("expected action map");
        };
        assert!(
            map.contains_key("time"),
            "the body press still carries a time so the host can park the cursor"
        );
        let Value::List(ids) = map.get("ids").expect("body clip ids").borrow().clone() else {
            panic!("body clip ids must be a list");
        };
        assert_eq!(
            ids.first().map(|id| id.borrow().clone()),
            Some(Value::Number(1.0)),
            "the host can promote a body press to clip selection in clip-editor mode"
        );

        // Without a title bar (piano roll) a body press selects, as always.
        let without_bar = title_bar_view(None);
        assert_eq!(
            action_type(
                &without_bar
                    .handle_pointer_down(8.0, 5.0)
                    .expect("body press")
            ),
            "select"
        );
    }

    /// Escape dismisses a REGION, not just selected items (region spec 4.4).
    /// An arrangement region names no items in the lane it covers, so gating
    /// Escape on the item selection left the highlight stuck on screen. It
    /// still declines Escape when the lane holds nothing, so the key keeps
    /// falling through to its global binding.
    #[test]
    fn escape_clears_a_region_selection_not_just_selected_items() {
        let escape = |view: &TimelineView| {
            view.handle_key(WidgetKeyEvent {
                code: KeyCode::Esc,
                modifiers: KeyModifiers::empty(),
            })
        };
        let action_type = |value: &Value| {
            let Value::Map(map) = value else {
                panic!("expected action map, got {value:?}");
            };
            match map.get("type").map(|cell| cell.borrow().clone()) {
                Some(Value::Keyword(kind)) => kind,
                other => panic!("expected an action type, got {other:?}"),
            }
        };

        let mut props = HashMap::from([
            (
                "items".to_string(),
                list_value_raw(vec![map_value_raw(vec![
                    ("id", number_value(1.0)),
                    ("lane", number_value(0.0)),
                    ("start", number_value(4.0)),
                    ("end", number_value(12.0)),
                ])]),
            ),
            ("view-start".to_string(), number_value(0.0)),
            ("view-duration".to_string(), number_value(16.0)),
            ("header-height".to_string(), number_value(0.0)),
        ]);
        let rect = Rect {
            row: 0.0,
            col: 0.0,
            width: 16.0,
            height: 4.0,
        };
        assert!(
            escape(&TimelineView::from_props(&props, rect)).is_none(),
            "nothing selected: Escape falls through to its global binding"
        );

        // A region with no selected item still clears — this is the case that
        // was stuck.
        props.insert(
            "selection-rect".to_string(),
            map_value_raw(vec![
                ("time-a", number_value(0.0)),
                ("time-b", number_value(8.0)),
                ("lane-a", number_value(0.0)),
                ("lane-b", number_value(0.0)),
            ]),
        );
        let action = escape(&TimelineView::from_props(&props, rect)).expect("region escape");
        assert_eq!(action_type(&action), "clear-selection");

        // And a selected item with no region clears, as it always has.
        props.remove("selection-rect");
        props.insert(
            "selection".to_string(),
            list_value_raw(vec![number_value(1.0)]),
        );
        let action = escape(&TimelineView::from_props(&props, rect)).expect("item escape");
        assert_eq!(action_type(&action), "clear-selection");
    }

    /// Backspace over a range with no items selected deletes the range
    /// (`:delete-range`, ordered); with items selected it deletes those.
    #[test]
    fn backspace_deletes_a_range_when_no_item_is_selected() {
        let backspace = |view: &TimelineView| {
            view.handle_key(WidgetKeyEvent {
                code: KeyCode::Backspace,
                modifiers: KeyModifiers::empty(),
            })
        };
        let field = |value: &Value, key: &str| {
            let Value::Map(map) = value else {
                panic!("expected action map, got {value:?}");
            };
            map.get(key).map(|cell| cell.borrow().clone())
        };
        let mut props = HashMap::from([
            ("view-start".to_string(), number_value(0.0)),
            ("view-duration".to_string(), number_value(16.0)),
            ("header-height".to_string(), number_value(0.0)),
        ]);
        let rect = Rect { row: 0.0, col: 0.0, width: 16.0, height: 4.0 };
        assert!(backspace(&TimelineView::from_props(&props, rect)).is_none());
        props.insert(
            "selection-rect".to_string(),
            map_value_raw(vec![
                ("time-a", number_value(8.0)),
                ("time-b", number_value(2.0)),
                ("lane-a", number_value(0.0)),
                ("lane-b", number_value(0.0)),
            ]),
        );
        assert!(
            backspace(&TimelineView::from_props(&props, rect)).is_none(),
            "a marquee-style rect (a crop) lets Backspace fall through"
        );
        props.insert("selection-rect-style".to_string(), Value::Keyword("region".to_string()));
        let action = backspace(&TimelineView::from_props(&props, rect)).expect("range delete");
        assert_eq!(field(&action, "type"), Some(Value::Keyword("delete-range".to_string())));
        assert_eq!(field(&action, "time-a"), Some(Value::Number(2.0)));
        assert_eq!(field(&action, "time-b"), Some(Value::Number(8.0)));
    }

    /// `:grid-density` requests a finer initial candidate. When that would
    /// crowd the view, the shared rendering/editing grid promotes it back to
    /// a readable power-of-two interval.
    #[test]
    fn move_ghost_of_a_selected_item_carries_the_whole_selection() {
        let item = |id: f64, start: f64, selected: bool| {
            map_value_raw(vec![
                ("id", number_value(id)),
                ("lane", number_value(0.0)),
                ("start", number_value(start)),
                ("end", number_value(start + 2.0)),
                ("selected", bool_value(selected)),
            ])
        };
        let view_for_ghost = |anchor_selected: bool, ghost_id: f64, ghost_time: f64| {
            let props = HashMap::from([
                (
                    "items".to_string(),
                    list_value_raw(vec![
                        item(1.0, 0.0, anchor_selected),
                        item(2.0, 8.0, true),
                        item(3.0, 16.0, false),
                    ]),
                ),
                ("view-start".to_string(), number_value(0.0)),
                ("view-duration".to_string(), number_value(64.0)),
                ("ghost-kind".to_string(), number_value(1.0)),
                ("ghost-id".to_string(), number_value(ghost_id)),
                ("ghost-time".to_string(), number_value(ghost_time)),
            ]);
            let rect = Rect { row: 0.0, col: 0.0, width: 32.0, height: 8.0 };
            TimelineView::from_props(&props, rect)
        };
        let view_for = |anchor_selected: bool| view_for_ghost(anchor_selected, 1.0, 4.0);
        let starts = |view: &TimelineView| view.items.iter().map(|i| i.start).collect::<Vec<_>>();

        assert_eq!(starts(&view_for(true)), [4.0, 12.0, 16.0], "the selection moves together");
        assert_eq!(
            starts(&view_for(false)),
            [4.0, 8.0, 16.0],
            "an unselected item moves alone"
        );
        assert_eq!(
            starts(&view_for_ghost(true, 2.0, 2.0)),
            [0.0, 8.0, 16.0],
            "the selection stops when its earliest clip reaches beat 0"
        );
    }

    #[test]
    fn grid_density_never_crowds_or_moves_bar_lines() {
        let step_for = |density: Option<f64>, view_duration: f64| {
            let mut props = HashMap::from([
                ("view-start".to_string(), number_value(0.0)),
                ("view-duration".to_string(), number_value(view_duration)),
                ("header-height".to_string(), number_value(0.0)),
                (
                    "time-ruler".to_string(),
                    map_value_raw(vec![
                        ("mode", keyword_value("bars-beats")),
                        ("beats-per-bar", number_value(4.0)),
                    ]),
                ),
            ]);
            if let Some(density) = density {
                props.insert("grid-density".to_string(), number_value(density));
            }
            let view = TimelineView::from_props(
                &props,
                Rect {
                    row: 0.0,
                    col: 0.0,
                    width: 64.0,
                    height: 4.0,
                },
            );
            view.alignment_helper_grid_step()
        };

        for duration in [16.0, 32.0, 64.0, 128.0, 512.0] {
            let stock = step_for(None, duration);
            assert_eq!(
                step_for(Some(1.0), duration),
                stock,
                "density 1 is the stock ladder"
            );
            let dense = step_for(Some(2.0), duration);
            assert!(
                dense == stock || dense == stock / 2.0,
                "density 2 may select one finer rung only when it remains readable \
                 (stock {stock}, dense {dense}, view {duration})"
            );
            // Every resolved rung divides or multiplies the 4-beat bar, so
            // bar lines survive at any density.
            let ratio = 4.0 / dense;
            assert!(
                (ratio - ratio.round()).abs() < 1e-9 || (dense / 4.0).fract() < 1e-9,
                "step {dense} must stay bar-aligned at view {duration}"
            );
        }
        // Clamped to something sane rather than trusted blindly.
        assert_eq!(step_for(Some(0.1), 64.0), step_for(None, 64.0));
    }

    #[test]
    fn zoomed_out_cursor_and_marquee_share_the_sparse_visible_grid() {
        let props = HashMap::from([
            ("view-start".to_string(), number_value(0.0)),
            ("view-duration".to_string(), number_value(512.0)),
            ("grid-density".to_string(), number_value(2.0)),
            ("marquee-snap".to_string(), keyword_value("grid")),
            (
                "time-ruler".to_string(),
                map_value_raw(vec![
                    ("mode", keyword_value("bars-beats")),
                    ("beats-per-bar", number_value(4.0)),
                ]),
            ),
        ]);
        let view = TimelineView::from_props(
            &props,
            Rect {
                row: 0.0,
                col: 0.0,
                width: 96.0,
                height: 8.0,
            },
        );

        assert_eq!(
            view.alignment_helper_grid_step(),
            32.0,
            "the visible grid is one mark every eight bars"
        );
        assert_eq!(
            view.cursor_snap_time(70.0),
            64.0,
            "cursor placement uses the same eight-bar interval"
        );
        assert_eq!(
            view.marquee_span(70.0, 140.0),
            (64.0, 128.0),
            "selection bounds snap to the nearest line of that same interval"
        );
    }

    /// docs/arrangement-region-editing-spec.md 3.2: `:width` on a dot is
    /// optional and lenient — absent/malformed means the legacy point dot.
    #[test]
    fn dots_parse_optional_width_leniently() {
        let content = |width: Option<Value>| {
            let mut dot = vec![("offset", number_value(0.25)), ("value", number_value(0.5))];
            if let Some(width) = width {
                dot.push(("width", width));
            }
            map_value_raw(vec![("dots", list_value_raw(vec![map_value_raw(dot)]))])
        };
        let parsed_width = |width: Option<Value>| match parse_item_content(&content(width)) {
            Some(TimelineItemContent::Dots { dots, .. }) => dots[0].width,
            _ => panic!("expected dots content"),
        };
        assert_eq!(parsed_width(None), 0.0, "absent :width is a point dot");
        assert_eq!(parsed_width(Some(number_value(0.25))), 0.25);
        assert_eq!(parsed_width(Some(number_value(-1.0))), 0.0, "clamps low");
        assert_eq!(parsed_width(Some(number_value(4.0))), 1.0, "clamps high");
        assert_eq!(
            parsed_width(Some(Value::String("junk".to_string()))),
            0.0,
            "malformed degrades to a point dot"
        );
    }

    /// A rack-lane clip's ring summary (docs/arrangement-rack-lanes-spec.md
    /// §6): one hit list per ring, offsets wrapped into 0..1, malformed
    /// entries skipped, and it repeats along the item like dots do.
    #[test]
    fn rings_parse_leniently_and_repeat_like_dots() {
        let content = map_value_raw(vec![
            (
                "rings",
                list_value_raw(vec![
                    list_value_raw(vec![number_value(0.0), number_value(1.25)]),
                    Value::String("junk".to_string()),
                    list_value_raw(vec![number_value(0.5), Value::String("x".to_string())]),
                ]),
            ),
            ("cycle", number_value(0.25)),
            ("phase", number_value(-0.25)),
        ]);
        let Some(parsed) = parse_item_content(&content) else {
            panic!("expected rings content");
        };
        let TimelineItemContent::Rings { rings, cycle, phase } = &parsed else {
            panic!("expected rings content");
        };
        assert_eq!(rings, &vec![vec![0.0, 0.25], vec![0.5]]);
        assert_eq!((*cycle, *phase), (0.25, 0.75));
        assert_eq!(parsed.cycle(), Some((0.25, 0.75, true)), "rings repeat");
    }

    /// A looping waveform reports a cycle, so the clip draws a segment per
    /// repeat like a pattern clip does; a one-shot waveform does not.
    #[test]
    fn a_looping_waveform_cycles_like_a_pattern_clip() {
        let sample = std::sync::Arc::new(crate::audio::sample::SampleBuffer::from_pcm(
            std::path::PathBuf::from("loop-test"),
            48_000,
            1,
            vec![0.0; 48_000],
        ));
        let looping = TimelineItemContent::Waveform {
            sample: std::sync::Arc::clone(&sample),
            channels: None,
            offset: 0.25,
            span: 4.0,
            loop_window: Some((0.25, 0.75)),
            gain: 1.0,
            reversed: false,
        };
        assert_eq!(looping.cycle(), Some((0.125, 0.0, true)), "eight half-second repeats");
        let one_shot = TimelineItemContent::Waveform { sample, channels: None, offset: 0.0, span: 1.0, loop_window: None, gain: 1.0, reversed: false };
        assert_eq!(one_shot.cycle(), None);
    }

    /// A resize ghost on an audio item reveals or trims audio at its fixed
    /// rate instead of stretching the waveform across the new span.
    #[test]
    fn audio_resize_ghosts_keep_the_waveform_rate() {
        crate::audio::sample::SampleBuffer::from_pcm(
            std::path::PathBuf::from("ghost-rate-test"),
            48_000,
            1,
            vec![0.1; 48_000 * 8],
        )
        .register();
        let rect = Rect { row: 0.0, col: 0.0, width: 40.0, height: 3.0 };
        let props = |kind: f64, time: f64| {
            HashMap::from([
                (
                    "items".to_string(),
                    list_value_raw(vec![map_value_raw(vec![
                        ("id", number_value(7.0)),
                        ("start", number_value(4.0)),
                        ("end", number_value(8.0)),
                        (
                            "content",
                            map_value_raw(vec![
                                ("sample", Value::String("ghost-rate-test".to_string())),
                                ("offset", number_value(1.0)),
                                ("span", number_value(2.0)),
                            ]),
                        ),
                    ])]),
                ),
                ("view-duration".to_string(), number_value(32.0)),
                ("ghost-kind".to_string(), number_value(kind)),
                ("ghost-id".to_string(), number_value(7.0)),
                ("ghost-time".to_string(), number_value(time)),
            ])
        };
        let window = |view: &TimelineView| match view.items[0].content.as_ref() {
            Some(TimelineItemContent::Waveform { offset, span, .. }) => (*offset, *span),
            _ => panic!("waveform content"),
        };
        // Four beats hold two seconds: half a second per beat.
        let grown = TimelineView::build(&props(3.0, 12.0), rect, None);
        assert_eq!(window(&grown), (1.0, 4.0), "the end edge reveals two more seconds");
        let trimmed = TimelineView::build(&props(2.0, 6.0), rect, None);
        assert_eq!(window(&trimmed), (2.0, 1.0), "the start edge skips the audio under it");
        let moved = TimelineView::build(&props(1.0, 10.0), rect, None);
        assert_eq!(window(&moved), (1.0, 2.0), "a move carries the audio unchanged");
    }

    #[test]
    fn move_and_resize_support_snap_bypass_copy_cross_track_and_slip() {
        crate::audio::sample::SampleBuffer::from_pcm(
            std::path::PathBuf::from("gesture-p1-test"),
            48_000,
            1,
            vec![0.25; 48_000 * 4],
        )
        .register();
        let rect = Rect { row: 0.0, col: 0.0, width: 32.0, height: 4.0 };
        let props = HashMap::from([
            (
                "items".to_string(),
                list_value_raw(vec![map_value_raw(vec![
                    ("id", number_value(9.0)),
                    ("start", number_value(4.0)),
                    ("end", number_value(8.0)),
                    (
                        "content",
                        map_value_raw(vec![
                            ("sample", Value::String("gesture-p1-test".to_string())),
                            ("offset", number_value(0.5)),
                            ("span", number_value(2.0)),
                            ("gain", number_value(0.5)),
                        ]),
                    ),
                ])]),
            ),
            ("view-duration".to_string(), number_value(32.0)),
            ("snap".to_string(), number_value(4.0)),
            ("title-bar-height".to_string(), number_value(1.0)),
            ("header-height".to_string(), number_value(0.0)),
            ("sidebar-width".to_string(), number_value(0.0)),
            ("move-snap-mode".to_string(), keyword_value("alignment-helper")),
            ("resize-snap-mode".to_string(), keyword_value("alignment-helper")),
        ]);
        let view = TimelineView::from_props(&props, rect);
        // Waveform gain parsed from :content.
        match view.items[0].content.as_ref() {
            Some(TimelineItemContent::Waveform { gain, .. }) => assert!((*gain - 0.5).abs() < 1e-6),
            _ => panic!("expected waveform content"),
        }

        // Cmd+drag move bypasses grid snap, survives leaving the lane vertically,
        // and reports :row-delta + :copy when Alt is also held.
        let gesture = view.begin_gesture_with_modifiers(5.0, 0.5, KeyModifiers::NONE).expect("move gesture");
        let action = view
            .handle_pointer_drag_with_modifiers(5.3, 6.5, Some(&gesture), KeyModifiers::SUPER | KeyModifiers::ALT)
            .expect("unsnapped cross-track copy move");
        let Value::Map(map) = action else { panic!("expected action map") };
        assert_eq!(map["type"].borrow().clone(), keyword(":move-items-absolute"));
        let start = as_number(&map["start"].borrow()).unwrap();
        assert!((start - 4.3).abs() < 1e-6, "snap bypassed: got {start}");
        assert!((as_number(&map["row-delta"].borrow()).unwrap() - 6.0).abs() < 1e-6);
        assert_eq!(map["copy"].borrow().clone(), Value::Bool(true));

        // Opt+Cmd drag on a waveform item body emits :slip-item and :finish-slip-item.
        let slip = view
            .begin_gesture_with_modifiers(6.0, 2.5, KeyModifiers::ALT | KeyModifiers::SUPER)
            .expect("slip gesture");
        let slip_evt = view
            .handle_pointer_drag_with_modifiers(7.25, 2.5, Some(&slip), KeyModifiers::ALT | KeyModifiers::SUPER)
            .expect("slip drag");
        let Value::Map(slip_map) = slip_evt else { panic!("expected slip map") };
        assert_eq!(slip_map["type"].borrow().clone(), keyword(":slip-item"));
        assert!((as_number(&slip_map["delta-beats"].borrow()).unwrap() - 1.25).abs() < 1e-6);
        let done = view
            .handle_pointer_up_with_modifiers(7.25, 2.5, Some(&slip), KeyModifiers::ALT | KeyModifiers::SUPER)
            .expect("slip finish");
        let Value::Map(done_map) = done else { panic!("expected finish slip map") };
        assert_eq!(done_map["type"].borrow().clone(), keyword(":finish-slip-item"));
    }
}
