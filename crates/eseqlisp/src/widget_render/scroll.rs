use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

use super::{WidgetDefinition, WidgetEvent};
use crate::layout::{
    Constraints, LayoutCtx, LayoutNode, MeasureCtx, Rect, Size, f64_to_f32, get_prop_num,
    get_stable_widget_id, prop_is_keyword, prop_is_true,
};
use crate::vm::Value;

use super::{
    GpuPrimitive, GpuShadedMeshPrimitive, GpuShadedVertex, WidgetInstance, WidgetViewport,
    ndc_bounds,
};
use crate::backend::Color;

/// Rows over which content fades out toward an edge it is scrolled past.
const EDGE_FADE_ROWS: f32 = 1.8;
/// Rows of hidden content over which an edge's fade comes in, so it grows
/// with the first scroll instead of appearing at once.
const EDGE_FADE_ONSET_ROWS: f32 = 1.5;
/// How deep below a scroll its background is looked for.
const EDGE_FADE_BACKGROUND_DEPTH: usize = 4;

/// The colour a scroll's content fades into at its edges: the surface the
/// content sits on, so the fade shows on the content alone. That is
/// `:edge-fade-color`, else the scroll's own `:background-color`, else the
/// first opaque one down its chain of first children, else the buffer's.
fn edge_fade_color(node: &LayoutNode) -> Color {
    let named = |props: &HashMap<String, Value>, key: &str| {
        props.get(key).and_then(crate::theme::parse_color_value).filter(|color| color.a > 0.99)
    };
    let mut found = named(&node.props, "edge-fade-color").or_else(|| named(&node.props, "background-color"));
    let mut below = node.children.first();
    for _ in 0..EDGE_FADE_BACKGROUND_DEPTH {
        let Some(child) = below else { break };
        if found.is_some() {
            break;
        }
        found = named(&child.props, "background-color");
        below = child.children.first();
    }
    found.unwrap_or_else(crate::theme::BUFFER_BG)
}

/// The fade over a scroll's top and bottom edges: a gradient from `surface`
/// at the edge to clear, drawn only over an edge that hides content.
/// `hidden_above` and `hidden_below` are the rows scrolled out of view past
/// each edge.
fn edge_fade_mesh(
    rect: Rect,
    surface: Color,
    hidden_above: f32,
    hidden_below: f32,
) -> Option<GpuShadedMeshPrimitive> {
    let height = EDGE_FADE_ROWS.min(rect.height * 0.3);
    if height <= 0.0 || rect.width <= 0.0 {
        return None;
    }
    let mut vertices = Vec::new();
    let (left, right) = (rect.col, rect.col + rect.width);
    let shade = |alpha: f32| Color { a: alpha, ..surface };
    // `inward` is +1 from the top edge and -1 from the bottom one.
    let mut edge = |edge_row: f32, inward: f32, hidden: f32| {
        let strength = (hidden / EDGE_FADE_ONSET_ROWS).clamp(0.0, 1.0);
        if strength <= 0.003 {
            return;
        }
        // Bands ease the ramp: content is gone at the edge and mostly back
        // by the middle of the fade.
        let stops =
            [(0.0, strength), (0.25, strength * 0.62), (0.6, strength * 0.2), (1.0, 0.0)];
        for pair in stops.windows(2) {
            let (row_a, alpha_a) = (edge_row + inward * height * pair[0].0, pair[0].1);
            let (row_b, alpha_b) = (edge_row + inward * height * pair[1].0, pair[1].1);
            let vertex = |col: f32, row: f32, alpha: f32| GpuShadedVertex { point: [col, row], color: shade(alpha) };
            vertices.extend_from_slice(&[
                vertex(left, row_a, alpha_a),
                vertex(right, row_a, alpha_a),
                vertex(left, row_b, alpha_b),
                vertex(right, row_a, alpha_a),
                vertex(right, row_b, alpha_b),
                vertex(left, row_b, alpha_b),
            ]);
        }
    };
    edge(rect.row, 1.0, hidden_above);
    edge(rect.row + rect.height, -1.0, hidden_below);
    (!vertices.is_empty()).then_some(GpuShadedMeshPrimitive { vertices })
}

/// `rect` with its top and bottom moved out to whole pixels, as the scroll's
/// clip is (`ScissorRect::from_cells`). The fade has to reach the clip's edge:
/// a fade that stops at the fractional row leaves the last pixel row of
/// content at full strength, a bright line along the edge.
fn pixel_snapped_rows(rect: Rect, cell_h: f32) -> Rect {
    if cell_h <= 0.0 {
        return rect;
    }
    let top = (rect.row * cell_h).floor().max(0.0) / cell_h;
    let bottom = ((rect.row + rect.height) * cell_h).ceil() / cell_h;
    Rect { row: top, height: (bottom - top).max(0.0), ..rect }
}

// ── Scroll state ─────────────────────────────────────────────────────────────

#[derive(Clone, Debug, PartialEq)]
pub struct ScrollState {
    pub offset_y: f32,
    pub content_height: f32,
    pub viewport_height: f32,
    pub synced_selection: Option<String>,
    /// Last `:center-row` request honored (f32 bits), so a request only
    /// moves the view when it changes and manual scrolling holds otherwise.
    pub applied_center_bits: Option<u32>,
}

impl Default for ScrollState {
    fn default() -> Self {
        Self {
            offset_y: 0.0,
            content_height: 0.0,
            viewport_height: 0.0,
            synced_selection: None,
            applied_center_bits: None,
        }
    }
}

