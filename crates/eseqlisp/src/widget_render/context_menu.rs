//! Context menu: a pointer-anchored action-menu overlay (modal family).
//!
//! Unlike the `dropdown` (a value picker attached to a control), a
//! `context-menu` is an action menu opened at a pointer event — typically a
//! right-click. It reuses the modal overlay machinery (overlay stack entry of
//! kind `Modal`, subtree diversion into the overlay pass, focus/dismissal
//! intercepts keyed off `is_overlay_panel_widget`) with an anchored placement
//! policy instead of a centered one, and without a scrim.
//!
//! ```lisp
//! (context-menu :is-open (menu-open?) :anchor-col c :anchor-row r
//!               :on-close (fn () (close-menu!))
//!   (menu-item "Rename" :icon :pencil :shortcut "⌘R" :on-select (fn (info) ...))
//!   (menu-item "Change Pattern"
//!     (menu-item "Pattern 1" :checked true :on-select (fn (info) ...))
//!     (menu-item "Pattern 2" :on-select (fn (info) ...)))
//!   (menu-separator)
//!   (menu-item "Delete" :disabled true :on-select (fn (info) ...)))
//! ```

use std::collections::HashMap;

use super::WidgetDefinition;
use super::{
    GpuPrimitive, GpuProportionalTextPrimitive, GpuRectPrimitive, WidgetViewport,
    resolve_named_color,
};
use crate::backend::Color;
use crate::layout::{
    Constraints, DEFAULT_FONT_SIZE, LayoutCtx, LayoutNode, MeasureCtx, Rect, Size,
    current_frame_viewport, f64_to_f32, get_prop_num, get_prop_str,
};
use crate::vm::Value;

use super::{EventOutput, MouseEventOutcome, WidgetEvent};
use crossterm::event::{KeyModifiers, MouseButton, MouseEventKind};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// Menu rows span the panel width; text and hover insets come from the shared
/// popup-menu style rather than an additional context-menu-only gutter.
pub(crate) const PANEL_PADDING_COLS: f32 = 0.0;
/// Vertical content padding inside the panel, in rows.
pub(crate) const PANEL_PADDING_ROWS: f32 = super::menu_style::PANEL_PADDING_V;
/// Height of a `menu-item` row.
const ITEM_ROW_HEIGHT: f32 = super::menu_style::ROW_HEIGHT;
/// Height of a `menu-separator` row.
const SEPARATOR_ROW_HEIGHT: f32 = 0.6;
/// Minimum gap between an item's label and its right-aligned shortcut hint.
const SHORTCUT_GAP_COLS: f32 = 2.5;
/// Minimum panel content width, in columns.
const MIN_CONTENT_WIDTH: f32 = 8.0;
/// Fallback per-character width (cells at DEFAULT_FONT_SIZE) when no text
/// measurer is available (layout tests, TUI).
const APPROX_CHAR_WIDTH: f32 = super::menu_style::APPROX_CHAR_WIDTH;
/// Inner horizontal padding of a `menu-item` row (label inset / shortcut inset).
const ITEM_PADDING_COLS: f32 = super::menu_style::TEXT_PADDING_H;
pub struct ContextMenuWidget;
pub struct MenuItemWidget;
pub struct MenuSeparatorWidget;

pub static CONTEXT_MENU_WIDGET: ContextMenuWidget = ContextMenuWidget;
pub static MENU_ITEM_WIDGET: MenuItemWidget = MenuItemWidget;
pub static MENU_SEPARATOR_WIDGET: MenuSeparatorWidget = MenuSeparatorWidget;

/// The open submenu branch: the identities of its parent rows, outermost first.
/// At most one context menu is open, so there is one branch, and a menu knows
/// it as its own by holding the first row. The menu's own identity cannot key
/// it: a menu that is a `subtree` root keeps its old stable id through a
/// partial relayout and takes the tree's in a full one. Closed branches have
/// no layout children, so they cannot paint or receive input.
#[derive(Default)]
struct OpenBranch {
    path: Vec<u64>,
    /// The menu's stable id as last laid out, so its closed layout clears this.
    owner: Option<u64>,
}

#[derive(Default)]
struct MenuWindow {
    offset: usize,
    max_offset: usize,
    owner: u64,
}

thread_local! {
    static MENU_LAYOUT_OWNER: Cell<Option<u64>> = const { Cell::new(None) };
    static MENU_WINDOWS: RefCell<HashMap<u64, MenuWindow>> = RefCell::new(HashMap::new());
    static OPEN_BRANCH: RefCell<OpenBranch> = RefCell::new(OpenBranch::default());
}

fn identity(node: &LayoutNode) -> u64 {
    node.stable_widget_id.unwrap_or(node.widget_id)
}

/// The open menu closed: forget its submenu branch and scroll offsets.
pub(crate) fn close_branches() {
    OPEN_BRANCH.take();
    MENU_WINDOWS.take();
}

fn clear_menu_state(owner: u64) {
    OPEN_BRANCH.with_borrow_mut(|open| {
        if open.owner == Some(owner) { *open = OpenBranch::default(); }
    });
    MENU_WINDOWS.with(|windows| windows.borrow_mut().retain(|_, window| window.owner != owner));
}

/// Record `owner` as the open branch's menu if it holds the branch's first row.
fn claim_branch(owner: Option<u64>, rows: &[&Value]) {
    OPEN_BRANCH.with_borrow_mut(|open| {
        if let Some(first) = open.path.first()
            && rows.iter().any(|row| crate::ui::layout::get_stable_widget_id(row) == Some(*first))
        {
            open.owner = owner;
        }
    });
}

pub(crate) fn set_branch(node: &LayoutNode, path: Vec<u64>) -> bool {
    OPEN_BRANCH.with_borrow_mut(|open| {
        if open.path == path { return false; }
        *open = OpenBranch { path, owner: Some(identity(node)) };
        super::bump_widget_state_generation();
        true
    })
}

pub(crate) fn branch(node: &LayoutNode) -> Vec<u64> {
    OPEN_BRANCH.with_borrow(|open| match open.path.first() {
        Some(first) if node.children.iter().any(|row| identity(row) == *first) => open.path.clone(),
        _ => Vec::new(),
    })
}

