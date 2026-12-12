//! `curve-editor`: a breakpoint curve you draw.
//!
//! Any number of points (up to `:max-points`) on a unit square, x left to
//! right and y bottom to top, joined by segments that can each be bent. The
//! widget owns no data: `:points` comes in, every edit goes out through
//! `:on-change`, and during a gesture the widget draws its own working copy
//! so the curve tracks the pointer without waiting for the host's round trip.
//!
//! Gestures:
//! * drag a point to move it (x stays between its neighbours);
//! * press empty space to add a point there and keep dragging it;
//! * shift-drag up or down over a segment to bend it;
//! * double-click or alt-click a point to remove it.
//!
//! Plain geometry (rects plus one stroked mesh), so there is no shader pair.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use crossterm::event::{KeyModifiers, MouseButton, MouseEventKind};

use super::live_audio::{optional_source_from_props, prop_keyword};
use super::stroke::ShadedMesh;
use super::{
    get_f32_prop, resolve_named_color, styled_cell, CellBuffer, EventOutput, GpuPrimitive,
    GpuRectPrimitive, MouseEventOutcome, WidgetDefinition, WidgetEvent, WidgetViewport,
};
use crate::backend::Color;
use crate::layout::{f64_to_f32, get_prop_num, Constraints, LayoutNode, MeasureCtx, Rect, Size};
use crate::live_audio::source_probe_frame;
use crate::theme;
use crate::vm::Value;

pub struct CurveEditorWidget;

pub static CURVE_EDITOR_WIDGET: CurveEditorWidget = CurveEditorWidget;

const DEFAULT_WIDTH: f32 = 14.0;
const DEFAULT_HEIGHT: f32 = 6.0;
const DEFAULT_MAX_POINTS: usize = 16;
const MIN_POINTS: usize = 2;
/// How close a press has to land to grab a point, in design pixels.
const HIT_RADIUS_PX: f32 = 9.0;
/// Inset of the plot inside the widget, in design pixels, so a point on an
/// edge stays whole.
const PLOT_INSET_PX: f32 = 7.0;
const CURVE_HALF_WIDTH: f32 = 1.1;
const HANDLE_RADIUS: f32 = 4.2;
/// Polyline samples across a bent segment.
const BEND_SAMPLES: usize = 20;
/// Smallest x gap kept between neighbouring points.
const MIN_GAP: f32 = 0.002;
/// A full bend takes a shift-drag of this many widget heights.
const BEND_DRAG_HEIGHTS: f32 = 0.6;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CurvePoint {
    pub x: f32,
    pub y: f32,
    /// Bend of the segment leaving this point, -1..1.
    pub bend: f32,
}

/// A segment's progress `t` (0..1) bent by `bend` (-1..1): 0 is a straight
/// line, positive bends hold back and finish fast, negative ones rush out and
/// ease in. Dual-maintained with the engine that plays the curve
/// (`sequencer::instruments::track_modulator::bend_progress`).
pub fn bend_progress(t: f32, bend: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    if bend.abs() < 1e-3 {
        return t;
    }
    t.powf(2.0_f32.powf(bend.clamp(-1.0, 1.0) * 3.0))
}

/// The curve's value at `x`: flat before the first point and after the last.
pub fn curve_value(points: &[CurvePoint], x: f32) -> f32 {
    let (Some(first), Some(last)) = (points.first(), points.last()) else {
        return 0.0;
    };
    if x <= first.x {
        return first.y;
    }
    if x >= last.x {
        return last.y;
    }
    for pair in points.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        if x < b.x {
            let span = b.x - a.x;
            if span <= 1e-6 {
                return b.y;
            }
            return a.y + (b.y - a.y) * bend_progress((x - a.x) / span, a.bend);
        }
    }
    last.y
}

fn resolve_phase(props: &HashMap<String, Value>) -> f32 {
    if let (Some(source), Some(probe_id)) = (
        optional_source_from_props(props),
        prop_keyword(props, "phase-probe").filter(|s| !s.is_empty()),
    ) {
        let occurrence = props
            .get("phase-occurrence")
            .and_then(value_num)
            .filter(|v| *v >= 0.0)
            .map(|v| v.round() as u32)
            .unwrap_or(0);
        if let Some(frame) = source_probe_frame(&source.key_fragment(), &probe_id, occurrence)
            && !frame.stale
            && frame.last.is_finite()
        {
            return frame.last;
        }
        return -1.0;
    }
    get_f32_prop(props, "phase", -1.0)
}

fn value_num(value: &Value) -> Option<f32> {
    match value {
        Value::Number(n) if n.is_finite() => Some(*n as f32),
        _ => None,
    }
}

fn point_from_value(value: &Value) -> Option<CurvePoint> {
    let (x, y, bend) = match value {
        Value::List(items) => {
            let at = |index: usize| items.get(index).and_then(|cell| value_num(&cell.borrow()));
            (at(0)?, at(1)?, at(2).unwrap_or(0.0))
        }
        Value::Map(map) => {
            let key = |name: &str| map.get(name).and_then(|cell| value_num(&cell.borrow()));
            (key("x")?, key("y")?, key("bend").unwrap_or(0.0))
        }
        _ => return None,
    };
    Some(CurvePoint {
        x: x.clamp(0.0, 1.0),
        y: y.clamp(0.0, 1.0),
        bend: bend.clamp(-1.0, 1.0),
    })
}

