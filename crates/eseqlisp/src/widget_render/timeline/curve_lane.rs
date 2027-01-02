//! A `timeline`'s `:curve`: one parameter's breakpoint automation, drawn over
//! its items.
//!
//! `:spans` are curves with a dot per point, and `:base`, where nothing is
//! automated, a thin gray line at the value that plays there. The curve has
//! the lane below the items' title bars, drawing and pointer both: the title
//! bars still select, move and resize the items.
//!
//! A drag stays in the widget until release, when `:on-action` gets one
//! event, so an edit is one undo step whatever its length.

use std::cell::Cell;

use super::super::automation_lane::value_rect;
use super::super::{bump_widget_state_revision, pointer_hovered, ui_design_px};
use super::*;

/// How near a press must be to a point, and to the line, in design pixels.
const POINT_REACH_PX: f32 = 8.0;
const LINE_REACH_PX: f32 = 6.0;
/// A drag moves a point in time once it has gone this far sideways, so
/// changing a value leaves an off-grid point where it is.
const TIME_SLACK_PX: f32 = 5.0;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Shape {
    Linear,
    Log,
    /// Heights are cube roots; the range starts at zero.
    Cube,
    Stepped,
}

#[derive(Clone, Debug, PartialEq)]
struct Span {
    id: f64,
    start: f64,
    end: f64,
    recording: bool,
    /// (time, value)
    points: Vec<(f64, f64)>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Base {
    start: f64,
    end: f64,
    value: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Grab {
    /// A point of `spans[span]`.
    Point { span: usize, index: usize },
    /// A new point on `spans[span]`'s line.
    OnSpan { span: usize },
    /// The first point over `base[base]`.
    OnBase { base: usize },
    /// A swept time range, from this time.
    Range { from: f64 },
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Drag {
    widget_id: u64,
    grab: Grab,
    press: (f32, f32),
    /// The point as grabbed: time, and height on the axis (0..1).
    origin: (f64, f64),
    /// Where it is now: time and value (a range: its other end).
    now: (f64, f64),
    moved: bool,
    moved_in_time: bool,
}

thread_local! {
    static DRAG: Cell<Option<Drag>> = const { Cell::new(None) };
    static HOVERED: Cell<Option<(u64, Grab)>> = const { Cell::new(None) };
    /// Cell size at the last pointer event, for a double click, which is
    /// not told it.
    static CELL: Cell<(f32, f32)> = const { Cell::new((8.0, 16.0)) };
}

/// The lane's own props.
struct Lane {
    spans: Vec<Span>,
    base: Vec<Base>,
    min: f64,
    max: f64,
    shape: Shape,
}

fn numbers(value: &Value) -> Vec<f64> {
    let Value::List(items) = value else { return Vec::new() };
    items.iter().filter_map(|item| as_number(&item.borrow())).collect()
}

fn list(props: &HashMap<String, Value>, key: &str) -> Vec<Value> {
    match props.get(key) {
        Some(Value::List(items)) => items.iter().map(|item| item.borrow().clone()).collect(),
        _ => Vec::new(),
    }
}

impl Lane {
    fn from_props(props: &HashMap<String, Value>) -> Self {
        let min = get_num(props, "min", 0.0);
        let max = get_num(props, "max", 1.0);
        let shape = match props.get("shape") {
            Some(Value::Keyword(name) | Value::String(name)) => match name.trim_start_matches(':') {
                "log" if min > 0.0 => Shape::Log,
                "cube" if min == 0.0 => Shape::Cube,
                "stepped" => Shape::Stepped,
                _ => Shape::Linear,
            },
            _ => Shape::Linear,
        };
        let spans = list(props, "spans")
            .iter()
            .filter_map(|span| {
                let map = get_map(span)?;
                let points: Vec<_> = match map.get("points") {
                    Some(Value::List(points)) => (points.iter())
                        .filter_map(|point| match numbers(&point.borrow())[..] {
                            [time, value] => Some((time, value)),
                            _ => None,
                        })
                        .collect(),
                    _ => Vec::new(),
                };
                (!points.is_empty()).then_some(Span {
                    id: map_number(span, "id")?,
                    start: map_number(span, "start")?,
                    end: map_number(span, "end")?,
                    recording: map_bool(span, "recording"),
                    points,
                })
            })
            .collect();
        let base = list(props, "base")
            .iter()
            .filter_map(|base| match numbers(base)[..] {
                [start, end, value] => Some(Base { start, end, value }),
                _ => None,
            })
            .collect();
        Self { spans, base, min, max: if max > min { max } else { min + 1.0 }, shape }
    }

    /// `value`'s height on the axis, 0..1, on the knob's own scale.
    fn height(&self, value: f64) -> f64 {
        let t = match self.shape {
            Shape::Log => (value.max(self.min) / self.min).ln() / (self.max / self.min).ln(),
            Shape::Cube => (value / self.max).cbrt(),
            _ => (value - self.min) / (self.max - self.min),
        };
        t.clamp(0.0, 1.0)
    }

    fn value(&self, height: f64) -> f64 {
        let t = height.clamp(0.0, 1.0);
        match self.shape {
            Shape::Log => self.min * (self.max / self.min).powf(t),
            Shape::Cube => self.max * t.powi(3),
            Shape::Linear => self.min + (self.max - self.min) * t,
            Shape::Stepped => self.min + ((self.max - self.min) * t).round(),
        }
    }

    /// The height of `span`'s curve at `time`.
    fn curve_height(&self, span: &Span, time: f64) -> f64 {
        let after = span.points.partition_point(|point| point.0 <= time);
        let Some(before) = after.checked_sub(1) else {
            return self.height(span.points[0].1);
        };
        let from = span.points[before];
        match span.points.get(after) {
            Some(to) if self.shape != Shape::Stepped && to.0 > from.0 => {
                let t = (time - from.0) / (to.0 - from.0);
                let (a, b) = (self.height(from.1), self.height(to.1));
                a + (b - a) * t
            }
            _ => self.height(from.1),
        }
    }

    /// The times a dragged point may be moved between.
    fn bounds(&self, grab: Grab, at: f64) -> (f64, f64) {
        match grab {
            Grab::Point { span, index } => {
                let span = &self.spans[span];
                let before = index.checked_sub(1).map_or(span.start, |before| span.points[before].0);
                (before, span.points.get(index + 1).map_or(span.end, |after| after.0))
            }
            Grab::OnSpan { span } => {
                let span = &self.spans[span];
                let after = span.points.partition_point(|point| point.0 <= at);
                (
                    after.checked_sub(1).map_or(span.start, |before| span.points[before].0),
                    // A new point belongs to the span it is dropped in, which
                    // its end is not part of.
                    span.points.get(after).map_or(span.end - END_GAP, |after| after.0),
                )
            }
            Grab::OnBase { base } => (self.base[base].start, self.base[base].end - END_GAP),
            Grab::Range { .. } => (0.0, f64::INFINITY),
        }
    }

    /// The lane as it looks with `drag` let go now.
    fn dragged(&mut self, drag: Drag) {
        match drag.grab {
            Grab::Point { span, index } => {
                if let Some(point) =
                    self.spans.get_mut(span).and_then(|span| span.points.get_mut(index))
                {
                    *point = drag.now;
                }
            }
            Grab::OnSpan { span } => {
                if let Some(span) = self.spans.get_mut(span) {
                    let at = span.points.partition_point(|point| point.0 <= drag.now.0);
                    span.points.insert(at, drag.now);
                }
            }
            Grab::OnBase { base } => {
                if base < self.base.len() {
                    let base = self.base.remove(base);
                    let mut points = vec![drag.now];
                    if drag.now.0 > base.start {
                        points.insert(0, (base.start, base.value));
                    }
                    let (start, end) = (base.start, base.end);
                    self.spans.push(Span { id: -1.0, start, end, recording: false, points });
                }
            }
            Grab::Range { .. } => {}
        }
    }
}

/// Keeps a point dropped at a span's end inside it, in beats.
const END_GAP: f64 = 1.0 / 256.0;

/// The part of the lane the curve has: all below the items' title bars.
fn body(view: &TimelineView) -> Rect {
    let content = view.content_rect();
    let bar = view.title_bar_height.min(content.height * 0.5);
    Rect { row: content.row + bar, height: content.height - bar, ..content }
}

/// The `:curve` a timeline shows; none while a pattern is being placed.
fn curve_props(node: &LayoutNode) -> Option<HashMap<String, Value>> {
    let curve = node.props.get("curve")?;
    let placing = get_num(&node.props, "placement-active", 0.0) > 0.0;
    if placing || matches!(curve, Value::Nil) { None } else { get_map(curve) }
}

/// Whether a press at `row` is the curve's rather than the items'.
pub(super) fn takes_press(node: &LayoutNode, col: f32, row: f32) -> bool {
    if curve_props(node).is_none() {
        return false;
    }
    let body = body(&TimelineView::from_node(node));
    row >= body.row && row < body.row + body.height && col >= body.col
}

/// Where the lane puts a time and a height, in cells.
struct Axes {
    view: TimelineView,
    values: Rect,
    cell: (f32, f32),
}

impl Axes {
    fn new(node: &LayoutNode, cell_w: f32, cell_h: f32) -> Self {
        let mut view = TimelineView::from_node(node);
        view.view_start = pixel_snapped_view_start(&view, cell_w);
        let values = value_rect(body(&view), cell_h);
        Self { view, values, cell: (cell_w.max(1.0), cell_h.max(1.0)) }
    }

    fn x(&self, time: f64) -> f32 {
        self.view.unclamped_x_for_time(time)
    }

    fn y(&self, height: f64) -> f32 {
        self.values.row + self.values.height * (1.0 - height as f32)
    }

    fn time(&self, col: f32) -> f64 {
        UnclampedTimeAxis::new(&self.view).time(col).max(0.0)
    }

    fn snapped(&self, time: f64, modifiers: KeyModifiers) -> f64 {
        if snap_bypassed(modifiers) {
            return time;
        }
        self.view.snap_value(time, self.view.effective_resize_snap(), false).max(0.0)
    }

    /// What a press at (`col`, `row`) takes hold of: a point, else the line,
    /// else a range.
    fn grab(&self, lane: &Lane, col: f32, row: f32) -> Grab {
        let reach = ui_design_px(POINT_REACH_PX);
        let near = (lane.spans.iter().enumerate())
            .filter(|(_, span)| !span.recording)
            .flat_map(|(at, span)| {
                span.points.iter().enumerate().map(move |(index, point)| (at, index, *point))
            })
            .filter_map(|(span, index, (time, value))| {
                let dx = (self.x(time) - col) * self.cell.0;
                let dy = (self.y(lane.height(value)) - row) * self.cell.1;
                let distance = dx.hypot(dy);
                (distance <= reach).then_some((distance, Grab::Point { span, index }))
            })
            .min_by(|a, b| a.0.total_cmp(&b.0));
        if let Some((_, point)) = near {
            return point;
        }
        let time = self.time(col);
        let on_line = |height: f64| {
            (self.y(height) - row).abs() * self.cell.1 <= ui_design_px(LINE_REACH_PX)
        };
        let inside = |start: f64, end: f64| start <= time && time < end;
        if let Some(at) = lane.spans.iter().position(|span| inside(span.start, span.end)) {
            let span = &lane.spans[at];
            if !span.recording && on_line(lane.curve_height(span, time)) {
                return Grab::OnSpan { span: at };
            }
        } else if let Some(at) = lane.base.iter().position(|base| inside(base.start, base.end)) {
            if on_line(lane.height(lane.base[at].value)) {
                return Grab::OnBase { base: at };
            }
        }
        Grab::Range { from: time }
    }
}

fn set_drag(widget_id: u64, drag: Option<Drag>) {
    if DRAG.replace(drag) != drag {
        bump_widget_state_revision(widget_id);
    }
}

fn set_hovered(widget_id: u64, grab: Grab) {
    let next = (!matches!(grab, Grab::Range { .. })).then_some((widget_id, grab));
    if HOVERED.replace(next) != next {
        bump_widget_state_revision(widget_id);
    }
}

fn action(kind: &str, entries: &[(&str, f64)]) -> WidgetEvent {
    let mut map = vec![("type", keyword(kind))];
    map.extend(entries.iter().map(|&(key, value)| (key, Value::Number(value))));
    WidgetEvent::Custom(action_map(map))
}

/// `value` as the readout beside a point shows it.
fn readout(props: &HashMap<String, Value>, lane: &Lane, value: f64) -> String {
    let choices = list(props, "choices");
    if !choices.is_empty() {
        let index = (value - lane.min).round().max(0.0) as usize;
        return choices.get(index).and_then(as_string).unwrap_or_default();
    }
    let shown =
        value * get_num(props, "display-scale", 1.0) + get_num(props, "display-offset", 0.0);
    let decimals = match shown.abs() {
        size if size >= 100.0 => 0,
        size if size >= 10.0 => 1,
        _ => 2,
    };
    let unit = props.get("unit").and_then(as_string).unwrap_or_default();
    match unit.as_str() {
        "" => format!("{shown:.decimals$}"),
        "%" => format!("{shown:.decimals$}%"),
        unit => format!("{shown:.decimals$} {unit}"),
    }
}

/// What a pointer event does to the curve; `None` for one that is not its.
pub(super) fn mouse_event(
    node: &LayoutNode,
    mouse_kind: MouseEventKind,
    local_col: f32,
    row: f32,
    modifiers: KeyModifiers,
    cell_w: f32,
    cell_h: f32,
) -> Option<MouseEventOutcome> {
    let id = node.widget_id;
    let drag = DRAG.get().filter(|drag| drag.widget_id == id);
    let Some(props) = curve_props(node) else {
        if drag.is_some() {
            set_drag(id, None);
        }
        return None;
    };
    if drag.is_none() && !takes_press(node, local_col, row) {
        if HOVERED.get().is_some_and(|(hovered, _)| hovered == id) {
            set_hovered(id, Grab::Range { from: 0.0 });
        }
        return None;
    }
    CELL.set((cell_w, cell_h));
    Some(match mouse_kind {
        MouseEventKind::Moved => {
            let axes = Axes::new(node, cell_w, cell_h);
            set_hovered(id, axes.grab(&Lane::from_props(&props), local_col, row));
            MouseEventOutcome::Consume
        }
        MouseEventKind::Down(MouseButton::Left) => {
            let axes = Axes::new(node, cell_w, cell_h);
            let lane = Lane::from_props(&props);
            let grab = axes.grab(&lane, local_col, row);
            let time = axes.time(local_col);
            let (origin, now) = match grab {
                Grab::Point { span, index } => {
                    let point = lane.spans[span].points[index];
                    ((point.0, lane.height(point.1)), point)
                }
                Grab::OnSpan { .. } | Grab::OnBase { .. } => {
                    let (lo, hi) = lane.bounds(grab, time);
                    let time = axes.snapped(time, modifiers).clamp(lo, hi.max(lo));
                    let height = match grab {
                        Grab::OnSpan { span } => lane.curve_height(&lane.spans[span], time),
                        Grab::OnBase { base } => lane.height(lane.base[base].value),
                        _ => unreachable!("a line was grabbed"),
                    };
                    ((time, height), (time, lane.value(height)))
                }
                Grab::Range { .. } => ((time, 0.0), (time, 0.0)),
            };
            let press = (local_col, row);
            set_drag(id, Some(Drag {
                widget_id: id, grab, press, origin, now, moved: false, moved_in_time: false,
            }));
            MouseEventOutcome::Consume
        }
        MouseEventKind::Drag(MouseButton::Left) => {
            let mut drag = drag?;
            let axes = Axes::new(node, cell_w, cell_h);
            let lane = Lane::from_props(&props);
            let travel = (local_col - drag.press.0) * cell_w;
            drag.moved_in_time |= travel.abs() > ui_design_px(TIME_SLACK_PX);
            drag.moved |= drag.moved_in_time || (row - drag.press.1).abs() * cell_h >= 1.0;
            let time = axes.time(local_col);
            match drag.grab {
                Grab::Range { from } => {
                    // Out to the grid on both sides, as a sweep over clips.
                    let step = axes.view.effective_resize_snap();
                    let out = |time: f64, up: bool| match (snap_bypassed(modifiers), up) {
                        _ if step <= 0.0 => time,
                        (true, _) => time,
                        (_, true) => (time / step).ceil() * step,
                        (_, false) => (time / step).floor() * step,
                    };
                    if drag.moved_in_time {
                        let (lo, hi) = (from.min(time), from.max(time));
                        drag.now = (out(lo, false).max(0.0), out(hi, true));
                    }
                }
                grab => {
                    // The lane may have changed under the drag.
                    let gone = match grab {
                        Grab::Point { span, index } => {
                            lane.spans.get(span).is_none_or(|span| index >= span.points.len())
                        }
                        Grab::OnSpan { span } => span >= lane.spans.len(),
                        Grab::OnBase { base } => base >= lane.base.len(),
                        Grab::Range { .. } => false,
                    };
                    if gone {
                        set_drag(id, None);
                        return Some(MouseEventOutcome::Consume);
                    }
                    let up = (drag.press.1 - row) / axes.values.height.max(f32::EPSILON);
                    drag.now.1 = lane.value(drag.origin.1 + up as f64);
                    if drag.moved_in_time {
                        let (lo, hi) = lane.bounds(grab, drag.origin.0);
                        drag.now.0 = axes.snapped(time, modifiers).clamp(lo, hi.max(lo));
                    }
                }
            }
            set_drag(id, Some(drag));
            MouseEventOutcome::Consume
        }
        MouseEventKind::Up(MouseButton::Left) => {
            let drag = drag?;
            set_drag(id, None);
            let (time, value) = drag.now;
            MouseEventOutcome::Dispatch(match drag.grab {
                Grab::Range { .. } => {
                    let end = if drag.moved_in_time { value } else { time };
                    action("select-range", &[("start", time), ("end", end)])
                }
                Grab::OnSpan { .. } | Grab::OnBase { .. } => {
                    action("add-point", &[("time", time), ("value", value)])
                }
                Grab::Point { span, index } => {
                    let lane = Lane::from_props(&props);
                    let Some(span) = lane.spans.get(span).filter(|_| drag.moved) else {
                        return Some(MouseEventOutcome::Consume);
                    };
                    action("move-point", &[
                        ("span", span.id),
                        ("index", index as f64),
                        ("time", time),
                        ("value", value),
                    ])
                }
            })
        }
        _ => return None,
    })
}

/// A double click on a point deletes it.
pub(super) fn double_click_event(node: &LayoutNode, local_col: f32, row: f32) -> Option<WidgetEvent> {
    let (cell_w, cell_h) = CELL.get();
    let lane = Lane::from_props(&curve_props(node)?);
    let grab = Axes::new(node, cell_w, cell_h).grab(&lane, local_col, row);
    let Grab::Point { span, index } = grab else { return None };
    set_drag(node.widget_id, None);
    Some(action("delete-point", &[("span", lane.spans[span].id), ("index", index as f64)]))
}

/// Delete clears the selected range.
pub(super) fn key_event(node: &LayoutNode, key: &WidgetKeyEvent) -> Option<WidgetEvent> {
    (selected_range(&curve_props(node)?).is_some() && matches!(key.code, KeyCode::Backspace | KeyCode::Delete))
        .then(|| action("delete-range", &[]))
}

/// `:selection (start end)`.
fn selected_range(props: &HashMap<String, Value>) -> Option<(f64, f64)> {
    match numbers(props.get("selection")?)[..] {
        [start, end] if end > start => Some((start, end)),
        _ => None,
    }
}

/// The curve over the lane's items, which dim under it.
pub(super) fn build_primitives(node: &LayoutNode, viewport: WidgetViewport) -> Vec<GpuPrimitive> {
    let mut primitives = Vec::new();
    let Some(props) = curve_props(node) else { return primitives };
    let axes = Axes::new(node, viewport.cell_w, viewport.cell_h);
    let content = body(&axes.view);
    if content.width <= 0.0 || axes.values.height <= 0.0 {
        return primitives;
    }
    let mut lane = Lane::from_props(&props);
    primitives.push(GpuPrimitive::Quad(GpuQuadPrimitive {
        x: content.col,
        y: content.row,
        width: content.width,
        height: content.height,
        color: axes.view.background_color.unwrap_or(theme::BUFFER_BG()).with_alpha(0.5),
    }));
    let drag = DRAG.get().filter(|drag| drag.widget_id == node.widget_id);
    let hovered = HOVERED.get().filter(|(id, _)| *id == node.widget_id && pointer_hovered(*id));
    let held = drag.map(|drag| drag.grab).or(hovered.map(|(_, grab)| grab));
    if let Some(drag) = drag {
        lane.dragged(drag);
    }
    let color = resolve_named_color(&props, "color", super::super::AUTOMATED_COLOR);
    let base_color = resolve_named_color(
        &props,
        "base-color",
        crate::backend::Color { r: 0.6, g: 0.6, b: 0.62, a: 1.0 },
    );
    let (left, right) = (content.col, content.col + content.width);
    let mut mesh = ShadedMesh::new();

    // What the patterns play, stepping where the value changes from one
    // clip straight to the next.
    let mut line: Vec<[f32; 2]> = Vec::new();
    let mut reached = f64::NEG_INFINITY;
    for (at, base) in lane.base.iter().enumerate() {
        if base.start != reached {
            mesh.push_polyline(&line, base_color.with_alpha(0.75), viewport, 0.6);
            line.clear();
        }
        reached = base.end;
        let (from, to) = (axes.x(base.start).max(left), axes.x(base.end).min(right));
        if to <= from {
            continue;
        }
        let y = axes.y(lane.height(base.value));
        line.extend([[from, y], [to, y]]);
        if drag.is_none() && held == Some(Grab::OnBase { base: at }) {
            mesh.push_polyline(&[[from, y], [to, y]], base_color, viewport, 1.0);
        }
    }
    mesh.push_polyline(&line, base_color.with_alpha(0.75), viewport, 0.6);

    // A point is a ring, the line cut out inside it; the one held is filled.
    let (dot, hole) = (ui_design_px(6.0), ui_design_px(3.0));
    let mut shown = None;
    for (at, span) in lane.spans.iter().enumerate() {
        let (from, to) = (axes.x(span.start).max(left), axes.x(span.end).min(right));
        if to <= from {
            continue;
        }
        let (first, last) = (axes.time(from), axes.time(to));
        let mut tops = vec![[from, axes.y(lane.curve_height(span, first))]];
        for (index, &(time, value)) in span.points.iter().enumerate() {
            if time <= first || time >= last {
                continue;
            }
            let x = axes.x(time);
            if let Some(before) = index.checked_sub(1).filter(|_| lane.shape == Shape::Stepped) {
                tops.push([x, axes.y(lane.height(span.points[before].1))]);
            }
            tops.push([x, axes.y(lane.height(value))]);
        }
        tops.push([to, axes.y(lane.curve_height(span, last))]);
        let floor = content.row + content.height;
        let bottoms: Vec<_> = tops.iter().map(|top| [top[0], floor]).collect();
        mesh.push_band(&tops, &bottoms, color.with_alpha(0.10));
        let on_line = drag.is_none() && held == Some(Grab::OnSpan { span: at });
        mesh.push_polyline(&tops, color, viewport, if on_line { 1.4 } else { 1.0 });

        // A dense recording keeps its line readable: a dot only where
        // there is room for one.
        let mut last_dot = f32::NEG_INFINITY;
        for (index, &(time, value)) in span.points.iter().enumerate() {
            let x = axes.x(time);
            let grabbed = match drag {
                Some(drag) => (time, value) == drag.now && !span.recording,
                None => held == Some(Grab::Point { span: at, index }),
            };
            if span.recording || x < left || x > right {
                continue;
            }
            if !grabbed && (x - last_dot) * viewport.cell_w < dot * 2.5 {
                continue;
            }
            last_dot = x;
            let center = [x, axes.y(lane.height(value))];
            mesh.push_disc_px(center, if grabbed { dot * 1.2 } else { dot }, color, viewport);
            if grabbed {
                shown = Some((center, value));
            } else {
                mesh.push_disc_px(center, hole, theme::BUFFER_BG(), viewport);
            }
        }
    }
    let swept = match drag {
        Some(Drag { grab: Grab::Range { .. }, now, moved_in_time, .. }) => moved_in_time.then_some(now),
        _ => selected_range(&props),
    };
    if let Some(now) = swept {
        let (from, to) = (axes.x(now.0).max(left), axes.x(now.1).min(right));
        if to > from {
            primitives.push(GpuPrimitive::Rect(GpuRectPrimitive {
                rect: Rect { col: from, width: to - from, ..content },
                color: theme::FG().with_alpha(0.12),
            }));
        }
    }
    mesh.push_into(&mut primitives);
    if let Some((center, value)) = shown {
        let text = readout(&props, &lane, value);
        let width = text.chars().count() as f32 * 0.62;
        // Beside the point, on the side with room.
        let col = if center[0] + 1.0 + width < right { center[0] + 1.0 } else { center[0] - 1.0 - width };
        let row = (center[1] - 1.0).clamp(content.row, (content.row + content.height - 0.9).max(content.row));
        primitives.push(GpuPrimitive::ProportionalText(GpuProportionalTextPrimitive {
            row,
            col: col.max(left),
            align_width: 0.0,
            h_align: 0.0,
            text,
            font_size: 9.5,
            scale: 1.0,
            fg: theme::FG(),
            bg: crate::backend::Color { r: 0.0, g: 0.0, b: 0.0, a: 0.0 },
            face: crate::ui::glyph_atlas::TextFace::Regular,
            fade_width: 0.0,
        }));
    }
    primitives
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::LayoutAnimationHints;

    /// 16 beats over 160 cells of 10 px: a beat is 10 cells.
    fn lane(spans: Vec<Value>, base: Vec<Value>) -> LayoutNode {
        let curve = [
            ("spans", list_value(spans)),
            ("base", list_value(base)),
            ("min", Value::Number(0.0)),
            ("max", Value::Number(1.0)),
        ];
        let props = [
            ("curve", map_value(curve.into_iter().collect())),
            ("view-start", Value::Number(0.0)),
            ("view-duration", Value::Number(16.0)),
            ("header-height", Value::Number(0.0)),
            ("sidebar-width", Value::Number(0.0)),
            ("resize-snap", Value::Number(1.0)),
            ("open-ended", Value::Bool(true)),
            ("on-action", Value::Keyword("act".into())),
        ];
        LayoutNode {
            widget_id: 77,
            stable_widget_id: None,
            subtree_root_id: None,
            parent_subtree_root_id: None,
            stable_key: None,
            widget_type: "timeline".into(),
            rect: Rect { col: 0.0, row: 0.0, width: 160.0, height: 4.0 },
            props: props.into_iter().map(|(key, value)| (key.to_string(), value)).collect(),
            children: Vec::new(),
            focusable: true,
            animation: LayoutAnimationHints::default(),
        }
    }

    fn row_list(numbers: &[f64]) -> Value {
        list_value(numbers.iter().map(|number| Value::Number(*number)).collect())
    }

    fn span() -> Value {
        map_value(vec![
            ("id", Value::Number(9.0)),
            ("start", Value::Number(0.0)),
            ("end", Value::Number(8.0)),
            ("points", list_value(vec![row_list(&[0.0, 0.0]), row_list(&[4.0, 1.0])])),
        ])
    }

    fn at(node: &LayoutNode, time: f64, height: f64) -> (f32, f32) {
        let axes = Axes::new(node, 10.0, 20.0);
        (axes.x(time), axes.y(height))
    }

    /// Press at the first (time, height), drag through the rest, let go.
    fn gesture(node: &LayoutNode, path: &[(f64, f64)]) -> Option<HashMap<String, Value>> {
        let send = |kind, (time, height)| {
            let (col, row) = at(node, time, height);
            TIMELINE_WIDGET
                .mouse_event(node, kind, col, row, None, None, KeyModifiers::NONE, 10.0, 20.0)
        };
        send(MouseEventKind::Down(MouseButton::Left), path[0]);
        for point in &path[1..] {
            send(MouseEventKind::Drag(MouseButton::Left), *point);
        }
        match send(MouseEventKind::Up(MouseButton::Left), path[path.len() - 1]) {
            MouseEventOutcome::Dispatch(WidgetEvent::Custom(event)) => get_map(&event),
            _ => None,
        }
    }

    fn assert_event(event: Option<HashMap<String, Value>>, kind: &str, expected: &[(&str, f64)]) {
        let event = event.expect("an event");
        assert!(matches!(&event["type"], Value::Keyword(name) if name == kind), "{event:?}");
        for (key, value) in expected {
            let got = as_number(&event[*key]).unwrap();
            assert!((got - value).abs() < 0.02, "{kind} {key}: {got}, not {value}");
        }
    }

    #[test]
    fn a_press_takes_the_point_the_line_or_the_time() {
        let node = lane(vec![span()], vec![row_list(&[8.0, 16.0, 0.5])]);
        assert!(gesture(&node, &[(4.0, 1.0)]).is_none(), "a click on a point edits nothing");
        // Up and down leaves the time alone; the pointer's offset is kept.
        assert_event(gesture(&node, &[(4.0, 1.0), (4.1, 0.6)]), "move-point",
            &[("span", 9.0), ("index", 1.0), ("time", 4.0), ("value", 0.6)]);
        // Sideways it follows the grid, and stops at the span's end.
        assert_event(gesture(&node, &[(4.0, 1.0), (6.2, 1.0)]), "move-point", &[("time", 6.0)]);
        assert_event(gesture(&node, &[(4.0, 1.0), (12.0, 1.0)]), "move-point", &[("time", 8.0)]);
        // On the curve, which is at 0.5 half way up.
        assert_event(gesture(&node, &[(2.0, 0.5)]), "add-point", &[("time", 2.0), ("value", 0.5)]);
        // On the patterns' line.
        assert_event(gesture(&node, &[(11.0, 0.5), (11.0, 0.9)]), "add-point",
            &[("time", 11.0), ("value", 0.9)]);
        // Anywhere else, a range out to the grid; a click selects nothing.
        assert_event(gesture(&node, &[(10.4, 0.05), (12.3, 0.05)]), "select-range",
            &[("start", 10.0), ("end", 13.0)]);
        assert_event(gesture(&node, &[(10.4, 0.05)]), "select-range", &[("start", 10.4), ("end", 10.4)]);
        assert!(DRAG.get().is_none());
    }

    #[test]
    fn a_double_click_deletes_a_point_and_nothing_else() {
        let node = lane(vec![span()], Vec::new());
        CELL.set((10.0, 20.0));
        let click = |time, height| {
            let (col, row) = at(&node, time, height);
            TIMELINE_WIDGET.double_click_event(&node, col, row, KeyModifiers::NONE)
        };
        let Some(WidgetEvent::Custom(event)) = click(4.0, 1.0) else { panic!("a delete") };
        assert_event(get_map(&event), "delete-point", &[("span", 9.0), ("index", 1.0)]);
        assert!(click(6.0, 0.2).is_none());
    }

    #[test]
    fn a_frequency_is_even_in_octaves_and_a_switch_steps() {
        let mut props = HashMap::new();
        props.insert("min".into(), Value::Number(20.0));
        props.insert("max".into(), Value::Number(20_480.0));
        props.insert("shape".into(), Value::Keyword("log".into()));
        let lane = Lane::from_props(&props);
        assert!((lane.height(640.0) - 0.5).abs() < 1.0e-9);
        assert!((lane.value(0.5) - 640.0).abs() < 1.0e-6);
        props.insert("min".into(), Value::Number(0.0));
        props.insert("max".into(), Value::Number(3.0));
        props.insert("shape".into(), Value::Keyword("stepped".into()));
        let lane = Lane::from_props(&props);
        assert_eq!(lane.value(0.4), 1.0);
        let held = Span { id: 0.0, start: 0.0, end: 8.0, recording: false, points: vec![(0.0, 0.0), (4.0, 3.0)] };
        assert_eq!((lane.curve_height(&held, 3.9), lane.curve_height(&held, 4.0)), (0.0, 1.0));
    }

    /// The items keep their title bars: only a press below them is the curve's.
    #[test]
    fn the_title_bars_stay_the_items() {
        let mut node = lane(vec![span()], Vec::new());
        node.props.insert("title-bar-height".into(), Value::Number(1.0));
        node.props.insert("items".into(), list_value(vec![map_value(vec![
            ("id", Value::Number(5.0)),
            ("lane", Value::Number(0.0)),
            ("start", Value::Number(0.0)),
            ("end", Value::Number(8.0)),
        ])]));
        let press = |row: f32| {
            let down = MouseEventKind::Down(MouseButton::Left);
            let sent = TIMELINE_WIDGET
                .mouse_event(&node, down, 40.0, row, None, None, KeyModifiers::NONE, 10.0, 20.0);
            let held = DRAG.take().is_some();
            let id = match sent {
                MouseEventOutcome::Dispatch(WidgetEvent::Custom(event)) => {
                    get_map(&event).and_then(|event| Some(numbers(event.get("ids")?)))
                }
                _ => None,
            };
            (held, id)
        };
        assert_eq!(press(0.5), (false, Some(vec![5.0])), "the bar selects its item");
        assert_eq!(press(2.5), (true, None), "below it the curve is held");
        node.props.insert("curve".into(), Value::Nil);
        let down = MouseEventKind::Down(MouseButton::Left);
        TIMELINE_WIDGET.mouse_event(&node, down, 40.0, 2.5, None, None, KeyModifiers::NONE, 10.0, 20.0);
        assert!(DRAG.get().is_none(), "no curve, nothing to hold");
    }
}