fn branch_contains(id: u64) -> bool {
    OPEN_BRANCH.with_borrow(|open| open.path.contains(&id))
}

pub(crate) fn submenu_open(node: &LayoutNode) -> bool {
    branch_contains(identity(node))
}

pub(crate) fn has_submenu(node: &LayoutNode) -> bool {
    matches!(node.props.get("__has-submenu"), Some(Value::Bool(true)))
}

pub(crate) fn path_to_item(root: &LayoutNode, target: u64) -> Option<Vec<u64>> {
    for child in &root.children {
        if child.widget_id == target {
            return Some(if has_submenu(child) && !item_disabled(&child.props) {
                vec![identity(child)]
            } else { vec![] });
        }
        if let Some(mut path) = path_to_item(child, target) {
            if has_submenu(child) { path.insert(0, identity(child)); }
            return Some(path);
        }
    }
    None
}

pub(crate) fn scroll_window(node: &LayoutNode) -> (usize, usize) {
    MENU_WINDOWS.with(|windows| windows.borrow().get(&identity(node)).map(|window| (window.offset, window.max_offset)).unwrap_or_default())
}

pub(crate) fn scroll_panel(node: &LayoutNode, amount: isize, wrap: bool) -> bool {
    MENU_WINDOWS.with(|windows| {
        let mut windows = windows.borrow_mut();
        let Some(window) = windows.get_mut(&identity(node)) else { return false; };
        let MenuWindow { offset, max_offset: max, .. } = window;
        let next = if wrap && amount > 0 && *offset == *max { 0 }
            else if wrap && amount < 0 && *offset == 0 { *max }
            else { offset.saturating_add_signed(amount).min(*max) };
        if next == *offset { return false; }
        *offset = next;
        super::bump_widget_state_generation();
        true
    })
}

pub(crate) fn scroll_at(node: &LayoutNode, row: f32, col: f32, amount: isize) -> bool {
    for child in node.children.iter().rev() {
        if contains_panel(child, row, col) { return scroll_at(child, row, col, amount); }
    }
    scroll_panel(node, amount, false)
}

fn layout_rows(
    node: &Value, panel: Rect, children: &[&Value], sizes: Vec<Size>,
    build_child: &mut dyn FnMut(&Value, Rect, LayoutCtx) -> LayoutNode,
) -> Vec<LayoutNode> {
    let available = (panel.height - PANEL_PADDING_ROWS * 2.0).max(ITEM_ROW_HEIGHT);
    let mut tail_height = 0.0;
    let mut max_offset = children.len();
    for size in sizes.iter().rev() {
        if tail_height + size.height > available { break; }
        tail_height += size.height;
        max_offset -= 1;
    }
    let offset = crate::ui::layout::get_stable_widget_id(node).map(|id| MENU_WINDOWS.with(|windows| {
        let mut windows = windows.borrow_mut();
        let window = windows.entry(id).or_default();
        window.offset = window.offset.min(max_offset);
        window.max_offset = max_offset;
        window.owner = MENU_LAYOUT_OWNER.get().unwrap_or(id);
        window.offset
    })).unwrap_or(0);
    let start = panel.row + PANEL_PADDING_ROWS;
    let bottom = start + available;
    children.iter().zip(sizes).skip(offset).scan(start, |next, (child, size)| {
        if *next + size.height > bottom + 0.001 { return None; }
        let row = *next;
        *next += size.height;
        Some(build_child(child, Rect { row, col: panel.col + PANEL_PADDING_COLS,
            width: panel.width - PANEL_PADDING_COLS * 2.0, height: size.height }, LayoutCtx::default()))
    }).collect()
}

pub(crate) fn panel_bounds(node: &LayoutNode) -> Option<Rect> {
    let mut panel = panel_rect_from_children(&node.children)?;
    for child in &node.children {
        if let Some(other) = panel_bounds(child) {
            let right = (panel.col + panel.width).max(other.col + other.width);
            let bottom = (panel.row + panel.height).max(other.row + other.height);
            panel.col = panel.col.min(other.col);
            panel.row = panel.row.min(other.row);
            panel.width = right - panel.col;
            panel.height = bottom - panel.row;
        }
    }
    Some(panel)
}

pub(crate) fn contains_panel(node: &LayoutNode, row: f32, col: f32) -> bool {
    panel_rect_from_children(&node.children).is_some_and(|rect|
        row >= rect.row && row < rect.row + rect.height && col >= rect.col && col < rect.col + rect.width)
        || node.children.iter().any(|child| contains_panel(child, row, col))
}

// Each panel is a separate overlay clip segment. This preserves stacking even
// on backends that batch text and background primitives separately.
pub(crate) fn emit_panels(node: &LayoutNode, viewport: WidgetViewport, scroll_top: f32, max_rows: u16) {
    let Some(panel) = panel_rect_from_children(&node.children) else { return; };
    let screen_panel = Rect { col: panel.col - viewport.scroll_left,
        row: panel.row - viewport.scroll_top, ..panel };
    emit_menu_chrome(&node.props, screen_panel, viewport);
    super::push_overlay_primitive(GpuPrimitive::PushClipRect(screen_panel));
    for child in &node.children {
        let mut row = child.clone();
        row.children.clear();
        let mut primitives = Vec::new();
        super::collect_gpu_primitives_recursive(&row, viewport, scroll_top, max_rows, None, &mut primitives);
        for mut primitive in primitives {
            super::offset_primitive_x_mut(&mut primitive, -viewport.scroll_left, viewport);
            super::offset_primitive_y_mut(&mut primitive, -viewport.scroll_top, viewport);
            super::push_overlay_primitive(primitive);
        }
    }
    super::push_overlay_primitive(GpuPrimitive::PopClipRect);
    for child in &node.children { emit_panels(child, viewport, scroll_top, max_rows); }
}

fn value_is_open(node: &Value) -> bool {
    let Value::Map(map) = node else {
        return false;
    };
    // `:anchor nil` (no point yet) keeps the menu hidden.
    if matches!(anchor_point(node), Some(None)) {
        return false;
    }
    match map.get("is-open").map(|value| value.borrow().clone()) {
        Some(Value::Bool(open)) => open,
        Some(Value::Number(n)) => n > 0.5,
        Some(Value::ReactiveRef { slot, .. }) => crate::reactive::read_float_slot(&slot) > 0.5,
        _ => false,
    }
}