/// `:points` as given: each entry `(x y bend)` or `{:x :y :bend}`.
pub fn prop_points(props: &HashMap<String, Value>) -> Vec<CurvePoint> {
    let Some(Value::List(items)) = props.get("points") else {
        return Vec::new();
    };
    items.iter().filter_map(|item| point_from_value(&item.borrow())).collect()
}

fn max_points(props: &HashMap<String, Value>) -> usize {
    (get_f32_prop(props, "max-points", DEFAULT_MAX_POINTS as f32).round().max(MIN_POINTS as f32)) as usize
}

fn points_value(points: &[CurvePoint]) -> Value {
    let number = |n: f32| Rc::new(RefCell::new(Value::Number(n as f64)));
    Value::List(
        points
            .iter()
            .map(|point| {
                Rc::new(RefCell::new(Value::List(vec![
                    number(point.x),
                    number(point.y),
                    number(point.bend),
                ])))
            })
            .collect(),
    )
}

fn change_event(kind: &str, index: usize, points: &[CurvePoint]) -> WidgetEvent {
    WidgetEvent::Custom(Value::Map(HashMap::from([
        ("kind".to_string(), Rc::new(RefCell::new(Value::Keyword(kind.to_string())))),
        ("index".to_string(), Rc::new(RefCell::new(Value::Number(index as f64)))),
        ("points".to_string(), Rc::new(RefCell::new(points_value(points)))),
    ])))
}

/// What a press started.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Gesture {
    Move(usize),
    /// Insert a point at this index, then drag it.
    Add(usize),
    /// Bend the segment leaving this point.
    Bend(usize),
    Remove(usize),
}

#[derive(Clone, Debug, Default, PartialEq)]
struct InteractionState {
    hovered: Option<usize>,
    /// The point (or segment) being dragged.
    active: Option<usize>,
    /// The working copy while a gesture runs.
    drag_points: Option<Vec<CurvePoint>>,
    /// The bend the active segment had when a bend drag began.
    bend_origin: f32,
    /// The drag bends `active`'s segment rather than moving the point.
    bending: bool,
    /// The point the last press added. A double-click's second press lands
    /// on it; it must not then remove what the first press just made.
    just_added: Option<usize>,
}

thread_local! {
    static STATES: RefCell<HashMap<u64, InteractionState>> = RefCell::new(HashMap::new());
}

fn interaction_state(widget_id: u64) -> InteractionState {
    STATES.with(|states| states.borrow().get(&widget_id).cloned().unwrap_or_default())
}

fn update_interaction_state(widget_id: u64, update: impl FnOnce(&mut InteractionState)) {
    STATES.with(|states| {
        let mut states = states.borrow_mut();
        let state = states.entry(widget_id).or_default();
        let before = state.clone();
        update(state);
        let changed = *state != before;
        if *state == InteractionState::default() {
            // Nothing to remember: do not keep an entry per editor ever shown.
            states.remove(&widget_id);
        }
        if changed {
            super::bump_widget_state_revision(widget_id);
        }
    });
}

/// The points to draw and hit-test: the gesture's working copy, else props.
fn visual_points(node: &LayoutNode) -> Vec<CurvePoint> {
    interaction_state(node.widget_id)
        .drag_points
        .unwrap_or_else(|| prop_points(&node.props))
}

/// The plot area in cell units: the widget rect inset by `PLOT_INSET_PX`.
pub fn plot_rect(rect: Rect, cell_w: f32, cell_h: f32) -> Rect {
    let inset = super::ui_design_px(PLOT_INSET_PX);
    let dx = (inset / cell_w.max(1.0)).min(rect.width * 0.2);
    let dy = (inset / cell_h.max(1.0)).min(rect.height * 0.2);
    Rect {
        col: rect.col + dx,
        row: rect.row + dy,
        width: (rect.width - dx * 2.0).max(0.0),
        height: (rect.height - dy * 2.0).max(0.0),
    }
}

fn to_cell(plot: Rect, x: f32, y: f32) -> [f32; 2] {
    [plot.col + plot.width * x, plot.row + plot.height * (1.0 - y)]
}

fn from_cell(plot: Rect, col: f32, row: f32) -> (f32, f32) {
    let x = if plot.width > 0.0 { (col - plot.col) / plot.width } else { 0.0 };
    let y = if plot.height > 0.0 { 1.0 - (row - plot.row) / plot.height } else { 0.0 };
    (x.clamp(0.0, 1.0), y.clamp(0.0, 1.0))
}

/// The point under the pointer, nearest first.
fn point_at(points: &[CurvePoint], plot: Rect, col: f32, row: f32, cell_w: f32, cell_h: f32) -> Option<usize> {
    let radius = super::ui_design_px(HIT_RADIUS_PX);
    points
        .iter()
        .enumerate()
        .map(|(index, point)| {
            let [px, py] = to_cell(plot, point.x, point.y);
            let dx = (px - col) * cell_w.max(1.0);
            let dy = (py - row) * cell_h.max(1.0);
            (index, (dx * dx + dy * dy).sqrt())
        })
        .filter(|(_, distance)| *distance <= radius)
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(index, _)| index)
}

/// Index of the point that starts the segment containing `x`.
fn segment_at(points: &[CurvePoint], x: f32) -> Option<usize> {
    if points.len() < 2 {
        return None;
    }
    let index = points.iter().rposition(|point| point.x <= x).unwrap_or(0);
    Some(index.min(points.len() - 2))
}