/// `:center-row R` (cells, may be a bound float) asks the view to keep the
/// band `[R, R + :center-span)` centered — the classic tracker follow: the
/// offset is `R + span/2 - viewport/2`, clamped at 0 so the first half-screen
/// of rows stays put, and at the bottom likewise. A negative R is "no
/// request". Only a changed request scrolls, so a wheel or drag in between
/// is not fought.
/// Returns whether the offset moved.
fn apply_center_request(state: &mut ScrollState, center: Option<f32>, span: f32) -> bool {
    let Some(center) = center.filter(|c| *c >= 0.0 && c.is_finite()) else {
        return false;
    };
    let bits = center.to_bits();
    if state.applied_center_bits == Some(bits) {
        return false;
    }
    state.applied_center_bits = Some(bits);
    if state.viewport_height <= 0.0 {
        return false;
    }
    let before = state.offset_y;
    state.offset_y = center + span * 0.5 - state.viewport_height * 0.5;
    clamp_offset(state);
    state.offset_y != before
}

fn center_request_from_props(props: &HashMap<String, Value>) -> (Option<f32>, f32) {
    let center = props
        .contains_key("center-row")
        .then(|| super::get_f32_prop(props, "center-row", -1.0));
    (center, super::get_f32_prop(props, "center-span", 1.0))
}

fn center_request_from_value(node: &Value) -> (Option<f32>, f32) {
    let Value::Map(map) = node else {
        return (None, 1.0);
    };
    let read = |key: &str, default: f32| -> f32 {
        match map.get(key).map(|cell| cell.borrow().clone()) {
            Some(Value::Number(n)) => n as f32,
            Some(Value::ReactiveRef { slot, .. }) => {
                crate::reactive::read_float_slot(&slot) as f32
            }
            _ => default,
        }
    };
    let center = map.contains_key("center-row").then(|| read("center-row", -1.0));
    (center, read("center-span", 1.0))
}

thread_local! {
    static SCROLL_STATES: RefCell<HashMap<u64, ScrollState>> = RefCell::new(HashMap::new());
    static CURRENT_EVENT_SCROLL_OFFSET: RefCell<Option<f32>> = const { RefCell::new(None) };
    // Scroll state keys (stable ids) whose state changed since the last drain.
    // Scroll changes are scoped to the owning scroll widget's subtree, so they
    // flow through the dirty-widget-id path instead of bumping the global
    // widget state generation (which would invalidate every tile's caches).
    static DIRTY_SCROLL_KEYS: RefCell<HashSet<u64>> = RefCell::new(HashSet::new());
    // Scroll state keys whose offset moved at RENDER time (a `:center-row`
    // follow) rather than through a gesture. A gesture already schedules the
    // relayout a virtualizing child needs; these did not, so the editor does.
    static RELAYOUT_SCROLL_KEYS: RefCell<HashSet<u64>> = RefCell::new(HashSet::new());
}

thread_local! {
    // `:scroll-group`: each grouped scroll's state key, its group's name, and
    // each group's member keys. Scrolls of one group share their offset, as
    // Ableton's session clip columns scroll together.
    static SCROLL_GROUP_OF: RefCell<HashMap<u64, String>> = RefCell::new(HashMap::new());
    static SCROLL_GROUP_MEMBERS: RefCell<HashMap<String, Vec<u64>>> = RefCell::new(HashMap::new());
}

thread_local! {
    // When each scroll (state key) last moved by a gesture, its group's
    // included, on the SDF clock: `:scrollbar :auto` shows the bar until
    // `:scrollbar-linger` seconds past it, then fades it out.
    static LAST_SCROLLED_AT: RefCell<HashMap<u64, f32>> = RefCell::new(HashMap::new());
}

/// How long an `:auto` scrollbar takes to fade out once its linger is up.
const SCROLLBAR_FADE_SECONDS: f32 = 0.3;
const DEFAULT_SCROLLBAR_LINGER_SECONDS: f32 = 0.8;

fn note_scrolled(key: u64) {
    let now = super::sdf_widget::current_sdf_time_fallback_seconds();
    LAST_SCROLLED_AT.with(|at| at.borrow_mut().insert(key, now));
}

fn scrollbar_autohides(node: &LayoutNode) -> bool {
    matches!(node.props.get("scrollbar"), Some(Value::Keyword(mode) | Value::String(mode)) if mode == "auto")
}

fn scrollbar_linger(node: &LayoutNode) -> f32 {
    match node.props.get("scrollbar-linger") {
        Some(Value::Number(seconds)) => (*seconds as f32).max(0.0),
        _ => DEFAULT_SCROLLBAR_LINGER_SECONDS,
    }
}

/// The scrollbar's opacity at `now`: 1 unless `:scrollbar :auto`, which
/// shows it only from a scroll until its linger is up, then fades it.
fn scrollbar_opacity(node: &LayoutNode, now: f32) -> f32 {
    if !scrollbar_autohides(node) {
        return 1.0;
    }
    let Some(at) = LAST_SCROLLED_AT.with(|last| last.borrow().get(&scroll_state_key(node)).copied()) else {
        return 0.0;
    };
    let past_linger = (now - at).max(0.0) - scrollbar_linger(node);
    if past_linger <= 0.0 {
        1.0
    } else {
        (1.0 - past_linger / SCROLLBAR_FADE_SECONDS).clamp(0.0, 1.0)
    }
}

/// `scrollbar_opacity` for the primitive cache key.
pub(crate) fn scrollbar_paint_opacity(node: &LayoutNode, now: f32) -> f32 {
    scrollbar_opacity(node, now)
}

fn group_name(value: Option<&Value>) -> Option<String> {
    match value {
        Some(Value::String(name) | Value::Keyword(name)) if !name.is_empty() => Some(name.clone()),
        _ => None,
    }
}