/// Numeric prop that may be a plain number or a reactive binding (the anchor
/// props accept bindings so apps can point them straight at state cells).
fn prop_f32(node: &Value, key: &str) -> Option<f32> {
    let Value::Map(map) = node else {
        return None;
    };
    match map.get(key).map(|value| value.borrow().clone()) {
        Some(Value::Number(n)) => Some(n as f32),
        Some(Value::ReactiveRef { slot, .. }) => {
            Some(crate::reactive::read_float_slot(&slot) as f32)
        }
        _ => None,
    }
}

/// The `:anchor` prop: `None` when absent, `Some(None)` when nil (or not a
/// point), else the point's `(col, row)`. A point is a map with `:col` and
/// `:row`, as a pointer event's `e.at` is.
fn anchor_point(node: &Value) -> Option<Option<(f32, f32)>> {
    let Value::Map(map) = node else {
        return None;
    };
    let anchor = map.get("anchor")?.borrow().clone();
    let Value::Map(point) = anchor else {
        return Some(None);
    };
    let coord = |key: &str| match point.get(key).map(|value| value.borrow().clone()) {
        Some(Value::Number(n)) => Some(n as f32),
        _ => None,
    };
    Some(coord("col").zip(coord("row")))
}

/// True when a `menu-item` layout node is disabled.
pub(crate) fn item_disabled(props: &HashMap<String, Value>) -> bool {
    match props.get("disabled") {
        Some(Value::Bool(disabled)) => *disabled,
        Some(Value::Number(n)) => *n > 0.5,
        _ => false,
    }
}

/// Anchored placement with flip + clamp: the panel opens with its top-left
/// corner at the anchor; if it would overflow the frame's right/bottom edge
/// it flips to the left/above the anchor, and is finally clamped fully inside
/// the frame on both axes.
pub(crate) fn anchored_panel_rect(
    anchor_col: f32,
    anchor_row: f32,
    width: f32,
    height: f32,
    frame: Rect,
) -> Rect {
    let width = width.clamp(1.0, frame.width.max(1.0));
    let height = height.clamp(1.0, frame.height.max(1.0));
    let right = frame.col + frame.width;
    let bottom = frame.row + frame.height;

    let col = if anchor_col + width <= right {
        anchor_col
    } else if anchor_col - width >= frame.col {
        anchor_col - width
    } else {
        right - width
    };
    let row = if anchor_row + height <= bottom {
        anchor_row
    } else if anchor_row - height >= frame.row {
        anchor_row - height
    } else {
        bottom - height
    };

    Rect {
        row: row.clamp(frame.row, (bottom - height).max(frame.row)),
        col: col.clamp(frame.col, (right - width).max(frame.col)),
        width,
        height,
    }
}

/// The panel rect implied by a laid-out context-menu's children: their
/// bounding box expanded by the panel padding. Used by `build_layout_node` to
/// inject the overlay geometry props (the render path cannot re-run child
/// measurement).
pub(crate) fn panel_rect_from_children(children: &[LayoutNode]) -> Option<Rect> {
    let first = children.first()?;
    let mut top = first.rect.row;
    let mut left = first.rect.col;
    let mut bottom = first.rect.row + first.rect.height;
    let mut right = first.rect.col + first.rect.width;
    for child in &children[1..] {
        top = top.min(child.rect.row);
        left = left.min(child.rect.col);
        bottom = bottom.max(child.rect.row + child.rect.height);
        right = right.max(child.rect.col + child.rect.width);
    }
    Some(Rect {
        row: top - PANEL_PADDING_ROWS,
        col: left - PANEL_PADDING_COLS,
        width: (right - left) + PANEL_PADDING_COLS * 2.0,
        height: (bottom - top) + PANEL_PADDING_ROWS * 2.0,
    })
}

fn measured_text_width(text: &str, font_size: f32, ctx: &MeasureCtx<'_>) -> f32 {
    match ctx.text_measurer {
        Some(measurer) if ctx.cell_w > 0.0 => {
            measurer.measure_text_px(text, font_size) / ctx.cell_w
        }
        _ => text.chars().count() as f32 * APPROX_CHAR_WIDTH * (font_size / DEFAULT_FONT_SIZE),
    }
}

/// A `menu-item`'s `:icon` (keyword or string) as a `button-icon` glyph id;
/// unknown names draw nothing and reserve no slot.
fn item_icon_value(value: &Value) -> Option<f32> {
    match value {
        Value::Keyword(name) | Value::String(name) => super::button::icon_name_value(name),
        _ => None,
    }
}

pub(crate) fn menu_item_select_info(node: &LayoutNode) -> Value {
    let mut info = HashMap::new();
    let mut insert = |key: &str, value: Value| {
        info.insert(key.to_string(), Rc::new(RefCell::new(value)));
    };
    insert("phase", Value::String("select".to_string()));
    if let Some(Value::String(text)) = node.props.get("text") {
        insert("text", Value::String(text.clone()));
    }
    if let Some(value) = node.props.get("value") {
        insert("value", value.clone());
    }
    Value::Map(info)
}

/// Panel border + background. Same chrome family as the dropdown menu and the
/// modal panel, with a tighter corner radius; no scrim behind it.
pub(crate) fn emit_menu_chrome(
    props: &HashMap<String, Value>,
    panel_rect: Rect,
    viewport: WidgetViewport,
) {
    let border_color =
        resolve_named_color(props, "border-color", crate::theme::DROPDOWN_MENU_BORDER());
    let panel_bg = resolve_named_color(props, "background-color", crate::theme::DROPDOWN_MENU_BG());
    super::menu_style::emit_panel_chrome(panel_rect, panel_bg, border_color, viewport);
}