/// Where a new point at `x` goes to keep the list sorted.
fn insertion_index(points: &[CurvePoint], x: f32) -> usize {
    points.iter().position(|point| point.x > x).unwrap_or(points.len())
}

/// Move `points[index]` to `(x, y)`, held between its neighbours.
fn move_point(points: &mut [CurvePoint], index: usize, x: f32, y: f32) {
    let low = if index == 0 { 0.0 } else { points[index - 1].x + MIN_GAP };
    let high = if index + 1 >= points.len() { 1.0 } else { points[index + 1].x - MIN_GAP };
    if let Some(point) = points.get_mut(index) {
        point.x = if high >= low { x.clamp(low, high) } else { low.min(1.0) };
        point.y = y.clamp(0.0, 1.0);
    }
}

fn decide_gesture(node: &LayoutNode, col: f32, row: f32, modifiers: KeyModifiers, cell_w: f32, cell_h: f32) -> Option<Gesture> {
    let points = prop_points(&node.props);
    let plot = plot_rect(node.rect, cell_w, cell_h);
    let hit = point_at(&points, plot, col, row, cell_w, cell_h);
    let (x, _) = from_cell(plot, col, row);
    if modifiers.contains(KeyModifiers::SHIFT) {
        return segment_at(&points, x).map(Gesture::Bend);
    }
    match hit {
        Some(index) if modifiers.contains(KeyModifiers::ALT) => {
            (points.len() > MIN_POINTS).then_some(Gesture::Remove(index))
        }
        Some(index) => Some(Gesture::Move(index)),
        None => (points.len() < max_points(&node.props)).then(|| Gesture::Add(insertion_index(&points, x))),
    }
}

fn color_prop(props: &HashMap<String, Value>, key: &str, default: Color) -> Color {
    resolve_named_color(props, key, default)
}

fn with_alpha(color: Color, alpha: f32) -> Color {
    Color { a: color.a * alpha, ..color }
}

fn lighten(color: Color, amount: f32) -> Color {
    Color {
        r: color.r + (1.0 - color.r) * amount,
        g: color.g + (1.0 - color.g) * amount,
        b: color.b + (1.0 - color.b) * amount,
        ..color
    }
}

/// The curve as a polyline in cell units, sampled finely enough that a bent
/// segment reads as a curve.
fn curve_polyline(points: &[CurvePoint], plot: Rect) -> Vec<[f32; 2]> {
    let (Some(first), Some(last)) = (points.first(), points.last()) else {
        return Vec::new();
    };
    let mut line = Vec::with_capacity(points.len() * BEND_SAMPLES + 2);
    if first.x > 0.0 {
        line.push(to_cell(plot, 0.0, first.y));
    }
    line.push(to_cell(plot, first.x, first.y));
    for pair in points.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        if a.bend.abs() >= 1e-3 && b.x - a.x > 1e-6 {
            for step in 1..BEND_SAMPLES {
                let t = step as f32 / BEND_SAMPLES as f32;
                line.push(to_cell(plot, a.x + (b.x - a.x) * t, a.y + (b.y - a.y) * bend_progress(t, a.bend)));
            }
        }
        line.push(to_cell(plot, b.x, b.y));
    }
    if last.x < 1.0 {
        line.push(to_cell(plot, 1.0, last.y));
    }
    line
}