/// Record (or forget) scroll `key`'s `:scroll-group`. Joining a group, it
/// answers the offset the group's other members are at, for `key` to take.
fn register_scroll_group(key: u64, group: Option<String>) -> Option<f32> {
    let previous = SCROLL_GROUP_OF.with(|of| {
        let mut of = of.borrow_mut();
        match &group {
            Some(name) if of.get(&key) == Some(name) => None,
            Some(name) => Some(of.insert(key, name.clone())),
            None => of.remove(&key).map(Some),
        }
    });
    let previous = previous?;
    SCROLL_GROUP_MEMBERS.with(|members| {
        let mut members = members.borrow_mut();
        if let Some(old) = previous.and_then(|name| members.get_mut(&name)) {
            old.retain(|member| *member != key);
        }
        let name = group?;
        let list = members.entry(name).or_default();
        let joined_at = list.iter().find(|member| **member != key).map(|member| scroll_offset_y(*member));
        if !list.contains(&key) {
            list.push(key);
        }
        joined_at
    })
}

/// The other scrolls of `key`'s group follow its offset, each clamped to
/// its own content (and marked dirty to repaint).
fn follow_scroll_group(key: u64, offset_y: f32) {
    let Some(group) = SCROLL_GROUP_OF.with(|of| of.borrow().get(&key).cloned()) else {
        return;
    };
    let others: Vec<u64> = SCROLL_GROUP_MEMBERS
        .with(|members| members.borrow().get(&group).cloned().unwrap_or_default())
        .into_iter()
        .filter(|member| *member != key)
        .collect();
    for member in others {
        note_scrolled(member);
        let mut state = get_scroll_state(member);
        state.offset_y = offset_y;
        clamp_offset(&mut state);
        set_scroll_state(member, state);
    }
}

pub fn take_relayout_scroll_keys() -> HashSet<u64> {
    RELAYOUT_SCROLL_KEYS.with(|keys| std::mem::take(&mut *keys.borrow_mut()))
}

pub fn get_scroll_state(widget_id: u64) -> ScrollState {
    SCROLL_STATES.with(|s| s.borrow().get(&widget_id).cloned().unwrap_or_default())
}

/// The inverse of `event_content_row`: a rect-space row (a widget's own
/// top-left, reported when an activation carries no pointer position) in the
/// viewport space pointer events arrive in.
pub fn event_viewport_row(content_row: f32) -> f32 {
    content_row - current_event_scroll_offset()
}

/// `get_scroll_state(key).offset_y` without cloning the state.
pub fn scroll_offset_y(key: u64) -> f32 {
    SCROLL_STATES.with(|s| s.borrow().get(&key).map_or(0.0, |state| state.offset_y))
}

pub fn set_scroll_state(widget_id: u64, state: ScrollState) {
    let changed = SCROLL_STATES.with(|s| {
        let mut states = s.borrow_mut();
        let old = states.insert(widget_id, state.clone());
        old.as_ref() != Some(&state)
    });
    if changed {
        DIRTY_SCROLL_KEYS.with(|keys| keys.borrow_mut().insert(widget_id));
    }
}

pub fn take_dirty_scroll_keys() -> HashSet<u64> {
    DIRTY_SCROLL_KEYS.with(|keys| std::mem::take(&mut *keys.borrow_mut()))
}

pub fn has_dirty_scroll_keys() -> bool {
    DIRTY_SCROLL_KEYS.with(|keys| !keys.borrow().is_empty())
}

pub fn scroll_state_key(node: &LayoutNode) -> u64 {
    node.stable_widget_id.unwrap_or(node.widget_id)
}

pub fn scroll_state_key_for_value(node: &Value) -> Option<u64> {
    get_stable_widget_id(node)
}

/// Per-event scroll context for child widgets that need to map pointer input
/// into content coordinates inside a scroll container.
pub fn current_event_scroll_offset() -> f32 {
    CURRENT_EVENT_SCROLL_OFFSET.with(|offset| offset.borrow().unwrap_or(0.0))
}

/// A pointer row as handed to a widget event, mapped into the content space
/// its layout rect lives in. Pointer rows arrive in the enclosing `scroll`
/// container's viewport space (tile scroll already folded in), so any
/// comparison against `node.rect` needs this; the pointer `:row` reported to
/// Lisp stays unshifted, since context-menu anchors expect that space.
pub fn event_content_row(local_row: f32) -> f32 {
    local_row + current_event_scroll_offset()
}

pub fn set_current_event_scroll_offset(offset_y: Option<f32>) {
    CURRENT_EVENT_SCROLL_OFFSET.with(|offset| *offset.borrow_mut() = offset_y);
}

/// Clamp an existing scroll offset when content/viewport dimensions change.
fn clamp_offset(state: &mut ScrollState) {
    let max_scroll = (state.content_height - state.viewport_height).max(0.0);
    state.offset_y = state.offset_y.clamp(0.0, max_scroll);
}

fn stick_to_bottom_enabled(node: &LayoutNode) -> bool {
    matches!(node.props.get("stick-to-bottom"), Some(Value::Bool(true)))
}

fn stick_to_bottom_enabled_value(node: &Value) -> bool {
    matches!(
        crate::layout::get_map(node).and_then(|props| props.get("stick-to-bottom").cloned()),
        Some(Value::Bool(true))
    )
}

fn current_content_height(node: &LayoutNode) -> f32 {
    if let Some(child) = node.children.first()
        && let Some(height) = super::tree::current_content_height(child)
    {
        return height;
    }
    node.props
        .get("_content_height")
        .and_then(|v| {
            if let Value::Number(n) = v {
                Some(*n as f32)
            } else {
                None
            }
        })
        .unwrap_or(0.0)
}