impl WidgetDefinition for ContextMenuWidget {
    fn names(&self) -> &'static [&'static str] {
        &["context-menu"]
    }

    fn doc(&self) -> &'static str {
        "A pointer-anchored action menu (a right-click menu) drawn above everything; it takes \
no space where it is written. Its children are menu-item and menu-separator rows. It \
is open while :is-open is true and :anchor is a point (a map with :col and :row, \
which a pointer event's e.at is; nil keeps it closed); :anchor-col and :anchor-row \
are the plain-number alternative. The panel opens with its top-left corner at the \
anchor, flips left or up near the window edges, is at least 8 cells (or :width) \
wide, and a long menu scrolls with the wheel. :on-close receives no arguments and \
runs on Escape, on a click outside, and after any item is chosen; it is a request, \
so it must set the open flag false. The usual idiom imports eseq.view-kit :refer \
(open-menu! menu-of): keep (def-kind m :key () :state ((open false) (at :point \
:default nil))), call (open-menu! m e) from a widget's :on-right-click handler, and \
render (menu-of m items...), which builds the context-menu with :is-open m.open, \
:anchor m.at and an :on-close that clears m.open. Arrow keys move between items, \
Right opens a submenu, Left or Escape backs out. Example: (box :on-right-click \
(lambda (e) (open-menu! m e)) (v-stack (label \"Track\") (menu-of m (menu-item \
\"Rename\" :on-select (lambda (e) (rename!))) (menu-separator) (menu-item \"Delete\" \
:on-select (lambda (e) (delete!))))))"
    }

    fn completion_props(&self) -> &'static [&'static str] {
        &[
            "is-open",
            "anchor",
            "anchor-col",
            "anchor-row",
            "width",
            "on-close",
            "background-color",
            "border-color",
        ]
    }

    fn is_container(&self) -> bool {
        true
    }

    fn size_affecting_props(&self) -> &'static [&'static str] {
        &["is-open", "anchor", "anchor-col", "anchor-row", "width"]
    }

    fn bindable_props(&self) -> &'static [&'static str] {
        &["is-open", "anchor-col", "anchor-row"]
    }

    fn renders_own_focus(&self) -> bool {
        true
    }

    fn measure(
        &self,
        _node: &Value,
        _children: &[&Value],
        _constraints: Constraints,
        _ctx: &MeasureCtx<'_>,
        _measure_child: &mut dyn FnMut(&Value, Constraints) -> Option<Size>,
    ) -> Option<Size> {
        // Zero parent footprint, like the modal: opening the menu must never
        // shift the surrounding layout.
        Some(Size {
            width: 0.0,
            height: 0.0,
        })
    }

    fn layout_children(
        &self,
        node: &Value,
        area: Rect,
        children: &[&Value],
        aspect: f32,
        _measure_ctx: &MeasureCtx<'_>,
        _layout_ctx: LayoutCtx,
        measure_child: &mut dyn FnMut(&Value, Constraints) -> Option<Size>,
        build_child: &mut dyn FnMut(&Value, Rect, LayoutCtx) -> LayoutNode,
    ) -> Vec<LayoutNode> {
        if !value_is_open(node) {
            if let Some(id) = crate::ui::layout::get_stable_widget_id(node) {
                clear_menu_state(id);
            }
            return vec![];
        }
        let frame = current_frame_viewport().unwrap_or(area);
        let max_content_width = (frame.width - PANEL_PADDING_COLS * 2.0).max(1.0);
        let constraints = Constraints {
            min_width: 0.0,
            max_width: max_content_width,
            min_height: 0.0,
            max_height: f32::INFINITY,
            aspect,
        };
        let sizes: Vec<Size> = children
            .iter()
            .map(|child| {
                measure_child(child, constraints).unwrap_or(Size {
                    width: 0.0,
                    height: ITEM_ROW_HEIGHT,
                })
            })
            .collect();
        let content_width = sizes
            .iter()
            .map(|size| size.width)
            .fold(MIN_CONTENT_WIDTH, f32::max)
            .max(
                get_prop_num(node, "width")
                    .map(f64_to_f32)
                    .map(|w| w - PANEL_PADDING_COLS * 2.0)
                    .unwrap_or(0.0),
            )
            .min(max_content_width);
        let content_height: f32 = sizes.iter().map(|size| size.height).sum();

        let (anchor_col, anchor_row) = anchor_point(node).flatten().unwrap_or_else(|| {
            (
                prop_f32(node, "anchor-col").unwrap_or(frame.col),
                prop_f32(node, "anchor-row").unwrap_or(frame.row),
            )
        });
        let panel = anchored_panel_rect(
            anchor_col,
            anchor_row,
            content_width + PANEL_PADDING_COLS * 2.0,
            content_height + PANEL_PADDING_ROWS * 2.0,
            frame,
        );

        let owner = crate::ui::layout::get_stable_widget_id(node);
        claim_branch(owner, children);
        let previous_owner = MENU_LAYOUT_OWNER.replace(owner);
        let rows = layout_rows(node, panel, children, sizes, build_child);
        MENU_LAYOUT_OWNER.set(previous_owner);
        rows
    }
}