impl WidgetDefinition for CurveEditorWidget {
    fn names(&self) -> &'static [&'static str] {
        &["curve-editor"]
    }

    fn doc(&self) -> &'static str {
        "A breakpoint curve the user draws: points on a unit square (x left to right, y \
bottom to top) joined by segments that can each be bent. :points is a list of (x y bend) \
lists (or {:x :y :bend} maps), sorted by x, all in 0..1 except bend in -1..1 (0 straight, \
positive holds back then rushes, negative the reverse; it bends the segment that leaves \
the point). The widget stores nothing: keep the points yourself and write back what \
:on-change reports. :on-change receives one map {:kind :index :points}: :points is the \
whole curve after the edit as (x y bend) lists; :kind is :move (point :index dragged, sent \
every drag frame), :add (a point was inserted at :index by pressing empty space; a drag \
of it follows as :move), :remove (point :index removed by double-click or alt-click), \
:bend (segment leaving point :index bent by shift-drag) or :commit on release. Drag a \
point to move it between its neighbours. :max-points caps the count (default 16); at \
least two points always remain. :phase (bindable, 0..1) draws a playhead with a dot on \
the curve; a negative value hides it. Alternatively, :source + :phase-probe (optional \
:phase-occurrence, default 0) reads a live DGen `(probe ...)` scalar directly from the \
device's display voice without re-running Lisp. Colours: :curve-color, :fill-color, :grid-color, \
:handle-color, :background-color. Example: (curve-editor :width 14 :height 6 \
:points (list (list 0 0 0) (list 0.2 1 0) (list 1 0 0)) :phase #'d.modulator-phase \
:on-change (lambda (ev) (save-points (get ev :points))))"
    }

    fn size_affecting_props(&self) -> &'static [&'static str] {
        &["width", "height"]
    }

    fn bindable_props(&self) -> &'static [&'static str] {
        &["phase"]
    }

    fn completion_props(&self) -> &'static [&'static str] {
        &[
            "points",
            "max-points",
            "phase",
            "source",
            "phase-probe",
            "phase-occurrence",
            "width",
            "height",
            "curve-color",
            "fill-color",
            "grid-color",
            "handle-color",
            "background-color",
            "on-change",
        ]
    }

    fn measure(
        &self,
        node: &Value,
        _children: &[&Value],
        _constraints: Constraints,
        _ctx: &MeasureCtx<'_>,
        _measure_child: &mut dyn FnMut(&Value, Constraints) -> Option<Size>,
    ) -> Option<Size> {
        let width = get_prop_num(node, "width").map(f64_to_f32).unwrap_or(DEFAULT_WIDTH).max(2.0);
        let height = get_prop_num(node, "height").map(f64_to_f32).unwrap_or(DEFAULT_HEIGHT).max(1.0);
        Some(Size { width, height })
    }

    fn tui_render(&self, props: &HashMap<String, Value>, rect: Rect, buf: &mut CellBuffer) {
        let points = prop_points(props);
        let color = color_prop(props, "curve-color", theme::WIDGET_KNOB_FILLED());
        let cols = rect.width.max(1.0) as usize;
        let row_max = (rect.row + rect.height - 1.0).max(rect.row);
        for col in 0..cols {
            let x = if cols > 1 { col as f32 / (cols - 1) as f32 } else { 0.0 };
            let y = curve_value(&points, x);
            let row = (rect.row + (rect.height - 1.0).max(0.0) * (1.0 - y)).round().clamp(rect.row, row_max);
            buf.set(row as u16, (rect.col + col as f32) as u16, styled_cell('•', color, None));
        }
    }

    fn captures_drag(&self) -> bool {
        true
    }

    /// A dragged point clamps to the plot, so the pointer may leave it.
    fn unclamped_drag(&self) -> bool {
        true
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
        cell_w: f32,
        cell_h: f32,
    ) -> MouseEventOutcome {
        let local_row = super::scroll::event_content_row(local_row);
        // What a press hit is decided here, not in `begin_gesture`: that hook
        // is given no cell metrics, and a hit radius in pixels judged against
        // remembered ones took a press on a point for a press beside it.
        LAST_CELL_SIZE.with(|size| size.set((cell_w, cell_h)));
        let plot = plot_rect(node.rect, cell_w, cell_h);
        let (x, y) = from_cell(plot, local_col, local_row);
        match mouse_kind {
            MouseEventKind::Moved => {
                let hovered = point_at(&prop_points(&node.props), plot, local_col, local_row, cell_w, cell_h);
                // A move arrives only with no button held, so a drag whose
                // release never came (focus lost mid-gesture) ends here.
                update_interaction_state(node.widget_id, |state| {
                    *state = InteractionState { hovered, ..Default::default() };
                });
                MouseEventOutcome::Consume
            }
            MouseEventKind::Down(MouseButton::Left) => {
                let gesture = decide_gesture(node, local_col, local_row, modifiers, cell_w, cell_h);
                let mut points = prop_points(&node.props);
                match gesture {
                    Some(Gesture::Move(index)) if index < points.len() => {
                        update_interaction_state(node.widget_id, |state| {
                            *state = InteractionState {
                                active: Some(index),
                                hovered: Some(index),
                                drag_points: Some(points),
                                ..Default::default()
                            };
                        });
                        MouseEventOutcome::Consume
                    }
                    Some(Gesture::Add(index)) if index <= points.len() => {
                        points.insert(index, CurvePoint { x, y, bend: 0.0 });
                        move_point(&mut points, index, x, y);
                        let event = change_event("add", index, &points);
                        update_interaction_state(node.widget_id, |state| {
                            *state = InteractionState {
                                active: Some(index),
                                hovered: Some(index),
                                drag_points: Some(points),
                                just_added: Some(index),
                                ..Default::default()
                            };
                        });
                        MouseEventOutcome::Dispatch(event)
                    }
                    Some(Gesture::Bend(index)) if index < points.len() => {
                        let origin = points[index].bend;
                        update_interaction_state(node.widget_id, |state| {
                            *state = InteractionState {
                                active: Some(index),
                                drag_points: Some(points),
                                bend_origin: origin,
                                bending: true,
                                ..Default::default()
                            };
                        });
                        MouseEventOutcome::Consume
                    }
                    Some(Gesture::Remove(index)) if index < points.len() && points.len() > MIN_POINTS => {
                        points.remove(index);
                        update_interaction_state(node.widget_id, |state| *state = InteractionState::default());
                        MouseEventOutcome::Dispatch(change_event("remove", index, &points))
                    }
                    _ => {
                        update_interaction_state(node.widget_id, |state| *state = InteractionState::default());
                        MouseEventOutcome::Consume
                    }
                }
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                let state = interaction_state(node.widget_id);
                let (Some(index), Some(mut points)) = (state.active, state.drag_points) else {
                    return MouseEventOutcome::Consume;
                };
                let kind = if state.bending {
                    let start_row = drag_start.map(|(_, row)| super::scroll::event_content_row(row)).unwrap_or(local_row);
                    let travel = (start_row - local_row) / (node.rect.height * BEND_DRAG_HEIGHTS).max(0.01);
                    // Dragging up always lifts the middle of the segment,
                    // whichever way it runs.
                    let rising = points.get(index + 1).is_some_and(|next| next.y >= points[index].y);
                    let delta = if rising { -travel } else { travel };
                    if let Some(point) = points.get_mut(index) {
                        point.bend = (state.bend_origin + delta).clamp(-1.0, 1.0);
                    }
                    "bend"
                } else {
                    move_point(&mut points, index, x, y);
                    "move"
                };
                let event = change_event(kind, index, &points);
                update_interaction_state(node.widget_id, |state| state.drag_points = Some(points));
                MouseEventOutcome::Dispatch(event)
            }
            MouseEventKind::Up(MouseButton::Left) => {
                let state = interaction_state(node.widget_id);
                update_interaction_state(node.widget_id, |state| {
                    state.active = None;
                    state.drag_points = None;
                    state.bend_origin = 0.0;
                    state.bending = false;
                });
                match (state.active, state.drag_points) {
                    (Some(index), Some(points)) => MouseEventOutcome::Dispatch(change_event("commit", index, &points)),
                    _ => MouseEventOutcome::Consume,
                }
            }
            _ => MouseEventOutcome::Ignore,
        }
    }

    fn double_click_event(
        &self,
        node: &LayoutNode,
        local_col: f32,
        local_row: f32,
        _modifiers: KeyModifiers,
    ) -> Option<WidgetEvent> {
        let local_row = super::scroll::event_content_row(local_row);
        let (cell_w, cell_h) = last_cell_size();
        let mut points = prop_points(&node.props);
        if points.len() <= MIN_POINTS {
            return None;
        }
        let plot = plot_rect(node.rect, cell_w, cell_h);
        let index = point_at(&points, plot, local_col, local_row, cell_w, cell_h)?;
        if interaction_state(node.widget_id).just_added == Some(index) {
            // The first click of this double-click made the point: leave it.
            return None;
        }
        points.remove(index);
        update_interaction_state(node.widget_id, |state| *state = InteractionState::default());
        Some(change_event("remove", index, &points))
    }

    fn handle_event(&self, node: &LayoutNode, event: WidgetEvent) -> Option<EventOutput> {
        let WidgetEvent::Custom(value) = event else {
            return None;
        };
        let callback = node.props.get("on-change")?.clone();
        Some(EventOutput { callback, args: vec![value] })
    }

    fn build_primitives(
        &self,
        _widget_type: &str,
        node: &LayoutNode,
        viewport: WidgetViewport,
    ) -> Vec<GpuPrimitive> {
        let rect = node.rect;
        if !(rect.width.is_finite() && rect.height.is_finite()) || rect.width <= 0.0 || rect.height <= 0.0 {
            return Vec::new();
        }
        let cell_w = viewport.cell_w.max(1.0);
        let cell_h = viewport.cell_h.max(1.0);
        let plot = plot_rect(rect, cell_w, cell_h);
        let curve_color = color_prop(&node.props, "curve-color", theme::WIDGET_KNOB_FILLED());
        let fill_color = color_prop(&node.props, "fill-color", with_alpha(curve_color, 0.16));
        let grid_color = color_prop(&node.props, "grid-color", Color { r: 0.5, g: 0.5, b: 0.5, a: 1.0 });
        let handle_color = color_prop(&node.props, "handle-color", curve_color);
        let background = color_prop(&node.props, "background-color", theme::BUTTON_GHOST_BG());

        let mut primitives = vec![GpuPrimitive::Rect(GpuRectPrimitive { rect, color: background })];
        let hairline_w = super::ui_design_px(1.0) / cell_w;
        let hairline_h = super::ui_design_px(1.0) / cell_h;
        for quarter in 0..=4 {
            let t = quarter as f32 / 4.0;
            let alpha = if quarter == 0 || quarter == 4 { 0.22 } else { 0.1 };
            primitives.push(GpuPrimitive::Rect(GpuRectPrimitive {
                rect: Rect { col: plot.col + plot.width * t - hairline_w * 0.5, row: plot.row, width: hairline_w, height: plot.height },
                color: with_alpha(grid_color, alpha),
            }));
            primitives.push(GpuPrimitive::Rect(GpuRectPrimitive {
                rect: Rect { col: plot.col, row: plot.row + plot.height * t - hairline_h * 0.5, width: plot.width, height: hairline_h },
                color: with_alpha(grid_color, alpha),
            }));
        }

        let state = interaction_state(node.widget_id);
        // The highlight follows the pointer out of the widget.
        let hovered = state.hovered.filter(|_| super::pointer_hovered(node.widget_id));
        let points = state.drag_points.clone().unwrap_or_else(|| prop_points(&node.props));
        let line = curve_polyline(&points, plot);
        let mut mesh = ShadedMesh::new();
        if line.len() >= 2 {
            let floor: Vec<[f32; 2]> = line.iter().map(|point| [point[0], plot.row + plot.height]).collect();
            mesh.push_band(&line, &floor, fill_color);
            mesh.push_polyline(&line, curve_color, viewport, CURVE_HALF_WIDTH);
        }

        let phase = resolve_phase(&node.props);
        if (0.0..=1.0).contains(&phase) && !points.is_empty() {
            let x = plot.col + plot.width * phase;
            primitives.push(GpuPrimitive::Rect(GpuRectPrimitive {
                rect: Rect { col: x - hairline_w, row: plot.row, width: hairline_w * 2.0, height: plot.height },
                color: with_alpha(lighten(curve_color, 0.5), 0.55),
            }));
            mesh.push_disc(to_cell(plot, phase, curve_value(&points, phase)), HANDLE_RADIUS * 0.8, lighten(curve_color, 0.7), viewport);
        }

        for (index, point) in points.iter().enumerate() {
            let center = to_cell(plot, point.x, point.y);
            let lit = state.active == Some(index) || (state.active.is_none() && hovered == Some(index));
            let radius = if lit { HANDLE_RADIUS + 1.4 } else { HANDLE_RADIUS };
            mesh.push_disc(center, radius, if lit { lighten(handle_color, 0.45) } else { handle_color }, viewport);
            mesh.push_disc(center, radius * 0.48, Color { a: 0.95, ..background }, viewport);
        }
        mesh.push_into(&mut primitives);
        primitives
    }
}