fn sync_selected_child_into_view(node: &LayoutNode, state: &mut ScrollState) {
    let Some(child) = node.children.first() else {
        return;
    };
    let Some((selection_key, selected_row, row_height)) = super::tree::selection_view_hint(child)
    else {
        state.synced_selection = None;
        return;
    };
    if state.synced_selection.as_deref() == Some(selection_key.as_str()) {
        return;
    }

    let row_top = selected_row as f32 * row_height;
    let row_bottom = row_top + row_height;
    if row_top < state.offset_y {
        state.offset_y = row_top;
    } else if row_bottom > state.offset_y + state.viewport_height {
        state.offset_y = row_bottom - state.viewport_height;
    }
    state.synced_selection = Some(selection_key);
    clamp_offset(state);
}

pub(crate) fn sync_node_state(node: &LayoutNode) -> ScrollState {
    let content_height = current_content_height(node);
    let viewport_height = node.rect.height;

    let key = scroll_state_key(node);
    let joined_at = register_scroll_group(key, group_name(node.props.get("scroll-group")));
    let mut state = get_scroll_state(key);
    if let Some(offset_y) = joined_at {
        state.offset_y = offset_y;
    }
    let old_content_height = state.content_height;
    let old_max_scroll = (state.content_height - state.viewport_height).max(0.0);
    let was_at_bottom = state.offset_y >= old_max_scroll - 0.001;
    state.content_height = content_height;
    state.viewport_height = viewport_height;
    sync_selected_child_into_view(node, &mut state);
    if stick_to_bottom_enabled(node) && (old_content_height <= 0.0 || was_at_bottom) {
        state.offset_y = (state.content_height - state.viewport_height).max(0.0);
    }
    let (center, span) = center_request_from_props(&node.props);
    if apply_center_request(&mut state, center, span) {
        RELAYOUT_SCROLL_KEYS.with(|keys| keys.borrow_mut().insert(key));
    }
    clamp_offset(&mut state);
    set_scroll_state(key, state.clone());
    state
}

fn sync_layout_state(node: &Value, content_height: f32, viewport_height: f32) -> ScrollState {
    let Some(key) = scroll_state_key_for_value(node) else {
        return ScrollState {
            content_height,
            viewport_height,
            ..ScrollState::default()
        };
    };

    let joined_at = register_scroll_group(
        key,
        group_name(crate::layout::get_map(node).and_then(|props| props.get("scroll-group").cloned()).as_ref()),
    );
    let mut state = get_scroll_state(key);
    if let Some(offset_y) = joined_at {
        state.offset_y = offset_y;
    }
    let old_content_height = state.content_height;
    let old_max_scroll = (state.content_height - state.viewport_height).max(0.0);
    let was_at_bottom = state.offset_y >= old_max_scroll - 0.001;
    state.content_height = content_height;
    state.viewport_height = viewport_height;
    if stick_to_bottom_enabled_value(node) && (old_content_height <= 0.0 || was_at_bottom) {
        state.offset_y = (state.content_height - state.viewport_height).max(0.0);
    }
    let (center, span) = center_request_from_value(node);
    apply_center_request(&mut state, center, span);
    clamp_offset(&mut state);
    set_scroll_state(key, state.clone());
    state
}

// ── Widget definition ────────────────────────────────────────────────────────

pub struct ScrollWidget;

pub static SCROLL_WIDGET: ScrollWidget = ScrollWidget;