impl WidgetDefinition for MenuItemWidget {
    fn names(&self) -> &'static [&'static str] {
        &["menu-item"]
    }

    fn doc(&self) -> &'static str {
        "One row of a context-menu: (menu-item \"Label\" ...). Clicking it, or Enter while it \
has keyboard focus, calls :on-select with one map: :phase \"select\", :text (the \
label) and :value (the item's own :value prop, for one shared handler); the menu \
then asks to close through its :on-close. :disabled true greys the row out and \
ignores it. :checked marks a toggle: any :checked prop reserves a check column so \
labels line up, and true (or a number above 0.5) draws the tick. :icon names an icon \
drawn before the label; :shortcut shows a right-aligned key hint (display only, it \
binds nothing). menu-item children make it a submenu that opens on hover or Right \
arrow; such an item does not fire :on-select itself. Colours: :text-color, \
:hover-color, :icon-color, :shortcut-color; :font-size overrides the menu size. \
Example: (menu-item \"Snap to grid\" :checked snap? :shortcut \"Cmd-G\" :on-select \
(lambda (e) (set! snap? (not snap?))))"
    }

    fn completion_props(&self) -> &'static [&'static str] {
        &[
            "text",
            "value",
            "on-select",
            "disabled",
            "checked",
            "icon",
            "shortcut",
            "font-size",
            "text-color",
            "hover-color",
            "icon-color",
            "shortcut-color",
        ]
    }

    // Keyboard focus uses the same inset row as pointer hover. Do not let the
    // container collector paint its full-width square focus background too.
    fn renders_own_focus(&self) -> bool { true }

    fn is_container(&self) -> bool { true }

    fn layout_children(
        &self, node: &Value, area: Rect, children: &[&Value], aspect: f32,
        _measure_ctx: &MeasureCtx<'_>, _layout_ctx: LayoutCtx,
        measure_child: &mut dyn FnMut(&Value, Constraints) -> Option<Size>,
        build_child: &mut dyn FnMut(&Value, Rect, LayoutCtx) -> LayoutNode,
    ) -> Vec<LayoutNode> {
        let open = crate::ui::layout::get_stable_widget_id(node).is_some_and(branch_contains);
        if !open || children.is_empty() { return vec![]; }
        let frame = current_frame_viewport().unwrap_or(area);
        let sizes: Vec<_> = children.iter().map(|child| measure_child(child, Constraints {
            min_width: 0.0, max_width: frame.width, min_height: 0.0,
            max_height: f32::INFINITY, aspect,
        }).unwrap_or(Size { width: MIN_CONTENT_WIDTH, height: ITEM_ROW_HEIGHT })).collect();
        let width = sizes.iter().map(|size| size.width).fold(MIN_CONTENT_WIDTH, f32::max).min(frame.width);
        let height = sizes.iter().map(|size| size.height).sum::<f32>() + PANEL_PADDING_ROWS * 2.0;
        // Prefer the row's right edge; flip to its LEFT edge, not its right
        // anchor, so the child panel never covers the parent row.
        let col = if area.col + area.width + width <= frame.col + frame.width {
            area.col + area.width
        } else { (area.col - width).max(frame.col) };
        let top = (area.row - PANEL_PADDING_ROWS).min(frame.row + frame.height - height.min(frame.height)).max(frame.row);
        layout_rows(node, Rect { row: top, col, width, height: height.min(frame.height) }, children, sizes, build_child)
    }

    fn size_affecting_props(&self) -> &'static [&'static str] {
        &["text", "shortcut", "font-size", "checked", "icon"]
    }

    fn measure(
        &self,
        node: &Value,
        children: &[&Value],
        _constraints: Constraints,
        ctx: &MeasureCtx<'_>,
        _measure_child: &mut dyn FnMut(&Value, Constraints) -> Option<Size>,
    ) -> Option<Size> {
        let font_size = super::menu_style::menu_font_size_from_node(node);
        let text = get_prop_str(node, "text").unwrap_or_default();
        let mut width = ITEM_PADDING_COLS * 2.0 + measured_text_width(&text, font_size, ctx);
        if let Some(shortcut) = get_prop_str(node, "shortcut")
            && !shortcut.is_empty()
        {
            width += SHORTCUT_GAP_COLS + measured_text_width(&shortcut, font_size, ctx);
        }
        if !children.is_empty() { width += SHORTCUT_GAP_COLS; }
        if matches!(node, Value::Map(map) if map.contains_key("checked")) { width += 1.5; }
        if matches!(node, Value::Map(map) if map.get("icon").is_some_and(|icon| item_icon_value(&icon.borrow()).is_some())) {
            width += super::menu_style::ICON_SLOT_COLS;
        }
        Some(Size {
            width,
            height: ITEM_ROW_HEIGHT,
        })
    }

    fn mouse_event(
        &self,
        node: &LayoutNode,
        mouse_kind: MouseEventKind,
        _local_col: f32,
        _local_row: f32,
        _drag_start: Option<(f32, f32)>,
        _gesture: Option<&Value>,
        _modifiers: KeyModifiers,
        _cell_w: f32,
        _cell_h: f32,
    ) -> MouseEventOutcome {
        match mouse_kind {
            MouseEventKind::Down(MouseButton::Left) => {
                if item_disabled(&node.props) || has_submenu(node) {
                    return MouseEventOutcome::Consume;
                }
                if node.props.contains_key("on-select") {
                    return MouseEventOutcome::Dispatch(WidgetEvent::Custom(
                        menu_item_select_info(node),
                    ));
                }
                MouseEventOutcome::Consume
            }
            MouseEventKind::Up(MouseButton::Left) => MouseEventOutcome::Consume,
            _ => MouseEventOutcome::Ignore,
        }
    }

    fn handle_event(&self, node: &LayoutNode, event: WidgetEvent) -> Option<EventOutput> {
        let WidgetEvent::Custom(value) = event else {
            return None;
        };
        let callback = node.props.get("on-select")?.clone();
        Some(EventOutput {
            callback,
            args: vec![value],
        })
    }

    fn build_primitives(
        &self,
        _widget_type: &str,
        node: &LayoutNode,
        _viewport: WidgetViewport,
    ) -> Vec<GpuPrimitive> {
        let mut prims = Vec::new();
        let disabled = item_disabled(&node.props);
        let dim = |color: Color| {
            if disabled {
                Color::rgba(color.r, color.g, color.b, color.a * 0.4)
            } else {
                color
            }
        };
        if !disabled && (super::pointer_hovered(node.widget_id) || _viewport.focused_widget_id == Some(node.widget_id) || submenu_open(node)) {
            prims.push(super::menu_style::row_highlight_primitive(
                node.rect,
                resolve_named_color(&node.props, "hover-color", crate::theme::DROPDOWN_HOVER_BG()),
                _viewport,
            ));
        }
        let font_size = super::menu_style::menu_font_size_from_props(&node.props);
        let text_row = node.rect.row + (ITEM_ROW_HEIGHT - 1.0) * 0.5;
        let check_cols = if node.props.contains_key("checked") { 1.5 } else { 0.0 };
        let icon = node.props.get("icon").and_then(item_icon_value);
        if let Some(icon) = icon {
            prims.push(super::menu_style::icon_primitive(
                node.rect,
                node.rect.col + ITEM_PADDING_COLS + check_cols,
                font_size,
                icon,
                dim(resolve_named_color(
                    &node.props,
                    "icon-color",
                    resolve_named_color(&node.props, "text-color", crate::theme::DROPDOWN_FG()),
                )),
                _viewport,
            ));
        }
        let icon_cols = if icon.is_some() { super::menu_style::ICON_SLOT_COLS } else { 0.0 };
        if let Some(Value::String(text)) = node.props.get("text") {
            prims.push(GpuPrimitive::ProportionalText(
                GpuProportionalTextPrimitive {
                    row: text_row,
                    col: node.rect.col + ITEM_PADDING_COLS + check_cols + icon_cols,
                    align_width: 0.0,
                    h_align: 0.0,
                    text: text.clone(),
                    font_size,
                    scale: 1.0,
                    fg: dim(resolve_named_color(
                        &node.props,
                        "text-color",
                        crate::theme::DROPDOWN_FG(),
                    )),
                    bg: Color::rgba(0.0, 0.0, 0.0, 0.0),
                    face: crate::ui::glyph_atlas::TextFace::Regular,
                    fade_width: 0.0,
                },
            ));
        }
        let checked = matches!(node.props.get("checked"), Some(Value::Bool(true)))
            || matches!(node.props.get("checked"), Some(Value::Number(n)) if *n > 0.5);
        if checked {
            prims.push(super::menu_style::checkmark_primitive(
                node.rect, font_size, dim(crate::theme::DROPDOWN_CHECK()), _viewport,
            ));
        }
        if has_submenu(node) {
            prims.push(GpuPrimitive::ProportionalText(GpuProportionalTextPrimitive {
                row: text_row,
                col: node.rect.col + ITEM_PADDING_COLS,
                align_width: (node.rect.width - ITEM_PADDING_COLS * 2.0).max(0.0),
                h_align: 1.0,
                text: "›".to_string(),
                font_size, scale: 1.0,
                fg: dim(crate::theme::DROPDOWN_FG()), bg: Color::rgba(0.0, 0.0, 0.0, 0.0),
                face: crate::ui::glyph_atlas::TextFace::Regular,
                fade_width: 0.0,
            }));
        }
        if let Some(Value::String(shortcut)) = node.props.get("shortcut")
            && !shortcut.is_empty()
        {
            let fg = resolve_named_color(&node.props, "shortcut-color", {
                let base = crate::theme::DROPDOWN_FG();
                Color::rgba(base.r, base.g, base.b, base.a * 0.55)
            });
            prims.push(GpuPrimitive::ProportionalText(
                GpuProportionalTextPrimitive {
                    row: text_row,
                    col: node.rect.col + ITEM_PADDING_COLS,
                    align_width: (node.rect.width - ITEM_PADDING_COLS * 2.0).max(0.0),
                    h_align: 1.0,
                    text: shortcut.clone(),
                    font_size,
                    scale: 1.0,
                    fg: dim(fg),
                    bg: Color::rgba(0.0, 0.0, 0.0, 0.0),
                    face: crate::ui::glyph_atlas::TextFace::Regular,
                    fade_width: 0.0,
                },
            ));
        }
        prims
    }
}

