use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use crate::backend::Color;
use crate::host::BufferId;
use crate::editor::widget_focus::AutoFocusMark;
use crate::layout::{LayoutNode, Rect};
use crate::mode::{BufferMode, TokenSpan};
use crate::ui::hit::HitGrid;
use crate::vm::Value;

pub type TileId = u32;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TileFrameCacheKey {
    pub buffer_id: BufferId,
    pub frame_state_revision: u64,
    pub widget_tree_revision: u64,
    pub layout_revision: u64,
    pub text_scroll_top: usize,
    pub widget_scroll_top_bits: u32,
    pub widget_scroll_left_bits: u32,
    pub viewport_width: usize,
    pub viewport_height: usize,
    pub exact_viewport_width_bits: u32,
    pub exact_viewport_height_bits: u32,
    pub text_cell_width_scale_bits: u32,
    pub text_cell_height_scale_bits: u32,
    pub view_mode: crate::editor::ViewMode,
    pub focused_widget_id: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplitDir {
    Horizontal, // children stacked top/bottom
    Vertical,   // children stacked left/right
}

pub enum TileNode {
    Leaf(TileLeaf),
    Split(TileSplit),
}

#[derive(Debug, Clone, PartialEq)]
pub struct TileBufferTab {
    pub label: String,
    pub buffer_idx: usize,
    pub on_close: Option<Value>,
    pub on_select: Option<Value>,
    /// The `defwidget` drawn in the tab's icon chip, if any.
    pub icon: Option<String>,
    /// The chip's fill; the renderer picks one when this is `None`.
    pub icon_fill: Option<Color>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TileTabLayout {
    pub index: usize,
    pub label: String,
    pub rect: Rect,
    /// Where the label text may draw: it starts at this rect's left edge
    /// (tab content is left-aligned). A label wider than the rect is cut
    /// at its right edge and fades out toward it.
    pub label_rect: Rect,
    /// The icon's `defwidget`, drawn inside the chip. A tab without one
    /// still gets the empty chip, so every tab's label starts in line.
    pub icon: Option<String>,
    /// The chip's fill, when the tab names one (see `TileBufferTab`).
    pub icon_fill: Option<Color>,
    /// The slot reserved for the chip at the tab's left edge. The renderer
    /// draws the chip left-aligned in it; the label starts a gap
    /// after it.
    pub icon_slot: Rect,
    pub close_rect: Option<Rect>,
    pub close_visible: bool,
    /// The pointer is over this tab: an unselected tab brightens its label.
    pub hovered: bool,
    pub selected: bool,
    /// Draw a hairline between this tab and the next. Set when neither of
    /// the two is selected (the selected pill is its own boundary) or under
    /// the pointer.
    pub separator_after: bool,
}

pub const TILE_TAB_STRIP_HEIGHT: f32 = 1.78;
pub const TILE_TAB_TOP_INSET: f32 = 0.0;
/// Rows of window background between the floating tab strip and the tile
/// it belongs to.
pub const TILE_TAB_BOTTOM_GAP: f32 = 0.35;
const TILE_TAB_HORIZONTAL_INSET: f32 = 0.0;
/// Tabs split the tile evenly only once they no longer fit at this width;
/// fewer tabs stay this wide and leave the rest of the strip empty.
const TILE_TAB_MAX_WIDTH: f32 = 28.7;
/// Padding between a tab's edge and its content.
const TILE_TAB_PAD_LEFT: f32 = 1.3;
const TILE_TAB_PAD_RIGHT: f32 = 1.2;
/// Tabs narrower than this scale that padding down in proportion.
const TILE_TAB_FULL_PAD_WIDTH: f32 = 12.0;
const TILE_TAB_CLOSE_WIDTH: f32 = 1.65;
/// Columns between the close button and the tab's right edge: it sits as
/// far in from the right as the icon chip's center does from the left.
const TILE_TAB_CLOSE_RIGHT_INSET: f32 = 1.55;
/// Columns the hovered tab's close button takes from the label's right.
const TILE_TAB_CLOSE_RESERVED_WIDTH: f32 = 3.6;
/// Columns the icon chip plus its gap to the label take from the label.
const TILE_TAB_ICON_RESERVED_WIDTH: f32 = 3.7;
const TILE_TAB_ICON_GAP: f32 = 1.2;
/// A tab taller than the strip's own: how much further in its chip sits, and
/// the extra columns kept between the chip and the label for a stack.
const TILE_TAB_TALL_LEFT_NUDGE: f32 = 0.25;
const TILE_TAB_TALL_STACK_ROOM: f32 = 0.7;
/// Below this many columns of label room a tab shows no label at all.
const TILE_TAB_MIN_LABEL_WIDTH: f32 = 1.5;

pub struct TileLeaf {
    pub id: TileId,
    pub buffer_idx: usize,
    pub tabs: Vec<TileBufferTab>,
    pub selected_tab: Option<usize>,
    /// Rows at the bottom of this tile's content area given to its footer
    /// (`set-buffer-footer`); 0 without one. The tile's chrome still frames
    /// the whole body, so the footer sits inside the same card.
    pub footer_rows: f32,
    /// Rows at the top of the content area given to its header
    /// (`set-buffer-header`), the footer's twin.
    pub header_rows: f32,
    pub show_status: bool,
    pub show_border: bool,
    /// Extend this tile through the window's outer gap (`:outer-gap`) on any
    /// outer window edge it touches, keeping sibling tiles' margins intact.
    pub flush: bool,
    /// Pixel width for Metal tile borders. TUI rendering ignores this.
    pub border_width_px: f32,
    /// Pixel radius for Metal tile borders. TUI rendering ignores this.
    pub border_radius_px: f32,
    /// Default Metal background color for this tile's buffer content.
    pub background_color: Option<Color>,
    /// Theme color name to resolve for the Metal background each frame.
    pub background_color_name: Option<String>,
    /// Minimum tile width in cells (enforced during divider drag).
    pub min_width: Option<f32>,
    /// Minimum tile height in cells (enforced during divider drag).
    pub min_height: Option<f32>,
    /// Maximum tile width in cells.
    pub max_width: Option<f32>,
    /// Maximum tile height in cells.
    pub max_height: Option<f32>,
    /// Fraction of the enforced minimum size that must be dragged through
    /// before this pane collapses on pointer release.
    pub collapse_threshold: Option<f32>,
    pub on_collapse: Option<Value>,
    /// Edge of this tile that, when dragged inward past `expand_threshold` cells,
    /// invokes `on_expand` (used to pull a collapsed sibling pane back open).
    pub expand_edge: Option<TileDropEdge>,
    pub expand_threshold: Option<f32>,
    pub on_expand: Option<Value>,
    // Per-tile interaction state (moved from Editor)
    pub focused_widget_id: Option<u64>,
    pub focused_widget_node: Option<LayoutNode>,
    /// `:auto-focus` is a one-shot per appearance of the widget; this records
    /// the target already honoured so a deliberate focus-clear stays cleared.
    pub consumed_auto_focus: Option<AutoFocusMark>,
    /// `Some` while an open modal in this tile traps focus; the inner value
    /// is the widget focused before the modal opened (restored on close,
    /// `None` = nothing). Per tile, not per editor: a modal in the window
    /// overlay leaf is routed into for each event while another tile stays
    /// active, and a shared slot read every routed event as the modal
    /// opening and every switch back as it closing, resetting focus to the
    /// modal's first focusable child.
    pub modal_focus_return: Option<Option<LayoutNode>>,
    pub widget_scroll_top: f32,
    pub widget_viewport_width: f32,
    pub widget_viewport_height: f32,
    /// Whole-frame viewport used when this tile's cached layout was built,
    /// expressed in the tile's local content coordinates. Frame-anchored
    /// widgets such as modals make this part of the layout cache identity.
    pub layout_frame_viewport: Option<Rect>,
    pub widget_scroll_left: f32,
    /// (layout revision, viewport width bits, viewport height bits, aspect
    /// bits, maximum vertical scroll, maximum horizontal scroll).
    pub widget_scroll_limits_cache: Option<(u64, u32, u32, u32, f32, f32)>,
    pub active_widget_gesture: Option<WidgetGesture>,
    pub last_widget_click: Option<WidgetClick>,
    pub hit_grid_cache: Option<CachedHitGrid>,
    pub highlight_cache: Option<HighlightCache>,
    layout_index: Option<LayoutIndex>,
    // Per-tile layout cache
    pub cached_layout: Option<Arc<LayoutNode>>,
    pub cached_layout_widget_tree_revision: u64,
    pub dirty_widget_ids: Vec<u64>,
    pub layout_revision: u64,
    /// Cached RenderFrame for active UI-only and inactive tile optimization.
    pub cached_inactive_frame: Option<(TileFrameCacheKey, crate::backend::RenderFrame)>,
}

/// Every tile on screen: the user-arranged split tree plus the optional
/// titlebar leaf (`set-titlebar`), which sits in the window's titlebar band
/// outside the splits.
///
/// Derefs to the split tree, so structural operations (split, remove,
/// resize, `leaf_count`) only ever see user tiles. The lookups below shadow
/// the tree's own: they also find the titlebar leaf, so the per-tile
/// machinery (layout caching, reactive sync, event routing) serves it
/// unchanged.
pub struct TileTree {
    pub content: TileNode,
    pub titlebar: Option<TileLeaf>,
    /// Window-level bottom bar (`set-bottom-bar`), pinned below all content
    /// tiles outside the split tree. Like the titlebar it is never the active tile.
    pub bottom_bar: Option<TileLeaf>,
    /// Footer leaves (`set-buffer-footer`), each docked in the bottom band
    /// of the content leaf `host`. Like the titlebar they are real leaves
    /// outside the split tree, and never the active tile.
    pub footers: Vec<TileFooter>,
    /// Window-level transparent overlay leaf (`set-overlay-buffer`), spanning
    /// the whole window outside the split tree so global modals render and
    /// receive input regardless of which buffers or view are currently shown.
    pub overlay: Option<TileLeaf>,
}

/// A footer leaf and the content leaf whose bottom band it fills.
pub struct TileFooter {
    pub host: TileId,
    pub leaf: TileLeaf,
    /// A header: docked in the host's top band instead of its bottom one.
    pub top: bool,
}

impl TileTree {
    pub fn new(content: TileNode) -> Self {
        Self { content, titlebar: None, bottom_bar: None, footers: Vec::new(), overlay: None }
    }

    pub fn titlebar_id(&self) -> Option<TileId> {
        self.titlebar.as_ref().map(|leaf| leaf.id)
    }

    pub fn is_titlebar(&self, id: TileId) -> bool {
        self.titlebar_id() == Some(id)
    }

    pub fn bottom_bar_id(&self) -> Option<TileId> {
        self.bottom_bar.as_ref().map(|leaf| leaf.id)
    }

    pub fn is_bottom_bar(&self, id: TileId) -> bool {
        self.bottom_bar_id() == Some(id)
    }

    pub fn overlay_id(&self) -> Option<TileId> {
        self.overlay.as_ref().map(|leaf| leaf.id)
    }

    pub fn is_overlay(&self, id: TileId) -> bool {
        self.overlay_id() == Some(id)
    }

    /// The content leaf a footer leaf is docked in.
    pub fn footer_host(&self, id: TileId) -> Option<TileId> {
        self.footers.iter().find(|footer| footer.leaf.id == id).map(|footer| footer.host)
    }

    /// The footer leaf docked in a content leaf.
    pub fn footer_of(&self, host: TileId) -> Option<TileId> {
        self.band_of(host, false)
    }

    /// The header leaf docked in a content leaf.
    pub fn header_of(&self, host: TileId) -> Option<TileId> {
        self.band_of(host, true)
    }

    fn band_of(&self, host: TileId, top: bool) -> Option<TileId> {
        self.footers
            .iter()
            .find(|footer| footer.host == host && footer.top == top)
            .map(|footer| footer.leaf.id)
    }

    /// A leaf outside the split tree: the titlebar, bottom bar, overlay, or a
    /// footer. Docked leaves take input without ever becoming the active tile.
    pub fn is_docked(&self, id: TileId) -> bool {
        self.is_titlebar(id)
            || self.is_bottom_bar(id)
            || self.is_overlay(id)
            || self.footer_host(id).is_some()
    }

    /// Docked leaves, footers first, then titlebar, then bottom bar, then overlay.
    pub fn docked_leaves(&self) -> impl Iterator<Item = &TileLeaf> {
        self.footers
            .iter()
            .map(|footer| &footer.leaf)
            .chain(self.titlebar.as_ref())
            .chain(self.bottom_bar.as_ref())
            .chain(self.overlay.as_ref())
    }

    pub fn docked_leaves_mut(&mut self) -> impl Iterator<Item = &mut TileLeaf> {
        self.footers
            .iter_mut()
            .map(|footer| &mut footer.leaf)
            .chain(self.titlebar.as_mut())
            .chain(self.bottom_bar.as_mut())
            .chain(self.overlay.as_mut())
    }

    pub fn find_leaf(&self, id: TileId) -> Option<&TileLeaf> {
        self.docked_leaves()
            .find(|leaf| leaf.id == id)
            .or_else(|| self.content.find_leaf(id))
    }

    pub fn find_leaf_mut(&mut self, id: TileId) -> Option<&mut TileLeaf> {
        if let Some(leaf) = self.titlebar.as_mut().filter(|leaf| leaf.id == id) {
            return Some(leaf);
        }
        if let Some(leaf) = self.bottom_bar.as_mut().filter(|leaf| leaf.id == id) {
            return Some(leaf);
        }
        if let Some(leaf) = self.overlay.as_mut().filter(|leaf| leaf.id == id) {
            return Some(leaf);
        }
        if let Some(footer) = self.footers.iter_mut().find(|footer| footer.leaf.id == id) {
            return Some(&mut footer.leaf);
        }
        self.content.find_leaf_mut(id)
    }

    /// Every visible leaf: the split tree's in order, then each footer (so a
    /// footer draws over its host), then the titlebar, then the bottom bar,
    /// then the window overlay.
    pub fn leaf_ids(&self) -> Vec<TileId> {
        let mut ids = self.content.leaf_ids();
        ids.extend(self.footers.iter().map(|footer| footer.leaf.id));
        ids.extend(self.titlebar_id());
        ids.extend(self.bottom_bar_id());
        ids.extend(self.overlay_id());
        ids
    }

    /// The user tiles only — what tile cycling and active-tile fallback pick from.
    pub fn content_leaf_ids(&self) -> Vec<TileId> {
        self.content.leaf_ids()
    }

    pub fn clear_focus_except(&mut self, keep_id: TileId) {
        self.content.clear_focus_except(keep_id);
        for leaf in self.docked_leaves_mut().filter(|leaf| leaf.id != keep_id) {
            leaf.focused_widget_id = None;
            leaf.focused_widget_node = None;
        }
    }
}

impl std::ops::Deref for TileTree {
    type Target = TileNode;
    fn deref(&self) -> &TileNode {
        &self.content
    }
}

impl std::ops::DerefMut for TileTree {
    fn deref_mut(&mut self) -> &mut TileNode {
        &mut self.content
    }
}

/// A stacked child's starting height (`:start-height`): at most `rows`, so it
/// is content-sized in a tall window. It holds while the split still has the
/// `ratio` its layout named; any resize gives it another.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StartHeight {
    pub child: SplitSide,
    pub rows: f32,
    pub ratio: f32,
}

pub struct TileSplit {
    pub id: TileId,
    pub dir: SplitDir,
    pub ratio: f32, // 0.0..1.0, portion for child `a`
    pub gap: f32,
    /// Stable opt-in identity used to restore a user-resized ratio when a
    /// declarative layout is rebuilt.
    pub remember_key: Option<String>,
    /// How tall a child starts, until this split is given another ratio.
    pub start_height: Option<StartHeight>,
    pub a: Box<TileNode>,
    pub b: Box<TileNode>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplitSide {
    A,
    B,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SplitDividerHit {
    pub split_id: TileId,
    pub dir: SplitDir,
    pub area: Rect,
}

// Types moved from editor/mod.rs to be shared

#[derive(Debug, Clone)]
pub struct WidgetGesture {
    pub widget_id: u64,
    pub node: LayoutNode,
    pub start_precise_col: f32,
    pub start_precise_row: f32,
    pub drag_active: bool,
    /// True when the gesture's widget opted into hidden-cursor infinite drag
    /// (`WidgetDefinition::hidden_drag`). The app loop reads this to ask the
    /// backend to hide and lock the pointer for the life of the gesture.
    pub hidden_drag: bool,
    pub gesture_data: Option<Value>,
    /// Modifier mode captured at pointer-down. Gesture routing must not change
    /// merely because the user releases a modifier before the mouse button.
    pub modifiers: crossterm::event::KeyModifiers,
}

#[derive(Debug, Clone)]
pub struct WidgetClick {
    pub widget_id: u64,
    pub stable_widget_id: Option<u64>,
    pub identity_widget_id: Option<u64>,
    pub identity_stable_widget_id: Option<u64>,
    pub precise_col: f32,
    pub precise_row: f32,
    pub at: Instant,
}

pub struct CachedHitGrid {
    pub layout_revision: u64,
    pub scroll_top: f32,
    pub grid: HitGrid,
}

#[derive(Debug, Clone)]
pub struct HighlightCache {
    pub buffer_id: BufferId,
    pub buffer_revision: u64,
    pub buffer_mode: BufferMode,
    pub runtime_symbol_revision: u64,
    pub visible: std::ops::Range<usize>,
    pub vocabulary: Rc<crate::mode::HighlightVocabulary>,
    pub spans: Rc<Vec<Vec<TokenSpan>>>,
}

/// Indexed once per layout content revision, shared by dirty routing and
/// host display-demand queries. It holds no extra Arc that would force layout
/// copy-on-write during edits.
pub struct LayoutIndex {
    identity: usize,
    layout_revision: u64,
    content_revision: u64,
    pub widget_ids: std::collections::HashSet<u64>,
    pub sources: std::collections::HashMap<String, std::collections::HashSet<String>>,
}

// ── TileLeaf constructors ────────────────────────────────────────────────

impl TileLeaf {
    pub fn layout_index(&mut self) -> Option<&LayoutIndex> {
        let layout = self.cached_layout.as_ref()?;
        let identity = Arc::as_ptr(layout) as usize;
        if !self.layout_index.as_ref().is_some_and(|index|
            index.identity == identity && index.layout_revision == self.layout_revision
                && index.content_revision == self.cached_layout_widget_tree_revision)
        {
            let mut index = LayoutIndex {
                identity, layout_revision: self.layout_revision,
                content_revision: self.cached_layout_widget_tree_revision,
                widget_ids: Default::default(), sources: Default::default(),
            };
            let mut pending = vec![layout.as_ref()];
            while let Some(node) = pending.pop() {
                index.widget_ids.insert(node.widget_id);
                if let Some(Value::String(source)) = node.props.get("source") {
                    index.sources.entry(node.widget_type.clone()).or_default().insert(source.clone());
                }
                pending.extend(node.children.iter());
            }
            self.layout_index = Some(index);
        }
        self.layout_index.as_ref()
    }

    /// This tile's body less its tab strip and footer band: where its own
    /// content goes. See `tile_content_body_rect`.
    pub fn content_body_rect(&self, rect: Rect) -> Rect {
        tile_content_body_rect(rect, !self.tabs.is_empty(), self.header_rows, self.footer_rows)
    }

    pub fn new(id: TileId, buffer_idx: usize) -> Self {
        Self {
            id,
            buffer_idx,
            tabs: Vec::new(),
            selected_tab: None,
            show_status: true,
            show_border: true,
            flush: false,
            border_width_px: 2.0,
            border_radius_px: 0.0,
            background_color: None,
            background_color_name: None,
            min_width: None,
            min_height: None,
            max_width: None,
            max_height: None,
            collapse_threshold: None,
            on_collapse: None,
            expand_edge: None,
            expand_threshold: None,
            on_expand: None,
            focused_widget_id: None,
            focused_widget_node: None,
            consumed_auto_focus: None,
            modal_focus_return: None,
            footer_rows: 0.0,
            header_rows: 0.0,
            widget_scroll_top: 0.0,
            widget_viewport_width: 0.0,
            widget_viewport_height: 0.0,
            layout_frame_viewport: None,
            widget_scroll_left: 0.0,
            widget_scroll_limits_cache: None,
            active_widget_gesture: None,
            last_widget_click: None,
            hit_grid_cache: None,
            highlight_cache: None,
            layout_index: None,
            cached_layout: None,
            cached_layout_widget_tree_revision: 0,
            dirty_widget_ids: Vec::new(),
            layout_revision: 0,
            cached_inactive_frame: None,
        }
    }
}

pub fn tile_body_rect(rect: Rect, has_tabs: bool) -> Rect {
    if !has_tabs {
        return rect;
    }
    let strip_height = (TILE_TAB_TOP_INSET + TILE_TAB_STRIP_HEIGHT + TILE_TAB_BOTTOM_GAP)
        .min(rect.height.max(0.0));
    Rect {
        row: rect.row + strip_height,
        col: rect.col,
        width: rect.width,
        height: (rect.height - strip_height).max(0.0),
    }
}

/// The part of a tile's body its own content is laid out in: the body less
/// the footer band at its bottom. Chrome still frames the full body.
pub fn tile_content_body_rect(
    rect: Rect,
    has_tabs: bool,
    header_rows: f32,
    footer_rows: f32,
) -> Rect {
    let body = tile_body_rect(rect, has_tabs);
    let header = header_rows.max(0.0).min(body.height);
    Rect {
        row: body.row + header,
        height: (body.height - header - footer_rows.max(0.0)).max(0.0),
        ..body
    }
}

pub fn tile_tab_layouts(
    rect: Rect,
    tabs: &[TileBufferTab],
    selected_tab: Option<usize>,
) -> Vec<TileTabLayout> {
    tile_tab_layouts_with_hover(rect, tabs, selected_tab, None)
}

pub fn tile_tab_layouts_with_hover(
    rect: Rect,
    tabs: &[TileBufferTab],
    selected_tab: Option<usize>,
    hovered_tab: Option<usize>,
) -> Vec<TileTabLayout> {
    if tabs.is_empty() || rect.width <= 0.0 || rect.height <= 0.0 {
        return Vec::new();
    }
    let tab_container_width = (rect.width - TILE_TAB_HORIZONTAL_INSET * 2.0).max(0.0);
    let tab_width = (tab_container_width / tabs.len() as f32).clamp(0.0, TILE_TAB_MAX_WIDTH);
    if tab_width <= 0.0 {
        return Vec::new();
    }

    let selected = selected_tab.unwrap_or(usize::MAX);
    tabs.iter()
        .enumerate()
        .map(|(index, tab)| {
            let col = rect.col + TILE_TAB_HORIZONTAL_INSET + tab_width * index as f32;
            let tab_rect = Rect {
                row: rect.row + TILE_TAB_TOP_INSET,
                col,
                width: tab_width,
                height: TILE_TAB_STRIP_HEIGHT,
            };
            let mut layout = tile_tab_layout_in(
                tab_rect,
                &tab.label,
                tab.icon.clone(),
                tab.icon_fill,
                tab.on_close.is_some(),
                index == selected,
                hovered_tab == Some(index),
            );
            layout.index = index;
            layout.separator_after = index + 1 < tabs.len()
                && index != selected
                && index + 1 != selected
                && hovered_tab != Some(index)
                && hovered_tab != Some(index + 1);
            layout
        })
        .collect()
}

/// One tab's content inside `tab_rect`: the icon slot, the label and the
/// close button, exactly as a tile's tab strip places them. The `tab`
/// widget draws a lone tab with this, so a Lisp tab looks like a tile tab.
/// `index` is 0 and `separator_after` false; a strip sets both.
pub fn tile_tab_layout_in(
    tab_rect: Rect,
    label: &str,
    icon: Option<String>,
    icon_fill: Option<Color>,
    closable: bool,
    selected: bool,
    hovered: bool,
) -> TileTabLayout {
    let tab_right = tab_rect.col + tab_rect.width;
    // The close button sits at the tab's right end and only shows
    // (and only takes room from the label) while the tab is hovered.
    let close_rect = closable.then(|| {
        let width = TILE_TAB_CLOSE_WIDTH.min(tab_rect.width);
        let right_inset = TILE_TAB_CLOSE_RIGHT_INSET.min((tab_rect.width - width).max(0.0) * 0.5);
        Rect {
            row: tab_rect.row,
            col: (tab_right - right_inset - width).max(tab_rect.col),
            width,
            height: tab_rect.height,
        }
    });
    let close_visible = close_rect.is_some() && hovered;
    // Narrow tabs give up padding before they give up the icon.
    let pad_scale = (tab_rect.width / TILE_TAB_FULL_PAD_WIDTH).min(1.0);
    let content_right = if close_visible {
        tab_right - TILE_TAB_CLOSE_RESERVED_WIDTH.min(tab_rect.width)
    } else {
        tab_right - TILE_TAB_PAD_RIGHT * pad_scale
    };
    let mut content_left = tab_rect.col + TILE_TAB_PAD_LEFT * pad_scale;
    // The icon chip is sized from the tab's height, so a tab taller than the
    // strip's own (a `tab` widget given a `:height`) reserves it more room.
    let icon_scale = (tab_rect.height / TILE_TAB_STRIP_HEIGHT).max(1.0);
    // A taller tab (a view strip's) also sets its chip a little further in,
    // and leaves room after it for the chips stacked behind, which fan out
    // to its right.
    let tall = icon_scale > 1.0;
    if tall {
        content_left += TILE_TAB_TALL_LEFT_NUDGE * pad_scale;
    }
    let stack_room = if tall { TILE_TAB_TALL_STACK_ROOM } else { 0.0 };
    let icon_width = (TILE_TAB_ICON_RESERVED_WIDTH * icon_scale + stack_room)
        .min((content_right - content_left).max(0.0));
    let icon_slot = Rect {
        row: tab_rect.row,
        col: content_left,
        width: (icon_width - TILE_TAB_ICON_GAP * icon_scale - stack_room).max(0.0),
        height: tab_rect.height,
    };
    content_left += icon_width;
    let label_rect = Rect {
        row: tab_rect.row,
        col: content_left,
        width: (content_right - content_left).max(0.0),
        height: tab_rect.height,
    };
    // A sliver of a first letter reads as noise: drop the label.
    let label = if label_rect.width < TILE_TAB_MIN_LABEL_WIDTH {
        String::new()
    } else {
        label.to_string()
    };
    TileTabLayout {
        index: 0,
        label,
        rect: tab_rect,
        label_rect,
        icon,
        icon_fill,
        icon_slot,
        close_rect,
        close_visible,
        hovered,
        selected,
        separator_after: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tab(label: &str, icon: Option<&str>, closable: bool) -> TileBufferTab {
        TileBufferTab {
            label: label.to_string(),
            buffer_idx: 0,
            on_close: closable.then_some(Value::Nil),
            on_select: None,
            icon: icon.map(str::to_string),
            icon_fill: None,
        }
    }

    const RECT: Rect = Rect { row: 10.0, col: 0.0, width: 80.0, height: 20.0 };

    #[test]
    fn a_leaf_moves_whole_beside_another() {
        let leaf = |id, buffer| TileNode::Leaf(TileLeaf::new(id, buffer));
        let mut tree = TileNode::Split(TileSplit {
            id: 10, dir: SplitDir::Vertical, ratio: 0.5, gap: 1.0, remember_key: None, start_height: None,
            a: Box::new(leaf(1, 0)),
            b: Box::new(TileNode::Split(TileSplit {
                id: 11, dir: SplitDir::Horizontal, ratio: 0.5, gap: 1.0, remember_key: None, start_height: None,
                a: Box::new(leaf(2, 1)),
                b: Box::new(leaf(3, 2)),
            })),
        });
        let (mut moved, gap) = tree.take_leaf(3).expect("taken");
        moved.show_status = false;
        assert_eq!(gap, 1.0);
        assert_eq!(tree.leaf_ids(), [1, 2]);
        assert!(tree.insert_beside(1, moved, TileDropEdge::Left, 12, gap).is_ok());
        assert_eq!(tree.leaf_ids(), [3, 1, 2]);
        assert!(!tree.find_leaf(3).unwrap().show_status, "the leaf keeps its chrome");
    }

    #[test]
    fn the_nearest_edge_picks_the_half() {
        let r = Rect { row: 0.0, col: 0.0, width: 100.0, height: 50.0 };
        assert_eq!(TileDropEdge::nearest(r, 5.0, 25.0), TileDropEdge::Left);
        assert_eq!(TileDropEdge::nearest(r, 50.0, 48.0), TileDropEdge::Bottom);
        assert_eq!(TileDropEdge::Right.preview(r), Rect { row: 0.0, col: 50.0, width: 50.0, height: 50.0 });
    }

    #[test]
    fn few_tabs_keep_the_max_width_instead_of_filling_the_tile() {
        let layouts = tile_tab_layouts(RECT, &[tab("iii", None, false), tab("WWW", None, false)], Some(0));
        assert_eq!(layouts.len(), 2);
        assert_eq!(layouts[0].rect.width, TILE_TAB_MAX_WIDTH);
        assert_eq!(layouts[1].rect.width, TILE_TAB_MAX_WIDTH);
        assert_eq!(layouts[0].rect.col, RECT.col + TILE_TAB_HORIZONTAL_INSET);
        assert_eq!(layouts[1].rect.col, layouts[0].rect.col + TILE_TAB_MAX_WIDTH);
        assert!(layouts[1].rect.col + layouts[1].rect.width < RECT.col + RECT.width * 0.75);
        assert_eq!(layouts[1].label, "WWW");
    }

    #[test]
    fn many_tabs_split_the_tile_evenly() {
        let tabs: Vec<_> = (0..8).map(|_| tab("Seq", None, false)).collect();
        let layouts = tile_tab_layouts(RECT, &tabs, Some(0));
        let width = (RECT.width - TILE_TAB_HORIZONTAL_INSET * 2.0) / 8.0;
        assert!(width < TILE_TAB_MAX_WIDTH);
        for layout in &layouts {
            assert!((layout.rect.width - width).abs() < 1e-4);
        }
        let last = layouts.last().unwrap().rect;
        assert!((last.col + last.width - (RECT.width - TILE_TAB_HORIZONTAL_INSET)).abs() < 1e-3);
    }

    #[test]
    fn content_is_left_aligned_chip_first_with_or_without_an_icon() {
        let plain = tile_tab_layouts(RECT, &[tab("Seq", None, false)], Some(0));
        let iconed = tile_tab_layouts(RECT, &[tab("Seq", Some("seq-tab-icon"), false)], Some(0));
        assert_eq!(plain[0].icon, None);
        assert_eq!(iconed[0].icon.as_deref(), Some("seq-tab-icon"));
        assert_eq!(plain[0].icon_slot, iconed[0].icon_slot);
        assert_eq!(plain[0].label_rect, iconed[0].label_rect);
        let slot = iconed[0].icon_slot;
        assert_eq!(slot.col, iconed[0].rect.col + TILE_TAB_PAD_LEFT);
        assert!((slot.col + slot.width + TILE_TAB_ICON_GAP - iconed[0].label_rect.col).abs() < 1e-4);
    }

    #[test]
    fn narrow_tabs_keep_their_icon_slot() {
        let tabs: Vec<_> = (0..16).map(|_| tab("Seq", Some("seq-tab-icon"), false)).collect();
        for layout in tile_tab_layouts(RECT, &tabs, Some(0)) {
            let slot = layout.icon_slot;
            assert!(slot.col > layout.rect.col);
            assert!(slot.width >= 2.0, "{}", slot.width);
            assert!(slot.col + slot.width <= layout.rect.col + layout.rect.width);
            assert_eq!(layout.label, "");
        }
    }

    #[test]
    fn separators_sit_only_between_two_unselected_tabs() {
        let tabs: Vec<_> = (0..5).map(|_| tab("Seq", None, false)).collect();
        let separators = |selected| -> Vec<bool> {
            tile_tab_layouts(RECT, &tabs, selected).iter().map(|t| t.separator_after).collect()
        };
        assert_eq!(separators(Some(4)), [true, true, true, false, false]);
        assert_eq!(separators(Some(0)), [false, true, true, true, false]);
        assert_eq!(separators(Some(2)), [true, false, false, true, false]);
        assert_eq!(separators(None), [true, true, true, true, false]);
    }

    #[test]
    fn hovering_a_tab_hides_the_separators_on_both_its_sides() {
        let tabs: Vec<_> = (0..5).map(|_| tab("Seq", None, false)).collect();
        let separators = |hovered| -> Vec<bool> {
            tile_tab_layouts_with_hover(RECT, &tabs, Some(4), hovered)
                .iter()
                .map(|t| t.separator_after)
                .collect()
        };
        assert_eq!(separators(None), [true, true, true, false, false]);
        assert_eq!(separators(Some(1)), [false, false, true, false, false]);
        assert_eq!(separators(Some(0)), [false, true, true, false, false]);
        assert_eq!(separators(Some(4)), [true, true, true, false, false]);
    }

    #[test]
    fn long_label_is_kept_whole_for_the_renderer_to_fade() {
        let name = "a very long buffer name that cannot possibly fit in one tab";
        let layouts = tile_tab_layouts(RECT, &[tab(name, None, false), tab("Seq", None, false)], Some(0));
        assert_eq!(layouts[0].label, name);
        assert_eq!(layouts[1].label, "Seq");
    }

    #[test]
    fn close_button_sits_at_the_right_and_takes_label_room_only_on_hover() {
        let tabs = [tab("Seq", None, true)];
        let idle = tile_tab_layouts_with_hover(RECT, &tabs, Some(0), None);
        let hovered = tile_tab_layouts_with_hover(RECT, &tabs, Some(0), Some(0));
        let close = idle[0].close_rect.expect("close rect");
        assert!(!idle[0].close_visible);
        assert!(hovered[0].close_visible);
        assert_eq!(hovered[0].close_rect, Some(close));
        assert!(close.col + close.width <= idle[0].rect.col + idle[0].rect.width);
        assert!(close.col >= hovered[0].label_rect.col + hovered[0].label_rect.width);
        assert!(hovered[0].label_rect.width < idle[0].label_rect.width);
    }

    #[test]
    fn fixed_height_panes_keep_exact_fractional_height_across_window_heights() {
        let mut transport = TileLeaf::new(1, 0);
        transport.min_height = Some(3.4);
        transport.max_height = Some(3.4);

        let sequencer = TileLeaf::new(2, 1);

        let mut fx = TileLeaf::new(3, 2);
        fx.min_height = Some(11.5);
        fx.max_height = Some(11.5);

        let mut root = TileNode::Split(TileSplit {
            id: 10,
            dir: SplitDir::Horizontal,
            ratio: 0.05,
            gap: 1.0,
            remember_key: None, start_height: None,
            a: Box::new(TileNode::Leaf(transport)),
            b: Box::new(TileNode::Split(TileSplit {
                id: 11,
                dir: SplitDir::Horizontal,
                ratio: 0.95,
                gap: 1.0,
                remember_key: None, start_height: None,
                a: Box::new(TileNode::Leaf(sequencer)),
                b: Box::new(TileNode::Leaf(fx)),
            })),
        });

        let gap_px_per_unit = 15.0;
        let cell_w = 18.0;
        let cell_h = 38.0;

        fn clamp_tree(node: &mut TileNode, area: Rect, gap_px: f32, cell_w: f32, cell_h: f32) {
            let TileNode::Split(split) = node else { return };
            split.ratio = split.clamp_ratio(split.ratio, area, gap_px, cell_w, cell_h);
            let gap = gap_to_cells(split.dir, split.gap, gap_px, cell_w, cell_h);
            let (a_rect, b_rect) = split_rect(area, split.dir, split.ratio, gap);
            clamp_tree(&mut split.a, a_rect, gap_px, cell_w, cell_h);
            clamp_tree(&mut split.b, b_rect, gap_px, cell_w, cell_h);
        }

        // Sweep across fractional window heights to exercise every remainder in [0, 1).
        for step in 0..300 {
            let height = 35.0 + step as f32 * 0.07;
            let area = Rect { row: 1.75, col: 0.5, width: 160.0, height };
            clamp_tree(&mut root, area, gap_px_per_unit, cell_w, cell_h);
            let rects = root.compute_rects(area, gap_px_per_unit, cell_w, cell_h);
            let transport_rect = rects.iter().find(|(id, _)| *id == 1).unwrap().1;
            let fx_rect = rects.iter().find(|(id, _)| *id == 3).unwrap().1;
            assert!(
                (transport_rect.height - 3.4).abs() < 1e-4,
                "transport height drifted at area height {height}: {}",
                transport_rect.height
            );
            assert!(
                (fx_rect.height - 11.5).abs() < 1e-4,
                "fx height drifted at area height {height}: {}",
                fx_rect.height
            );
        }
    }

    #[test]
    fn nested_fixed_panes_include_inner_gap_in_extent_constraints() {
        let sequencer = TileLeaf::new(1, 0);

        let mut mixer = TileLeaf::new(2, 1);
        mixer.min_height = Some(10.5);
        mixer.max_height = Some(10.5);

        let mut fx = TileLeaf::new(3, 2);
        fx.min_height = Some(11.5);
        fx.max_height = Some(11.5);

        let mut root = TileNode::Split(TileSplit {
            id: 10,
            dir: SplitDir::Horizontal,
            ratio: 0.5,
            gap: 1.0,
            remember_key: None, start_height: None,
            a: Box::new(TileNode::Leaf(sequencer)),
            b: Box::new(TileNode::Split(TileSplit {
                id: 11,
                dir: SplitDir::Horizontal,
                ratio: 0.5,
                gap: 1.0,
                remember_key: None, start_height: None,
                a: Box::new(TileNode::Leaf(mixer)),
                b: Box::new(TileNode::Leaf(fx)),
            })),
        });

        let gap_px = 15.0;
        let cell_w = 18.0;
        let cell_h = 30.0;
        let expected_gap = gap_px / cell_h; // 0.5 cells
        let area = Rect { row: 0.0, col: 0.0, width: 120.0, height: 50.37 };

        fn clamp_tree(node: &mut TileNode, area: Rect, gap_px: f32, cell_w: f32, cell_h: f32) {
            let TileNode::Split(split) = node else { return };
            split.ratio = split.clamp_ratio(split.ratio, area, gap_px, cell_w, cell_h);
            let gap = gap_to_cells(split.dir, split.gap, gap_px, cell_w, cell_h);
            let (a_rect, b_rect) = split_rect(area, split.dir, split.ratio, gap);
            clamp_tree(&mut split.a, a_rect, gap_px, cell_w, cell_h);
            clamp_tree(&mut split.b, b_rect, gap_px, cell_w, cell_h);
        }

        clamp_tree(&mut root, area, gap_px, cell_w, cell_h);
        let rects = root.compute_rects(area, gap_px, cell_w, cell_h);
        let mixer_rect = rects.iter().find(|(id, _)| *id == 2).unwrap().1;
        let fx_rect = rects.iter().find(|(id, _)| *id == 3).unwrap().1;
        assert!((mixer_rect.height - 10.5).abs() < 1e-4, "mixer height: {}", mixer_rect.height);
        assert!((fx_rect.height - 11.5).abs() < 1e-4, "fx height: {}", fx_rect.height);
        assert!(
            ((fx_rect.row - (mixer_rect.row + mixer_rect.height)) - expected_gap).abs() < 1e-4,
            "inner gap should stay {expected_gap}"
        );
    }
}

// ── Tree operations ──────────────────────────────────────────────────────

#[derive(Debug, Clone)]
pub struct ExpandEdgeHit {
    pub tile_id: TileId,
    pub buffer_idx: usize,
    pub edge: TileDropEdge,
    pub dir: SplitDir,
    pub rect: Rect,
    pub threshold: f32,
    pub on_expand: Value,
}

impl TileNode {
    /// Compute the screen rect for each leaf tile given the total available area.
    pub fn compute_rects(
        &self,
        area: Rect,
        gap_px_per_unit: f32,
        cell_w: f32,
        cell_h: f32,
    ) -> Vec<(TileId, Rect)> {
        match self {
            TileNode::Leaf(leaf) => vec![(leaf.id, area)],
            TileNode::Split(s) => {
                let (a_rect, b_rect) = s.split_area(area, gap_px_per_unit, cell_w, cell_h);
                let mut r = s.a.compute_rects(a_rect, gap_px_per_unit, cell_w, cell_h);
                r.extend(s.b.compute_rects(b_rect, gap_px_per_unit, cell_w, cell_h));
                r
            }
        }
    }

    /// Compute the minimum extent of this subtree along `dir`'s split axis
    /// (width for `Vertical`, height for `Horizontal`), in cells, including
    /// gaps of nested splits along the same axis when either child has a
    /// minimum constraint.
    pub fn min_extent(
        &self,
        dir: SplitDir,
        gap_px_per_unit: f32,
        cell_w: f32,
        cell_h: f32,
    ) -> f32 {
        match self {
            TileNode::Leaf(leaf) => match dir {
                SplitDir::Vertical => leaf.min_width.unwrap_or(0.0),
                SplitDir::Horizontal => leaf.min_height.unwrap_or(0.0),
            },
            TileNode::Split(s) => {
                let a = s.a.min_extent(dir, gap_px_per_unit, cell_w, cell_h);
                let b = s.b.min_extent(dir, gap_px_per_unit, cell_w, cell_h);
                if s.dir == dir {
                    if a > 0.0 || b > 0.0 {
                        a + b + gap_to_cells(s.dir, s.gap, gap_px_per_unit, cell_w, cell_h)
                    } else {
                        0.0
                    }
                } else {
                    a.max(b)
                }
            }
        }
    }

    /// Compute the maximum extent of this subtree along `dir`'s split axis
    /// (width for `Vertical`, height for `Horizontal`), in cells, including
    /// gaps of nested splits along the same axis. Returns `None` when
    /// unbounded.
    pub fn max_extent(
        &self,
        dir: SplitDir,
        gap_px_per_unit: f32,
        cell_w: f32,
        cell_h: f32,
    ) -> Option<f32> {
        match self {
            TileNode::Leaf(leaf) => match dir {
                SplitDir::Vertical => leaf.max_width,
                SplitDir::Horizontal => leaf.max_height,
            },
            TileNode::Split(s) => {
                let a = s.a.max_extent(dir, gap_px_per_unit, cell_w, cell_h);
                let b = s.b.max_extent(dir, gap_px_per_unit, cell_w, cell_h);
                if s.dir == dir {
                    match (a, b) {
                        (Some(a), Some(b)) => Some(
                            a + b + gap_to_cells(s.dir, s.gap, gap_px_per_unit, cell_w, cell_h),
                        ),
                        _ => None,
                    }
                } else {
                    match (a, b) {
                        (Some(a), Some(b)) => Some(a.min(b)),
                        (Some(a), None) => Some(a),
                        (None, Some(b)) => Some(b),
                        (None, None) => None,
                    }
                }
            }
        }
    }

    /// Find a leaf by the buffer index it is currently showing.
    pub fn find_leaf_by_buffer_idx_mut(&mut self, buffer_idx: usize) -> Option<&mut TileLeaf> {
        match self {
            TileNode::Leaf(leaf) if leaf.buffer_idx == buffer_idx => Some(leaf),
            TileNode::Leaf(_) => None,
            TileNode::Split(s) => {
                s.a.find_leaf_by_buffer_idx_mut(buffer_idx)
                    .or_else(|| s.b.find_leaf_by_buffer_idx_mut(buffer_idx))
            }
        }
    }

    /// Find a leaf by the buffer index it is currently showing.
    pub fn find_leaf_by_buffer_idx(&self, buffer_idx: usize) -> Option<&TileLeaf> {
        match self {
            TileNode::Leaf(leaf) if leaf.buffer_idx == buffer_idx => Some(leaf),
            TileNode::Leaf(_) => None,
            TileNode::Split(s) => {
                s.a.find_leaf_by_buffer_idx(buffer_idx)
                    .or_else(|| s.b.find_leaf_by_buffer_idx(buffer_idx))
            }
        }
    }

    /// Find a leaf by tile ID and return a mutable reference.
    pub fn find_leaf_mut(&mut self, id: TileId) -> Option<&mut TileLeaf> {
        match self {
            TileNode::Leaf(leaf) if leaf.id == id => Some(leaf),
            TileNode::Leaf(_) => None,
            TileNode::Split(s) => s.a.find_leaf_mut(id).or_else(|| s.b.find_leaf_mut(id)),
        }
    }

    /// Find a leaf by tile ID and return an immutable reference.
    pub fn find_leaf(&self, id: TileId) -> Option<&TileLeaf> {
        match self {
            TileNode::Leaf(leaf) if leaf.id == id => Some(leaf),
            TileNode::Leaf(_) => None,
            TileNode::Split(s) => s.a.find_leaf(id).or_else(|| s.b.find_leaf(id)),
        }
    }

    /// Take the leaf with tile ID `id` out of a tree that is being discarded.
    pub fn into_leaf(self, id: TileId) -> Option<TileLeaf> {
        match self {
            TileNode::Leaf(leaf) if leaf.id == id => Some(leaf),
            TileNode::Leaf(_) => None,
            TileNode::Split(s) => s.a.into_leaf(id).or_else(|| s.b.into_leaf(id)),
        }
    }

    /// Collect all leaf tile IDs in order (left-to-right / top-to-bottom).
    pub fn leaf_ids(&self) -> Vec<TileId> {
        match self {
            TileNode::Leaf(leaf) => vec![leaf.id],
            TileNode::Split(s) => {
                let mut ids = s.a.leaf_ids();
                ids.extend(s.b.leaf_ids());
                ids
            }
        }
    }

    /// Clear `focused_widget_id` on every leaf except the one with `keep_id`.
    pub fn clear_focus_except(&mut self, keep_id: TileId) {
        match self {
            TileNode::Leaf(leaf) => {
                if leaf.id != keep_id {
                    leaf.focused_widget_id = None;
                    leaf.focused_widget_node = None;
                }
            }
            TileNode::Split(s) => {
                s.a.clear_focus_except(keep_id);
                s.b.clear_focus_except(keep_id);
            }
        }
    }

    /// Count total leaves.
    pub fn leaf_count(&self) -> usize {
        match self {
            TileNode::Leaf(_) => 1,
            TileNode::Split(s) => s.a.leaf_count() + s.b.leaf_count(),
        }
    }

    /// Find the parent split of a given tile ID and which side it's on.
    /// Returns None if id is the root.
    pub fn find_parent_split(&mut self, id: TileId) -> Option<&mut TileSplit> {
        match self {
            TileNode::Leaf(_) => None,
            TileNode::Split(s) => {
                let a_match = match s.a.as_ref() {
                    TileNode::Leaf(leaf) => leaf.id == id,
                    TileNode::Split(child) => child.id == id,
                };
                let b_match = match s.b.as_ref() {
                    TileNode::Leaf(leaf) => leaf.id == id,
                    TileNode::Split(child) => child.id == id,
                };
                if a_match || b_match {
                    Some(s)
                } else {
                    s.a.find_parent_split(id)
                        .or_else(|| s.b.find_parent_split(id))
                }
            }
        }
    }

    pub fn find_split(&self, id: TileId) -> Option<&TileSplit> {
        match self {
            TileNode::Leaf(_) => None,
            TileNode::Split(s) => {
                if s.id == id {
                    return Some(s);
                }
                if let Some(split) = s.a.find_split(id) {
                    return Some(split);
                }
                s.b.find_split(id)
            }
        }
    }

    pub fn find_split_mut(&mut self, id: TileId) -> Option<&mut TileSplit> {
        match self {
            TileNode::Leaf(_) => None,
            TileNode::Split(s) => {
                if s.id == id {
                    return Some(s);
                }
                if let Some(split) = s.a.find_split_mut(id) {
                    return Some(split);
                }
                s.b.find_split_mut(id)
            }
        }
    }

    /// Locate split `id` inside `area`, returning its current `Rect` and the
    /// nearest enclosing ancestor split that shares its `SplitDir` (even if
    /// perpendicular splits sit in between), together with that ancestor's
    /// `Rect` and which side (`A` or `B`) contains `id`.
    pub fn find_split_with_same_axis_parent(
        &self,
        id: TileId,
        target_dir: SplitDir,
        area: Rect,
        gap_px_per_unit: f32,
        cell_w: f32,
        cell_h: f32,
    ) -> Option<(Rect, Option<(TileId, Rect, SplitSide)>)> {
        fn walk(
            node: &TileNode,
            id: TileId,
            target_dir: SplitDir,
            area: Rect,
            parent: Option<(TileId, Rect, SplitSide)>,
            gap_px_per_unit: f32,
            cell_w: f32,
            cell_h: f32,
        ) -> Option<(Rect, Option<(TileId, Rect, SplitSide)>)> {
            let TileNode::Split(s) = node else {
                return None;
            };
            if s.id == id {
                return Some((area, parent));
            }
            let (a_rect, b_rect) = s.split_area(area, gap_px_per_unit, cell_w, cell_h);
            let next_a_parent = if s.dir == target_dir {
                Some((s.id, area, SplitSide::A))
            } else {
                parent
            };
            if let Some(found) = walk(
                &s.a,
                id,
                target_dir,
                a_rect,
                next_a_parent,
                gap_px_per_unit,
                cell_w,
                cell_h,
            ) {
                return Some(found);
            }
            let next_b_parent = if s.dir == target_dir {
                Some((s.id, area, SplitSide::B))
            } else {
                parent
            };
            walk(
                &s.b,
                id,
                target_dir,
                b_rect,
                next_b_parent,
                gap_px_per_unit,
                cell_w,
                cell_h,
            )
        }
        walk(
            self,
            id,
            target_dir,
            area,
            None,
            gap_px_per_unit,
            cell_w,
            cell_h,
        )
    }

    /// Locate a split by its `:remember` key and axis inside `area`, returning
    /// its live `SplitDividerHit` (used to hand off an active resize drag after
    /// a nested pane collapses and the layout rebuilds).
    pub fn find_split_by_remember_key(
        &self,
        key: &str,
        dir: SplitDir,
        area: Rect,
        gap_px_per_unit: f32,
        cell_w: f32,
        cell_h: f32,
    ) -> Option<SplitDividerHit> {
        let TileNode::Split(s) = self else {
            return None;
        };
        if s.dir == dir && s.remember_key.as_deref() == Some(key) {
            return Some(SplitDividerHit {
                split_id: s.id,
                dir: s.dir,
                area,
            });
        }
        let (a_rect, b_rect) = s.split_area(area, gap_px_per_unit, cell_w, cell_h);
        s.a.find_split_by_remember_key(key, dir, a_rect, gap_px_per_unit, cell_w, cell_h)
            .or_else(|| {
                s.b.find_split_by_remember_key(key, dir, b_rect, gap_px_per_unit, cell_w, cell_h)
            })
    }

    pub fn hit_test_split_divider(
        &self,
        area: Rect,
        col: f32,
        row: f32,
        tolerance: f32,
        gap_px_per_unit: f32,
        cell_w: f32,
        cell_h: f32,
    ) -> Option<SplitDividerHit> {
        match self {
            TileNode::Leaf(_) => None,
            TileNode::Split(s) => {
                let (a_rect, b_rect) = s.split_area(area, gap_px_per_unit, cell_w, cell_h);
                if let Some(hit) = s.a.hit_test_split_divider(
                    a_rect,
                    col,
                    row,
                    tolerance,
                    gap_px_per_unit,
                    cell_w,
                    cell_h,
                ) {
                    return Some(hit);
                }
                if let Some(hit) = s.b.hit_test_split_divider(
                    b_rect,
                    col,
                    row,
                    tolerance,
                    gap_px_per_unit,
                    cell_w,
                    cell_h,
                ) {
                    return Some(hit);
                }

                if !s.is_draggable(area, gap_px_per_unit, cell_w, cell_h) {
                    return None;
                }

                let (gap_start, gap_end, coord, cross, cross_start, cross_end, cell_axis) = match s.dir {
                    SplitDir::Vertical => (
                        a_rect.col + a_rect.width,
                        b_rect.col,
                        col,
                        row,
                        area.row,
                        area.row + area.height,
                        cell_w,
                    ),
                    SplitDir::Horizontal => (
                        a_rect.row + a_rect.height,
                        b_rect.row,
                        row,
                        col,
                        area.col,
                        area.col + area.width,
                        cell_h,
                    ),
                };
                let gap = (gap_end - gap_start).max(0.0);
                // Cover the entire gap between siblings, plus a small physical
                // bleed (~quarter of a gap unit) onto each tile border. With
                // zero gap this reduces to `±tolerance`; with a wider gap the
                // bleed stays tight so the divider does not reach deep into an
                // adjacent tile header.
                let min_bleed = (gap_px_per_unit * 0.25 / cell_axis.max(1.0)).min(tolerance);
                let bleed = (tolerance - gap * 0.5).max(min_bleed);
                let divider_hit = coord >= gap_start - bleed
                    && coord <= gap_end + bleed
                    && cross >= cross_start
                    && cross < cross_end;

                divider_hit.then_some(SplitDividerHit {
                    split_id: s.id,
                    dir: s.dir,
                    area,
                })
            }
        }
    }

    pub fn hit_test_expand_edge(
        &self,
        area: Rect,
        col: f32,
        row: f32,
        tolerance: f32,
        gap_px_per_unit: f32,
        cell_w: f32,
        cell_h: f32,
    ) -> Option<ExpandEdgeHit> {
        match self {
            TileNode::Leaf(leaf) => {
                let edge = leaf.expand_edge?;
                let threshold = leaf.expand_threshold?;
                let on_expand = leaf.on_expand.clone()?;
                let outer = tolerance.max(0.6);
                let inner = (tolerance * 0.6).min(0.35);
                let hit = match edge {
                    TileDropEdge::Top => {
                        row >= area.row - outer
                            && row <= area.row + inner
                            && col >= area.col
                            && col < area.col + area.width
                    }
                    TileDropEdge::Bottom => {
                        let bottom = area.row + area.height;
                        row >= bottom - inner
                            && row <= bottom + outer
                            && col >= area.col
                            && col < area.col + area.width
                    }
                    TileDropEdge::Left => {
                        col >= area.col - outer
                            && col <= area.col + inner
                            && row >= area.row
                            && row < area.row + area.height
                    }
                    TileDropEdge::Right => {
                        let right = area.col + area.width;
                        col >= right - inner
                            && col <= right + outer
                            && row >= area.row
                            && row < area.row + area.height
                    }
                };
                hit.then_some(ExpandEdgeHit {
                    tile_id: leaf.id,
                    buffer_idx: leaf.buffer_idx,
                    edge,
                    dir: edge.split_dir(),
                    rect: area,
                    threshold,
                    on_expand,
                })
            }
            TileNode::Split(s) => {
                let (a_rect, b_rect) = s.split_area(area, gap_px_per_unit, cell_w, cell_h);
                s.a.hit_test_expand_edge(
                    a_rect,
                    col,
                    row,
                    tolerance,
                    gap_px_per_unit,
                    cell_w,
                    cell_h,
                )
                .or_else(|| {
                    s.b.hit_test_expand_edge(
                        b_rect,
                        col,
                        row,
                        tolerance,
                        gap_px_per_unit,
                        cell_w,
                        cell_h,
                    )
                })
            }
        }
    }

    pub fn find_parent_split_for_buffer(
        &self,
        area: Rect,
        buffer_idx: usize,
        dir: SplitDir,
        gap_px_per_unit: f32,
        cell_w: f32,
        cell_h: f32,
    ) -> Option<SplitDividerHit> {
        match self {
            TileNode::Leaf(_) => None,
            TileNode::Split(s) => {
                let (a_rect, b_rect) = s.split_area(area, gap_px_per_unit, cell_w, cell_h);
                if let Some(hit) = s.a.find_parent_split_for_buffer(
                    a_rect,
                    buffer_idx,
                    dir,
                    gap_px_per_unit,
                    cell_w,
                    cell_h,
                ) {
                    return Some(hit);
                }
                if let Some(hit) = s.b.find_parent_split_for_buffer(
                    b_rect,
                    buffer_idx,
                    dir,
                    gap_px_per_unit,
                    cell_w,
                    cell_h,
                ) {
                    return Some(hit);
                }
                let contains_direct = |node: &TileNode| match node {
                    TileNode::Leaf(leaf) => leaf.buffer_idx == buffer_idx,
                    TileNode::Split(sub) if sub.dir != dir => {
                        sub.a.find_leaf_by_buffer_idx(buffer_idx).is_some()
                            || sub.b.find_leaf_by_buffer_idx(buffer_idx).is_some()
                    }
                    TileNode::Split(_) => false,
                };
                if s.dir == dir && (contains_direct(&s.a) || contains_direct(&s.b)) {
                    Some(SplitDividerHit {
                        split_id: s.id,
                        dir: s.dir,
                        area,
                    })
                } else {
                    None
                }
            }
        }
    }

    /// Split a leaf tile, creating a new split node. The existing leaf stays
    /// as child `a`, and a new leaf (with `new_tile_id` and `new_buffer_idx`)
    /// becomes child `b`.
    pub fn split_leaf(
        &mut self,
        target_id: TileId,
        split_id: TileId,
        new_tile_id: TileId,
        new_buffer_idx: usize,
        dir: SplitDir,
    ) -> bool {
        match self {
            TileNode::Leaf(leaf) if leaf.id == target_id => {
                let existing_leaf = std::mem::replace(
                    leaf,
                    TileLeaf::new(0, 0), // placeholder, will be overwritten
                );
                let new_leaf = TileLeaf::new(new_tile_id, new_buffer_idx);
                *self = TileNode::Split(TileSplit {
                    id: split_id,
                    dir,
                    ratio: 0.5,
                    gap: 0.0,
                    remember_key: None, start_height: None,
                    a: Box::new(TileNode::Leaf(existing_leaf)),
                    b: Box::new(TileNode::Leaf(new_leaf)),
                });
                true
            }
            TileNode::Leaf(_) => false,
            TileNode::Split(s) => {
                s.a.split_leaf(target_id, split_id, new_tile_id, new_buffer_idx, dir)
                    || s.b
                        .split_leaf(target_id, split_id, new_tile_id, new_buffer_idx, dir)
            }
        }
    }

    /// Remove a leaf by ID, collapsing its parent split. Returns the removed
    /// leaf's buffer_idx if successful.
    pub fn remove_leaf(&mut self, id: TileId) -> Option<usize> {
        match self {
            TileNode::Leaf(_) => None, // can't remove root leaf
            TileNode::Split(s) => {
                // Check if either direct child is the target leaf
                let a_is_target = matches!(s.a.as_ref(), TileNode::Leaf(l) if l.id == id);
                let b_is_target = matches!(s.b.as_ref(), TileNode::Leaf(l) if l.id == id);

                if a_is_target {
                    let buffer_idx = if let TileNode::Leaf(l) = s.a.as_ref() {
                        l.buffer_idx
                    } else {
                        0
                    };
                    // Replace self with child b
                    let b = std::mem::replace(s.b.as_mut(), TileNode::Leaf(TileLeaf::new(0, 0)));
                    *self = b;
                    Some(buffer_idx)
                } else if b_is_target {
                    let buffer_idx = if let TileNode::Leaf(l) = s.b.as_ref() {
                        l.buffer_idx
                    } else {
                        0
                    };
                    let a = std::mem::replace(s.a.as_mut(), TileNode::Leaf(TileLeaf::new(0, 0)));
                    *self = a;
                    Some(buffer_idx)
                } else {
                    // Recurse
                    s.a.remove_leaf(id).or_else(|| s.b.remove_leaf(id))
                }
            }
        }
    }

    /// Take a leaf out of the tree whole (its state and chrome with it),
    /// collapsing its parent split. Returns the leaf and that split's gap.
    pub fn take_leaf(&mut self, id: TileId) -> Option<(TileLeaf, f32)> {
        let TileNode::Split(s) = self else { return None };
        let a_is = matches!(s.a.as_ref(), TileNode::Leaf(l) if l.id == id);
        let b_is = matches!(s.b.as_ref(), TileNode::Leaf(l) if l.id == id);
        if !(a_is || b_is) {
            return s.a.take_leaf(id).or_else(|| s.b.take_leaf(id));
        }
        let gap = s.gap;
        let placeholder = || TileNode::Leaf(TileLeaf::new(0, 0));
        let (taken, rest) = if a_is {
            (std::mem::replace(s.a.as_mut(), placeholder()), std::mem::replace(s.b.as_mut(), placeholder()))
        } else {
            (std::mem::replace(s.b.as_mut(), placeholder()), std::mem::replace(s.a.as_mut(), placeholder()))
        };
        *self = rest;
        match taken {
            TileNode::Leaf(leaf) => Some((leaf, gap)),
            TileNode::Split(_) => None,
        }
    }

    /// Put `leaf` beside the leaf `target` in a new split taking the `edge`
    /// half. Gives the leaf back when `target` is not in the tree.
    pub fn insert_beside(
        &mut self,
        target: TileId,
        leaf: TileLeaf,
        edge: TileDropEdge,
        split_id: TileId,
        gap: f32,
    ) -> Result<(), TileLeaf> {
        match self {
            TileNode::Leaf(existing) if existing.id == target => {
                let existing = std::mem::replace(existing, TileLeaf::new(0, 0));
                let (a, b) = if edge.is_before() { (leaf, existing) } else { (existing, leaf) };
                *self = TileNode::Split(TileSplit {
                    id: split_id,
                    dir: edge.split_dir(),
                    ratio: 0.5,
                    gap,
                    remember_key: None, start_height: None,
                    a: Box::new(TileNode::Leaf(a)),
                    b: Box::new(TileNode::Leaf(b)),
                });
                Ok(())
            }
            TileNode::Leaf(_) => Err(leaf),
            TileNode::Split(s) => match s.a.insert_beside(target, leaf, edge, split_id, gap) {
                Ok(()) => Ok(()),
                Err(leaf) => s.b.insert_beside(target, leaf, edge, split_id, gap),
            },
        }
    }

    /// Collapse to a single leaf showing the given buffer_idx.
    pub fn collapse_to_single(&mut self, tile_id: TileId, buffer_idx: usize) {
        *self = TileNode::Leaf(TileLeaf::new(tile_id, buffer_idx));
    }
}

/// Where a tile dragged by its header lands on another tile: the half of
/// it that the dragged tile takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TileDropEdge {
    Left,
    Right,
    Top,
    Bottom,
}

impl TileDropEdge {
    /// The edge of `rect` the point is nearest to, each distance measured
    /// as a fraction of the rect's size across that axis.
    pub fn nearest(rect: Rect, col: f32, row: f32) -> Self {
        let fx = ((col - rect.col) / rect.width.max(0.001)).clamp(0.0, 1.0);
        let fy = ((row - rect.row) / rect.height.max(0.001)).clamp(0.0, 1.0);
        [(fx, Self::Left), (1.0 - fx, Self::Right), (fy, Self::Top), (1.0 - fy, Self::Bottom)]
            .into_iter()
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(_, edge)| edge)
            .unwrap_or(Self::Right)
    }

    fn is_before(self) -> bool {
        matches!(self, Self::Left | Self::Top)
    }

    fn split_dir(self) -> SplitDir {
        match self {
            Self::Left | Self::Right => SplitDir::Vertical,
            Self::Top | Self::Bottom => SplitDir::Horizontal,
        }
    }

    /// The half of `rect` the dropped tile would take.
    pub fn preview(self, rect: Rect) -> Rect {
        let (w, h) = (rect.width * 0.5, rect.height * 0.5);
        match self {
            Self::Left => Rect { width: w, ..rect },
            Self::Right => Rect { col: rect.col + w, width: w, ..rect },
            Self::Top => Rect { height: h, ..rect },
            Self::Bottom => Rect { row: rect.row + h, height: h, ..rect },
        }
    }
}

impl TileSplit {
    /// Whether dragging this split's divider can do anything: either its ratio
    /// has room to move between its min/max constraints, or a direct leaf child
    /// can collapse past a drag threshold.
    pub fn is_draggable(
        &self,
        area: Rect,
        gap_px_per_unit: f32,
        cell_w: f32,
        cell_h: f32,
    ) -> bool {
        let min_ratio = self.clamp_ratio(0.0, area, gap_px_per_unit, cell_w, cell_h);
        let max_ratio = self.clamp_ratio(1.0, area, gap_px_per_unit, cell_w, cell_h);
        if max_ratio - min_ratio > 1e-4 {
            return true;
        }
        fn collapsible(node: &TileNode, dir: SplitDir) -> bool {
            match node {
                TileNode::Leaf(leaf) => {
                    leaf.collapse_threshold.is_some()
                        && match dir {
                            SplitDir::Vertical => leaf.min_width.is_some(),
                            SplitDir::Horizontal => leaf.min_height.is_some(),
                        }
                }
                TileNode::Split(sub) if sub.dir != dir => {
                    collapsible(&sub.a, dir) || collapsible(&sub.b, dir)
                }
                TileNode::Split(_) => false,
            }
        }
        collapsible(&self.a, self.dir) || collapsible(&self.b, self.dir)
    }

    /// Clamp `ratio` so children `a` and `b` satisfy their min/max extent
    /// constraints inside `area`, accounting for this split's gap.
    pub fn clamp_ratio(
        &self,
        mut ratio: f32,
        area: Rect,
        gap_px_per_unit: f32,
        cell_w: f32,
        cell_h: f32,
    ) -> f32 {
        let total = match self.dir {
            SplitDir::Vertical => area.width,
            SplitDir::Horizontal => area.height,
        };
        let gap = gap_to_cells(self.dir, self.gap, gap_px_per_unit, cell_w, cell_h);
        let content = (total - gap.min(total.max(0.0))).max(0.0);
        if content <= 0.0 {
            return ratio.clamp(0.0, 1.0);
        }
        let a_min = self.a.min_extent(self.dir, gap_px_per_unit, cell_w, cell_h);
        let b_min = self.b.min_extent(self.dir, gap_px_per_unit, cell_w, cell_h);
        let a_max = self.a.max_extent(self.dir, gap_px_per_unit, cell_w, cell_h);
        let b_max = self.b.max_extent(self.dir, gap_px_per_unit, cell_w, cell_h);
        if a_min > 0.0 {
            ratio = ratio.max(a_min / content);
        }
        if b_min > 0.0 {
            ratio = ratio.min(1.0 - b_min / content);
        }
        if let Some(a_max) = a_max {
            ratio = ratio.min(a_max / content);
        }
        if let Some(b_max) = b_max {
            ratio = ratio.max(1.0 - b_max / content);
        }
        ratio.clamp(0.0, 1.0)
    }

    /// The ratio this split shows in `area`: its own, or the one its
    /// `start_height` asks for, within its children's bounds.
    pub fn effective_ratio(
        &self,
        area: Rect,
        gap_px_per_unit: f32,
        cell_w: f32,
        cell_h: f32,
    ) -> f32 {
        let mut ratio = self.ratio;
        if let Some(start) = self.start_height
            && start.ratio == self.ratio
            && self.dir == SplitDir::Horizontal
        {
            let gap = gap_to_cells(self.dir, self.gap, gap_px_per_unit, cell_w, cell_h);
            let content = area.height - gap;
            if content > 0.0 {
                let share = start.rows / content;
                ratio = match start.child {
                    SplitSide::A => ratio.min(share),
                    SplitSide::B => ratio.max(1.0 - share),
                };
            }
        }
        self.clamp_ratio(ratio, area, gap_px_per_unit, cell_w, cell_h)
    }

    /// Divide `area` between children `a` and `b` using the non-destructively
    /// clamped effective ratio so transient small viewports never overwrite the
    /// split's stored target ratio.
    pub fn split_area(
        &self,
        area: Rect,
        gap_px_per_unit: f32,
        cell_w: f32,
        cell_h: f32,
    ) -> (Rect, Rect) {
        let ratio = self.effective_ratio(area, gap_px_per_unit, cell_w, cell_h);
        let gap = gap_to_cells(self.dir, self.gap, gap_px_per_unit, cell_w, cell_h);
        split_rect(area, self.dir, ratio, gap)
    }
}

/// Divide a rect by direction and ratio.
pub fn split_rect(area: Rect, dir: SplitDir, ratio: f32, gap: f32) -> (Rect, Rect) {
    let ratio = ratio.clamp(0.0, 1.0);
    let gap = gap.max(0.0);
    match dir {
        SplitDir::Horizontal => {
            // Stacked top/bottom — split height
            let effective_gap = gap.min(area.height.max(0.0));
            let content_height = (area.height - effective_gap).max(0.0);
            let a_height = content_height * ratio;
            let b_height = (content_height - a_height).max(0.0);
            (
                Rect {
                    row: area.row,
                    col: area.col,
                    width: area.width,
                    height: a_height,
                },
                Rect {
                    row: area.row + a_height + effective_gap,
                    col: area.col,
                    width: area.width,
                    height: b_height,
                },
            )
        }
        SplitDir::Vertical => {
            // Stacked left/right — split width
            let effective_gap = gap.min(area.width.max(0.0));
            let content_width = (area.width - effective_gap).max(0.0);
            let a_width = content_width * ratio;
            let b_width = (content_width - a_width).max(0.0);
            (
                Rect {
                    row: area.row,
                    col: area.col,
                    width: a_width,
                    height: area.height,
                },
                Rect {
                    row: area.row,
                    col: area.col + a_width + effective_gap,
                    width: b_width,
                    height: area.height,
                },
            )
        }
    }
}

pub fn gap_to_cells(
    dir: SplitDir,
    gap_units: f32,
    px_per_unit: f32,
    cell_w: f32,
    cell_h: f32,
) -> f32 {
    let px = (gap_units * px_per_unit).max(0.0);
    match dir {
        SplitDir::Horizontal => px / cell_h.max(1.0),
        SplitDir::Vertical => px / cell_w.max(1.0),
    }
}

pub fn split_ratio_for_point(area: Rect, dir: SplitDir, col: f32, row: f32) -> f32 {
    match dir {
        SplitDir::Horizontal => ((row - area.row) / area.height.max(1.0)).clamp(0.1, 0.9),
        SplitDir::Vertical => ((col - area.col) / area.width.max(1.0)).clamp(0.1, 0.9),
    }
}

#[cfg(test)]
mod layout_index_tests {
    use super::*;

    #[test]
    fn in_place_content_edits_refresh_widget_ids_and_host_sources() {
        let mut leaf = TileLeaf::new(1, 0);
        leaf.cached_layout = Some(Arc::new(LayoutNode {
            widget_id: 41, stable_widget_id: None, subtree_root_id: None,
            parent_subtree_root_id: None, stable_key: None, widget_type: "sound-glyph".into(),
            rect: Rect { row: 0.0, col: 0.0, width: 5.0, height: 5.0 },
            props: std::collections::HashMap::from([("source".into(), Value::String("pattern-glyph:old".into()))]),
            children: vec![], focusable: false, animation: Default::default(),
        }));
        assert!(leaf.layout_index().unwrap().widget_ids.contains(&41));
        let identity = Arc::as_ptr(leaf.cached_layout.as_ref().unwrap());
        let node = Arc::get_mut(leaf.cached_layout.as_mut().unwrap()).expect("index must not retain a layout Arc");
        node.widget_id = 42;
        node.props.insert("source".into(), Value::String("pattern-glyph:new".into()));
        leaf.cached_layout_widget_tree_revision += 1;
        assert_eq!(identity, Arc::as_ptr(leaf.cached_layout.as_ref().unwrap()));
        let index = leaf.layout_index().unwrap();
        assert!(!index.widget_ids.contains(&41));
        assert!(index.widget_ids.contains(&42));
        assert!(index.sources["sound-glyph"].contains("pattern-glyph:new"));
        assert!(!index.sources["sound-glyph"].contains("pattern-glyph:old"));
    }
}