impl WidgetDefinition for ScrollWidget {
    fn names(&self) -> &'static [&'static str] {
        &["scroll"]
    }

    fn doc(&self) -> &'static str {
        "A vertically scrolling viewport around ONE child (wrap several in a v-stack). The \
child is laid out at the scroll's width with unbounded height and clipped, with a \
thin scrollbar on the right when it is taller than the viewport. The scroll's \
natural height is 0, so give it :height N, or :flex 1 inside a column with room (the \
usual form: (scroll :width :fill :flex 1 ...)), or :fit-content true to report the \
content height so a parent sizes it to its content and clips only when space runs \
out (pair with :shrink 1 in a v-stack). Width is :width N or the parent's width. \
Wheel and trackpad scroll vertically only; sideways gestures pass through. \
:stick-to-bottom true keeps the view at the end as content grows (a log) unless the \
user has scrolled up. :center-row R (cells, a number or a bound value) scrolls so \
the band from R to R + :center-span (default 1) is centred, only when R changes, so \
manual scrolling is not fought; a negative R is no request. A tree child's selected \
row is scrolled into view automatically. A child with :height :fill gets at least \
the viewport height. Content fades out toward an edge that has more scrolled past \
it, into :edge-fade-color (default: the :background-color of the scroll or of what \
it holds, else the buffer's); :edge-fade false turns that off. Give the scroll a :key so its position survives rebuilds. \
Scrolls sharing a :scroll-group name scroll together: one scrolled moves the others to \
the same offset (each clamped to its own content), and one joining takes theirs. \
:scrollbar :auto hides the scrollbar until the scroll moves, then shows it for \
:scrollbar-linger seconds (default 0.8) and fades it out. \
Example: (scroll :key \"log\" :width :fill :flex 1 :stick-to-bottom true (v-stack \
(each lines |l i| (label l :key (str \"line-\" i)))))"
    }

    fn completion_props(&self) -> &'static [&'static str] {
        &[
            "width",
            "height",
            "fit-content",
            "stick-to-bottom",
            "center-row",
            "center-span",
            "edge-fade",
            "edge-fade-color",
            "scroll-group",
            "scrollbar",
            "scrollbar-linger",
        ]
    }

    fn is_container(&self) -> bool {
        true
    }

    fn size_affecting_props(&self) -> &'static [&'static str] {
        &["padding", "fit-content"]
    }

    fn bindable_props(&self) -> &'static [&'static str] {
        &["center-row"]
    }

    fn measure(
        &self,
        node: &Value,
        children: &[&Value],
        constraints: Constraints,
        _ctx: &MeasureCtx<'_>,
        measure_child: &mut dyn FnMut(&Value, Constraints) -> Option<Size>,
    ) -> Option<Size> {
        // Width: use explicit :width, or fill available space (like a block element).
        // Falls back to child width only if max_width is unbounded.
        let explicit_width = get_prop_num(node, "width").map(f64_to_f32);
        let explicit_height = get_prop_num(node, "height").map(f64_to_f32);
        let fit_content = prop_is_true(node, "fit-content");
        let needs_child_width = explicit_width.is_none() && constraints.max_width >= f32::MAX;
        let needs_child_height = explicit_height.is_none() && fit_content;
        let child_size = if needs_child_width || needs_child_height {
            let child_max_width = explicit_width.unwrap_or(constraints.max_width);
            children.first().and_then(|child| {
                measure_child(
                    child,
                    Constraints {
                        max_width: child_max_width,
                        max_height: f32::INFINITY,
                        ..constraints
                    },
                )
            })
        } else {
            None
        };
        let width = explicit_width.unwrap_or_else(|| {
            if constraints.max_width < f32::MAX {
                constraints.max_width
            } else {
                child_size.map(|s| s.width).unwrap_or(0.0)
            }
        });
        // `:fit-content true` reports the content height as the natural height,
        // so a parent can size the scroll to its content and only clip (via
        // `:shrink`) when space runs out.
        let height = match explicit_height {
            Some(height) => height,
            None if fit_content => child_size.map(|s| s.height).unwrap_or(0.0),
            None => 0.0,
        };
        Some(Size { width, height })
    }

    fn layout_children(
        &self,
        _node: &Value,
        area: Rect,
        children: &[&Value],
        _aspect: f32,
        _measure_ctx: &MeasureCtx<'_>,
        _layout_ctx: LayoutCtx,
        measure_child: &mut dyn FnMut(&Value, Constraints) -> Option<Size>,
        build_child: &mut dyn FnMut(&Value, Rect, LayoutCtx) -> LayoutNode,
    ) -> Vec<LayoutNode> {
        let Some(child) = children.first() else {
            return vec![];
        };

        // Measure child with full parent width but unbounded height
        let child_size = measure_child(
            child,
            Constraints {
                min_width: 0.0,
                max_width: area.width,
                min_height: 0.0,
                max_height: f32::INFINITY,
                aspect: 1.0,
            },
        )
        .unwrap_or(Size {
            width: area.width,
            height: area.height,
        });

        // A fill child has the viewport as its minimum extent, not its maximum:
        // short content can distribute spare space while long content still scrolls.
        let content_height = if prop_is_keyword(child, "height", "fill") {
            child_size.height.max(area.height)
        } else {
            child_size.height
        };

        // Child is positioned at scroll container's origin with full content height.
        // The scroll offset is applied at render time, not here.
        let child_rect = Rect {
            row: area.row,
            col: area.col,
            width: area.width,
            height: content_height,
        };

        let scroll_state = sync_layout_state(_node, content_height, area.height);
        let child_layout_ctx = LayoutCtx::with_scroll(scroll_state.offset_y, area.height);

        vec![build_child(child, child_rect, child_layout_ctx)]
    }

    fn captures_scroll_gesture(&self, _node: &LayoutNode) -> bool {
        true
    }

    /// An `:auto` scrollbar animates its fade-out after a scroll.
    fn wants_animation_frames(&self, node: &LayoutNode) -> bool {
        scrollbar_autohides(node) && {
            let now = super::sdf_widget::current_sdf_time_fallback_seconds();
            let opacity = scrollbar_opacity(node, now);
            opacity > 0.0
        }
    }

    fn animation_frame_policy(&self) -> super::AnimationFramePolicy {
        super::AnimationFramePolicy::RuntimeState
    }

    fn scroll_gesture_event(
        &self,
        node: &LayoutNode,
        _local_col: f32,
        _local_row: f32,
        delta_x: f32,
        delta_y: f32,
    ) -> Option<WidgetEvent> {
        // This widget only scrolls vertically. A mostly-sideways gesture is
        // not ours: returning None lets the editor fall through to the tile's
        // smooth horizontal widget scroll, so a wide buffer (the tracker)
        // pans under a pinned viewport instead of swallowing the swipe.
        if delta_x != 0.0 && delta_x.abs() > delta_y.abs() {
            return None;
        }
        let key = scroll_state_key(node);
        let mut state = get_scroll_state(key);

        // Update dimensions from current child state; tree children can change
        // visible height via expand/collapse without changing widget props.
        state.content_height = current_content_height(node);
        state.viewport_height = node
            .props
            .get("_viewport_height")
            .and_then(|v| {
                if let Value::Number(n) = v {
                    Some(*n as f32)
                } else {
                    None
                }
            })
            .unwrap_or(state.viewport_height);

        // Trackpad delta_y: negative = scroll content up (reveal below), positive = scroll down
        // We want: scrolling down (two-finger swipe up) increases offset_y
        let scroll_speed = 0.05; // cells per pixel-delta
        state.offset_y -= delta_y * scroll_speed;
        clamp_offset(&mut state);

        register_scroll_group(key, group_name(node.props.get("scroll-group")));
        let offset_y = state.offset_y;
        set_scroll_state(key, state);
        note_scrolled(key);
        follow_scroll_group(key, offset_y);

        // Return Custom(Nil) to trigger a redraw without invoking a Lisp callback
        Some(WidgetEvent::Custom(Value::Nil))
    }

    fn fragment_shader(
        &self,
        _widget_type: &str,
        backend: super::ShaderBackend,
    ) -> Option<&'static str> {
        SCROLL_FRAGMENT_SHADER.source(backend)
    }

    fn build_primitives(
        &self,
        widget_type: &str,
        node: &LayoutNode,
        viewport: WidgetViewport,
    ) -> Vec<GpuPrimitive> {
        let state = sync_node_state(node);
        let content_height = state.content_height;
        let viewport_height = state.viewport_height;

        // No scrollbar if content fits
        if content_height <= viewport_height || viewport_height <= 0.0 {
            return Vec::new();
        }

        // The scrollbar is drawn as a thin vertical strip on the right edge.
        // The shader handles the rounded pill shape internally.
        let bar_width: f32 = 0.4; // cells
        let bar_rect = Rect {
            row: node.rect.row,
            col: node.rect.col + node.rect.width - bar_width,
            width: bar_width,
            height: viewport_height,
        };
        let (ndc_min, ndc_max) = ndc_bounds(bar_rect, viewport);
        let px_w = bar_rect.width * viewport.cell_w;
        let px_h = bar_rect.height * viewport.cell_h;

        let max_scroll = (content_height - viewport_height).max(1.0);
        let scroll_ratio = state.offset_y / max_scroll;
        let thumb_ratio = (viewport_height / content_height).clamp(0.05, 1.0);

        let opacity = scrollbar_opacity(node, viewport.time_seconds);
        let mut primitives = Vec::new();
        if super::get_bool_prop(&node.props, "edge-fade", true) {
            let view = pixel_snapped_rows(Rect { height: viewport_height, ..node.rect }, viewport.cell_h);
            let hidden_below = content_height - viewport_height - state.offset_y;
            // Resolving the surface colour walks props: only when an edge hides content.
            let mesh = (state.offset_y.max(hidden_below) > 0.005)
                .then(|| edge_fade_mesh(view, edge_fade_color(node), state.offset_y, hidden_below))
                .flatten();
            if let Some(mesh) = mesh {
                primitives.push(GpuPrimitive::ForegroundMesh(mesh));
            }
        }
        if opacity <= 0.0 {
            return primitives;
        }
        primitives.push(GpuPrimitive::WidgetInstance {
            widget_type: widget_type.to_string(),
            instance: WidgetInstance {
                ndc_min,
                ndc_max,
                value_t: scroll_ratio,
                orientation: 0.0,
                itime: viewport.time_seconds,
                // uniform_a.x = thumb height ratio, uniform_a.y = track padding (cells)
                uniform_a: [thumb_ratio, 0.15, 0.0, 0.0],
                uniform_b: [0.0; 4],
                uniform_c: [0.0; 4],
                uniform_d: [0.0; 4],
                // color_a = thumb color (semi-transparent white)
                color_a: [1.0, 1.0, 1.0, 0.35 * opacity],
                // color_b = track color
                color_b: [1.0, 1.0, 1.0, 0.06 * opacity],
                color_c: [0.0, 0.0, 1.0, 1.0], // full UV bounds
                color_d: [0.0; 4],
                corner_radius: 1.0,
                pixel_aspect: if px_h > 0.0 { px_w / px_h } else { 1.0 },
            },
            is_background: false,
        });
        primitives
    }
}