thread_local! {
    /// Cell metrics of the last mouse event. `double_click_event` is given
    /// none, and the hit radius is in pixels; the press before it had them.
    static LAST_CELL_SIZE: std::cell::Cell<(f32, f32)> = const { std::cell::Cell::new((10.0, 20.0)) };
}

fn last_cell_size() -> (f32, f32) {
    LAST_CELL_SIZE.with(std::cell::Cell::get)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::LayoutAnimationHints;

    const CELL_W: f32 = 10.0;
    const CELL_H: f32 = 20.0;

    fn points_prop(points: &[(f32, f32, f32)]) -> Value {
        points_value(&points.iter().map(|&(x, y, bend)| CurvePoint { x, y, bend }).collect::<Vec<_>>())
    }

    fn node(widget_id: u64, points: &[(f32, f32, f32)]) -> LayoutNode {
        let mut props = HashMap::new();
        props.insert("points".to_string(), points_prop(points));
        props.insert("on-change".to_string(), Value::Nil);
        LayoutNode {
            widget_id,
            stable_widget_id: None,
            subtree_root_id: None,
            parent_subtree_root_id: None,
            stable_key: None,
            widget_type: "curve-editor".to_string(),
            rect: Rect { col: 0.0, row: 0.0, width: 40.0, height: 10.0 },
            props,
            children: Vec::new(),
            focusable: false,
            animation: LayoutAnimationHints::default(),
        }
    }

    fn cell_for(node: &LayoutNode, x: f32, y: f32) -> (f32, f32) {
        let [col, row] = to_cell(plot_rect(node.rect, CELL_W, CELL_H), x, y);
        (col, row)
    }

    fn send(node: &LayoutNode, kind: MouseEventKind, at: (f32, f32), start: Option<(f32, f32)>, gesture: Option<&Value>, modifiers: KeyModifiers) -> MouseEventOutcome {
        CURVE_EDITOR_WIDGET.mouse_event(node, kind, at.0, at.1, start, gesture, modifiers, CELL_W, CELL_H)
    }

    fn event_parts(outcome: MouseEventOutcome) -> (String, usize, Vec<CurvePoint>) {
        let MouseEventOutcome::Dispatch(WidgetEvent::Custom(Value::Map(map))) = outcome else {
            panic!("expected a dispatched change event");
        };
        let kind = match &*map["kind"].borrow() {
            Value::Keyword(kind) => kind.clone(),
            other => panic!("kind should be a keyword, got {other:?}"),
        };
        let index = value_num(&map["index"].borrow()).unwrap() as usize;
        let Value::List(items) = &*map["points"].borrow() else {
            panic!("points should be a list");
        };
        let points = items.iter().map(|item| point_from_value(&item.borrow()).unwrap()).collect();
        (kind, index, points)
    }

    const RAMP: [(f32, f32, f32); 3] = [(0.0, 0.0, 0.0), (0.5, 1.0, 0.0), (1.0, 0.0, 0.0)];

    #[test]
    fn curve_value_interpolates_bends_and_holds_the_ends() {
        let points: Vec<CurvePoint> = [(0.2, 0.0, 0.0), (0.6, 1.0, 1.0), (1.0, 0.0, 0.0)]
            .iter()
            .map(|&(x, y, bend)| CurvePoint { x, y, bend })
            .collect();
        assert_eq!(curve_value(&points, 0.0), 0.0, "flat before the first point");
        assert!((curve_value(&points, 0.4) - 0.5).abs() < 1e-5);
        assert!(curve_value(&points, 0.8) > 0.9, "a positive bend holds back: {}", curve_value(&points, 0.8));
        assert_eq!(curve_value(&points, 1.0), 0.0);
        assert_eq!(curve_value(&[], 0.5), 0.0);
        assert_eq!(bend_progress(0.5, 0.0), 0.5);
        assert!(bend_progress(0.5, -1.0) > 0.9);
    }

    #[test]
    fn dragging_a_point_moves_it_between_its_neighbours_and_commits_on_release() {
        let node = node(101, &RAMP);
        let press = cell_for(&node, 0.5, 1.0);
        LAST_CELL_SIZE.with(|size| size.set((CELL_W, CELL_H)));
        let gesture = decide_gesture(&node, press.0, press.1, KeyModifiers::NONE, CELL_W, CELL_H);
        assert_eq!(gesture, Some(Gesture::Move(1)));
        assert!(matches!(
            send(&node, MouseEventKind::Down(MouseButton::Left), press, None, None, KeyModifiers::NONE),
            MouseEventOutcome::Consume
        ));

        let (kind, index, points) = event_parts(send(
            &node,
            MouseEventKind::Drag(MouseButton::Left),
            cell_for(&node, 0.25, 0.5),
            Some(press),
            None,
            KeyModifiers::NONE,
        ));
        assert_eq!((kind.as_str(), index), ("move", 1));
        assert!((points[1].x - 0.25).abs() < 1e-3 && (points[1].y - 0.5).abs() < 1e-3);

        // Past the right neighbour: held just short of it, and off the top.
        let far = (cell_for(&node, 1.0, 1.0).0 + 30.0, -50.0);
        let (_, _, points) = event_parts(send(&node, MouseEventKind::Drag(MouseButton::Left), far, Some(press), None, KeyModifiers::NONE));
        assert!((points[1].x - (1.0 - MIN_GAP)).abs() < 1e-5, "{}", points[1].x);
        assert_eq!(points[1].y, 1.0);

        let (kind, _, committed) = event_parts(send(&node, MouseEventKind::Up(MouseButton::Left), far, Some(press), None, KeyModifiers::NONE));
        assert_eq!(kind, "commit");
        assert_eq!(committed, points, "release reports the dragged curve, not the stale props");
        assert_eq!(interaction_state(node.widget_id), InteractionState { hovered: Some(1), ..Default::default() });
        // A pointer move with no button held clears whatever a lost release left.
        update_interaction_state(node.widget_id, |state| state.drag_points = Some(Vec::new()));
        send(&node, MouseEventKind::Moved, (0.0, 0.0), None, None, KeyModifiers::NONE);
        assert_eq!(interaction_state(node.widget_id), InteractionState::default());
    }

    #[test]
    fn pressing_empty_space_adds_a_point_and_drags_it() {
        let node = node(102, &RAMP);
        LAST_CELL_SIZE.with(|size| size.set((CELL_W, CELL_H)));
        let press = cell_for(&node, 0.75, 0.9);
        let gesture = decide_gesture(&node, press.0, press.1, KeyModifiers::NONE, CELL_W, CELL_H);
        assert_eq!(gesture, Some(Gesture::Add(2)));
        let (kind, index, points) = event_parts(send(&node, MouseEventKind::Down(MouseButton::Left), press, None, None, KeyModifiers::NONE));
        assert_eq!((kind.as_str(), index, points.len()), ("add", 2, 4));
        assert!((points[2].x - 0.75).abs() < 1e-3 && (points[2].y - 0.9).abs() < 1e-3);

        // The props still hold three points; the drag works on the copy.
        let (kind, index, points) = event_parts(send(
            &node,
            MouseEventKind::Drag(MouseButton::Left),
            cell_for(&node, 0.8, 0.2),
            Some(press),
            None,
            KeyModifiers::NONE,
        ));
        assert_eq!((kind.as_str(), index, points.len()), ("move", 2, 4));
        assert!((points[2].y - 0.2).abs() < 1e-3);
        send(&node, MouseEventKind::Up(MouseButton::Left), press, Some(press), None, KeyModifiers::NONE);

        // The second press of a double-click lands on the new point: it stays.
        let grown = self::node(102, &[RAMP[0], RAMP[1], (0.8, 0.2, 0.0), RAMP[2]]);
        let at = cell_for(&grown, 0.8, 0.2);
        assert!(CURVE_EDITOR_WIDGET.double_click_event(&grown, at.0, at.1, KeyModifiers::NONE).is_none());
        // Once the pointer has moved on, a double-click there removes it.
        send(&grown, MouseEventKind::Moved, at, None, None, KeyModifiers::NONE);
        assert!(CURVE_EDITOR_WIDGET.double_click_event(&grown, at.0, at.1, KeyModifiers::NONE).is_some());
    }

    #[test]
    fn a_full_curve_takes_no_more_points() {
        let mut full = node(103, &RAMP);
        full.props.insert("max-points".to_string(), Value::Number(3.0));
        LAST_CELL_SIZE.with(|size| size.set((CELL_W, CELL_H)));
        let press = cell_for(&full, 0.75, 0.9);
        assert!(decide_gesture(&full, press.0, press.1, KeyModifiers::NONE, CELL_W, CELL_H).is_none());
    }

    #[test]
    fn shift_drag_bends_the_segment_under_the_pointer() {
        let node = node(104, &RAMP);
        LAST_CELL_SIZE.with(|size| size.set((CELL_W, CELL_H)));
        let press = cell_for(&node, 0.25, 0.5);
        let gesture = decide_gesture(&node, press.0, press.1, KeyModifiers::SHIFT, CELL_W, CELL_H);
        assert_eq!(gesture, Some(Gesture::Bend(0)));
        send(&node, MouseEventKind::Down(MouseButton::Left), press, None, None, KeyModifiers::SHIFT);
        // Up the screen on a rising segment: the middle lifts (negative bend).
        let (kind, index, points) = event_parts(send(
            &node,
            MouseEventKind::Drag(MouseButton::Left),
            (press.0, press.1 - 3.0),
            Some(press),
            None,
            KeyModifiers::SHIFT,
        ));
        assert_eq!((kind.as_str(), index), ("bend", 0));
        assert!((points[0].bend + 0.5).abs() < 1e-3, "{}", points[0].bend);
        assert_eq!(points[1].bend, 0.0);
        send(&node, MouseEventKind::Up(MouseButton::Left), press, Some(press), None, KeyModifiers::SHIFT);
    }

    #[test]
    fn double_click_and_alt_click_remove_a_point_but_keep_two() {
        let node3 = node(105, &RAMP);
        LAST_CELL_SIZE.with(|size| size.set((CELL_W, CELL_H)));
        let at = cell_for(&node3, 0.5, 1.0);
        let event = CURVE_EDITOR_WIDGET.double_click_event(&node3, at.0, at.1, KeyModifiers::NONE).expect("removes");
        let (kind, index, points) = event_parts(MouseEventOutcome::Dispatch(event));
        assert_eq!((kind.as_str(), index, points.len()), ("remove", 1, 2));

        let gesture = decide_gesture(&node3, at.0, at.1, KeyModifiers::ALT, CELL_W, CELL_H);
        assert_eq!(gesture, Some(Gesture::Remove(1)));
        let (kind, _, points) = event_parts(send(&node3, MouseEventKind::Down(MouseButton::Left), at, None, None, KeyModifiers::ALT));
        assert_eq!((kind.as_str(), points.len()), ("remove", 2));

        let node2 = node(106, &[(0.0, 0.0, 0.0), (1.0, 1.0, 0.0)]);
        LAST_CELL_SIZE.with(|size| size.set((CELL_W, CELL_H)));
        let at = cell_for(&node2, 1.0, 1.0);
        assert!(CURVE_EDITOR_WIDGET.double_click_event(&node2, at.0, at.1, KeyModifiers::NONE).is_none());
        assert!(decide_gesture(&node2, at.0, at.1, KeyModifiers::ALT, CELL_W, CELL_H).is_none());
    }

    #[test]
    fn primitives_draw_the_curve_the_handles_and_the_playhead() {
        let mut node = node(107, &RAMP);
        let viewport = WidgetViewport {
            cell_w: CELL_W,
            cell_h: CELL_H,
            vp_w: 800.0,
            vp_h: 600.0,
            time_seconds: 0.0,
            focused_widget_id: None,
            focused_branch: false,
            overlay_viewport_bottom: 30.0,
            scroll_top: 0.0,
            scroll_left: 0.0,
            inherited_hover: false,
        };
        let without = CURVE_EDITOR_WIDGET.build_primitives("curve-editor", &node, viewport);
        assert!(matches!(without.last(), Some(GpuPrimitive::ForegroundMesh(_))), "curve and handles are one mesh");
        let rects = |prims: &[GpuPrimitive]| prims.iter().filter(|p| matches!(p, GpuPrimitive::Rect(_))).count();
        node.props.insert("phase".to_string(), Value::Number(0.25));
        let with = CURVE_EDITOR_WIDGET.build_primitives("curve-editor", &node, viewport);
        assert_eq!(rects(&with), rects(&without) + 1, "the playhead adds one line");
        node.props.insert("phase".to_string(), Value::Number(-1.0));
        assert_eq!(rects(&CURVE_EDITOR_WIDGET.build_primitives("curve-editor", &node, viewport)), rects(&without));
    }

    #[test]
    fn phase_probe_reads_live_display_voice_and_hides_when_stale() {
        use std::collections::HashSet;
        use crate::live_audio::{
            ProbeFrame, clear_probe_frames, probe_frame_key, publish_probe_frame,
            publish_source_probe_instance, retain_source_probe_instances,
        };
        use super::super::probe_view::collect_probe_view_requests;

        let mut node = node(108, &RAMP);
        let source_map = Value::Map(HashMap::from([
            ("kind".to_string(), Rc::new(RefCell::new(Value::Keyword("track".to_string())))),
            ("index".to_string(), Rc::new(RefCell::new(Value::Number(3.0)))),
        ]));
        node.props.insert("source".to_string(), source_map);
        node.props.insert("phase-probe".to_string(), Value::String("grain_phase".to_string()));

        let reqs = collect_probe_view_requests(&node);
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].source_key, "track:3");
        assert_eq!(reqs[0].probe_id, "grain_phase");
        assert!(!reqs[0].needs_history);

        let viewport = WidgetViewport {
            cell_w: CELL_W,
            cell_h: CELL_H,
            vp_w: 800.0,
            vp_h: 600.0,
            time_seconds: 0.0,
            focused_widget_id: None,
            focused_branch: false,
            overlay_viewport_bottom: 30.0,
            scroll_top: 0.0,
            scroll_left: 0.0,
            inherited_hover: false,
        };
        let rects = |prims: &[GpuPrimitive]| prims.iter().filter(|p| matches!(p, GpuPrimitive::Rect(_))).count();

        clear_probe_frames();
        retain_source_probe_instances(&HashSet::new());
        let idle = CURVE_EDITOR_WIDGET.build_primitives("curve-editor", &node, viewport);

        publish_source_probe_instance("track:3", Some("eng7"));
        let key = probe_frame_key("eng7", "grain_phase", 0);
        publish_probe_frame(&key, ProbeFrame {
            revision: 1,
            last: 0.42,
            min: 0.42,
            max: 0.42,
            seq: 1,
            stale: false,
            scope: None,
            display_range: None,
            history: None,
            history_step_seconds: 0.0,
            bars: None,
        });
        let active = CURVE_EDITOR_WIDGET.build_primitives("curve-editor", &node, viewport);
        assert_eq!(rects(&active), rects(&idle) + 1, "active live probe draws playhead");

        publish_probe_frame(&key, ProbeFrame {
            revision: 2,
            last: 0.42,
            min: 0.42,
            max: 0.42,
            seq: 1,
            stale: true,
            scope: None,
            display_range: None,
            history: None,
            history_step_seconds: 0.0,
            bars: None,
        });
        let stale = CURVE_EDITOR_WIDGET.build_primitives("curve-editor", &node, viewport);
        assert_eq!(rects(&stale), rects(&idle), "stale probe hides playhead");

        clear_probe_frames();
        retain_source_probe_instances(&HashSet::new());
    }
}