impl WidgetDefinition for MenuSeparatorWidget {
    fn names(&self) -> &'static [&'static str] {
        &["menu-separator"]
    }

    fn doc(&self) -> &'static str {
        "A thin divider line between groups of menu-item rows inside a context-menu. It takes \
no children and no handlers; :color overrides the line colour (default: the menu \
border colour). Example: (menu-separator)"
    }

    fn completion_props(&self) -> &'static [&'static str] {
        &[
            "color",
        ]
    }

    fn measure(
        &self,
        _node: &Value,
        _children: &[&Value],
        _constraints: Constraints,
        _ctx: &MeasureCtx<'_>,
        _measure_child: &mut dyn FnMut(&Value, Constraints) -> Option<Size>,
    ) -> Option<Size> {
        // Minimal width so a separator never drives the menu width.
        Some(Size {
            width: 1.0,
            height: SEPARATOR_ROW_HEIGHT,
        })
    }

    fn build_primitives(
        &self,
        _widget_type: &str,
        node: &LayoutNode,
        viewport: WidgetViewport,
    ) -> Vec<GpuPrimitive> {
        let line_height = 1.0 / viewport.cell_h.max(1.0);
        vec![GpuPrimitive::Rect(GpuRectPrimitive {
            rect: Rect {
                row: node.rect.row + (node.rect.height - line_height) * 0.5,
                col: node.rect.col + ITEM_PADDING_COLS,
                width: (node.rect.width - ITEM_PADDING_COLS * 2.0).max(0.0),
                height: line_height,
            },
            color: resolve_named_color(&node.props, "color", crate::theme::DROPDOWN_MENU_BORDER()),
        })]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRAME: Rect = Rect {
        row: 0.0,
        col: 0.0,
        width: 100.0,
        height: 40.0,
    };

    #[test]
    fn panel_opens_below_and_right_of_the_anchor_when_it_fits() {
        let rect = anchored_panel_rect(10.0, 5.0, 20.0, 8.0, FRAME);
        assert!((rect.col - 10.0).abs() < 0.001);
        assert!((rect.row - 5.0).abs() < 0.001);
    }

    #[test]
    fn panel_flips_left_and_above_near_the_far_edges() {
        let rect = anchored_panel_rect(95.0, 38.0, 20.0, 8.0, FRAME);
        assert!((rect.col - 75.0).abs() < 0.001);
        assert!((rect.row - 30.0).abs() < 0.001);
    }

    #[test]
    fn panel_is_clamped_fully_inside_the_frame() {
        // Anchor near the corner of a frame too small to flip cleanly.
        let small = Rect {
            row: 0.0,
            col: 0.0,
            width: 15.0,
            height: 6.0,
        };
        let rect = anchored_panel_rect(14.0, 5.5, 12.0, 5.0, small);
        assert!(rect.col >= small.col - 0.001);
        assert!(rect.row >= small.row - 0.001);
        assert!(rect.col + rect.width <= small.col + small.width + 0.001);
        assert!(rect.row + rect.height <= small.row + small.height + 0.001);
    }

    #[test]
    fn oversized_panel_is_clamped_to_the_frame_dimensions() {
        let rect = anchored_panel_rect(10.0, 5.0, 500.0, 90.0, FRAME);
        assert!((rect.width - FRAME.width).abs() < 0.001);
        assert!((rect.height - FRAME.height).abs() < 0.001);
        assert!((rect.col - FRAME.col).abs() < 0.001);
        assert!((rect.row - FRAME.row).abs() < 0.001);
    }


    fn widget_node(kind: &str, props: &[(&str, Value)], children: Vec<Value>) -> Value {
        let mut map: HashMap<String, Rc<RefCell<Value>>> = HashMap::new();
        map.insert(
            "type".to_string(),
            Rc::new(RefCell::new(Value::String(kind.to_string()))),
        );
        for (key, value) in props {
            map.insert(key.to_string(), Rc::new(RefCell::new(value.clone())));
        }
        if !children.is_empty() {
            map.insert(
                "children".to_string(),
                Rc::new(RefCell::new(Value::List(
                    children
                        .into_iter()
                        .map(|child| Rc::new(RefCell::new(child)))
                        .collect(),
                ))),
            );
        }
        Value::Map(map)
    }

    fn find_widget<'a>(node: &'a LayoutNode, widget_type: &str) -> Option<&'a LayoutNode> {
        if node.widget_type == widget_type {
            return Some(node);
        }
        node.children
            .iter()
            .find_map(|child| find_widget(child, widget_type))
    }

    /// Regression (eseq-swo follow-up): the measure pass sized the panel from
    /// the shared popup font while the render pass drew the label at the tile's
    /// *inherited* font, so labels clipped (or the panel sat over-wide).
    /// Both sides must now resolve the same size.
    #[test]
    fn panel_width_and_row_font_agree_under_a_non_default_tile_font() {
        const LABEL: &str = "Rename this drum rack pad";
        let tile_font = 12.0_f32;
        assert!((tile_font - DEFAULT_FONT_SIZE).abs() > 0.01);
        assert!((tile_font - super::super::menu_style::MENU_FONT_SIZE).abs() > 0.01);

        let tree = widget_node(
            "box",
            &[("font-size", Value::Number(tile_font as f64))],
            vec![widget_node(
                "context-menu",
                &[
                    ("is-open", Value::Bool(true)),
                    ("anchor-col", Value::Number(2.0)),
                    ("anchor-row", Value::Number(2.0)),
                ],
                vec![widget_node(
                    "menu-item",
                    &[("text", Value::String(LABEL.to_string()))],
                    vec![],
                )],
            )],
        );

        let layout = crate::layout::LayoutEngine::new(120, 40, 1.0)
            .layout(&tree)
            .expect("layout");
        let item = find_widget(&layout, "menu-item").expect("menu-item laid out");

        // The layout pass really did inject the inherited tile font — without
        // it this test would pass vacuously.
        assert!(
            matches!(item.props.get("font-size"), Some(Value::Number(n)) if (*n as f32 - tile_font).abs() < 0.01),
            "expected the inherited tile font to be injected into the row props"
        );

        // Render side resolves to the shared popup font, not the tile font.
        let rendered = super::super::menu_style::menu_font_size_from_props(&item.props);
        assert!(
            (rendered - super::super::menu_style::MENU_FONT_SIZE).abs() < 0.001,
            "render font {rendered} should be the shared popup font"
        );

        // Measure side (which drives the panel width) used the same value.
        let width_at = |font_size: f32| {
            ITEM_PADDING_COLS * 2.0
                + LABEL.chars().count() as f32 * APPROX_CHAR_WIDTH * (font_size / DEFAULT_FONT_SIZE)
        };
        let expected = width_at(rendered);
        assert!(expected > MIN_CONTENT_WIDTH, "label must clear the min width");
        assert!(
            (item.rect.width - expected).abs() < 0.001,
            "panel row width {} should come from the rendered font ({expected}), not the tile font ({})",
            item.rect.width,
            width_at(tile_font)
        );
    }

    #[test]
    fn anchor_takes_a_point_and_nil_keeps_the_menu_hidden() {
        let point = |col: f64, row: f64| {
            Value::Map(HashMap::from([
                ("col".to_string(), Rc::new(RefCell::new(Value::Number(col)))),
                ("row".to_string(), Rc::new(RefCell::new(Value::Number(row)))),
            ]))
        };
        let menu = |anchor: Option<Value>| {
            let mut props = vec![("is-open", Value::Bool(true))];
            if let Some(anchor) = anchor {
                props.push(("anchor", anchor));
            }
            let tree = widget_node(
                "context-menu",
                &props,
                vec![widget_node(
                    "menu-item",
                    &[("text", Value::String("Clone scene".to_string()))],
                    vec![],
                )],
            );
            let layout = crate::layout::LayoutEngine::new(120, 40, 1.0)
                .layout(&tree)
                .expect("layout");
            find_widget(&layout, "menu-item").map(|item| item.rect)
        };
        let at = menu(Some(point(30.0, 12.0))).expect("open at the point");
        let cols = menu(None).expect("open at the frame corner");
        assert!(at.col > cols.col && at.row > cols.row, "{at:?} vs {cols:?}");
        assert!(
            (at.col - 30.0).abs() < 2.0 && (at.row - 12.0).abs() < 2.0,
            "{at:?}"
        );
        assert!(menu(Some(Value::Nil)).is_none(), "nil anchor: hidden");
    }

    #[test]
    fn checked_context_row_emits_finite_vector_mark_and_focus_highlight() {
        let tree = widget_node("context-menu", &[("is-open", Value::Bool(true))], vec![
            widget_node("menu-item", &[
                ("text", Value::String("Route".to_string())),
                ("checked", Value::Bool(true)),
            ], vec![]),
        ]);
        let layout = crate::layout::LayoutEngine::new(80, 30, 1.0).layout(&tree).unwrap();
        let item = find_widget(&layout, "menu-item").unwrap();
        assert!(item.rect.width.is_finite() && item.rect.width > 0.0);
        assert!(item.rect.height.is_finite() && item.rect.height > 0.0);
        let viewport = WidgetViewport {
            cell_w: 14.0, cell_h: 28.0, vp_w: 1120.0, vp_h: 840.0,
            time_seconds: 0.0, focused_widget_id: Some(item.widget_id),
            focused_branch: false, overlay_viewport_bottom: 30.0,
            scroll_top: 0.0, scroll_left: 0.0, inherited_hover: false,
        };
        let (primitives, _) = super::super::collect_gpu_primitives(item, viewport, 0.0, 30);
        assert!(!primitives.iter().any(|p| matches!(p, GpuPrimitive::Rect(_))),
            "menu focus must not add the generic square container background");
        for kind in ["dropdown", "dropdown-checkmark"] {
            let instance = primitives.iter().find_map(|p| match p {
                GpuPrimitive::WidgetInstance { widget_type, instance, .. } if widget_type == kind => Some(instance),
                _ => None,
            }).expect("shared menu shape");
            for axis in 0..2 {
                assert!(instance.ndc_min[axis].is_finite());
                assert!(instance.ndc_max[axis].is_finite());
                assert!((instance.ndc_max[axis] - instance.ndc_min[axis]).abs() > 0.0);
            }
        }
    }

    #[test]
    fn icon_row_draws_its_glyph_and_shifts_the_label_past_the_icon_slot() {
        // Long enough to clear MIN_CONTENT_WIDTH, so the icon slot shows in the width.
        const LABEL: &str = "Rename this drum rack pad";
        let row = |icon: Option<&str>| {
            let mut props = vec![("text", Value::String(LABEL.to_string()))];
            if let Some(icon) = icon {
                props.push(("icon", Value::Keyword(icon.to_string())));
            }
            let tree = widget_node("context-menu", &[("is-open", Value::Bool(true))], vec![
                widget_node("menu-item", &props, vec![]),
            ]);
            let layout = crate::layout::LayoutEngine::new(80, 30, 1.0).layout(&tree).unwrap();
            let item = find_widget(&layout, "menu-item").unwrap().clone();
            let viewport = WidgetViewport {
                cell_w: 14.0, cell_h: 28.0, vp_w: 1120.0, vp_h: 840.0,
                time_seconds: 0.0, focused_widget_id: None,
                focused_branch: false, overlay_viewport_bottom: 30.0,
                scroll_top: 0.0, scroll_left: 0.0, inherited_hover: false,
            };
            let (primitives, _) = super::super::collect_gpu_primitives(&item, viewport, 0.0, 30);
            let glyph = primitives.iter().find_map(|p| match p {
                GpuPrimitive::WidgetInstance { widget_type, instance, .. }
                    if widget_type == "button-icon" => Some(instance.value_t),
                _ => None,
            });
            let label_col = primitives.iter().find_map(|p| match p {
                GpuPrimitive::ProportionalText(text) if text.text == LABEL => Some(text.col - item.rect.col),
                _ => None,
            }).expect("label");
            (item.rect.width, glyph, label_col)
        };
        let (plain_width, plain_glyph, plain_col) = row(None);
        let (icon_width, icon_glyph, icon_col) = row(Some("pencil"));
        let (unknown_width, unknown_glyph, _) = row(Some("no-such-icon"));
        assert_eq!(plain_glyph, None);
        assert_eq!(icon_glyph, super::super::button::icon_name_value("pencil"));
        let slot = super::super::menu_style::ICON_SLOT_COLS;
        assert!((icon_col - plain_col - slot).abs() < 0.001);
        assert!((icon_width - plain_width - slot).abs() < 0.001);
        assert_eq!(unknown_glyph, None, "unknown icon names draw nothing");
        assert!((unknown_width - plain_width).abs() < 0.001, "and reserve no slot");
    }

    fn menu_item_node(props: &[(&str, Value)]) -> Value {
        let mut map = HashMap::new();
        for (key, value) in props {
            map.insert(key.to_string(), Rc::new(RefCell::new(value.clone())));
        }
        Value::Map(map)
    }

    fn measure_menu_item(node: &Value, inherited_font_size: f32) -> Size {
        let ctx = MeasureCtx {
            text_measurer: None,
            cell_w: 0.0,
            cell_h: 0.0,
            inherited_font_size,
        };
        MENU_ITEM_WIDGET
            .measure(
                node,
                &[],
                Constraints {
                    min_width: 0.0,
                    max_width: f32::INFINITY,
                    min_height: 0.0,
                    max_height: f32::INFINITY,
                    aspect: 1.0,
                },
                &ctx,
                &mut |_, _| None,
            )
            .unwrap()
    }

    #[test]
    fn menu_item_ignores_the_inherited_tile_font_size() {
        // The context menu is chrome: it must match a dropdown popup whatever
        // font the tile it was opened from happens to use.
        let node = menu_item_node(&[("text", Value::String("Rename".to_string()))]);
        let small = measure_menu_item(&node, 8.0);
        let large = measure_menu_item(&node, 24.0);
        assert!((small.width - large.width).abs() < 0.001);

        let expected = ITEM_PADDING_COLS * 2.0
            + "Rename".chars().count() as f32
                * APPROX_CHAR_WIDTH
                * (super::super::menu_style::MENU_FONT_SIZE / DEFAULT_FONT_SIZE);
        assert!((small.width - expected).abs() < 0.001);
    }

    #[test]
    fn explicit_font_size_still_overrides_the_shared_menu_default() {
        let node = menu_item_node(&[
            ("text", Value::String("Rename".to_string())),
            ("font-size", Value::Number(20.0)),
        ]);
        let measured = measure_menu_item(&node, 8.0);
        let expected = ITEM_PADDING_COLS * 2.0
            + "Rename".chars().count() as f32 * APPROX_CHAR_WIDTH * (20.0 / DEFAULT_FONT_SIZE);
        assert!((measured.width - expected).abs() < 0.001);
    }

    #[test]
    fn panel_rect_from_children_expands_their_bounding_box_by_the_padding() {
        let child = |row: f32, height: f32| LayoutNode {
            widget_id: 0,
            stable_widget_id: None,
            subtree_root_id: None,
            parent_subtree_root_id: None,
            stable_key: None,
            widget_type: "menu-item".to_string(),
            rect: Rect {
                row,
                col: 4.0,
                width: 12.0,
                height,
            },
            props: HashMap::new(),
            children: vec![],
            focusable: false,
            animation: Default::default(),
        };
        let rect = panel_rect_from_children(&[child(2.0, 1.4), child(3.4, 0.6)]).unwrap();
        assert!((rect.row - (2.0 - PANEL_PADDING_ROWS)).abs() < 0.001);
        assert!((rect.col - (4.0 - PANEL_PADDING_COLS)).abs() < 0.001);
        assert!((rect.width - (12.0 + PANEL_PADDING_COLS * 2.0)).abs() < 0.001);
        assert!((rect.height - (2.0 + PANEL_PADDING_ROWS * 2.0)).abs() < 0.001);
    }
}