#[cfg(test)]
mod edge_fade_tests {
    use super::*;

    fn view() -> Rect {
        Rect { row: 10.0, col: 2.0, width: 30.0, height: 20.0 }
    }

    fn edge_fade_mesh(rect: Rect, above: f32, below: f32) -> Option<GpuShadedMeshPrimitive> {
        super::edge_fade_mesh(rect, Color::rgba(0.2, 0.3, 0.4, 1.0), above, below)
    }

    fn rows(mesh: &GpuShadedMeshPrimitive) -> (f32, f32) {
        mesh.vertices.iter().fold((f32::MAX, f32::MIN), |(low, high), vertex| {
            (low.min(vertex.point[1]), high.max(vertex.point[1]))
        })
    }

    #[test]
    fn the_fade_reaches_the_pixel_edges_of_the_clip() {
        // 2.3 rows of 10 px starts mid-pixel at 23 px and ends at 23 + 71.5.
        let rect = Rect { row: 2.33, col: 0.0, width: 10.0, height: 7.12 };
        let snapped = super::pixel_snapped_rows(rect, 10.0);
        assert!((snapped.row * 10.0 - 23.0).abs() < 1e-3, "{snapped:?}");
        assert!(((snapped.row + snapped.height) * 10.0 - 95.0).abs() < 1e-3, "{snapped:?}");
        // Already on whole pixels: unchanged.
        let whole = Rect { row: 2.0, col: 0.0, width: 10.0, height: 7.0 };
        assert_eq!(super::pixel_snapped_rows(whole, 10.0), whole);
    }

    #[test]
    fn an_edge_with_nothing_hidden_past_it_is_not_faded() {
        assert!(edge_fade_mesh(view(), 0.0, 0.0).is_none());
        // Scrolled to the end: only the top edge hides content.
        let top = edge_fade_mesh(view(), 8.0, 0.0).expect("top shade");
        assert_eq!(rows(&top), (10.0, 11.8));
        let bottom = edge_fade_mesh(view(), 0.0, 8.0).expect("bottom shade");
        assert_eq!(rows(&bottom), (28.2, 30.0));
    }

    #[test]
    fn the_fade_is_the_surface_colour_solid_at_the_edge_clear_inside_and_grows_with_the_scroll() {
        let alpha_at_edge = |hidden: f32| {
            let mesh = edge_fade_mesh(view(), hidden, 0.0).expect("top shade");
            let at = |row: f32| {
                mesh.vertices.iter().find(|vertex| vertex.point[1] == row).expect("row").color.a
            };
            assert_eq!(at(11.8), 0.0);
            assert!(mesh.vertices.iter().all(|vertex| vertex.color.g == 0.3));
            at(10.0)
        };
        assert!(alpha_at_edge(0.5) < alpha_at_edge(1.0));
        assert_eq!(alpha_at_edge(1.5), 1.0);
        assert_eq!(alpha_at_edge(40.0), 1.0);
    }

    #[test]
    fn edge_fade_false_omits_the_fade_mesh_while_keeping_the_scrollbar() {
        let layout_scroll = |id: u64, extra_props: Vec<Value>| {
            let mut args = vec![
                Value::Keyword("__stable-widget-id".to_string()),
                Value::Number(id as f64),
                Value::Keyword("width".to_string()),
                Value::Number(30.0),
                Value::Keyword("height".to_string()),
                Value::Number(20.0),
            ];
            args.extend(extra_props);
            args.push(crate::widgets::build_widget(
                "box",
                vec![
                    Value::Keyword("width".to_string()),
                    Value::Number(30.0),
                    Value::Keyword("height".to_string()),
                    Value::Number(60.0),
                ],
            ));
            let tree = crate::widgets::build_widget("scroll", args);
            let engine = crate::layout::LayoutEngine::new(80, 30, 1.0);
            let node = engine.layout(&tree).expect("scroll layout");
            let mut state = sync_node_state(&node);
            state.offset_y = 10.0;
            set_scroll_state(scroll_state_key(&node), state);
            node
        };
        let viewport = WidgetViewport {
            vp_w: 800.0,
            vp_h: 600.0,
            cell_w: 10.0,
            cell_h: 20.0,
            scroll_top: 0.0,
            scroll_left: 0.0,
            overlay_viewport_bottom: 30.0,
            focused_widget_id: None,
            focused_branch: false,
            inherited_hover: false,
            time_seconds: 0.0,
        };

        let with_fade_node = layout_scroll(910_001, vec![]);
        let with_fade = SCROLL_WIDGET.build_primitives("scroll", &with_fade_node, viewport);
        assert!(
            with_fade.iter().any(|p| matches!(p, GpuPrimitive::ForegroundMesh(_))),
            "default scroll should emit the edge fade mesh when scrolled past an edge"
        );
        assert!(
            with_fade.iter().any(|p| matches!(p, GpuPrimitive::WidgetInstance { .. })),
            "default scroll should emit the scrollbar"
        );

        let without_fade_node = layout_scroll(
            910_002,
            vec![Value::Keyword("edge-fade".to_string()), Value::Bool(false)],
        );
        let without_fade = SCROLL_WIDGET.build_primitives("scroll", &without_fade_node, viewport);
        assert!(
            !without_fade.iter().any(|p| matches!(p, GpuPrimitive::ForegroundMesh(_))),
            ":edge-fade false must omit the edge fade mesh"
        );
        assert!(
            without_fade.iter().any(|p| matches!(p, GpuPrimitive::WidgetInstance { .. })),
            ":edge-fade false should still emit the scrollbar"
        );
    }

    #[test]
    fn an_auto_scrollbar_shows_on_scroll_lingers_then_fades_out() {
        use super::super::WidgetDefinition;
        let tree = crate::widgets::build_widget(
            "scroll",
            vec![
                Value::Keyword("__stable-widget-id".to_string()),
                Value::Number(910_101.0),
                Value::Keyword("scrollbar".to_string()),
                Value::Keyword("auto".to_string()),
                Value::Keyword("width".to_string()),
                Value::Number(30.0),
                Value::Keyword("height".to_string()),
                Value::Number(20.0),
                crate::widgets::build_widget(
                    "box",
                    vec![
                        Value::Keyword("width".to_string()),
                        Value::Number(30.0),
                        Value::Keyword("height".to_string()),
                        Value::Number(60.0),
                    ],
                ),
            ],
        );
        let node = crate::layout::LayoutEngine::new(80, 30, 1.0).layout(&tree).expect("scroll layout");
        sync_node_state(&node);
        let at = |time_seconds: f32| WidgetViewport {
            vp_w: 800.0,
            vp_h: 600.0,
            cell_w: 10.0,
            cell_h: 20.0,
            scroll_top: 0.0,
            scroll_left: 0.0,
            overlay_viewport_bottom: 30.0,
            focused_widget_id: None,
            focused_branch: false,
            inherited_hover: false,
            time_seconds,
        };
        let thumb_alpha = |time: f32| {
            SCROLL_WIDGET.build_primitives("scroll", &node, at(time)).iter().find_map(|p| match p {
                GpuPrimitive::WidgetInstance { instance, .. } => Some(instance.color_a[3]),
                _ => None,
            })
        };
        let now = super::super::sdf_widget::current_sdf_time_fallback_seconds();
        assert_eq!(thumb_alpha(now), None, "hidden before any scroll");
        assert!(!ScrollWidget.wants_animation_frames(&node));

        ScrollWidget.scroll_gesture_event(&node, 0.0, 0.0, 0.0, -40.0).expect("scrolled");
        let t0 = super::super::sdf_widget::current_sdf_time_fallback_seconds();
        assert_eq!(thumb_alpha(t0), Some(0.35), "shown while scrolling");
        assert!(ScrollWidget.wants_animation_frames(&node), "frames until it has faded");
        assert_eq!(thumb_alpha(t0 + 0.7), Some(0.35), "it lingers");
        let fading = thumb_alpha(t0 + 0.8 + 0.15).expect("fading");
        assert!(fading > 0.1 && fading < 0.25, "half way through its fade: {fading}");
        assert_eq!(thumb_alpha(t0 + 1.2), None, "gone after the fade");
    }
}

// ── Metal shader ─────────────────────────────────────────────────────────────

const SCROLL_FRAGMENT_SHADER: super::ShaderSources = super::ShaderSources::both(r#"
fragment float4 widget_frag(WidgetVaryings in [[stage_in]])
{
    float2 uv = in.uv;
    float aspect = in.aspect;

    // Uniforms: value_t = scroll position [0,1]
    //           uniform_a.x = thumb height ratio (viewport/content)
    //           uniform_a.y = horizontal padding in normalized coords
    float scroll_t = in.value_t;
    float thumb_ratio = in.uniform_a.x;
    float pad = in.uniform_a.y;

    // Thumb vertical position and size in UV space
    float thumb_h = max(thumb_ratio, 0.04);
    float thumb_y = scroll_t * (1.0 - thumb_h);

    // Thumb horizontal bounds (centered pill, narrow)
    float bar_left = pad;
    float bar_right = 1.0 - pad;
    float bar_cx = 0.5;
    float bar_hw = (bar_right - bar_left) * 0.5;

    // SDF for the thumb pill (rounded rect)
    // Map to centered coords for the thumb
    float2 thumb_center = float2(bar_cx, thumb_y + thumb_h * 0.5);
    float2 half_size = float2(bar_hw, thumb_h * 0.5);

    // Pill radius = half the width (fully round on short axis)
    float radius = min(half_size.x * aspect, half_size.y);

    // Aspect-correct SDF
    float2 p = float2((uv.x - thumb_center.x) * aspect, uv.y - thumb_center.y);
    float2 q = abs(p) - float2(half_size.x * aspect - radius, half_size.y - radius);
    float dist = length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - radius;

    // Anti-aliased edge
    float edge = fwidth(dist) * 1.0;
    float thumb_mask = smoothstep(edge, -edge, dist);

    // Thumb color with alpha
    float4 thumb_color = in.color_a;
    float4 result = float4(thumb_color.rgb, thumb_color.a * thumb_mask);

    // Discard fully transparent pixels
    if (result.a < 0.002) { discard_fragment(); }

    return result;
}
"#, super::wgsl::SCROLL_FRAGMENT_SHADER);

#[cfg(test)]
mod center_row_tests {
    use super::*;

    fn state(viewport: f32, content: f32) -> ScrollState {
        ScrollState {
            content_height: content,
            viewport_height: viewport,
            ..ScrollState::default()
        }
    }

    #[test]
    fn scrolls_of_one_scroll_group_scroll_together() {
        use super::WidgetDefinition;
        let layout_scroll = |id: u64, group: &str, content: f64| {
            let tree = crate::widgets::build_widget(
                "scroll",
                vec![
                    Value::Keyword("__stable-widget-id".to_string()),
                    Value::Number(id as f64),
                    Value::Keyword("scroll-group".to_string()),
                    Value::String(group.to_string()),
                    Value::Keyword("width".to_string()),
                    Value::Number(30.0),
                    Value::Keyword("height".to_string()),
                    Value::Number(20.0),
                    crate::widgets::build_widget(
                        "box",
                        vec![
                            Value::Keyword("width".to_string()),
                            Value::Number(30.0),
                            Value::Keyword("height".to_string()),
                            Value::Number(content),
                        ],
                    ),
                ],
            );
            let node = crate::layout::LayoutEngine::new(80, 30, 1.0).layout(&tree).expect("scroll layout");
            sync_node_state(&node);
            node
        };
        let a = layout_scroll(97101, "clips", 60.0);
        let b = layout_scroll(97102, "clips", 60.0);
        let short = layout_scroll(97103, "clips", 26.0);
        let other = layout_scroll(97104, "elsewhere", 60.0);
        take_dirty_scroll_keys();

        // Scrolling one moves its group, each clamped to its own content.
        ScrollWidget.scroll_gesture_event(&a, 0.0, 0.0, 0.0, -200.0).expect("scrolled");
        assert_eq!(scroll_offset_y(scroll_state_key(&a)), 10.0);
        assert_eq!(scroll_offset_y(scroll_state_key(&b)), 10.0, "the group follows");
        assert_eq!(scroll_offset_y(scroll_state_key(&short)), 6.0, "clamped to its own content");
        assert_eq!(scroll_offset_y(scroll_state_key(&other)), 0.0, "another group stays");
        let dirty = take_dirty_scroll_keys();
        assert!(dirty.contains(&97102) && dirty.contains(&97103), "followers repaint: {dirty:?}");

        // One joining the group takes its offset.
        let late = layout_scroll(97105, "clips", 60.0);
        assert_eq!(scroll_offset_y(scroll_state_key(&late)), 10.0);
    }

    #[test]
    fn center_row_holds_the_top_until_the_row_passes_the_middle() {
        let mut s = state(20.0, 64.0);
        apply_center_request(&mut s, Some(3.0), 1.0);
        assert_eq!(s.offset_y, 0.0, "row 3 is above the middle of a 20-row view");
        apply_center_request(&mut s, Some(9.5), 1.0);
        assert_eq!(s.offset_y, 0.0, "row 9.5 sits exactly on the middle");
        apply_center_request(&mut s, Some(30.0), 1.0);
        assert_eq!(s.offset_y, 20.5, "past the middle the row is kept centered");
        apply_center_request(&mut s, Some(63.0), 1.0);
        assert_eq!(s.offset_y, 44.0, "clamped at the bottom");
    }

    #[test]
    fn a_repeated_center_request_does_not_fight_manual_scrolling() {
        let mut s = state(20.0, 64.0);
        apply_center_request(&mut s, Some(30.0), 1.0);
        s.offset_y = 5.0;
        apply_center_request(&mut s, Some(30.0), 1.0);
        assert_eq!(s.offset_y, 5.0);
        apply_center_request(&mut s, Some(-1.0), 1.0);
        assert_eq!(s.offset_y, 5.0, "negative is no request");
    }
}
