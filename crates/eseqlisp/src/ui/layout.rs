use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::vm::{Value, format_lisp_value};
use crate::widget_render;
use crate::widget_render::sdf_widget::{FACES_PROP, INHERITED_FACES_PROP, faces_with};

/// Default font size (in points) used when no explicit font-size is specified.
pub const DEFAULT_FONT_SIZE: f32 = 14.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub row: f32,
    pub col: f32,
    pub width: f32,
    pub height: f32,
}

impl Rect {
    pub fn contains(&self, col: f32, row: f32) -> bool {
        col >= self.col && col < self.col + self.width && row >= self.row && row < self.row + self.height
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Size {
    pub width: f32,
    pub height: f32,
}

#[derive(Clone, Copy)]
pub struct Constraints {
    pub min_width: f32,
    pub max_width: f32,
    pub min_height: f32,
    pub max_height: f32,
    pub aspect: f32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LayoutCtx {
    pub scroll_offset_y: f32,
    pub scroll_viewport_height: f32,
}

impl LayoutCtx {
    pub fn with_scroll(offset_y: f32, viewport_height: f32) -> Self {
        Self {
            scroll_offset_y: offset_y.max(0.0),
            scroll_viewport_height: viewport_height.max(0.0),
        }
    }

    pub fn has_scroll_viewport(self) -> bool {
        self.scroll_viewport_height > 0.0
    }
}

#[derive(Debug)]
pub struct LayoutNode {
    pub widget_id: u64,
    pub stable_widget_id: Option<u64>,
    pub subtree_root_id: Option<u64>,
    pub parent_subtree_root_id: Option<u64>,
    pub stable_key: Option<String>,
    pub widget_type: String,
    pub rect: Rect,
    pub props: HashMap<String, Value>,
    pub children: Vec<LayoutNode>,
    pub focusable: bool,
    pub animation: LayoutAnimationHints,
}

impl Clone for LayoutNode {
    fn clone(&self) -> Self {
        crate::ui::drag_profile::note_layout_node_clone();
        Self {
            widget_id: self.widget_id,
            stable_widget_id: self.stable_widget_id,
            subtree_root_id: self.subtree_root_id,
            parent_subtree_root_id: self.parent_subtree_root_id,
            stable_key: self.stable_key.clone(),
            widget_type: self.widget_type.clone(),
            rect: self.rect,
            props: self.props.clone(),
            children: self.children.clone(),
            focusable: self.focusable,
            animation: self.animation,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LayoutAnimationHints {
    pub(crate) initialized: bool,
    pub(crate) self_static: bool,
    pub(crate) subtree_static: bool,
    pub(crate) self_dynamic: bool,
    pub(crate) subtree_dynamic: bool,
}

fn with_cached_animation(mut node: LayoutNode) -> LayoutNode {
    widget_render::cache_layout_animation_hints(&mut node);
    node
}

const FILL_CONTENT_STYLE_PROP: &str = "fill-content-style";
const NATURAL_CONTENT_WIDTH_PROP: &str = "__natural-content-width";

fn set_natural_content_width_prop(layout: &mut LayoutNode, natural_width: Option<f32>) {
    if let Some(natural_width) = natural_width {
        layout.props.insert(
            NATURAL_CONTENT_WIDTH_PROP.to_string(),
            Value::Number(natural_width as f64),
        );
    }
}

/// Natural content width persisted on the cached layout root by a prior full
/// layout pass. Targeted subtree relayouts reuse it instead of re-measuring
/// the entire tree; edits that change the natural width rebuild the root
/// through the full layout path.
fn stored_natural_content_width(existing: &LayoutNode, tree: &Value) -> Option<f32> {
    if !prop_is_true(tree, FILL_CONTENT_STYLE_PROP) {
        return None;
    }
    match existing.props.get(NATURAL_CONTENT_WIDTH_PROP) {
        Some(Value::Number(natural)) if natural.is_finite() => Some(*natural as f32),
        _ => None,
    }
}

pub fn layout_root_matches_viewport(layout: &LayoutNode, cols: f32, rows: f32) -> bool {
    fn fills_axis(layout: &LayoutNode, prop: &str) -> bool {
        matches!(layout.props.get(prop), Some(Value::Keyword(value)) if value == "fill")
    }

    fn width_valid(layout: &LayoutNode, available: f32) -> bool {
        const EPSILON: f32 = 0.05;
        let expected = match (
            layout.props.get(FILL_CONTENT_STYLE_PROP),
            layout.props.get(NATURAL_CONTENT_WIDTH_PROP),
        ) {
            (Some(Value::Bool(true)), Some(Value::Number(natural))) => {
                available.max(*natural as f32)
            }
            _ => available,
        };
        (layout.rect.width - expected).abs() <= EPSILON
    }

    fn height_valid(cached: f32, available: f32, fills_axis: bool) -> bool {
        const EPSILON: f32 = 0.05;
        if fills_axis {
            (cached - available).abs() <= EPSILON
        } else {
            cached <= available + EPSILON
        }
    }

    width_valid(layout, cols)
        && height_valid(layout.rect.height, rows, fills_axis(layout, "height"))
}

/// Trait for measuring proportional text width in pixels.
/// Implemented by the Metal backend wrapping `ProportionalGlyphAtlas`.
/// `None` in TUI mode — labels fall back to monospace char-count measurement.
pub trait TextMeasurer {
    fn measure_text_px(&self, text: &str, font_size: f32) -> f32;
    fn line_height_px(&self, font_size: f32) -> f32;
    /// Ink height of a capital above the baseline. Vertical centering aligns
    /// this band, not the line box, so text reads as centered whatever the
    /// font's ascent/descent split happens to be.
    fn cap_height_px(&self, font_size: f32) -> f32 {
        self.line_height_px(font_size) * 0.7
    }
    /// Positive distance below the baseline, excluding inter-line leading.
    fn descent_px(&self, font_size: f32) -> f32 {
        self.line_height_px(font_size) * 0.2
    }
    /// Ink above and below the baseline, both positive distances. Unlike
    /// line metrics, these bounds exclude leading and unused descender space.
    fn text_ink_extents_px(&self, _text: &str, font_size: f32) -> (f32, f32) {
        (self.cap_height_px(font_size), self.descent_px(font_size))
    }
    /// Per-face variants for `label :mono true` / `label :bold true`.
    /// Measurers without a face answer with the regular metrics, the same
    /// fallback the glyph atlas draws with.
    fn measure_text_face_px(
        &self,
        text: &str,
        font_size: f32,
        _face: crate::ui::glyph_atlas::TextFace,
    ) -> f32 {
        self.measure_text_px(text, font_size)
    }
    /// Advance width in pixels of a single character for the requested face.
    /// Backends backed by a per-glyph advance cache override this to avoid
    /// allocating temporary strings per character.
    fn char_advance_face_px(
        &self,
        ch: char,
        font_size: f32,
        face: crate::ui::glyph_atlas::TextFace,
    ) -> f32 {
        let mut buf = [0u8; 4];
        self.measure_text_face_px(ch.encode_utf8(&mut buf), font_size, face)
    }
    fn char_advance_px(&self, ch: char, font_size: f32) -> f32 {
        self.char_advance_face_px(ch, font_size, crate::ui::glyph_atlas::TextFace::Regular)
    }
    fn cap_height_face_px(&self, font_size: f32, _face: crate::ui::glyph_atlas::TextFace) -> f32 {
        self.cap_height_px(font_size)
    }
}

/// Context passed to `WidgetDefinition::measure()` for proportional text support.
pub struct MeasureCtx<'a> {
    pub text_measurer: Option<&'a dyn TextMeasurer>,
    /// Monospace cell width in pixels (for converting proportional px → cell units).
    pub cell_w: f32,
    /// Monospace cell height in pixels.
    pub cell_h: f32,
    /// Font size inherited from ancestor containers (logical points).
    /// Labels use this as their default when no explicit `:font-size` is set.
    pub inherited_font_size: f32,
}

pub struct LayoutEngine<'a> {
    pub terminal_cols: f32,
    pub terminal_rows: f32,
    pub aspect: f32,
    pub text_measurer: Option<&'a dyn TextMeasurer>,
    pub cell_w: f32,
    pub cell_h: f32,
    /// Whole-window viewport in this tile's local cell coordinates (origin
    /// may be negative for non-top-left tiles). Consumed by frame-anchored
    /// widgets (modal). `None` falls back to the tile's own root area.
    ///
    /// Expressed in POST-SCROLL frame space: panning the tile does not move
    /// it. Use `content_scroll` to bring it into the content space layout
    /// rects live in.
    pub frame_viewport: Option<Rect>,
    /// The tile's content-scroll offsets `(cols, rows)` for this pass.
    ///
    /// Layout rects live in CONTENT space — the backend draws the whole
    /// layout (and the overlay channel) translated by `-content_scroll`. The
    /// frame viewport, by contrast, is fixed in frame space. Frame-anchored
    /// widgets add this offset to reconcile the two; see
    /// `current_frame_viewport`.
    pub content_scroll: (f32, f32),
    /// Memoized `measure` results for the pass in progress. Containers
    /// measure their children, then measure them again while laying them
    /// out, and each child repeats that for its own subtree, so without the
    /// memo a leaf is measured once per ancestor. Keyed on node address,
    /// which is stable because the widget tree is frozen for the pass; only
    /// nodes known to live in that tree are cached (see `ChildMembership`).
    /// Cleared by `begin_pass`.
    measure_cache: std::cell::RefCell<HashMap<MeasureKey, Option<Size>, MeasureKeyHasherBuilder>>,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct MeasureKey {
    node: usize,
    constraints: [u32; 5],
    font_size: u32,
}

impl MeasureKey {
    fn new(node: &Value, constraints: Constraints, font_size: f32) -> Self {
        Self {
            node: node as *const Value as usize,
            constraints: [
                constraints.min_width.to_bits(),
                constraints.max_width.to_bits(),
                constraints.min_height.to_bits(),
                constraints.max_height.to_bits(),
                constraints.aspect.to_bits(),
            ],
            font_size: font_size.to_bits(),
        }
    }
}

/// Multiply-rotate hasher for `MeasureKey`'s fixed-width integers; SipHash
/// costs more than the lookups it guards.
#[derive(Default)]
struct MeasureKeyHasher(u64);

impl std::hash::Hasher for MeasureKeyHasher {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for byte in bytes {
            self.write_u64(u64::from(*byte));
        }
    }
    fn write_u32(&mut self, value: u32) {
        self.write_u64(u64::from(value));
    }
    fn write_u64(&mut self, value: u64) {
        self.0 = (self.0.rotate_left(5) ^ value).wrapping_mul(0x51_7c_c1_b7_27_22_0a_95);
    }
    fn write_usize(&mut self, value: usize) {
        self.write_u64(value as u64);
    }
}

type MeasureKeyHasherBuilder = std::hash::BuildHasherDefault<MeasureKeyHasher>;

/// Membership test for "is this value one of `children`", used to decide
/// whether a value a widget hands back to the measure/build callbacks is a
/// node of the frozen tree (cacheable by address) or a value the widget
/// synthesized (whose address a later temporary could reuse). Widgets visit
/// children in order, so the next expected index is checked first.
struct ChildMembership<'c> {
    children: &'c [&'c Value],
    next: std::cell::Cell<usize>,
}

impl<'c> ChildMembership<'c> {
    fn new(children: &'c [&'c Value]) -> Self {
        Self {
            children,
            next: std::cell::Cell::new(0),
        }
    }

    fn contains(&self, child: &Value) -> bool {
        let next = self.next.get();
        if let Some(candidate) = self.children.get(next)
            && std::ptr::eq(*candidate, child)
        {
            self.next.set(next + 1);
            return true;
        }
        match self.children.iter().position(|candidate| std::ptr::eq(*candidate, child)) {
            Some(idx) => {
                self.next.set(idx + 1);
                true
            }
            None => false,
        }
    }
}

std::thread_local! {
    /// Frame and cell geometry for the layout pass currently running on this
    /// thread. Installed by `LayoutEngine` entry points so container
    /// definitions can resolve frame-anchored and pixel-sized geometry.
    static LAYOUT_PASS_GEOMETRY: std::cell::Cell<Option<LayoutPassGeometry>> =
        const { std::cell::Cell::new(None) };
}

#[derive(Clone, Copy)]
struct LayoutPassGeometry {
    frame_viewport: Rect,
    content_scroll: (f32, f32),
    cell_w: f32,
    cell_h: f32,
}

/// The frame viewport of the in-progress layout pass, if any, expressed in
/// the CONTENT space layout rects use.
///
/// The raw frame viewport is fixed in post-scroll frame space, but a widget
/// anchored against it produces a layout rect that the backend then draws
/// translated by `-content_scroll` (widget primitives and the overlay channel
/// alike). Translating the frame into content space here keeps clamping and
/// flipping decisions in the same space as the anchors they are compared
/// against — without it, panning a tile shifts every frame-anchored widget by
/// the scroll amount (a context menu flips to the left of the pointer once the
/// mixer is panned right).
pub(crate) fn current_frame_viewport() -> Option<Rect> {
    LAYOUT_PASS_GEOMETRY.with(|slot| {
        slot.get().map(|geometry| {
            let (scroll_col, scroll_row) = geometry.content_scroll;
            Rect {
                col: geometry.frame_viewport.col + scroll_col,
                row: geometry.frame_viewport.row + scroll_row,
                ..geometry.frame_viewport
            }
        })
    })
}

pub(crate) fn current_layout_cell_dims() -> Option<(f32, f32)> {
    LAYOUT_PASS_GEOMETRY.with(|slot| {
        slot.get()
            .map(|geometry| (geometry.cell_w, geometry.cell_h))
    })
}

/// Installs a frame viewport for the duration of a layout pass; restores the
/// previous value on drop so nested/snapshot layouts do not leak state.
struct LayoutPassGeometryGuard {
    previous: Option<LayoutPassGeometry>,
}

impl LayoutPassGeometryGuard {
    fn install(frame_viewport: Rect, content_scroll: (f32, f32), cell_w: f32, cell_h: f32) -> Self {
        let geometry = LayoutPassGeometry {
            frame_viewport,
            content_scroll,
            cell_w,
            cell_h,
        };
        let previous = LAYOUT_PASS_GEOMETRY.with(|slot| slot.replace(Some(geometry)));
        Self { previous }
    }
}

impl Drop for LayoutPassGeometryGuard {
    fn drop(&mut self) {
        let previous = self.previous;
        LAYOUT_PASS_GEOMETRY.with(|slot| slot.set(previous));
    }
}

impl<'a> LayoutEngine<'a> {
    pub fn new(cols: u16, rows: u16, aspect: f32) -> Self {
        Self::new_exact(cols as f32, rows as f32, aspect)
    }

    pub fn new_exact(cols: f32, rows: f32, aspect: f32) -> Self {
        Self {
            terminal_cols: cols.max(1.0),
            terminal_rows: rows.max(1.0),
            aspect,
            text_measurer: None,
            cell_w: 1.0,
            cell_h: 1.0,
            frame_viewport: None,
            content_scroll: (0.0, 0.0),
            measure_cache: Default::default(),
        }
    }

    pub fn with_text_measurer(
        cols: u16,
        rows: u16,
        aspect: f32,
        text_measurer: &'a dyn TextMeasurer,
        cell_w: f32,
        cell_h: f32,
    ) -> Self {
        Self::with_text_measurer_exact(
            cols as f32,
            rows as f32,
            aspect,
            text_measurer,
            cell_w,
            cell_h,
        )
    }

    pub fn with_text_measurer_exact(
        cols: f32,
        rows: f32,
        aspect: f32,
        text_measurer: &'a dyn TextMeasurer,
        cell_w: f32,
        cell_h: f32,
    ) -> Self {
        Self {
            terminal_cols: cols.max(1.0),
            terminal_rows: rows.max(1.0),
            aspect,
            text_measurer: Some(text_measurer),
            cell_w,
            cell_h,
            frame_viewport: None,
            content_scroll: (0.0, 0.0),
            measure_cache: Default::default(),
        }
    }

    pub fn layout(&self, tree: &Value) -> Option<LayoutNode> {
        self.layout_with_id_offset(tree, 0)
    }

    pub fn layout_with_id_offset(&self, tree: &Value, widget_id_offset: u64) -> Option<LayoutNode> {
        let _layout_geometry = self.begin_pass();
        let (root_max_width, natural_width) = self.root_layout_width(tree);
        let size = self.measure(
            tree,
            self.root_constraints(root_max_width),
            DEFAULT_FONT_SIZE,
            true,
        )?;
        let root_rect = self.root_rect(tree, size, root_max_width, 0.0, 0.0);
        let mut layout = {
            let _root = FaceScope::enter(None);
            self.build_layout_node(tree, root_rect, DEFAULT_FONT_SIZE, LayoutCtx::default(), true)
        };
        set_natural_content_width_prop(&mut layout, natural_width);
        let mut next_widget_id = widget_id_offset.wrapping_add(1);
        assign_widget_ids(&mut layout, &mut next_widget_id);
        Some(layout)
    }

    /// Start a layout pass: install its frame geometry and drop measurements
    /// memoized by an earlier pass, whose tree may have changed since.
    fn begin_pass(&self) -> LayoutPassGeometryGuard {
        self.measure_cache.borrow_mut().clear();
        LayoutPassGeometryGuard::install(
            self.effective_frame_viewport(),
            self.content_scroll,
            self.cell_w,
            self.cell_h,
        )
    }

    /// The frame viewport used for frame-anchored layout: the backend-supplied
    /// window rect when present, otherwise the tile's own root area.
    fn effective_frame_viewport(&self) -> Rect {
        self.frame_viewport.unwrap_or(Rect {
            row: 0.0,
            col: 0.0,
            width: self.terminal_cols,
            height: self.terminal_rows,
        })
    }

    fn root_layout_width(&self, tree: &Value) -> (f32, Option<f32>) {
        if prop_is_true(tree, FILL_CONTENT_STYLE_PROP) {
            let natural_width = self.natural_content_width(tree);
            (self.terminal_cols.max(natural_width), Some(natural_width))
        } else {
            (self.terminal_cols, None)
        }
    }

    fn root_constraints(&self, max_width: f32) -> Constraints {
        Constraints {
            min_width: 0.0,
            max_width,
            min_height: 0.0,
            max_height: f32::INFINITY,
            aspect: self.aspect,
        }
    }

    fn root_rect(&self, tree: &Value, size: Size, fill_width: f32, row: f32, col: f32) -> Rect {
        let root_width = if prop_is_keyword(tree, "width", "fill") {
            fill_width
        } else {
            size.width
        };
        // If any direct child has :flex, use viewport height so flex children
        // can fill remaining space (e.g. a scroll container with :flex 1).
        // Otherwise use measured content height to preserve existing behavior.
        let has_flex_children = with_children(tree, |children| {
            children
                .iter()
                .any(|child| get_prop_num(child, "flex").is_some_and(|f| f > 0.0))
        });
        let root_height = if prop_is_keyword(tree, "height", "fill") {
            self.terminal_rows
        } else if has_flex_children {
            self.terminal_rows.max(size.height)
        } else {
            size.height
        };
        Rect {
            row,
            col,
            width: root_width,
            height: root_height,
        }
    }

    /// Measure one changed layout branch while reusing the measured geometry of
    /// unchanged, non-flex siblings. This is the intrinsic-size counterpart to
    /// `relayout_node_at_path`: it lets an auto-height root grow beyond its old
    /// viewport-sized rect without turning a targeted relayout into a full-tree
    /// measurement.
    fn measure_node_at_paths(
        &self,
        existing: &LayoutNode,
        tree: &Value,
        constraints: Constraints,
        inherited_font_size: f32,
        child_paths: &[&[usize]],
    ) -> Result<Size, String> {
        if child_paths.iter().any(|path| path.is_empty()) {
            return self
                .measure(tree, constraints, inherited_font_size, true)
                .ok_or_else(|| "target-measure-failed".to_string());
        }

        let widget_type = get_widget_type(tree).ok_or_else(|| "not-widget".to_string())?;
        if widget_type != existing.widget_type {
            return Err(format!(
                "widget-type:{}->{}",
                existing.widget_type, widget_type
            ));
        }
        validate_replacement_root_identity(existing, tree)?;

        with_children(tree, |children_values| {
            let mut grouped: HashMap<usize, Vec<&[usize]>> = HashMap::new();
            for path in child_paths {
                let target_child_idx = path[0];
                if target_child_idx >= existing.children.len() {
                    return Err(format!(
                        "missing-layout-child:{widget_type}[{target_child_idx}]"
                    ));
                }
                grouped.entry(target_child_idx).or_default().push(&path[1..]);
            }
            let child_indices = children_values
                .iter()
                .enumerate()
                .map(|(idx, child)| (*child as *const Value as usize, idx))
                .collect::<HashMap<_, _>>();
            let selected_tab_idx = (widget_type == "tabs").then(|| {
                (get_prop_num(tree, "value").map(f64_to_f32).unwrap_or(0.0) as usize)
                    .min(children_values.len().saturating_sub(1))
            });
            let vstack_visible_map = (widget_type == "v-stack").then(|| {
                let mut next = 0usize;
                children_values
                    .iter()
                    .map(|child| {
                        if widget_render::vstack::child_visible_for_height(child, constraints.max_height) {
                            let idx = next;
                            next += 1;
                            Some(idx)
                        } else {
                            None
                        }
                    })
                    .collect::<Vec<_>>()
            });
            let layout_child_idx = |tree_child_idx: usize| -> Option<usize> {
                if let Some(ref visible) = vstack_visible_map {
                    return visible.get(tree_child_idx).copied().flatten();
                }
                match selected_tab_idx {
                    Some(selected) if tree_child_idx == selected => Some(0),
                    Some(_) => None,
                    None => Some(tree_child_idx),
                }
            };

            let font_size = get_prop_num(tree, "font-size")
                .map(f64_to_f32)
                .unwrap_or(inherited_font_size);
            let ctx = MeasureCtx {
                text_measurer: self.text_measurer,
                cell_w: self.cell_w,
                cell_h: self.cell_h,
                inherited_font_size: font_size,
            };
            let Some(definition) = widget_render::widget_definition(&widget_type) else {
                return Err(format!("non-container:{widget_type}"));
            };
            let mut failure = None;
            let size = definition.measure(
                tree,
                &children_values,
                constraints,
                &ctx,
                &mut |child, child_constraints| {
                    let child_ptr = child as *const Value as usize;
                    let tree_child_idx = child_indices.get(&child_ptr).copied()?;
                    let child_idx = layout_child_idx(tree_child_idx)?;
                    if let Some(sub_paths) = grouped.get(&child_idx) {
                        let existing_child = existing.children.get(child_idx)?;
                        match self.measure_node_at_paths(
                            existing_child,
                            child,
                            child_constraints,
                            font_size,
                            sub_paths,
                        ) {
                            Ok(size) => Some(size),
                            Err(reason) => {
                                failure.get_or_insert(reason);
                                None
                            }
                        }
                    } else if get_prop_num(child, "flex").is_none_or(|flex| flex <= 0.0) {
                        existing.children.get(child_idx).map(|existing_child| Size {
                            width: existing_child.rect.width,
                            height: existing_child.rect.height,
                        })
                    } else {
                        self.measure(child, child_constraints, font_size, true)
                    }
                },
            );
            if let Some(reason) = failure {
                return Err(reason);
            }
            let size = size.ok_or_else(|| format!("measure-failed:{widget_type}"))?;
            Ok(clamp_size_for_node(tree, size, constraints))
        })
    }

    fn layout_replacement_subtree(
        &self,
        existing: &LayoutNode,
        tree: &Value,
        rect: Rect,
        inherited_font_size: f32,
        layout_ctx: LayoutCtx,
        dirty_widget_ids: &mut Vec<u64>,
        next_widget_id: &mut u64,
        in_tree: bool,
    ) -> Result<LayoutNode, String> {
        validate_replacement_root_identity(existing, tree)?;
        collect_layout_widget_ids(existing, dirty_widget_ids);
        let mut layout = with_faces_of(existing, || {
            self.build_layout_node(tree, rect, inherited_font_size, layout_ctx, in_tree)
        });
        preserve_layout_internal_props(&existing.props, &mut layout.props);
        if existing.subtree_root_id.is_some()
            && existing.subtree_root_id == layout.subtree_root_id
        {
            layout.stable_widget_id = existing.stable_widget_id;
            layout.parent_subtree_root_id = existing.parent_subtree_root_id;
        }
        let mut reusable_widget_ids = HashMap::new();
        collect_stable_widget_ids(existing, &mut reusable_widget_ids);
        let mut used_widget_ids = HashSet::new();
        assign_replacement_widget_ids(
            &mut layout,
            existing.widget_id,
            &reusable_widget_ids,
            &mut used_widget_ids,
            next_widget_id,
        );
        collect_layout_widget_ids(&layout, dirty_widget_ids);
        Ok(layout)
    }

    fn relayout_node_at_paths(
        &self,
        existing: &LayoutNode,
        tree: &Value,
        rect: Rect,
        inherited_font_size: f32,
        layout_ctx: LayoutCtx,
        child_paths: &[&[usize]],
        dirty_widget_ids: &mut Vec<u64>,
        next_widget_id: &mut u64,
        trace_path: &mut Vec<String>,
        in_tree: bool,
    ) -> Result<LayoutNode, String> {
        if child_paths.iter().any(|path| path.is_empty()) {
            return self.layout_replacement_subtree(
                existing,
                tree,
                rect,
                inherited_font_size,
                layout_ctx,
                dirty_widget_ids,
                next_widget_id,
                in_tree,
            );
        }

        let widget_type = get_widget_type(tree).ok_or_else(|| "not-widget".to_string())?;
        if widget_type != existing.widget_type {
            return Err(format!(
                "widget-type:{}->{}",
                existing.widget_type, widget_type
            ));
        }
        validate_replacement_root_identity(existing, tree)?;
        if widget_type == "tree" {
            return Err("tree-widget".to_string());
        }

        let mut new_props = collect_props(tree);
        preserve_layout_internal_props(&existing.props, &mut new_props);
        if !size_affecting_props_equal(&widget_type, &existing.props, &new_props) {
            return Err(format!("size-props:{widget_type}"));
        }
        if existing.props != new_props {
            dirty_widget_ids.push(existing.widget_id);
        }
        if existing.rect != rect {
            dirty_widget_ids.push(existing.widget_id);
        }

        // The scope on entry is the root's, not necessarily this node's.
        let inherited = existing.props.get(INHERITED_FACES_PROP).cloned();
        let _child_scope = own_face_scope(inherited.as_ref(), tree)
            .unwrap_or_else(|| FaceScope::enter(inherited));
        with_children(tree, |children_values| {
            let Some(definition) = widget_render::widget_definition(&widget_type) else {
                return Err(format!("non-container:{widget_type}"));
            };
            let font_size = get_prop_num(tree, "font-size")
                .map(f64_to_f32)
                .unwrap_or(inherited_font_size);
            let mut grouped: HashMap<usize, Vec<&[usize]>> = HashMap::new();
            for path in child_paths {
                let target_child_idx = path[0];
                if target_child_idx >= existing.children.len() {
                    return Err(format!(
                        "missing-layout-child:{widget_type}[{target_child_idx}]"
                    ));
                }
                grouped.entry(target_child_idx).or_default().push(&path[1..]);
            }
            let child_indices = if widget_type == "v-stack" {
                let mut next = 0usize;
                children_values
                    .iter()
                    .filter_map(|child| {
                        if widget_render::vstack::child_visible_for_height(child, rect.height) {
                            let idx = next;
                            next += 1;
                            Some((*child as *const Value as usize, idx))
                        } else {
                            None
                        }
                    })
                    .collect::<HashMap<_, _>>()
            } else {
                children_values
                    .iter()
                    .enumerate()
                    .map(|(idx, child)| (*child as *const Value as usize, idx))
                    .collect::<HashMap<_, _>>()
            };

            let measure_ctx = MeasureCtx {
                text_measurer: self.text_measurer,
                cell_w: self.cell_w,
                cell_h: self.cell_h,
                inherited_font_size: font_size,
            };
            let mut build_idx = 0usize;
            let mut visited_targets = HashSet::with_capacity(grouped.len());
            let mut failure = None::<String>;
            let children = definition.layout_children(
                tree,
                rect,
                &children_values,
                self.aspect,
                &measure_ctx,
                layout_ctx,
                &mut |child, child_constraints| {
                    let child_ptr = child as *const Value as usize;
                    if let Some(idx) = child_indices.get(&child_ptr).copied()
                        && !grouped.contains_key(&idx)
                        && get_prop_num(child, "flex").is_none_or(|flex| flex <= 0.0)
                        && let Some(existing_child) = existing.children.get(idx)
                    {
                        return Some(Size {
                            width: existing_child.rect.width,
                            height: existing_child.rect.height,
                        });
                    }
                    let child_in_tree = in_tree && child_indices.contains_key(&child_ptr);
                    self.measure_layout_child(child, child_constraints, font_size, child_in_tree)
                },
                &mut |child, child_rect, child_layout_ctx| {
                    let idx = build_idx;
                    build_idx += 1;
                    let child_in_tree =
                        in_tree && child_indices.contains_key(&(child as *const Value as usize));
                    let Some(existing_child) = existing.children.get(idx) else {
                        failure
                            .get_or_insert_with(|| format!("extra-layout-child:{widget_type}[{idx}]"));
                        return self.build_layout_node(
                            child,
                            child_rect,
                            font_size,
                            child_layout_ctx,
                            child_in_tree,
                        );
                    };
                    if let Some(sub_paths) = grouped.get(&idx) {
                        visited_targets.insert(idx);
                        trace_path.push(format!("{widget_type}[{idx}]"));
                        let result = self.relayout_node_at_paths(
                            existing_child,
                            child,
                            child_rect,
                            font_size,
                            child_layout_ctx,
                            sub_paths,
                            dirty_widget_ids,
                            next_widget_id,
                            trace_path,
                            child_in_tree,
                        );
                        trace_path.pop();
                        match result {
                            Ok(node) => node,
                            Err(reason) => {
                                failure.get_or_insert(reason);
                                self.build_layout_node(
                                    child,
                                    child_rect,
                                    font_size,
                                    child_layout_ctx,
                                    child_in_tree,
                                )
                            }
                        }
                    } else {
                        match translate_reused_layout(existing_child, child_rect, dirty_widget_ids) {
                            Ok(node) => node,
                            Err(reason) => {
                                match self.layout_replacement_subtree(
                                    existing_child,
                                    child,
                                    child_rect,
                                    font_size,
                                    child_layout_ctx,
                                    dirty_widget_ids,
                                    next_widget_id,
                                    child_in_tree,
                                ) {
                                    Ok(node) => node,
                                    Err(replacement_reason) => {
                                        failure.get_or_insert(format!(
                                            "{reason}; sibling-relayout:{replacement_reason}"
                                        ));
                                        self.build_layout_node(
                                            child,
                                            child_rect,
                                            font_size,
                                            child_layout_ctx,
                                            child_in_tree,
                                        )
                                    }
                                }
                            }
                        }
                    }
                },
            );

            if let Some(reason) = failure {
                return Err(reason);
            }
            for &target_child_idx in grouped.keys() {
                if !visited_targets.contains(&target_child_idx) {
                    return Err(format!(
                        "target-child-not-laid-out:{widget_type}[{target_child_idx}]"
                    ));
                }
            }

            let focusable = matches!(new_props.get("focusable"), Some(Value::Bool(true)));
            Ok(with_cached_animation(LayoutNode {
                widget_id: existing.widget_id,
                stable_widget_id: existing.stable_widget_id,
                subtree_root_id: existing.subtree_root_id,
                parent_subtree_root_id: existing.parent_subtree_root_id,
                stable_key: existing.stable_key.clone(),
                widget_type,
                rect,
                props: new_props,
                children,
                focusable,
                animation: LayoutAnimationHints::default(),
            }))
        })
    }

    /// Measure the natural (unconstrained) content width of a widget tree.
    /// Used for horizontal scroll bounds — if this exceeds the viewport, scrolling is needed.
    pub fn natural_content_width(&self, tree: &Value) -> f32 {
        self.measure_cache.borrow_mut().clear();
        self.measure(
            tree,
            Constraints {
                min_width: 0.0,
                max_width: f32::INFINITY,
                min_height: 0.0,
                max_height: f32::INFINITY,
                aspect: self.aspect,
            },
            DEFAULT_FONT_SIZE,
            true,
        )
        .map(|s| s.width)
        .filter(|w| w.is_finite())
        .unwrap_or(0.0)
    }

    /// Measure a child during container layout with the same aspect semantics
    /// as a full tree layout. Container definitions may use a unit-aspect
    /// placeholder when constructing child constraints.
    fn measure_layout_child(
        &self,
        child: &Value,
        mut constraints: Constraints,
        inherited_font_size: f32,
        in_tree: bool,
    ) -> Option<Size> {
        constraints.aspect = self.aspect;
        self.measure(child, constraints, inherited_font_size, in_tree)
    }

    /// Measure `node`. `in_tree` asserts that `node` is a node of the frozen
    /// widget tree being laid out (not a value a widget synthesized), which
    /// makes its address a valid memo key for the rest of the pass.
    fn measure(
        &self,
        node: &Value,
        constraints: Constraints,
        inherited_font_size: f32,
        in_tree: bool,
    ) -> Option<Size> {
        let key = in_tree.then(|| MeasureKey::new(node, constraints, inherited_font_size));
        if let Some(key) = key
            && let Some(size) = self.measure_cache.borrow().get(&key)
        {
            return *size;
        }
        let size = self.measure_uncached(node, constraints, inherited_font_size, in_tree);
        if let Some(key) = key {
            self.measure_cache.borrow_mut().insert(key, size);
        }
        size
    }

    fn measure_uncached(
        &self,
        node: &Value,
        constraints: Constraints,
        inherited_font_size: f32,
        in_tree: bool,
    ) -> Option<Size> {
        let widget_type = get_widget_type(node)?;

        // If this node sets :font-size, children inherit it.
        let font_size = get_prop_num(node, "font-size")
            .map(f64_to_f32)
            .unwrap_or(inherited_font_size);

        let ctx = MeasureCtx {
            text_measurer: self.text_measurer,
            cell_w: self.cell_w,
            cell_h: self.cell_h,
            inherited_font_size: font_size,
        };

        let size = with_children(node, |children| {
            if let Some(definition) = widget_render::widget_definition(&widget_type) {
                let members = ChildMembership::new(children);
                definition.measure(
                    node,
                    children,
                    constraints,
                    &ctx,
                    &mut |child, child_constraints| {
                        let child_in_tree = in_tree && members.contains(child);
                        self.measure(child, child_constraints, font_size, child_in_tree)
                    },
                )
            } else if let Some(sdf_size) = widget_render::sdf_widget::sdf_widget_measure(
                &widget_type,
                node,
                children,
                constraints,
                &ctx,
            ) {
                Some(sdf_size)
            } else {
                Some(measure_builtin_leaf(node, &widget_type, constraints.aspect))
            }
        })?;

        Some(clamp_size_for_node(node, size, constraints))
    }

    /// Lay out `node` at `rect`. `in_tree` has `measure`'s meaning and
    /// carries down to the node's children.
    fn build_layout_node(
        &self,
        node: &Value,
        rect: Rect,
        inherited_font_size: f32,
        layout_ctx: LayoutCtx,
        in_tree: bool,
    ) -> LayoutNode {
        let widget_type = get_widget_type(node).unwrap_or_default();

        // Resolve font-size: explicit on this node, or inherited from parent.
        let font_size = get_prop_num(node, "font-size")
            .map(f64_to_f32)
            .unwrap_or(inherited_font_size);

        let inherited_faces = inherited_faces();
        let child_scope = own_face_scope(inherited_faces.as_ref(), node);
        let (children, has_child_values) = with_children(node, |children_values| {
            (
                self.layout_children_with_font(
                    node,
                    &widget_type,
                    rect,
                    children_values,
                    font_size,
                    layout_ctx,
                    in_tree,
                ),
                !children_values.is_empty(),
            )
        });
        drop(child_scope);
        let mut props = collect_props(node);
        if let Some(faces) = inherited_faces {
            props.insert(INHERITED_FACES_PROP.to_string(), faces);
        }
        if widget_type == "menu-item" && has_child_values {
            props.insert("__has-submenu".to_string(), Value::Bool(true));
        }


        // Inject inherited font-size into props so the rendering path can use it.
        if !props.contains_key("font-size")
            && (inherited_font_size - DEFAULT_FONT_SIZE).abs() > 0.01
        {
            props.insert(
                "font-size".to_string(),
                Value::Number(inherited_font_size as f64),
            );
            // Mark it as *inherited* rather than authored: popup-menu chrome
            // deliberately keeps its own font size and must be able to tell the
            // two apart (see widget_render::menu_style).
            props.insert(
                crate::widget_render::menu_style::INHERITED_FONT_SIZE_MARKER.to_string(),
                Value::Bool(true),
            );
        }

        // For scroll containers, inject content/viewport dimensions so the
        // scroll event handler and renderer can compute scroll bounds.
        if widget_type == "scroll" {
            let content_height = children.first().map(|c| c.rect.height).unwrap_or(0.0);
            props.insert(
                "_content_height".to_string(),
                Value::Number(content_height as f64),
            );
            props.insert(
                "_viewport_height".to_string(),
                Value::Number(rect.height as f64),
            );
        }

        // Open modals record the frame viewport + panel rect they were laid
        // out against so the render path can rebuild the scrim/panel chrome
        // (the frame viewport is only known during layout).
        if widget_type == "modal" && !children.is_empty() {
            let frame = current_frame_viewport().unwrap_or(rect);
            let modal_rect = widget_render::modal::modal_rect_for_value(node, frame);
            for (key, value) in widget_render::modal::injected_layout_props(frame, modal_rect) {
                props.insert(key, value);
            }
        }

        if widget_type == "popover" && !children.is_empty() {
            let frame = current_frame_viewport().unwrap_or(rect);
            let popover_rect = widget_render::popover::popover_rect_for_value(node, frame, rect);
            for (key, value) in widget_render::modal::injected_layout_props(frame, popover_rect) {
                props.insert(key, value);
            }
        }

        // Same handoff for open context menus. Their panel rect depends on
        // child measurement, so it is recovered from the laid-out children's
        // bounding box instead of re-derived from the node's props.
        if widget_type == "context-menu"
            && let Some(panel_rect) = widget_render::context_menu::panel_rect_from_children(&children)
        {
            let frame = current_frame_viewport().unwrap_or(rect);
            for (key, value) in widget_render::modal::injected_layout_props(frame, panel_rect) {
                props.insert(key, value);
            }
        }

        let focusable = matches!(props.get("focusable"), Some(Value::Bool(true)));
        let stable_key = get_stable_widget_key(node);
        let stable_widget_id = get_stable_widget_id(node);
        let subtree_root_id = get_prop_u64(node, "__subtree-root-id");
        let parent_subtree_root_id = get_prop_u64(node, "__parent-subtree-root-id");
        with_cached_animation(LayoutNode {
            widget_id: 0,
            stable_widget_id,
            subtree_root_id,
            parent_subtree_root_id,
            stable_key,
            widget_type,
            rect,
            props,
            children,
            focusable,
            animation: LayoutAnimationHints::default(),
        })
    }

    /// `font_size` is the container's resolved font size, which its
    /// children inherit.
    fn layout_children_with_font(
        &self,
        node: &Value,
        widget_type: &str,
        area: Rect,
        children: &[&Value],
        font_size: f32,
        layout_ctx: LayoutCtx,
        in_tree: bool,
    ) -> Vec<LayoutNode> {
        let measure_ctx = MeasureCtx {
            text_measurer: self.text_measurer,
            cell_w: self.cell_w,
            cell_h: self.cell_h,
            inherited_font_size: font_size,
        };
        let members = ChildMembership::new(children);
        widget_render::widget_definition(widget_type)
            .map(|definition| {
                definition.layout_children(
                    node,
                    area,
                    children,
                    self.aspect,
                    &measure_ctx,
                    layout_ctx,
                    &mut |child, child_constraints| {
                        let child_in_tree = in_tree && members.contains(child);
                        self.measure_layout_child(child, child_constraints, font_size, child_in_tree)
                    },
                    &mut |child, rect, child_layout_ctx| {
                        let child_in_tree = in_tree && members.contains(child);
                        self.build_layout_node(child, rect, font_size, child_layout_ctx, child_in_tree)
                    },
                )
            })
            .unwrap_or_default()
    }
}

fn node_has_event_handler(node: &LayoutNode) -> bool {
    widget_render::node_handles_pointer_events(node)
}

pub fn hit_test_layout(node: &LayoutNode, row: f32, col: f32) -> Option<&LayoutNode> {
    hit_test_layout_impl(node, row, col, true)
}

/// Scroll routing needs the node under the pointer before click-handler
/// bubbling. Otherwise a clickable ancestor outside a scroll viewport can
/// steal hits on its padding or gaps, leaving no scroll ancestor to dispatch to.
pub(crate) fn hit_test_scroll_layout(node: &LayoutNode, row: f32, col: f32) -> Option<&LayoutNode> {
    hit_test_layout_impl(node, row, col, false)
}

fn hit_test_layout_impl(
    node: &LayoutNode,
    row: f32,
    col: f32,
    bubble_pointer_handlers: bool,
) -> Option<&LayoutNode> {
    // Scroll containers: only hit-test within viewport rect, and adjust
    // coordinates by scroll offset before recursing into children.
    if node.widget_type == "scroll" {
        if !rect_contains(node.rect, row, col) {
            return None;
        }
        let state =
            widget_render::scroll::get_scroll_state(widget_render::scroll::scroll_state_key(node));
        let adjusted_row = row + state.offset_y;
        for child in node.children.iter().rev() {
            if let Some(hit) = hit_test_layout_impl(child, adjusted_row, col, bubble_pointer_handlers) {
                return Some(hit);
            }
        }
        // The scroll container itself is hittable (for scroll gestures)
        return Some(node);
    }

    // Container nodes: always recurse into children — their rects may be
    // clamped to the viewport while children extend beyond (scroll).
    for child in node.children.iter().rev() {
        if let Some(hit) = hit_test_layout_impl(child, row, col, bubble_pointer_handlers) {
            // If the child doesn't handle events but this node does, bubble up
            if bubble_pointer_handlers && !node_has_event_handler(hit) && node_has_event_handler(node) {
                return Some(node);
            }
            return Some(hit);
        }
    }

    // Check if point is within this widget's rect
    if rect_contains(node.rect, row, col) {
        // Leaf widgets are always hittable.
        // Containers are hittable only if they handle mouse events
        // (e.g. tabs has a clickable header area).
        if !widget_render::is_layout_widget_type(&node.widget_type) {
            return Some(node);
        }
        if node_has_event_handler(node) {
            return Some(node);
        }
    }

    None
}

/// Scroll-aware focusable hit test: mirrors `hit_test_layout`'s scroll
/// handling (viewport clamp + offset adjustment before recursing) and
/// returns the deepest focusable node containing the point. The flat
/// rect-scan the focus path used before ignored widget scroll containers,
/// so clicking a scrolled-down focusable widget focused whichever widget's
/// UNSCROLLED layout rect covered the click.
pub fn hit_test_focusable(node: &LayoutNode, row: f32, col: f32) -> Option<&LayoutNode> {
    if node.widget_type == "scroll" {
        if !rect_contains(node.rect, row, col) {
            return None;
        }
        let state =
            widget_render::scroll::get_scroll_state(widget_render::scroll::scroll_state_key(node));
        let adjusted_row = row + state.offset_y;
        return node
            .children
            .iter()
            .rev()
            .find_map(|child| hit_test_focusable(child, adjusted_row, col));
    }
    if let Some(hit) = node
        .children
        .iter()
        .rev()
        .find_map(|child| hit_test_focusable(child, row, col))
    {
        return Some(hit);
    }
    (node.focusable && rect_contains(node.rect, row, col)).then_some(node)
}

pub fn layout_contains_widget_id(node: &LayoutNode, widget_id: u64) -> bool {
    node.widget_id == widget_id
        || node
            .children
            .iter()
            .any(|child| layout_contains_widget_id(child, widget_id))
}

fn reuse_layout_node_impl(
    existing: &LayoutNode,
    tree: &Value,
    dirty_widget_ids: &mut Vec<u64>,
    path: &mut Vec<String>,
) -> Result<LayoutNode, String> {
    let format_opt_u64 = |value: Option<u64>| {
        value
            .map(|value| value.to_string())
            .unwrap_or_else(|| "-".to_string())
    };
    let format_opt_str = |value: Option<&str>| value.unwrap_or("-").to_string();
    let format_reason = |reason: String, path: &[String]| {
        if path.is_empty() {
            reason
        } else {
            format!("{reason}@{}", path.join(">"))
        }
    };
    let widget_type = get_widget_type(tree).ok_or_else(|| "not-widget".to_string())?;
    if widget_type != existing.widget_type {
        return Err(format_reason(
            format!("widget-type:{}->{}", existing.widget_type, widget_type),
            path,
        ));
    }
    let new_stable_widget_id = get_stable_widget_id(tree);
    let new_subtree_root_id = get_prop_u64(tree, "__subtree-root-id");
    let new_parent_subtree_root_id = get_prop_u64(tree, "__parent-subtree-root-id");
    let new_stable_key = get_stable_widget_key(tree);
    let is_explicit_subtree_root =
        existing.subtree_root_id.is_some() && existing.subtree_root_id == new_subtree_root_id;
    let identity_mismatch = if is_explicit_subtree_root {
        existing.subtree_root_id != new_subtree_root_id || existing.stable_key != new_stable_key
    } else {
        existing.stable_widget_id != new_stable_widget_id
            || existing.subtree_root_id != new_subtree_root_id
            || existing.parent_subtree_root_id != new_parent_subtree_root_id
            || existing.stable_key != new_stable_key
    };
    if identity_mismatch {
        return Err(format_reason(
            format!(
                "stable-identity:{widget_type}:wid:{}->{}:root:{}->{}:parent:{}->{}:key:{}->{}",
                format_opt_u64(existing.stable_widget_id),
                format_opt_u64(new_stable_widget_id),
                format_opt_u64(existing.subtree_root_id),
                format_opt_u64(new_subtree_root_id),
                format_opt_u64(existing.parent_subtree_root_id),
                format_opt_u64(new_parent_subtree_root_id),
                format_opt_str(existing.stable_key.as_deref()),
                format_opt_str(new_stable_key.as_deref()),
            ),
            path,
        ));
    }
    // Tree widgets manage internal expand/collapse state that changes their
    // height without changing props. Always force full relayout.
    if widget_type == "tree" {
        return Err(format_reason("tree-widget".to_string(), path));
    }

    with_children(tree, |children_values| {
        let effective_children_values: Vec<&Value> = if widget_type == "tabs" {
            let selected = (get_prop_num(tree, "value").map(f64_to_f32).unwrap_or(0.0) as usize)
                .min(children_values.len().saturating_sub(1));
            children_values.get(selected).copied().into_iter().collect()
        } else if widget_type == "v-stack" {
            children_values
                .iter()
                .copied()
                .filter(|child| widget_render::vstack::child_visible_for_height(child, existing.rect.height))
                .collect()
        } else {
            children_values.to_vec()
        };

        if effective_children_values.len() != existing.children.len() {
            let old_children = existing
                .children
                .iter()
                .map(|child| child.widget_type.clone())
                .collect::<Vec<_>>()
                .join(",");
            let new_children = effective_children_values
                .iter()
                .map(|child| get_widget_type(child).unwrap_or_else(|| "non-widget".to_string()))
                .collect::<Vec<_>>()
                .join(",");
            return Err(format_reason(
                format!(
                    "children-len:{}:{}->{}:[{}]->[{}]",
                    widget_type,
                    existing.children.len(),
                    effective_children_values.len(),
                    old_children,
                    new_children
                ),
                path,
            ));
        }

        let mut new_props = collect_props(tree);
        preserve_layout_internal_props(&existing.props, &mut new_props);
        if !size_affecting_props_equal(&widget_type, &existing.props, &new_props) {
            return Err(format_reason(format!("size-props:{widget_type}"), path));
        }

        if existing.props != new_props {
            dirty_widget_ids.push(existing.widget_id);
        }

        let children = existing
            .children
            .iter()
            .zip(effective_children_values.iter())
            .enumerate()
            .map(|(idx, (child_layout, child_tree))| {
                path.push(format!("{widget_type}[{idx}]"));
                let result = reuse_layout_node_impl(child_layout, child_tree, dirty_widget_ids, path);
                path.pop();
                result
            })
            .collect::<Result<Vec<_>, _>>()?;

        let focusable = matches!(new_props.get("focusable"), Some(Value::Bool(true)));
        Ok(with_cached_animation(LayoutNode {
            widget_id: existing.widget_id,
            stable_widget_id: existing.stable_widget_id,
            subtree_root_id: existing.subtree_root_id,
            parent_subtree_root_id: existing.parent_subtree_root_id,
            stable_key: existing.stable_key.clone(),
            widget_type,
            rect: existing.rect,
            props: new_props,
            children,
            focusable,
            animation: LayoutAnimationHints::default(),
        }))
    })
}

pub fn reuse_layout_node(
    existing: &LayoutNode,
    tree: &Value,
    dirty_widget_ids: &mut Vec<u64>,
) -> Option<LayoutNode> {
    let mut path = Vec::new();
    reuse_layout_node_impl(existing, tree, dirty_widget_ids, &mut path).ok()
}

struct ReconcileCtx<'a, 'b> {
    engine: &'a LayoutEngine<'b>,
    next_widget_id: u64,
    rebuilds: usize,
}

/// Reconciling variant of [`reuse_layout_node`]: reuses every unchanged
/// descendant, and rebuilds a changed descendant in place — with the layout
/// engine, at the rect the old descendant occupied — when the rebuilt content
/// measures to exactly that size, so no geometry outside the rebuilt subtree
/// can shift. A change whose new content wants a different size escalates the
/// rebuild to its parent node; one that escalates past the root returns Err
/// and the caller falls back to a full relayout, exactly as a plain reuse
/// miss does today. Rebuilt subtrees reuse stable widget ids and mark both
/// the old and new subtree widgets dirty, mirroring
/// `layout_replacement_subtree`.
///
/// Returns the reconciled layout plus how many subtrees were rebuilt in
/// place (0 means the call degenerated to a pure reuse).
pub fn reconcile_layout_node(
    existing: &LayoutNode,
    tree: &Value,
    engine: &LayoutEngine<'_>,
    dirty_widget_ids: &mut Vec<u64>,
) -> Result<(LayoutNode, usize), String> {
    let _layout_geometry = engine.begin_pass();
    let mut ctx = ReconcileCtx {
        engine,
        next_widget_id: max_layout_widget_id(existing).wrapping_add(1),
        rebuilds: 0,
    };
    let mut path = Vec::new();
    let node = reconcile_node(
        &mut ctx,
        existing,
        tree,
        DEFAULT_FONT_SIZE,
        LayoutCtx::default(),
        dirty_widget_ids,
        &mut path,
    )?;
    Ok((node, ctx.rebuilds))
}

fn reconcile_node(
    ctx: &mut ReconcileCtx<'_, '_>,
    existing: &LayoutNode,
    tree: &Value,
    inherited_font_size: f32,
    layout_ctx: LayoutCtx,
    dirty_widget_ids: &mut Vec<u64>,
    path: &mut Vec<String>,
) -> Result<LayoutNode, String> {
    // A failure below — this node's own reuse checks, or a child whose change
    // needs different space — escalates to rebuilding THIS node in place;
    // only when that rebuild is refused too does the failure travel further
    // up. Speculative dirty ids from the reuse attempt are dropped on
    // escalation (the rebuild collects its own old+new id sets).
    let mut reuse_dirty = Vec::new();
    match try_reconcile_reuse(
        ctx,
        existing,
        tree,
        inherited_font_size,
        layout_ctx,
        &mut reuse_dirty,
        path,
    ) {
        Ok(node) => {
            dirty_widget_ids.append(&mut reuse_dirty);
            Ok(node)
        }
        Err(reuse_reason) => rebuild_layout_node_at_rect(
            ctx,
            existing,
            tree,
            inherited_font_size,
            layout_ctx,
            dirty_widget_ids,
        )
        .map_err(|rebuild_reason| format!("{reuse_reason}; in-place:{rebuild_reason}")),
    }
}

/// The reuse half of [`reconcile_node`]: the same identity / size-prop /
/// child-shape checks as [`reuse_layout_node_impl`], except that children are
/// reconciled (so a changed child can rebuild itself in place) instead of
/// failing the whole subtree.
fn try_reconcile_reuse(
    ctx: &mut ReconcileCtx<'_, '_>,
    existing: &LayoutNode,
    tree: &Value,
    inherited_font_size: f32,
    layout_ctx: LayoutCtx,
    dirty_widget_ids: &mut Vec<u64>,
    path: &mut Vec<String>,
) -> Result<LayoutNode, String> {
    let mut new_props = reconcile_check_node(existing, tree, dirty_widget_ids)
        .map_err(|reason| format_reconcile_reason(reason, path))?;
    let widget_type = existing.widget_type.clone();
    // Tree widgets manage internal expand/collapse state that changes their
    // height without changing props; never blind-reuse one (the rebuild path
    // re-measures it, which is also what a full relayout would do).
    if widget_type == "tree" {
        return Err(format_reconcile_reason("tree-widget".to_string(), path));
    }
    // Children are paired through their cells: no per-child Value clone on
    // the (dominant) unchanged path.
    let child_cells = effective_widget_child_cells(tree, existing.rect.height);
    if child_cells.len() != existing.children.len() {
        return Err(format_reconcile_reason(
            format!(
                "children-len:{}:{}->{}",
                widget_type,
                existing.children.len(),
                child_cells.len()
            ),
            path,
        ));
    }

    let font_size = get_prop_num(tree, "font-size")
        .map(f64_to_f32)
        .unwrap_or(inherited_font_size);
    // Scroll containers are the only widgets that hand their child a non-pass-
    // through LayoutCtx (see widget_render::scroll::layout_children); mirror
    // it so an in-place rebuild below a scroll sees the ctx a fresh layout
    // pass would give it.
    let child_layout_ctx = if widget_type == "scroll" {
        let state = widget_render::scroll::get_scroll_state(
            widget_render::scroll::scroll_state_key(existing),
        );
        LayoutCtx::with_scroll(state.offset_y, existing.rect.height)
    } else {
        layout_ctx
    };

    let children = existing
        .children
        .iter()
        .zip(child_cells.iter())
        .enumerate()
        .map(|(idx, (child_layout, child_cell))| {
            path.push(format!("{widget_type}[{idx}]"));
            let child_tree = child_cell.borrow();
            let result = reconcile_node(
                ctx,
                child_layout,
                &child_tree,
                font_size,
                child_layout_ctx,
                dirty_widget_ids,
                path,
            );
            path.pop();
            result
        })
        .collect::<Result<Vec<_>, _>>()?;

    let focusable = matches!(new_props.get("focusable"), Some(Value::Bool(true)));
    if widget_type == "scroll" {
        // build_layout_node refreshes _content_height from the laid-out child;
        // keep it current when the child was rebuilt in place.
        if let Some(child) = children.first() {
            new_props.insert(
                "_content_height".to_string(),
                Value::Number(child.rect.height as f64),
            );
        }
    }
    Ok(with_cached_animation(LayoutNode {
        widget_id: existing.widget_id,
        stable_widget_id: existing.stable_widget_id,
        subtree_root_id: existing.subtree_root_id,
        parent_subtree_root_id: existing.parent_subtree_root_id,
        stable_key: existing.stable_key.clone(),
        widget_type,
        rect: existing.rect,
        props: new_props,
        children,
        focusable,
        animation: LayoutAnimationHints::default(),
    }))
}

/// The effective child cells of a widget-tree node (tabs show only the
/// selected child; responsive `v-stack`s show only children visible at
/// `container_height`), without cloning the child values.
fn effective_widget_child_cells(
    tree: &Value,
    container_height: f32,
) -> Vec<std::rc::Rc<std::cell::RefCell<Value>>> {
    let Value::Map(map) = tree else {
        return Vec::new();
    };
    let cells = match map.get("children").map(|value| value.borrow()) {
        Some(children) => match &*children {
            Value::List(cells) => cells.clone(),
            _ => Vec::new(),
        },
        None => Vec::new(),
    };
    match get_widget_type(tree).as_deref() {
        Some("tabs") => {
            let selected = (get_prop_num(tree, "value").map(f64_to_f32).unwrap_or(0.0) as usize)
                .min(cells.len().saturating_sub(1));
            cells.get(selected).cloned().into_iter().collect()
        }
        Some("v-stack") => cells
            .into_iter()
            .filter(|cell| {
                widget_render::vstack::child_visible_for_height(&cell.borrow(), container_height)
            })
            .collect(),
        _ => cells,
    }
}

/// The node-local half of [`plan_layout_reuse_node`] — identity and
/// size-prop checks plus props-dirty marking — without materializing the
/// child values; the reconcile walk pairs children through their cells.
fn reconcile_check_node(
    existing: &LayoutNode,
    tree: &Value,
    dirty_widget_ids: &mut Vec<u64>,
) -> Result<HashMap<String, Value>, String> {
    let widget_type = get_widget_type(tree).ok_or_else(|| "not-widget".to_string())?;
    if widget_type != existing.widget_type {
        return Err(format!(
            "widget-type:{}->{}",
            existing.widget_type, widget_type
        ));
    }
    let new_stable_widget_id = get_stable_widget_id(tree);
    let new_subtree_root_id = get_prop_u64(tree, "__subtree-root-id");
    let new_parent_subtree_root_id = get_prop_u64(tree, "__parent-subtree-root-id");
    let new_stable_key = get_stable_widget_key(tree);
    let is_explicit_subtree_root =
        existing.subtree_root_id.is_some() && existing.subtree_root_id == new_subtree_root_id;
    let identity_mismatch = if is_explicit_subtree_root {
        existing.subtree_root_id != new_subtree_root_id || existing.stable_key != new_stable_key
    } else {
        existing.stable_widget_id != new_stable_widget_id
            || existing.subtree_root_id != new_subtree_root_id
            || existing.parent_subtree_root_id != new_parent_subtree_root_id
            || existing.stable_key != new_stable_key
    };
    if identity_mismatch {
        return Err(format!("stable-identity:{widget_type}"));
    }

    let mut new_props = collect_props(tree);
    preserve_layout_internal_props(&existing.props, &mut new_props);
    if !size_affecting_props_equal(&widget_type, &existing.props, &new_props) {
        return Err(format!("size-props:{widget_type}"));
    }
    if existing.props != new_props {
        dirty_widget_ids.push(existing.widget_id);
    }
    Ok(new_props)
}

fn format_reconcile_reason(reason: String, path: &[String]) -> String {
    if path.is_empty() {
        reason
    } else {
        format!("{reason}@{}", path.join(">"))
    }
}

/// Rebuild one changed subtree with the layout engine at the exact rect its
/// predecessor occupied. Sound only when the parent would assign the same
/// rect, which is guarded by measuring the new content first: any size
/// difference refuses the in-place rebuild so the caller escalates.
fn rebuild_layout_node_at_rect(
    ctx: &mut ReconcileCtx<'_, '_>,
    existing: &LayoutNode,
    tree: &Value,
    inherited_font_size: f32,
    layout_ctx: LayoutCtx,
    dirty_widget_ids: &mut Vec<u64>,
) -> Result<LayoutNode, String> {
    const SIZE_EPSILON: f32 = 0.01;
    let rect = existing.rect;
    // Parent containers inspect a child's `:fill` axes, `:flex`, `:shrink`, and
    // min/max bounds to decide what rect to assign it. If any of those changed
    // (for example a `(nothing)` placeholder `(box :width 0 :height 0)` turning
    // into a `:width :fill :height :fill` panel inside a `:v-align :start` box),
    // the old rect came from a different parent branch and cannot be reused.
    let existing_fills_width =
        matches!(existing.props.get("width"), Some(Value::Keyword(value)) if value == "fill");
    let new_fills_width = prop_is_keyword(tree, "width", "fill");
    let existing_fills_height =
        matches!(existing.props.get("height"), Some(Value::Keyword(value)) if value == "fill");
    let new_fills_height = prop_is_keyword(tree, "height", "fill");
    if existing_fills_width != new_fills_width || existing_fills_height != new_fills_height {
        return Err("fill-mode-changed".to_string());
    }
    if let Value::Map(map) = tree {
        for key in PARENT_SIZING_PROPS {
            let new_value = map.get(*key).map(|cell| cell.borrow());
            if !value_option_eq(existing.props.get(*key), new_value.as_deref()) {
                return Err(format!("parent-prop-changed:{key}"));
            }
        }
    }
    // Overlay panel widgets (`context-menu`, `modal`, `popover`) always
    // measure 0x0 regardless of open state or children; a parent with
    // `:align :stretch` may stretch their rect along the cross axis, and the
    // parent will assign the exact same rect again once parent-sizing props
    // matched above.
    let same_overlay_panel = widget_render::is_overlay_panel_widget(&existing.widget_type)
        && get_widget_type(tree).as_deref() == Some(existing.widget_type.as_str());
    if !same_overlay_panel {
        // Measure UNCLAMPED: with max_width = rect.width the measurement of any
        // non-explicit-width node clamps to exactly rect.width
        // (clamp_size_for_node), so grown or shrunk content passed the guard and
        // was rebuilt confined to a stale rect — content painted over the next
        // sibling, and a panel dropped into a wider predecessor's rect kept its
        // giant width. Only the honest natural size can prove the parent would
        // assign the same rect.
        let measured = ctx
            .engine
            .measure_layout_child(
                tree,
                Constraints {
                    min_width: 0.0,
                    max_width: f32::INFINITY,
                    min_height: 0.0,
                    max_height: f32::INFINITY,
                    aspect: 1.0,
                },
                inherited_font_size,
                true,
            )
            .ok_or_else(|| "measure-failed".to_string())?;
        // A `:fill` axis is exempt once proven unchanged above: both the previous
        // and new nodes fill that axis, so the assigned extent comes from the
        // parent rect and siblings' measures (already proven unchanged by the
        // reconcile walk) and is content-independent.
        let width_ok = new_fills_width || (measured.width - rect.width).abs() <= SIZE_EPSILON;
        let height_ok = new_fills_height || (measured.height - rect.height).abs() <= SIZE_EPSILON;
        if !width_ok || !height_ok {
            return Err(format!(
                "size-changed:{:.2}x{:.2}->{:.2}x{:.2}",
                rect.width, rect.height, measured.width, measured.height
            ));
        }
    }
    let mut built = with_faces_of(existing, || {
        ctx.engine.build_layout_node(tree, rect, inherited_font_size, layout_ctx, true)
    });
    if std::env::var_os("ESEQLISP_TRACE_UI").is_some() {
        let mut ids = Vec::new();
        collect_layout_widget_ids(&built, &mut ids);
        eprintln!(
            "[ui-trace][reconcile-rebuild] type={} rect={:.1}x{:.1} nodes={}",
            built.widget_type,
            rect.width,
            rect.height,
            ids.len(),
        );
    }
    preserve_layout_internal_props(&existing.props, &mut built.props);
    if existing.subtree_root_id.is_some()
        && existing.subtree_root_id == built.subtree_root_id
    {
        built.stable_widget_id = existing.stable_widget_id;
        built.parent_subtree_root_id = existing.parent_subtree_root_id;
    }
    collect_layout_widget_ids(existing, dirty_widget_ids);
    let mut reusable_widget_ids = HashMap::new();
    collect_stable_widget_ids(existing, &mut reusable_widget_ids);
    let mut used_widget_ids = HashSet::new();
    assign_replacement_widget_ids(
        &mut built,
        existing.widget_id,
        &reusable_widget_ids,
        &mut used_widget_ids,
        &mut ctx.next_widget_id,
    );
    collect_layout_widget_ids(&built, dirty_widget_ids);
    ctx.rebuilds += 1;
    Ok(built)
}

pub fn reuse_layout_node_for_subtree(
    existing: &LayoutNode,
    tree: &Value,
    subtree_root_id: u64,
    dirty_widget_ids: &mut Vec<u64>,
) -> Option<LayoutNode> {
    let mut child_path = Vec::new();
    find_subtree_path(existing, subtree_root_id, &mut child_path)?;
    reuse_layout_node_for_subtree_path(existing, tree, &child_path, dirty_widget_ids)
}

pub fn subtree_root_paths(existing: &LayoutNode) -> HashMap<u64, Vec<usize>> {
    let mut paths = HashMap::new();
    let mut path = Vec::new();
    collect_subtree_root_paths(existing, &mut path, &mut paths);
    paths
}

fn is_subtree_boundary(root_id: Option<u64>, parent_root_id: Option<u64>) -> bool {
    root_id.is_some() && root_id != parent_root_id
}

fn collect_subtree_root_paths(
    node: &LayoutNode,
    path: &mut Vec<usize>,
    paths: &mut HashMap<u64, Vec<usize>>,
) {
    if is_subtree_boundary(node.subtree_root_id, node.parent_subtree_root_id)
        && let Some(root_id) = node.subtree_root_id
    {
        paths.entry(root_id).or_insert_with(|| path.clone());
    }
    for (idx, child) in node.children.iter().enumerate() {
        path.push(idx);
        collect_subtree_root_paths(child, path, paths);
        path.pop();
    }
}

pub fn reuse_layout_node_for_subtree_path(
    existing: &LayoutNode,
    tree: &Value,
    child_path: &[usize],
    dirty_widget_ids: &mut Vec<u64>,
) -> Option<LayoutNode> {
    reuse_layout_node_for_subtree_path_result(existing, tree, child_path, dirty_widget_ids).ok()
}

pub fn reuse_layout_node_for_subtree_path_result(
    existing: &LayoutNode,
    tree: &Value,
    child_path: &[usize],
    dirty_widget_ids: &mut Vec<u64>,
) -> Result<LayoutNode, String> {
    let mut trace_path = Vec::new();
    reuse_layout_node_at_path(
        existing,
        tree,
        child_path,
        dirty_widget_ids,
        &mut trace_path,
    )
}

/// Applies several subtree replacements in ONE traversal of the layout tree.
///
/// Equivalent to calling `reuse_layout_node_for_subtree_path_result` once per
/// path, but the per-call cost of that loop is a deep clone of every sibling
/// along the path — effectively the whole layout tree — so N subtree flushes
/// into the same buffer paid N full-tree clones. Batching keeps the cost at
/// one tree rebuild regardless of how many subtrees changed.
///
/// A path that is a prefix of another covers the deeper replacement (both are
/// rebuilt from the same source `tree`), matching the sequential outcome.
/// Any failure returns Err without partial results; callers keep the per-path
/// loop as the fallback so failure semantics (per-root partial relayout) are
/// unchanged.
pub fn reuse_layout_node_for_subtree_paths_result(
    existing: &LayoutNode,
    tree: &Value,
    child_paths: &[&[usize]],
    dirty_widget_ids: &mut Vec<u64>,
) -> Result<LayoutNode, String> {
    // Clone first, then run the in-place update on the private copy: the
    // clone preserves the "no partial results on Err" contract for callers
    // that still hold the original.
    let mut node = Arc::new(existing.clone());
    reuse_layout_node_for_subtree_paths_in_place(&mut node, tree, child_paths, dirty_widget_ids)?;
    Ok(Arc::try_unwrap(node).unwrap_or_else(|shared| (*shared).clone()))
}

/// A planned subtree replacement: what phase two will write into the layout.
enum SubtreeReusePlan {
    /// Nothing below this node changes.
    Keep,
    /// This node is a replaced subtree root; swap in the rebuilt node.
    Replace(Box<LayoutNode>),
    /// This node is on the path to one; update its props and recurse.
    Descend {
        props: HashMap<String, Value>,
        children: Vec<(usize, SubtreeReusePlan)>,
    },
}

/// In-place variant of [`reuse_layout_node_for_subtree_paths_result`].
///
/// `reuse_layout_node_for_subtree_paths_result` must clone every sibling of
/// every node on the path — in practice the whole layout tree — because it
/// builds a fresh `LayoutNode` from a shared `&LayoutNode`. When the caller
/// owns the only reference to the layout, none of that copying is required:
/// only the nodes on the path and the replaced subtrees actually change.
///
/// The work is split so failure semantics stay identical: phase one plans the
/// whole update read-only (running exactly the same identity, size-prop and
/// subtree-rebuild checks) and can fail without touching the layout; phase two
/// applies the finished plan and cannot fail. `Arc::make_mut` keeps this sound
/// when the layout is shared after all — it then falls back to one clone,
/// which is what the cloning variant always paid.
pub fn reuse_layout_node_for_subtree_paths_in_place(
    existing: &mut Arc<LayoutNode>,
    tree: &Value,
    child_paths: &[&[usize]],
    dirty_widget_ids: &mut Vec<u64>,
) -> Result<(), String> {
    let mut trace_path = Vec::new();
    let mut planned_dirty = Vec::new();
    let plan = plan_layout_reuse_at_paths(
        existing.as_ref(),
        tree,
        child_paths,
        &mut planned_dirty,
        &mut trace_path,
    )?;
    apply_layout_reuse_plan(Arc::make_mut(existing), plan);
    dirty_widget_ids.append(&mut planned_dirty);
    Ok(())
}

fn plan_layout_reuse_at_paths(
    existing: &LayoutNode,
    tree: &Value,
    child_paths: &[&[usize]],
    dirty_widget_ids: &mut Vec<u64>,
    trace_path: &mut Vec<String>,
) -> Result<SubtreeReusePlan, String> {
    if child_paths.is_empty() {
        return Ok(SubtreeReusePlan::Keep);
    }
    if child_paths.iter().any(|path| path.is_empty()) {
        // This node itself is one of the replaced subtree roots; rebuilding it
        // from `tree` also covers any deeper replacement paths.
        return reuse_layout_node_impl(existing, tree, dirty_widget_ids, trace_path)
            .map(|node| SubtreeReusePlan::Replace(Box::new(node)));
    }

    let (props, effective_children_values) =
        plan_layout_reuse_node(existing, tree, dirty_widget_ids)?;

    let mut groups: std::collections::BTreeMap<usize, Vec<&[usize]>> =
        std::collections::BTreeMap::new();
    for path in child_paths {
        groups.entry(path[0]).or_default().push(&path[1..]);
    }

    let mut children = Vec::with_capacity(groups.len());
    for (child_idx, tails) in groups {
        let child_layout = existing
            .children
            .get(child_idx)
            .ok_or_else(|| format!("missing-layout-child:{}[{child_idx}]", existing.widget_type))?;
        let child_tree = effective_children_values
            .get(child_idx)
            .ok_or_else(|| format!("missing-tree-child:{}[{child_idx}]", existing.widget_type))?;
        trace_path.push(format!("{}[{child_idx}]", existing.widget_type));
        let plan = plan_layout_reuse_at_paths(
            child_layout,
            &child_tree.borrow(),
            &tails,
            dirty_widget_ids,
            trace_path,
        )?;
        trace_path.pop();
        children.push((child_idx, plan));
    }

    Ok(SubtreeReusePlan::Descend { props, children })
}

/// Shared validation for a node on the path to a replaced subtree: checks that
/// the incoming widget tree node still matches the cached layout node's
/// identity and size-affecting props, and returns its new props plus the
/// effective child values.
fn plan_layout_reuse_node(
    existing: &LayoutNode,
    tree: &Value,
    dirty_widget_ids: &mut Vec<u64>,
) -> Result<(HashMap<String, Value>, Vec<std::rc::Rc<std::cell::RefCell<Value>>>), String> {
    let widget_type = get_widget_type(tree).ok_or_else(|| "not-widget".to_string())?;
    if widget_type != existing.widget_type {
        return Err(format!(
            "widget-type:{}->{}",
            existing.widget_type, widget_type
        ));
    }

    let new_stable_widget_id = get_stable_widget_id(tree);
    let new_subtree_root_id = get_prop_u64(tree, "__subtree-root-id");
    let new_parent_subtree_root_id = get_prop_u64(tree, "__parent-subtree-root-id");
    let new_stable_key = get_stable_widget_key(tree);
    let is_explicit_subtree_root =
        existing.subtree_root_id.is_some() && existing.subtree_root_id == new_subtree_root_id;
    let identity_mismatch = if is_explicit_subtree_root {
        existing.subtree_root_id != new_subtree_root_id || existing.stable_key != new_stable_key
    } else {
        existing.stable_widget_id != new_stable_widget_id
            || existing.subtree_root_id != new_subtree_root_id
            || existing.parent_subtree_root_id != new_parent_subtree_root_id
            || existing.stable_key != new_stable_key
    };
    if identity_mismatch {
        return Err(format!("stable-identity:{widget_type}"));
    }

    let mut new_props = collect_props(tree);
    preserve_layout_internal_props(&existing.props, &mut new_props);
    if !size_affecting_props_equal(&widget_type, &existing.props, &new_props) {
        return Err(format!("size-props:{widget_type}"));
    }
    if existing.props != new_props {
        dirty_widget_ids.push(existing.widget_id);
    }

    let effective_children_values = effective_widget_child_cells(tree, existing.rect.height);
    if effective_children_values.len() != existing.children.len() {
        return Err(format!("children-len:{widget_type}"));
    }

    Ok((new_props, effective_children_values))
}

fn apply_layout_reuse_plan(node: &mut LayoutNode, plan: SubtreeReusePlan) {
    match plan {
        SubtreeReusePlan::Keep => {}
        SubtreeReusePlan::Replace(replacement) => {
            *node = *replacement;
        }
        SubtreeReusePlan::Descend { props, children } => {
            node.focusable = matches!(props.get("focusable"), Some(Value::Bool(true)));
            node.props = props;
            for (child_idx, child_plan) in children {
                if let Some(child) = node.children.get_mut(child_idx) {
                    apply_layout_reuse_plan(child, child_plan);
                }
            }
            node.animation = LayoutAnimationHints::default();
            widget_render::cache_layout_animation_hints(node);
        }
    }
}

/// Rebuild one or more changed subtrees in place when every replaced subtree
/// root keeps its exact predecessor rect and parent-sizing props (for example
/// a `context-menu`, `modal`, or `popover` opening/closing at its `0x0` anchor,
/// or a fixed-size slot changing its internal children).
///
/// Unlike [`relayout_subtree_paths_result`], this never walks ancestor
/// `layout_children` or clones sibling subtrees. Returns `Ok(geometry_changed)`
/// where `geometry_changed` is `false` whenever the normal-flow geometry of
/// every replaced subtree is unchanged (such as an overlay panel opening).
/// Any size or parent-prop change returns `Err` without mutating `existing` so
/// the caller can escalate to the full ancestor relayout path.
pub fn relayout_fixed_rect_subtree_paths_in_place(
    existing: &mut Arc<LayoutNode>,
    tree: &Value,
    child_paths: &[&[usize]],
    dirty_widget_ids: &mut Vec<u64>,
    engine: &LayoutEngine<'_>,
) -> Result<bool, String> {
    if child_paths.is_empty() {
        return Ok(false);
    }
    let _layout_geometry = engine.begin_pass();
    let mut ctx = ReconcileCtx {
        engine,
        next_widget_id: max_layout_widget_id(existing).wrapping_add(1),
        rebuilds: 0,
    };
    let mut planned_dirty = Vec::new();
    let mut geometry_changed = false;
    let plan = plan_fixed_rect_subtree_at_paths(
        &mut ctx,
        existing.as_ref(),
        tree,
        DEFAULT_FONT_SIZE,
        LayoutCtx::default(),
        child_paths,
        &mut planned_dirty,
        &mut geometry_changed,
    )?;
    apply_layout_reuse_plan(Arc::make_mut(existing), plan);
    dirty_widget_ids.append(&mut planned_dirty);
    Ok(geometry_changed)
}

#[allow(clippy::too_many_arguments)]
fn plan_fixed_rect_subtree_at_paths(
    ctx: &mut ReconcileCtx<'_, '_>,
    existing: &LayoutNode,
    tree: &Value,
    inherited_font_size: f32,
    layout_ctx: LayoutCtx,
    child_paths: &[&[usize]],
    dirty_widget_ids: &mut Vec<u64>,
    geometry_changed: &mut bool,
) -> Result<SubtreeReusePlan, String> {
    if child_paths.is_empty() {
        return Ok(SubtreeReusePlan::Keep);
    }
    if child_paths.iter().any(|path| path.is_empty()) {
        validate_replacement_root_identity(existing, tree)?;
        let rebuilt = rebuild_layout_node_at_rect(
            ctx,
            existing,
            tree,
            inherited_font_size,
            layout_ctx,
            dirty_widget_ids,
        )?;
        if !same_normal_flow_layout_geometry(existing, &rebuilt) {
            *geometry_changed = true;
        }
        return Ok(SubtreeReusePlan::Replace(Box::new(rebuilt)));
    }

    let (props, effective_children_values) =
        plan_layout_reuse_node(existing, tree, dirty_widget_ids)?;

    let font_size = get_prop_num(tree, "font-size")
        .map(f64_to_f32)
        .unwrap_or(inherited_font_size);
    let child_layout_ctx = if existing.widget_type == "scroll" {
        let state = widget_render::scroll::get_scroll_state(
            widget_render::scroll::scroll_state_key(existing),
        );
        LayoutCtx::with_scroll(state.offset_y, existing.rect.height)
    } else {
        layout_ctx
    };

    let mut groups: std::collections::BTreeMap<usize, Vec<&[usize]>> =
        std::collections::BTreeMap::new();
    for path in child_paths {
        groups.entry(path[0]).or_default().push(&path[1..]);
    }

    let mut children = Vec::with_capacity(groups.len());
    for (child_idx, tails) in groups {
        let child_layout = existing
            .children
            .get(child_idx)
            .ok_or_else(|| format!("missing-layout-child:{}[{child_idx}]", existing.widget_type))?;
        let child_tree = effective_children_values
            .get(child_idx)
            .ok_or_else(|| format!("missing-tree-child:{}[{child_idx}]", existing.widget_type))?;
        let plan = plan_fixed_rect_subtree_at_paths(
            ctx,
            child_layout,
            &child_tree.borrow(),
            font_size,
            child_layout_ctx,
            &tails,
            dirty_widget_ids,
            geometry_changed,
        )?;
        children.push((child_idx, plan));
    }

    Ok(SubtreeReusePlan::Descend { props, children })
}

pub fn relayout_subtree_path_result(
    existing: &LayoutNode,
    tree: &Value,
    child_path: &[usize],
    dirty_widget_ids: &mut Vec<u64>,
    engine: &LayoutEngine<'_>,
) -> Result<LayoutNode, String> {
    relayout_subtree_paths_result(existing, tree, &[child_path], dirty_widget_ids, engine)
}

/// Applies targeted subtree relayout across several changed subtree paths in
/// ONE traversal of the layout tree instead of cloning the full tree once per
/// changed subtree (e.g. resizing a shared divider across 16+ mixer strips).
pub fn relayout_subtree_paths_result(
    existing: &LayoutNode,
    tree: &Value,
    child_paths: &[&[usize]],
    dirty_widget_ids: &mut Vec<u64>,
    engine: &LayoutEngine<'_>,
) -> Result<LayoutNode, String> {
    if child_paths.is_empty() {
        return Ok(existing.clone());
    }
    let _layout_geometry = engine.begin_pass();
    let mut trace_path = Vec::new();
    let mut next_widget_id = max_layout_widget_id(existing).wrapping_add(1);
    // Reuse the natural content width computed by the last full layout rather
    // than re-measuring the whole tree on every targeted subtree relayout.
    let (root_max_width, natural_width) = match stored_natural_content_width(existing, tree) {
        Some(natural) => (engine.terminal_cols.max(natural), Some(natural)),
        None => engine.root_layout_width(tree),
    };
    let root_size = engine.measure_node_at_paths(
        existing,
        tree,
        engine.root_constraints(root_max_width),
        DEFAULT_FONT_SIZE,
        child_paths,
    )?;
    let root_rect = engine.root_rect(
        tree,
        root_size,
        root_max_width,
        existing.rect.row,
        existing.rect.col,
    );
    let mut layout = engine.relayout_node_at_paths(
        existing,
        tree,
        root_rect,
        DEFAULT_FONT_SIZE,
        LayoutCtx::default(),
        child_paths,
        dirty_widget_ids,
        &mut next_widget_id,
        &mut trace_path,
        true,
    )?;
    set_natural_content_width_prop(&mut layout, natural_width);
    Ok(layout)
}

fn validate_replacement_root_identity(existing: &LayoutNode, tree: &Value) -> Result<(), String> {
    let widget_type = get_widget_type(tree).ok_or_else(|| "not-widget".to_string())?;
    if widget_type != existing.widget_type {
        return Err(format!(
            "widget-type:{}->{}",
            existing.widget_type, widget_type
        ));
    }
    let new_stable_widget_id = get_stable_widget_id(tree);
    let new_subtree_root_id = get_prop_u64(tree, "__subtree-root-id");
    let new_parent_subtree_root_id = get_prop_u64(tree, "__parent-subtree-root-id");
    let new_stable_key = get_stable_widget_key(tree);
    let is_explicit_subtree_root =
        existing.subtree_root_id.is_some() && existing.subtree_root_id == new_subtree_root_id;
    let identity_mismatch = if is_explicit_subtree_root {
        existing.subtree_root_id != new_subtree_root_id || existing.stable_key != new_stable_key
    } else {
        existing.stable_widget_id != new_stable_widget_id
            || existing.subtree_root_id != new_subtree_root_id
            || existing.parent_subtree_root_id != new_parent_subtree_root_id
            || existing.stable_key != new_stable_key
    };
    if identity_mismatch {
        return Err(format!("stable-identity:{widget_type}"));
    }
    Ok(())
}

fn collect_stable_widget_ids(node: &LayoutNode, out: &mut HashMap<u64, u64>) {
    if let Some(stable_widget_id) = node.stable_widget_id {
        out.entry(stable_widget_id).or_insert(node.widget_id);
    }
    for child in &node.children {
        collect_stable_widget_ids(child, out);
    }
}

fn collect_layout_widget_ids(node: &LayoutNode, out: &mut Vec<u64>) {
    out.push(node.widget_id);
    for child in &node.children {
        collect_layout_widget_ids(child, out);
    }
}

fn max_layout_widget_id(node: &LayoutNode) -> u64 {
    node.children
        .iter()
        .map(max_layout_widget_id)
        .fold(node.widget_id, u64::max)
}

fn next_unused_widget_id(next_widget_id: &mut u64, used_widget_ids: &HashSet<u64>) -> u64 {
    while used_widget_ids.contains(next_widget_id) {
        *next_widget_id = next_widget_id.wrapping_add(1);
    }
    let widget_id = *next_widget_id;
    *next_widget_id = next_widget_id.wrapping_add(1);
    widget_id
}

fn assign_replacement_widget_ids(
    node: &mut LayoutNode,
    root_widget_id: u64,
    reusable_widget_ids: &HashMap<u64, u64>,
    used_widget_ids: &mut HashSet<u64>,
    next_widget_id: &mut u64,
) {
    node.widget_id = root_widget_id;
    used_widget_ids.insert(root_widget_id);
    for child in &mut node.children {
        assign_replacement_child_widget_ids(
            child,
            reusable_widget_ids,
            used_widget_ids,
            next_widget_id,
        );
    }
}

fn assign_replacement_child_widget_ids(
    node: &mut LayoutNode,
    reusable_widget_ids: &HashMap<u64, u64>,
    used_widget_ids: &mut HashSet<u64>,
    next_widget_id: &mut u64,
) {
    let reusable = node
        .stable_widget_id
        .and_then(|stable_widget_id| reusable_widget_ids.get(&stable_widget_id).copied())
        .filter(|widget_id| !used_widget_ids.contains(widget_id));
    node.widget_id =
        reusable.unwrap_or_else(|| next_unused_widget_id(next_widget_id, used_widget_ids));
    used_widget_ids.insert(node.widget_id);
    for child in &mut node.children {
        assign_replacement_child_widget_ids(
            child,
            reusable_widget_ids,
            used_widget_ids,
            next_widget_id,
        );
    }
}

fn translate_reused_layout(
    existing: &LayoutNode,
    rect: Rect,
    dirty_widget_ids: &mut Vec<u64>,
) -> Result<LayoutNode, String> {
    if (existing.rect.width - rect.width).abs() > 0.000_1
        || (existing.rect.height - rect.height).abs() > 0.000_1
    {
        return Err(format!("sibling-size:{}", existing.widget_type));
    }
    let delta_row = rect.row - existing.rect.row;
    let delta_col = rect.col - existing.rect.col;
    let mut translated = existing.clone();
    if delta_row.abs() > 0.000_1 || delta_col.abs() > 0.000_1 {
        translate_layout_node(&mut translated, delta_row, delta_col, dirty_widget_ids);
    }
    Ok(translated)
}

fn translate_layout_node(
    node: &mut LayoutNode,
    delta_row: f32,
    delta_col: f32,
    dirty_widget_ids: &mut Vec<u64>,
) {
    node.rect.row += delta_row;
    node.rect.col += delta_col;
    dirty_widget_ids.push(node.widget_id);
    for child in &mut node.children {
        translate_layout_node(child, delta_row, delta_col, dirty_widget_ids);
    }
}

fn find_subtree_path(node: &LayoutNode, subtree_root_id: u64, path: &mut Vec<usize>) -> Option<()> {
    if node.subtree_root_id == Some(subtree_root_id) {
        return Some(());
    }
    for (idx, child) in node.children.iter().enumerate() {
        path.push(idx);
        if find_subtree_path(child, subtree_root_id, path).is_some() {
            return Some(());
        }
        path.pop();
    }
    None
}

fn reuse_layout_node_at_path(
    existing: &LayoutNode,
    tree: &Value,
    child_path: &[usize],
    dirty_widget_ids: &mut Vec<u64>,
    trace_path: &mut Vec<String>,
) -> Result<LayoutNode, String> {
    if child_path.is_empty() {
        return reuse_layout_node_impl(existing, tree, dirty_widget_ids, trace_path);
    }

    let widget_type = get_widget_type(tree).ok_or_else(|| "not-widget".to_string())?;
    if widget_type != existing.widget_type {
        return Err(format!(
            "widget-type:{}->{}",
            existing.widget_type, widget_type
        ));
    }

    let new_stable_widget_id = get_stable_widget_id(tree);
    let new_subtree_root_id = get_prop_u64(tree, "__subtree-root-id");
    let new_parent_subtree_root_id = get_prop_u64(tree, "__parent-subtree-root-id");
    let new_stable_key = get_stable_widget_key(tree);
    let is_explicit_subtree_root =
        existing.subtree_root_id.is_some() && existing.subtree_root_id == new_subtree_root_id;
    let identity_mismatch = if is_explicit_subtree_root {
        existing.subtree_root_id != new_subtree_root_id || existing.stable_key != new_stable_key
    } else {
        existing.stable_widget_id != new_stable_widget_id
            || existing.subtree_root_id != new_subtree_root_id
            || existing.parent_subtree_root_id != new_parent_subtree_root_id
            || existing.stable_key != new_stable_key
    };
    if identity_mismatch {
        return Err(format!("stable-identity:{widget_type}"));
    }

    let mut new_props = collect_props(tree);
    preserve_layout_internal_props(&existing.props, &mut new_props);
    if !size_affecting_props_equal(&widget_type, &existing.props, &new_props) {
        return Err(format!("size-props:{widget_type}"));
    }
    if existing.props != new_props {
        dirty_widget_ids.push(existing.widget_id);
    }

    with_children(tree, |children_values| {
        let effective_children_values: Vec<&Value> = if widget_type == "tabs" {
            let selected = (get_prop_num(tree, "value").map(f64_to_f32).unwrap_or(0.0) as usize)
                .min(children_values.len().saturating_sub(1));
            children_values.get(selected).copied().into_iter().collect()
        } else if widget_type == "v-stack" {
            children_values
                .iter()
                .copied()
                .filter(|child| widget_render::vstack::child_visible_for_height(child, existing.rect.height))
                .collect()
        } else {
            children_values.to_vec()
        };
        if effective_children_values.len() != existing.children.len() {
            return Err(format!("children-len:{widget_type}"));
        }

        let child_idx = child_path[0];
        let child_layout = existing
            .children
            .get(child_idx)
            .ok_or_else(|| format!("missing-layout-child:{widget_type}[{child_idx}]"))?;
        let child_tree = effective_children_values
            .get(child_idx)
            .ok_or_else(|| format!("missing-tree-child:{widget_type}[{child_idx}]"))?;
        trace_path.push(format!("{widget_type}[{child_idx}]"));
        let updated_child = reuse_layout_node_at_path(
            child_layout,
            child_tree,
            &child_path[1..],
            dirty_widget_ids,
            trace_path,
        )?;
        trace_path.pop();

        let mut children = existing.children.clone();
        children[child_idx] = updated_child;
        let focusable = matches!(new_props.get("focusable"), Some(Value::Bool(true)));
        Ok(with_cached_animation(LayoutNode {
            widget_id: existing.widget_id,
            stable_widget_id: existing.stable_widget_id,
            subtree_root_id: existing.subtree_root_id,
            parent_subtree_root_id: existing.parent_subtree_root_id,
            stable_key: existing.stable_key.clone(),
            widget_type,
            rect: existing.rect,
            props: new_props,
            children,
            focusable,
            animation: LayoutAnimationHints::default(),
        }))
    })
}

pub fn reuse_layout_failure_reason(existing: &LayoutNode, tree: &Value) -> Option<String> {
    let mut dirty_widget_ids = Vec::new();
    let mut path = Vec::new();
    reuse_layout_node_impl(existing, tree, &mut dirty_widget_ids, &mut path).err()
}

fn preserve_layout_internal_props(
    existing_props: &HashMap<String, Value>,
    new_props: &mut HashMap<String, Value>,
) {
    for (key, value) in existing_props {
        if key.starts_with('_') && !new_props.contains_key(key) {
            new_props.insert(key.clone(), value.clone());
        }
    }
}

pub fn same_layout_geometry(left: &LayoutNode, right: &LayoutNode) -> bool {
    left.widget_type == right.widget_type
        && left.stable_widget_id == right.stable_widget_id
        && left.subtree_root_id == right.subtree_root_id
        && left.parent_subtree_root_id == right.parent_subtree_root_id
        && left.stable_key == right.stable_key
        && left.rect == right.rect
        && left.children.len() == right.children.len()
        && left
            .children
            .iter()
            .zip(right.children.iter())
            .all(|(left_child, right_child)| same_layout_geometry(left_child, right_child))
}

/// Like [`same_layout_geometry`], but stops at overlay panel roots
/// (`context-menu`, `modal`, `popover`) whose children live in the overlay pass
/// and are never stored in a tile's normal-flow `RetainedScene`. Opening or
/// closing a context menu therefore preserves the tile's `layout_revision`.
pub fn same_normal_flow_layout_geometry(left: &LayoutNode, right: &LayoutNode) -> bool {
    if left.widget_type != right.widget_type
        || left.stable_widget_id != right.stable_widget_id
        || left.subtree_root_id != right.subtree_root_id
        || left.parent_subtree_root_id != right.parent_subtree_root_id
        || left.stable_key != right.stable_key
        || left.rect != right.rect
    {
        return false;
    }
    if widget_render::is_overlay_panel_widget(&left.widget_type) {
        return true;
    }
    left.children.len() == right.children.len()
        && left
            .children
            .iter()
            .zip(right.children.iter())
            .all(|(left_child, right_child)| {
                same_normal_flow_layout_geometry(left_child, right_child)
            })
}

fn rect_contains(rect: Rect, row: f32, col: f32) -> bool {
    row >= rect.row
        && col >= rect.col
        && row < rect.row + rect.height
        && col < rect.col + rect.width
}

fn assign_widget_ids(node: &mut LayoutNode, next_widget_id: &mut u64) {
    node.widget_id = *next_widget_id;
    *next_widget_id = next_widget_id.wrapping_add(1);
    for child in &mut node.children {
        assign_widget_ids(child, next_widget_id);
    }
}

/// Layout props consumed by a node's parent container (or clamp pass) across
/// every widget type: changing any of these can alter the rect the parent
/// assigns, so neither blind reuse nor in-place rebuild at the old rect is safe.
const PARENT_SIZING_PROPS: &[&str] = &[
    "flex",
    "shrink",
    "min-width",
    "max-width",
    "min-height",
    "max-height",
    "min-container-height",
    "max-container-height",
];

fn size_affecting_props_equal(
    widget_type: &str,
    old_props: &HashMap<String, Value>,
    new_props: &HashMap<String, Value>,
) -> bool {
    // Not a size, but a container's `:faces` reaches every control under it
    // at layout (`__inherited-faces`), so a change must lay it out again.
    if !value_option_eq(old_props.get(FACES_PROP), new_props.get(FACES_PROP)) {
        return false;
    }
    if !PARENT_SIZING_PROPS
        .iter()
        .all(|key| value_option_eq(old_props.get(*key), new_props.get(*key)))
    {
        return false;
    }
    if widget_type == "label" {
        let width_equal = value_option_eq(old_props.get("width"), new_props.get("width"));
        let height_equal = value_option_eq(old_props.get("height"), new_props.get("height"));
        let font_size_equal =
            value_option_eq(old_props.get("font-size"), new_props.get("font-size"));
        let wrap_equal = value_option_eq(old_props.get("wrap"), new_props.get("wrap"));
        let width_locked = old_props.contains_key("width") || new_props.contains_key("width");
        return width_equal
            && height_equal
            && font_size_equal
            && wrap_equal
            && label_face_equal(old_props, new_props)
            && (width_locked || value_option_eq(old_props.get("text"), new_props.get("text")));
    }

    let keys: &[&str] = if let Some(definition) = widget_render::widget_definition(widget_type) {
        definition.size_affecting_props()
    } else if widget_render::sdf_widget::sdf_widget_def(widget_type).is_some() {
        &[]
    } else {
        match widget_type {
            "knob" => &[],
            "meter" => &[],
            "text-input" => &["width"],
            "select" => &["options"],
            _ => return false,
        }
    };

    keys.iter()
        .all(|key| value_option_eq(old_props.get(*key), new_props.get(*key)))
}

/// `:mono` / `:bold` pick the face a label is measured with, so a change
/// must measure it again. A bound face prop reads the same slot on both sides
/// and cannot show that the slot flipped since the rect was measured, so it
/// always counts as a size change.
fn label_face_equal(
    old_props: &HashMap<String, Value>,
    new_props: &HashMap<String, Value>,
) -> bool {
    let bound = |props: &HashMap<String, Value>| {
        ["mono", "bold"]
            .iter()
            .any(|key| matches!(props.get(*key), Some(Value::ReactiveRef { .. })))
    };
    if bound(old_props) || bound(new_props) {
        return false;
    }
    widget_render::label::text_face(old_props) == widget_render::label::text_face(new_props)
}

fn value_option_eq(left: Option<&Value>, right: Option<&Value>) -> bool {
    match (left, right) {
        (None, None) => true,
        (Some(left), Some(right)) => value_eq(left, right),
        _ => false,
    }
}

fn value_eq(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Number(a), Value::Number(b)) => a == b,
        (Value::Bool(a), Value::Bool(b)) => a == b,
        (Value::Nil, Value::Nil) => true,
        (Value::String(a), Value::String(b)) => a == b,
        (Value::Symbol(a), Value::Symbol(b)) => a == b,
        (Value::Keyword(a), Value::Keyword(b)) => a == b,
        (Value::List(a), Value::List(b)) => {
            a.len() == b.len()
                && a.iter()
                    .zip(b.iter())
                    .all(|(x, y)| value_eq(&x.borrow(), &y.borrow()))
        }
        (Value::Map(a), Value::Map(b)) => {
            a.len() == b.len()
                && a.iter().all(|(key, left_value)| match b.get(key) {
                    Some(right_value) => value_eq(&left_value.borrow(), &right_value.borrow()),
                    None => false,
                })
        }
        (Value::Closure(a, _), Value::Closure(b, _)) => a == b,
        (Value::Function(a), Value::Function(b)) => a == b,
        (Value::NodeRef(a), Value::NodeRef(b)) => a == b,
        (
            Value::ReactiveRef {
                namespace: a_ns,
                field: a_field,
                index: a_index,
                kind: a_kind,
                ..
            },
            Value::ReactiveRef {
                namespace: b_ns,
                field: b_field,
                index: b_index,
                kind: b_kind,
                ..
            },
        ) => a_ns == b_ns && a_field == b_field && a_index == b_index && a_kind == b_kind,
        _ => false,
    }
}

pub fn print_layout_tree(node: &LayoutNode, indent: usize) {
    for line in format_layout_tree_lines(node, indent) {
        println!("{line}");
    }
}

pub(crate) fn format_layout_tree_lines(node: &LayoutNode, indent: usize) -> Vec<String> {
    let mut lines = vec![format_layout_line(node, indent)];
    for child in &node.children {
        lines.extend(format_layout_tree_lines(child, indent + 1));
    }
    lines
}

fn format_layout_line(node: &LayoutNode, indent: usize) -> String {
    let fmt = |v: f32| -> String {
        if v.fract() == 0.0 {
            format!("{v:.0}")
        } else {
            format!("{v:.2}")
        }
    };
    let mut line = format!(
        "{}:{}  row={} col={} w={} h={}",
        "  ".repeat(indent),
        node.widget_type,
        fmt(node.rect.row),
        fmt(node.rect.col),
        fmt(node.rect.width),
        fmt(node.rect.height)
    );

    for key in ["text", "value", "min", "max"] {
        if let Some(value) = node.props.get(key) {
            line.push_str("  ");
            line.push_str(key);
            line.push('=');
            match (key, value) {
                ("text", Value::String(text)) => {
                    line.push('"');
                    line.push_str(text);
                    line.push('"');
                }
                _ => line.push_str(&format_compact_value(value)),
            }
        }
    }

    line
}

fn format_compact_value(value: &Value) -> String {
    match value {
        Value::Number(n) if n.fract() == 0.0 => format!("{n:.0}"),
        Value::Number(n) => format!("{n}"),
        _ => format_lisp_value(value),
    }
}

fn clamp_size(size: Size, constraints: Constraints) -> Size {
    Size {
        width: size
            .width
            .clamp(constraints.min_width, constraints.max_width),
        height: size
            .height
            .clamp(constraints.min_height, constraints.max_height),
    }
}

fn clamp_size_for_node(node: &Value, size: Size, constraints: Constraints) -> Size {
    let has_explicit_width = get_prop_num(node, "width").is_some();
    Size {
        width: if has_explicit_width {
            size.width.max(constraints.min_width)
        } else {
            size.width
                .clamp(constraints.min_width, constraints.max_width)
        },
        height: size
            .height
            .clamp(constraints.min_height, constraints.max_height),
    }
}

/// Shrink constraints by separate x and y padding (for aspect-corrected padding).
pub(crate) fn shrink_constraints_xy(
    constraints: Constraints,
    pad_x: f32,
    pad_y: f32,
) -> Constraints {
    Constraints {
        min_width: 0.0,
        max_width: (constraints.max_width - pad_x * 2.0).max(0.0),
        min_height: 0.0,
        max_height: (constraints.max_height - pad_y * 2.0).max(0.0),
        aspect: constraints.aspect,
    }
}

thread_local! {
    /// The faces the node being built inherits from its containers, as
    /// [`INHERITED_FACES_PROP`] holds them.
    static FACE_SCOPE: std::cell::RefCell<Option<Value>> = const { std::cell::RefCell::new(None) };
}

/// While it lives, nodes built inherit `faces`; the previous ones come back
/// when it drops.
struct FaceScope(Option<Value>);

impl FaceScope {
    fn enter(faces: Option<Value>) -> Self {
        Self(FACE_SCOPE.with(|scope| scope.replace(faces)))
    }
}

impl Drop for FaceScope {
    fn drop(&mut self) {
        let previous = self.0.take();
        FACE_SCOPE.with(|scope| *scope.borrow_mut() = previous);
    }
}

fn inherited_faces() -> Option<Value> {
    FACE_SCOPE.with(|scope| scope.borrow().clone())
}

/// A scope for `node`'s children when it sets `:faces` of its own over
/// `inherited`; without, its children inherit what it does.
fn own_face_scope(inherited: Option<&Value>, node: &Value) -> Option<FaceScope> {
    with_prop(node, FACES_PROP, |own| faces_with(inherited, own))
        .flatten()
        .map(|faces| FaceScope::enter(Some(faces)))
}

/// Lay out a replacement for `existing` with what it inherited in scope.
fn with_faces_of<R>(existing: &LayoutNode, build: impl FnOnce() -> R) -> R {
    let _scope = FaceScope::enter(existing.props.get(INHERITED_FACES_PROP).cloned());
    build()
}

fn collect_props(v: &Value) -> HashMap<String, Value> {
    // Single pass over the map cells: the previous `get_map` detour
    // materialized every prop (key clone + value clone) a second time just
    // to filter two keys out, which showed up in layout-walk profiles.
    let Value::Map(map) = v else {
        return HashMap::new();
    };
    // Sized up front: a filtered iterator reports no lower bound, so
    // `collect` would rehash its way up from an empty table.
    let mut props = HashMap::with_capacity(map.len());
    props.extend(
        map.iter()
            .filter(|(key, _)| key.as_str() != "type" && key.as_str() != "children")
            .map(|(key, value)| (key.clone(), value.borrow().clone())),
    );
    props
}

pub(crate) fn get_map(v: &Value) -> Option<HashMap<String, Value>> {
    match v {
        Value::Map(map) => Some(
            map.iter()
                .map(|(key, value)| (key.clone(), value.borrow().clone()))
                .collect(),
        ),
        _ => None,
    }
}

pub(crate) fn get_widget_type(v: &Value) -> Option<String> {
    let Value::Map(map) = v else {
        return None;
    };
    match map.get("type").map(|value| value.borrow()) {
        Some(value) => match &*value {
            Value::Keyword(widget_type) | Value::String(widget_type) => Some(widget_type.clone()),
            _ => None,
        },
        None => None,
    }
}

pub(crate) fn get_children(v: &Value) -> Vec<Value> {
    with_children(v, |children| children.iter().map(|child| (*child).clone()).collect())
}

/// Run `f` over `v`'s children borrowed in place from their cells. Layout
/// only reads the (frozen) widget tree, so borrowing avoids cloning every
/// child's prop map on each visit, and each child keeps a stable address
/// for the whole pass (the measure cache keys on it).
pub(crate) fn with_children<R>(v: &Value, f: impl FnOnce(&[&Value]) -> R) -> R {
    let Value::Map(map) = v else {
        return f(&[]);
    };
    let Some(list) = map.get("children").map(|value| value.borrow()) else {
        return f(&[]);
    };
    let Value::List(cells) = &*list else {
        return f(&[]);
    };
    let guards = cells.iter().map(|cell| cell.borrow()).collect::<Vec<_>>();
    let omit_preview = crate::ui::offscreen_surface::is_capturing_preview();
    let children = guards
        .iter()
        .map(|guard| &**guard)
        .filter(|child| !(omit_preview && prop_is_true(child, "omit-in-preview")))
        .collect::<Vec<&Value>>();
    f(&children)
}

/// Apply `f` to prop `key` of `v` in place, without cloning the value or
/// the prop map.
pub(crate) fn with_prop<R>(v: &Value, key: &str, f: impl FnOnce(&Value) -> R) -> Option<R> {
    let Value::Map(map) = v else {
        return None;
    };
    map.get(key).map(|value| f(&value.borrow()))
}

pub(crate) fn get_prop_num(v: &Value, key: &str) -> Option<f64> {
    let Value::Map(map) = v else {
        return None;
    };
    match map.get(key).map(|value| value.borrow()) {
        Some(value) => match &*value {
            Value::Number(n) => Some(*n),
            _ => None,
        },
        _ => None,
    }
}

pub(crate) fn get_prop_str(v: &Value, key: &str) -> Option<String> {
    let Value::Map(map) = v else {
        return None;
    };
    match map.get(key).map(|value| value.borrow()) {
        Some(value) => match &*value {
            Value::String(s) => Some(s.clone()),
            _ => None,
        },
        _ => None,
    }
}

pub(crate) fn stable_key_to_widget_id(key: &str) -> u64 {
    const FNV_OFFSET: u64 = 0xcbf29ce484222325;
    const FNV_PRIME: u64 = 0x100000001b3;
    let mut hash = FNV_OFFSET;
    for byte in b"eseqlisp-widget-key:" {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    for byte in key.as_bytes() {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash
}

pub(crate) fn get_stable_widget_key(v: &Value) -> Option<String> {
    get_prop_str(v, "__stable-key").or_else(|| get_prop_str(v, "key"))
}

pub(crate) fn get_stable_widget_id(v: &Value) -> Option<u64> {
    get_prop_u64(v, "__stable-widget-id")
        .or_else(|| get_stable_widget_key(v).map(|key| stable_key_to_widget_id(&key)))
}

pub(crate) fn get_prop_keyword(v: &Value, key: &str) -> Option<String> {
    let Value::Map(map) = v else {
        return None;
    };
    match map.get(key).map(|value| value.borrow()) {
        Some(value) => match &*value {
            Value::Keyword(s) => Some(s.clone()),
            _ => None,
        },
        _ => None,
    }
}

pub(crate) fn prop_is_keyword(v: &Value, key: &str, expected: &str) -> bool {
    get_prop_keyword(v, key).is_some_and(|value| value == expected)
}

pub(crate) fn prop_is_true(v: &Value, key: &str) -> bool {
    let Value::Map(map) = v else {
        return false;
    };
    matches!(
        map.get(key).map(|value| value.borrow()),
        Some(value) if matches!(&*value, Value::Bool(true))
    )
}

pub(crate) fn get_prop_u64(v: &Value, key: &str) -> Option<u64> {
    let Value::Map(map) = v else {
        return None;
    };
    match map.get(key).map(|value| value.borrow()) {
        Some(value) => match &*value {
            Value::Number(n) if *n >= 0.0 && n.fract() == 0.0 => Some(*n as u64),
            _ => None,
        },
        _ => None,
    }
}

pub(crate) fn f64_to_f32(n: f64) -> f32 {
    if !n.is_finite() || n <= 0.0 {
        0.0
    } else {
        n as f32
    }
}

pub(crate) fn usize_to_f32(value: usize) -> f32 {
    value as f32
}

fn measure_builtin_leaf(node: &Value, widget_type: &str, aspect: f32) -> Size {
    match widget_type {
        "knob" => Size {
            width: 5.0,
            height: 5.0,
        },
        "meter" => Size {
            width: 2.0,
            height: 8.0,
        },
        "text-input" => Size {
            width: get_prop_num(node, "width").map(f64_to_f32).unwrap_or(20.0),
            height: aspect,
        },
        "select" => {
            let width = match get_map(node).and_then(|map| map.get("options").cloned()) {
                Some(Value::List(items)) => items
                    .iter()
                    .filter_map(|item| match &*item.borrow() {
                        Value::String(s) => Some(s.chars().count()),
                        Value::Keyword(s) => Some(s.chars().count() + 1),
                        Value::Symbol(s) => Some(s.chars().count()),
                        _ => None,
                    })
                    .max()
                    .map(usize_to_f32)
                    .unwrap_or(8.0),
                _ => 8.0,
            };
            Size {
                width,
                height: aspect,
            }
        }
        _ => Size {
            width: 0.0,
            height: 0.0,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vm::Value;
    use crate::widget_render::{WidgetDefinition, WidgetKeyEvent};
    use crate::widgets::build_widget;
    use crossterm::event::{KeyCode, KeyModifiers};
    use std::cell::RefCell;
    use std::rc::Rc;

    /// Helper: keyword value
    fn kw(s: &str) -> Value {
        Value::Keyword(s.to_string())
    }

    /// Helper: number value
    fn num(n: f64) -> Value {
        Value::Number(n)
    }

    /// Helper: string value
    fn s(text: &str) -> Value {
        Value::String(text.to_string())
    }

    fn assert_num_approx(actual: Option<f64>, expected: f64) {
        let actual = actual.expect("expected numeric value");
        assert!(
            (actual - expected).abs() < 0.000_01,
            "expected {expected}, got {actual}"
        );
    }

    fn assert_f32_approx(actual: f32, expected: f32) {
        assert!(
            (actual - expected).abs() < 0.000_01,
            "expected {expected}, got {actual}"
        );
    }

    #[test]
    fn a_containers_faces_reach_the_controls_under_it_and_leave_with_it() {
        use crate::widget_render::sdf_widget::chosen_face;
        let faces = |widget: &str| {
            Value::Map(HashMap::from([(
                "knob-number-face".to_string(),
                Rc::new(RefCell::new(s(widget))),
            )]))
        };
        let panel = |faces: Option<Value>, value: f64| {
            let mut props = vec![kw("width"), num(20.0)];
            if let Some(faces) = faces {
                props.extend([kw("faces"), faces]);
            }
            props.push(build_widget(
                "v-stack",
                vec![build_widget("knob-number", vec![kw("value"), num(value)])],
            ));
            build_widget("box", props)
        };
        let face_of = |layout: &LayoutNode| {
            chosen_face("knob-number-face", &layout.children[0].children[0].props).into_owned()
        };
        let engine = LayoutEngine::new(80, 24, 1.0);
        let layout = engine.layout(&panel(Some(faces("ik-knob")), 0.5)).unwrap();
        assert_eq!(face_of(&layout), "ik-knob");
        assert!(
            !layout.props.contains_key(INHERITED_FACES_PROP),
            "the container's own :faces are for what is under it"
        );

        // A reuse (the knob turned) keeps it.
        let mut dirty = Vec::new();
        let turned = reuse_layout_node(&layout, &panel(Some(faces("ik-knob")), 0.7), &mut dirty)
            .expect("a turned knob reuses the layout");
        assert_eq!(face_of(&turned), "ik-knob");

        // So does relaying out part of the panel, which builds it afresh.
        let relaid = relayout_subtree_path_result(
            &layout,
            &panel(Some(faces("ik-knob")), 0.9),
            &[0],
            &mut dirty,
            &engine,
        )
        .expect("relayout under the panel");
        assert_eq!(face_of(&relaid), "ik-knob");

        // Changing or dropping the container's faces is never reused stale.
        assert!(reuse_layout_node(&layout, &panel(Some(faces("other")), 0.5), &mut dirty).is_none());
        assert!(reuse_layout_node(&layout, &panel(None, 0.5), &mut dirty).is_none());
        let (dropped, _) = reconcile_layout_node(&layout, &panel(None, 0.5), &engine, &mut dirty)
            .expect("reconcile rebuilds the panel");
        assert_eq!(face_of(&dropped), "knob-number-face");
        let (changed, _) =
            reconcile_layout_node(&layout, &panel(Some(faces("other")), 0.5), &engine, &mut dirty)
                .expect("reconcile rebuilds the panel");
        assert_eq!(face_of(&changed), "other");
    }

    fn layout_node(
        widget_type: &str,
        subtree_root_id: Option<u64>,
        parent_subtree_root_id: Option<u64>,
        children: Vec<LayoutNode>,
    ) -> LayoutNode {
        LayoutNode {
            widget_id: 0,
            stable_widget_id: None,
            subtree_root_id,
            parent_subtree_root_id,
            stable_key: None,
            widget_type: widget_type.to_string(),
            rect: Rect {
                row: 0.0,
                col: 0.0,
                width: 1.0,
                height: 1.0,
            },
            props: std::collections::HashMap::new(),
            children,
            focusable: false,
            animation: Default::default(),
        }
    }

    #[test]
    fn subtree_root_paths_record_boundary_nodes_not_inherited_descendants() {
        let layout = layout_node(
            "v-stack",
            None,
            None,
            vec![layout_node(
                "box",
                Some(11),
                None,
                vec![layout_node(
                    "v-stack",
                    Some(11),
                    Some(11),
                    vec![layout_node("label", Some(11), Some(11), Vec::new())],
                )],
            )],
        );

        assert_eq!(subtree_root_paths(&layout).get(&11), Some(&vec![0]));
    }

    /// Full structural signature of a layout node: identity, geometry, every
    /// prop and every child. `LayoutNode` is not `PartialEq`, and these tests
    /// need to prove that nothing outside the replaced path changed.
    fn node_signature(node: &LayoutNode) -> String {
        let mut props = node
            .props
            .iter()
            .map(|(key, value)| format!("{key}={}", format_lisp_value(value)))
            .collect::<Vec<_>>();
        props.sort();
        let children = node
            .children
            .iter()
            .map(node_signature)
            .collect::<Vec<_>>()
            .join(",");
        format!(
            "{}#{}/{:?}/{:?}/{:?}/{:?}@[{},{},{},{}]focus={}{{{}}}({children})",
            node.widget_type,
            node.widget_id,
            node.stable_widget_id,
            node.subtree_root_id,
            node.parent_subtree_root_id,
            node.stable_key,
            node.rect.row,
            node.rect.col,
            node.rect.width,
            node.rect.height,
            node.focusable,
            props.join(" "),
        )
    }

    fn subtree_box(stable_id: f64, subtree_root_id: f64, height: f64, color: &str) -> Value {
        build_widget(
            "box",
            vec![
                kw("__stable-widget-id"),
                num(stable_id),
                kw("__subtree-root-id"),
                num(subtree_root_id),
                kw("width"),
                kw("fill"),
                kw("height"),
                num(height),
                kw("background"),
                s(color),
            ],
        )
    }

    fn paint_only_stack(first_color: &str, second_color: &str) -> Value {
        build_widget(
            "v-stack",
            vec![
                kw("width"),
                kw("fill"),
                subtree_box(1.0, 11.0, 2.0, first_color),
                subtree_box(2.0, 12.0, 2.0, second_color),
            ],
        )
    }

    #[test]
    fn in_place_subtree_reuse_updates_only_the_replaced_paths() {
        let engine = LayoutEngine::new(80, 24, 1.0);
        let first = paint_only_stack("red", "blue");
        let mut layout = Arc::new(engine.layout(&first).expect("initial layout"));
        let untouched_sibling_id = layout.children[1].widget_id;
        let untouched_sibling = node_signature(&layout.children[1]);
        let root_rect = layout.rect;

        let second = paint_only_stack("green", "blue");
        let paths = subtree_root_paths(layout.as_ref());
        let first_path = paths.get(&11).expect("first subtree path").clone();
        let mut dirty_widget_ids = Vec::new();
        reuse_layout_node_for_subtree_paths_in_place(
            &mut layout,
            &second,
            &[first_path.as_slice()],
            &mut dirty_widget_ids,
        )
        .expect("paint-only subtree replacement should reuse the layout");

        assert_eq!(
            layout.children[0].props.get("background"),
            Some(&s("green"))
        );
        assert_eq!(node_signature(&layout.children[1]), untouched_sibling);
        assert_eq!(
            (layout.rect.width, layout.rect.height),
            (root_rect.width, root_rect.height)
        );
        assert!(
            !dirty_widget_ids.contains(&untouched_sibling_id),
            "an untouched sibling must not be reported dirty"
        );
        assert!(!dirty_widget_ids.is_empty(), "the repainted box is dirty");
    }

    #[test]
    fn in_place_subtree_reuse_matches_the_cloning_variant() {
        let engine = LayoutEngine::new(80, 24, 1.0);
        let first = paint_only_stack("red", "blue");
        let layout = engine.layout(&first).expect("initial layout");
        let second = paint_only_stack("green", "orange");
        let paths = subtree_root_paths(&layout);
        let first_path = paths.get(&11).expect("first subtree path").clone();
        let second_path = paths.get(&12).expect("second subtree path").clone();
        let batched = [first_path.as_slice(), second_path.as_slice()];

        let mut cloned_dirty = Vec::new();
        let cloned = reuse_layout_node_for_subtree_paths_result(
            &layout,
            &second,
            &batched,
            &mut cloned_dirty,
        )
        .expect("cloning variant should reuse the layout");

        let mut in_place = Arc::new(layout);
        let mut in_place_dirty = Vec::new();
        reuse_layout_node_for_subtree_paths_in_place(
            &mut in_place,
            &second,
            &batched,
            &mut in_place_dirty,
        )
        .expect("in-place variant should reuse the layout");

        assert_eq!(node_signature(&in_place), node_signature(&cloned));
        assert_eq!(in_place_dirty, cloned_dirty);
    }

    #[test]
    fn in_place_subtree_reuse_leaves_the_layout_untouched_when_planning_fails() {
        let engine = LayoutEngine::new(80, 24, 1.0);
        let first = paint_only_stack("red", "blue");
        let mut layout = Arc::new(engine.layout(&first).expect("initial layout"));
        let before = node_signature(layout.as_ref());
        let paths = subtree_root_paths(layout.as_ref());
        let first_path = paths.get(&11).expect("first subtree path").clone();

        // Height is size-affecting, so the reuse must be rejected — and the
        // caller's relayout fallback must still see the original layout.
        let resized = build_widget(
            "v-stack",
            vec![
                kw("width"),
                kw("fill"),
                subtree_box(1.0, 11.0, 9.0, "red"),
                subtree_box(2.0, 12.0, 2.0, "blue"),
            ],
        );
        let mut dirty_widget_ids = Vec::new();
        let error = reuse_layout_node_for_subtree_paths_in_place(
            &mut layout,
            &resized,
            &[first_path.as_slice()],
            &mut dirty_widget_ids,
        )
        .expect_err("a size-affecting prop change must not be reused");

        assert!(
            error.starts_with("size-props:"),
            "unexpected reason {error}"
        );
        assert_eq!(
            node_signature(layout.as_ref()),
            before,
            "a failed plan must not mutate the layout"
        );
        assert!(
            dirty_widget_ids.is_empty(),
            "a failed plan must not report dirty widgets"
        );
    }

    #[test]
    fn relayout_subtree_path_rebuilds_changed_child_and_translates_stable_siblings() {
        let engine = LayoutEngine::new(80, 24, 1.0);
        let first = build_widget(
            "v-stack",
            vec![
                kw("width"),
                kw("fill"),
                kw("gap"),
                num(1.0),
                keyed_box(1.0, 1.0, "one"),
                keyed_box(2.0, 2.0, "two"),
                keyed_box(3.0, 1.0, "three"),
            ],
        );
        let layout = engine.layout(&first).expect("initial layout");

        let second = build_widget(
            "v-stack",
            vec![
                kw("width"),
                kw("fill"),
                kw("gap"),
                num(1.0),
                keyed_box(1.0, 4.0, "one"),
                keyed_box(2.0, 2.0, "two"),
                keyed_box(3.0, 1.0, "three"),
            ],
        );
        let mut dirty_widget_ids = Vec::new();
        let updated =
            relayout_subtree_path_result(&layout, &second, &[0], &mut dirty_widget_ids, &engine)
                .expect("partial relayout should handle a size-changing child");

        assert_f32_approx(updated.children[0].rect.height, 4.0);
        assert_eq!(
            updated.children[1].widget_id, layout.children[1].widget_id,
            "unchanged sibling widget ids should be preserved"
        );
        assert_eq!(
            updated.children[2].widget_id, layout.children[2].widget_id,
            "later unchanged sibling widget ids should be preserved"
        );
        assert_f32_approx(
            updated.children[1].rect.row,
            layout.children[1].rect.row + 3.0,
        );
        assert_f32_approx(
            updated.children[2].children[0].rect.row,
            layout.children[2].children[0].rect.row + 3.0,
        );
        assert!(
            dirty_widget_ids.contains(&layout.children[1].widget_id),
            "translated siblings need to be reported dirty"
        );
    }

    #[test]
    fn relayout_subtree_path_grows_auto_height_root_beyond_viewport() {
        let engine = LayoutEngine::new(80, 6, 1.0);
        let first = build_widget(
            "v-stack",
            vec![
                kw("width"),
                kw("fill"),
                keyed_box(1.0, 1.0, "target"),
                keyed_box(2.0, 1.0, "tail"),
                flex_box(1.0, vec![keyed_box(3.0, 1.0, "filler")]),
            ],
        );
        let initial = engine.layout(&first).expect("initial layout");
        assert_f32_approx(initial.rect.height, 6.0);

        let second = build_widget(
            "v-stack",
            vec![
                kw("width"),
                kw("fill"),
                keyed_box(1.0, 8.0, "target"),
                keyed_box(2.0, 1.0, "tail"),
                flex_box(1.0, vec![keyed_box(3.0, 1.0, "filler")]),
            ],
        );
        let expected = engine.layout(&second).expect("fresh changed layout");
        let mut dirty_widget_ids = Vec::new();
        let updated =
            relayout_subtree_path_result(&initial, &second, &[0], &mut dirty_widget_ids, &engine)
                .expect("partial relayout should grow beyond the old viewport height");

        assert!(
            expected.rect.height > engine.terminal_rows,
            "fixture must grow beyond the viewport: {:?}",
            expected.rect
        );
        assert!(
            same_layout_geometry(&updated, &expected),
            "partial relayout must match a fresh layout after crossing the viewport boundary; updated={updated:#?} expected={expected:#?}"
        );
        assert!(
            updated.children[1].rect.row
                >= updated.children[0].rect.row + updated.children[0].rect.height,
            "the following sibling must start after the grown subtree"
        );
        assert!(
            dirty_widget_ids.contains(&initial.widget_id),
            "the resized root must be dirty for retained rendering"
        );
    }

    /// A tile-filling backdrop box aligned to the start keeps a taller body at
    /// its natural height instead of squeezing it into the viewport, and a
    /// row that grows by a targeted relayout matches a fresh layout.
    #[test]
    fn start_aligned_fill_box_lets_a_taller_body_overflow() {
        let engine = LayoutEngine::new(80, 6, 0.5);
        let tree = |h: f64| {
            let row = |child: Value| build_widget("box", vec![kw("width"), kw("fill"), kw("padding"), num(0.3), child]);
            let body = build_widget("v-stack", vec![kw("width"), kw("fill"),
                row(keyed_box(4.0, h, "target")), row(keyed_box(4.0, 2.0, "tail"))]);
            build_widget("box", vec![kw("width"), kw("fill"), kw("height"), kw("fill"),
                kw("h-align"), kw("start"), kw("v-align"), kw("start"),
                build_widget("box", vec![body])])
        };
        let initial = engine.layout(&tree(2.0)).expect("initial layout");
        let grown = tree(9.0);
        let expected = engine.layout(&grown).expect("fresh layout");
        let target = &expected.children[0].children[0].children[0].children[0];
        assert_f32_approx(target.rect.height, 9.0);
        assert_f32_approx(expected.rect.height, 6.0);
        let mut dirty = Vec::new();
        let updated = relayout_subtree_path_result(&initial, &grown, &[0, 0, 0], &mut dirty, &engine)
            .expect("targeted relayout");
        assert!(same_layout_geometry(&updated, &expected), "updated={updated:#?} expected={expected:#?}");
    }

    #[test]
    fn relayout_subtree_path_preserves_layout_aspect_when_remeasuring_changed_child() {
        fn padded_keyed_box(key: &str, child_height: f64) -> Value {
            build_widget(
                "box",
                vec![
                    kw("key"),
                    s(key),
                    kw("padding"),
                    num(1.0),
                    build_widget(
                        "box",
                        vec![kw("width"), num(1.0), kw("height"), num(child_height)],
                    ),
                ],
            )
        }

        let engine = LayoutEngine::new(80, 24, 2.0);
        let first = build_widget(
            "v-stack",
            vec![
                kw("width"),
                kw("fill"),
                padded_keyed_box("target", 1.0),
                flex_box(1.0, vec![keyed_box(1.0, 1.0, "filler")]),
            ],
        );
        let initial = engine.layout(&first).expect("initial layout");

        let second = build_widget(
            "v-stack",
            vec![
                kw("width"),
                kw("fill"),
                padded_keyed_box("target", 3.0),
                flex_box(1.0, vec![keyed_box(1.0, 1.0, "filler")]),
            ],
        );
        let expected = engine.layout(&second).expect("fresh changed layout");
        let mut dirty_widget_ids = Vec::new();
        let updated =
            relayout_subtree_path_result(&initial, &second, &[0], &mut dirty_widget_ids, &engine)
                .expect("aspect-aware partial relayout");

        assert_f32_approx(updated.children[0].rect.height, 4.0);
        assert!(
            same_layout_geometry(&updated, &expected),
            "partial relayout geometry should match a fresh layout at non-unit cell aspect"
        );
    }

    /// Build a label widget: (label "text" :width w)
    fn label(text: &str, width: Option<f64>) -> Value {
        let mut args = vec![s(text)];
        if let Some(w) = width {
            args.push(kw("width"));
            args.push(num(w));
        }
        build_widget("label", args)
    }

    fn wrapped_label(text: &str, width: Option<f64>) -> Value {
        let mut args = vec![s(text), kw("wrap"), Value::Bool(true)];
        if let Some(w) = width {
            args.push(kw("width"));
            args.push(num(w));
        }
        build_widget("label", args)
    }

    /// Build a hslider: (hslider :min 0 :max 1 :value 0.5)
    fn hslider() -> Value {
        build_widget(
            "hslider",
            vec![
                kw("min"),
                num(0.0),
                kw("max"),
                num(1.0),
                kw("value"),
                num(0.5),
            ],
        )
    }

    fn mixer_send_knob() -> Value {
        build_widget(
            "knob-number",
            vec![
                kw("label"),
                s("A"),
                kw("value"),
                num(0.5),
                kw("min"),
                num(0.0),
                kw("max"),
                num(1.0),
                kw("decimals"),
                num(2.0),
                kw("show-value"),
                Value::Bool(false),
                kw("font-size"),
                num(9.0),
                kw("label-font-size"),
                num(5.0),
                kw("width"),
                num(4.7),
                kw("height"),
                num(1.8),
                kw("knob-size"),
                num(1.84),
            ],
        )
    }

    #[test]
    fn knob_number_hit_test_is_bounded_by_declared_size() {
        let engine = LayoutEngine::new(80, 24, 1.0);
        let layout = engine.layout(&mixer_send_knob()).expect("knob layout");

        let declared_height = 1.8_f32;
        assert_f32_approx(layout.rect.height, declared_height);
        let hit_row = layout.rect.row + declared_height - 0.01;
        let hit_col = layout.rect.col + layout.rect.width * 0.5;
        let hit = hit_test_layout(&layout, hit_row, hit_col).expect("inside knob bounds");
        assert_eq!(hit.widget_type, "knob-number");

        assert!(
            hit_test_layout(&layout, layout.rect.row + declared_height + 0.01, hit_col,).is_none(),
            "knob interaction must not extend beyond its declared bounds"
        );
    }

    /// Build a vslider: (vslider :height h)
    fn vslider(height: f64) -> Value {
        build_widget("vslider", vec![kw("height"), num(height)])
    }

    /// Build a box: (box :width w :height h children...)
    fn bx(width: Option<f64>, height: Option<f64>, children: Vec<Value>) -> Value {
        let mut args = Vec::new();
        if let Some(w) = width {
            args.push(kw("width"));
            args.push(num(w));
        }
        if let Some(h) = height {
            args.push(kw("height"));
            args.push(num(h));
        }
        for child in children {
            args.push(child);
        }
        build_widget("box", args)
    }

    /// Build a v-stack: (v-stack :padding p :gap g children...)
    fn vstack(padding: f64, gap: f64, children: Vec<Value>) -> Value {
        let mut args = vec![kw("padding"), num(padding), kw("gap"), num(gap)];
        for child in children {
            args.push(child);
        }
        build_widget("v-stack", args)
    }

    /// Build a h-stack: (h-stack :gap g children...)
    fn hstack(gap: f64, children: Vec<Value>) -> Value {
        let mut args = vec![kw("gap"), num(gap)];
        for child in children {
            args.push(child);
        }
        build_widget("h-stack", args)
    }

    /// Build a h-stack: (h-stack :width :fill :gap g children...)
    fn hstack_fill(gap: f64, children: Vec<Value>) -> Value {
        let mut args = vec![kw("width"), kw("fill"), kw("gap"), num(gap)];
        for child in children {
            args.push(child);
        }
        build_widget("h-stack", args)
    }

    fn fill_content_root(children: Vec<Value>) -> Value {
        let mut args = vec![
            kw("width"),
            kw("fill"),
            kw(FILL_CONTENT_STYLE_PROP),
            Value::Bool(true),
        ];
        args.extend(children);
        build_widget("v-stack", args)
    }

    /// Build a box: (box :flex f children...)
    fn flex_box(flex: f64, children: Vec<Value>) -> Value {
        let mut args = vec![kw("flex"), num(flex)];
        for child in children {
            args.push(child);
        }
        build_widget("box", args)
    }

    fn flex_text_input(flex: f64, placeholder: &str) -> Value {
        build_widget(
            "text-input",
            vec![kw("placeholder"), s(placeholder), kw("flex"), num(flex)],
        )
    }

    fn button(text: &str) -> Value {
        build_widget("button", vec![s(text)])
    }

    /// Build a grid: (grid :cols c :col-width w children...)
    fn grid(cols: f64, col_width: f64, children: Vec<Value>) -> Value {
        let mut args = vec![kw("cols"), num(cols), kw("col-width"), num(col_width)];
        for child in children {
            args.push(child);
        }
        build_widget("grid", args)
    }

    #[test]
    fn vstack_shrinks_fit_content_scroll_to_keep_flex_sibling_min_height() {
        // Sample browser shape: a content-sized chip filter above a results
        // list that must keep at least 8 rows of a 20-row viewport.
        let engine = LayoutEngine::new(80, 20, 1.0);
        for (content, expected_filter) in [(4.0, 4.0), (30.0, 12.0)] {
            let tree = build_widget(
                "v-stack",
                vec![
                    kw("width"),
                    kw("fill"),
                    kw("height"),
                    kw("fill"),
                    build_widget(
                        "box",
                        vec![
                            kw("width"),
                            kw("fill"),
                            kw("shrink"),
                            num(1.0),
                            build_widget(
                                "scroll",
                                vec![
                                    kw("width"),
                                    kw("fill"),
                                    kw("fit-content"),
                                    Value::Bool(true),
                                    build_widget("box", vec![kw("height"), num(content)]),
                                ],
                            ),
                        ],
                    ),
                    // The results list's natural height can exceed the
                    // viewport (an empty message or tree takes what it is
                    // offered); flex space must give way before the filter.
                    build_widget(
                        "box",
                        vec![
                            kw("width"),
                            kw("fill"),
                            kw("flex"),
                            num(1.0),
                            kw("min-height"),
                            num(8.0),
                            build_widget("box", vec![kw("height"), num(25.0)]),
                        ],
                    ),
                ],
            );
            let layout = engine.layout(&tree).expect("layout");
            assert_f32_approx(layout.children[0].rect.height, expected_filter);
            assert_f32_approx(layout.children[0].children[0].rect.height, expected_filter);
            assert_f32_approx(layout.children[1].rect.height, 20.0 - expected_filter);
        }
    }

    #[test]
    fn nested_shrinking_panel_keeps_footer_below_sibling_header_in_view() {
        // Sample browser column: a search header above the samples panel,
        // whose chip filter shrinks to keep the results list and preview
        // strip in view. The panel measures itself against the column's full
        // height, so unless it is `:shrink` too the column cannot take the
        // header's height back and the preview strip falls off the bottom.
        let engine = LayoutEngine::new(80, 20, 1.0);
        let panel = build_widget(
            "v-stack",
            vec![
                kw("width"), kw("fill"), kw("flex"), num(1.0), kw("shrink"), num(1.0),
                build_widget("box", vec![
                    kw("width"), kw("fill"), kw("shrink"), num(1.0), kw("min-height"), num(2.0),
                    build_widget("scroll", vec![
                        kw("width"), kw("fill"), kw("fit-content"), Value::Bool(true),
                        build_widget("box", vec![kw("height"), num(30.0)]),
                    ]),
                ]),
                build_widget("box", vec![
                    kw("width"), kw("fill"), kw("flex"), num(1.0), kw("min-height"), num(8.0),
                ]),
                build_widget("box", vec![kw("width"), kw("fill"), kw("height"), num(2.0)]),
            ],
        );
        let tree = build_widget(
            "v-stack",
            vec![
                kw("width"), kw("fill"), kw("height"), kw("fill"),
                build_widget("box", vec![kw("width"), kw("fill"), kw("height"), num(3.0)]),
                panel,
            ],
        );
        let layout = engine.layout(&tree).expect("layout");
        let panel = &layout.children[1];
        assert_f32_approx(panel.rect.row + panel.rect.height, 20.0);
        let strip = &panel.children[2];
        assert_f32_approx(strip.rect.row + strip.rect.height, 20.0);
        assert_f32_approx(panel.children[1].rect.height, 8.0);
    }

    #[test]
    fn scroll_fill_content_uses_viewport_minimum_and_preserves_overflow() {
        for fill in [false, true] {
            for viewport in [5.0, 30.0, 8.0] {
                let child = build_widget("v-stack", vec![
                    kw("height"), if fill { kw("fill") } else { Value::Nil },
                    build_widget("box", vec![kw("height"), num(10.0)]),
                    build_widget("box", vec![kw("height"), num(2.0), kw("flex"), num(1.0)]),
                ]);
                let tree = build_widget("scroll", vec![
                    kw("__stable-widget-id"), num(99150.0),
                    kw("width"), num(20.0), kw("height"), num(viewport), child,
                ]);
                crate::widget_render::scroll::set_scroll_state(99150,
                    crate::widget_render::scroll::ScrollState {
                        offset_y: 100.0,
                        ..Default::default()
                    });
                let layout = LayoutEngine::new(80, 40, 1.0).layout(&tree).unwrap();
                let content = &layout.children[0];
                let expected = if fill { (viewport as f32).max(12.0) } else { 12.0 };
                assert_f32_approx(content.rect.height, expected);
                assert_f32_approx(content.children[1].rect.height, expected - 10.0);
                let state = crate::widget_render::scroll::sync_node_state(&layout);
                assert_f32_approx(state.content_height, expected);
                assert_f32_approx(state.viewport_height, viewport as f32);
                assert_f32_approx(state.offset_y, (expected - viewport as f32).max(0.0));

                // Box fills finite measure constraints directly. An unbounded
                // scroll measurement must not mistake f32::MAX for a viewport.
                let box_tree = build_widget("scroll", vec![
                    kw("width"), num(20.0), kw("height"), num(viewport),
                    build_widget("box", vec![
                        kw("height"), if fill { kw("fill") } else { Value::Nil },
                        build_widget("box", vec![kw("height"), num(12.0)]),
                    ]),
                ]);
                let box_layout = LayoutEngine::new(80, 40, 1.0).layout(&box_tree).unwrap();
                assert_f32_approx(box_layout.children[0].rect.height, expected);
            }
        }
    }

    fn scroll_with_tall_box(background: &str) -> Value {
        build_widget(
            "scroll",
            vec![
                kw("width"),
                num(20.0),
                kw("height"),
                num(5.0),
                build_widget(
                    "box",
                    vec![
                        kw("width"),
                        num(20.0),
                        kw("height"),
                        num(20.0),
                        kw("background-color"),
                        s(background),
                    ],
                ),
            ],
        )
    }

    fn sticky_scroll_with_content_height(stable_id: f64, content_height: f64) -> Value {
        build_widget(
            "scroll",
            vec![
                kw("__stable-widget-id"),
                num(stable_id),
                kw("width"),
                num(20.0),
                kw("height"),
                num(3.0),
                kw("stick-to-bottom"),
                Value::Bool(true),
                build_widget(
                    "box",
                    vec![kw("width"), num(20.0), kw("height"), num(content_height)],
                ),
            ],
        )
    }

    fn value_cell(value: Value) -> Rc<RefCell<Value>> {
        Rc::new(RefCell::new(value))
    }

    fn tree_item(label: &str, children: Vec<Value>) -> Value {
        let mut map = std::collections::HashMap::new();
        map.insert("label".to_string(), value_cell(s(label)));
        if !children.is_empty() {
            map.insert(
                "children".to_string(),
                value_cell(Value::List(children.into_iter().map(value_cell).collect())),
            );
        }
        Value::Map(map)
    }

    fn scroll_with_stable_tree(stable_id: f64) -> Value {
        let items = Value::List(
            vec![
                tree_item(
                    "root-a",
                    vec![
                        tree_item("a-1", vec![]),
                        tree_item("a-2", vec![]),
                        tree_item("a-3", vec![]),
                        tree_item("a-4", vec![]),
                    ],
                ),
                tree_item("root-b", vec![]),
            ]
            .into_iter()
            .map(value_cell)
            .collect(),
        );
        build_widget(
            "scroll",
            vec![
                kw("width"),
                num(20.0),
                kw("height"),
                num(3.0),
                build_widget(
                    "tree",
                    vec![
                        kw("__stable-widget-id"),
                        num(stable_id),
                        kw("width"),
                        kw("fill"),
                        kw("items"),
                        items,
                    ],
                ),
            ],
        )
    }

    fn virtual_vstack(
        stable_id: f64,
        estimated_item_height: f64,
        overscan: f64,
        children: Vec<Value>,
    ) -> Value {
        let mut args = vec![
            kw("__stable-widget-id"),
            num(stable_id),
            kw("width"),
            kw("fill"),
            kw("gap"),
            num(0.0),
            kw("padding"),
            num(0.0),
            kw("estimated-item-height"),
            num(estimated_item_height),
            kw("overscan"),
            num(overscan),
        ];
        for child in children {
            args.push(child);
        }
        build_widget("virtual-v-stack", args)
    }

    fn keyed_box(stable_id: f64, height: f64, text: &str) -> Value {
        build_widget(
            "box",
            vec![
                kw("__stable-widget-id"),
                num(stable_id),
                kw("width"),
                kw("fill"),
                kw("height"),
                num(height),
                label(text, None),
            ],
        )
    }

    fn scroll_with_virtual_vstack(
        scroll_id: f64,
        stack_id: f64,
        item_count: usize,
        item_height: f64,
        estimated_item_height: f64,
        overscan: f64,
        stick_to_bottom: bool,
    ) -> Value {
        let children = (0..item_count)
            .map(|index| {
                keyed_box(
                    10_000.0 + index as f64,
                    item_height,
                    &format!("row {index}"),
                )
            })
            .collect::<Vec<_>>();
        let mut args = vec![
            kw("__stable-widget-id"),
            num(scroll_id),
            kw("width"),
            num(20.0),
            kw("height"),
            num(5.0),
        ];
        if stick_to_bottom {
            args.push(kw("stick-to-bottom"));
            args.push(Value::Bool(true));
        }
        args.push(virtual_vstack(
            stack_id,
            estimated_item_height,
            overscan,
            children,
        ));
        build_widget("scroll", args)
    }

    fn scroll_with_flat_selected_tree(stable_id: f64, labels: &[&str], selected: &str) -> Value {
        let items = Value::List(
            labels
                .iter()
                .map(|label| value_cell(tree_item(label, vec![])))
                .collect(),
        );
        build_widget(
            "scroll",
            vec![
                kw("width"),
                num(20.0),
                kw("height"),
                num(3.0),
                build_widget(
                    "tree",
                    vec![
                        kw("__stable-widget-id"),
                        num(stable_id),
                        kw("width"),
                        kw("fill"),
                        kw("items"),
                        items,
                        kw("selected-label"),
                        s(selected),
                    ],
                ),
            ],
        )
    }

    fn tree_row_selected_bg_count(layout: &LayoutNode) -> usize {
        let viewport = crate::widget_render::WidgetViewport {
            cell_w: 10.0,
            cell_h: 10.0,
            vp_w: 800.0,
            vp_h: 240.0,
            time_seconds: 0.0,
            focused_widget_id: None,
            focused_branch: false,
            overlay_viewport_bottom: 24.0,
            scroll_top: 0.0,
            scroll_left: 0.0,
            inherited_hover: false,
        };
        let (primitives, _) =
            crate::widget_render::collect_gpu_primitives(layout, viewport, 0.0, 24);
        let selected_bg = crate::theme::WIDGET_FOCUS_BG();
        primitives
            .iter()
            .filter(|primitive| {
                let crate::widget_render::GpuPrimitive::WidgetInstance {
                    widget_type,
                    instance,
                    ..
                } = primitive
                else {
                    return false;
                };
                widget_type == "tree-row"
                    && (instance.color_a[0] - selected_bg.r).abs() < 0.001
                    && (instance.color_a[1] - selected_bg.g).abs() < 0.001
                    && (instance.color_a[2] - selected_bg.b).abs() < 0.001
                    && (instance.color_a[3] - selected_bg.a).abs() < 0.001
            })
            .count()
    }

    fn get_prop_num_from_layout(node: &LayoutNode, key: &str) -> Option<f64> {
        match node.props.get(key) {
            Some(Value::Number(value)) => Some(*value),
            _ => None,
        }
    }

    // ── Tests ──────────────────────────────────────────────────────────

    #[test]
    fn reused_scroll_layout_preserves_internal_content_dimensions() {
        let engine = LayoutEngine::new(80, 24, 1.0);
        let first = scroll_with_tall_box("first");
        let layout = engine.layout(&first).unwrap();

        assert_eq!(
            get_prop_num_from_layout(&layout, "_content_height"),
            Some(20.0)
        );
        assert_eq!(
            get_prop_num_from_layout(&layout, "_viewport_height"),
            Some(5.0)
        );

        let second = scroll_with_tall_box("second");
        let mut dirty_widget_ids = Vec::new();
        let reused = reuse_layout_node(&layout, &second, &mut dirty_widget_ids)
            .expect("scroll layout should be reusable for non-size prop changes");

        assert_eq!(
            get_prop_num_from_layout(&reused, "_content_height"),
            Some(20.0)
        );
        assert_eq!(
            get_prop_num_from_layout(&reused, "_viewport_height"),
            Some(5.0)
        );
    }

    #[test]
    fn tree_measure_uses_expansion_state_for_the_same_stable_tree_only() {
        let engine = LayoutEngine::new(80, 24, 1.0);
        let expanded_tree = scroll_with_stable_tree(200.0);
        let initial_layout = engine.layout(&expanded_tree).unwrap();
        assert_num_approx(
            get_prop_num_from_layout(&initial_layout, "_content_height"),
            2.5,
        );

        let tree_node = initial_layout.children.first().expect("tree child");
        let _ = crate::widget_render::tree::TREE_WIDGET.key_event(
            tree_node,
            WidgetKeyEvent {
                code: KeyCode::Right,
                modifiers: KeyModifiers::empty(),
            },
        );

        let expanded_layout = engine.layout(&expanded_tree).unwrap();
        assert_num_approx(
            get_prop_num_from_layout(&expanded_layout, "_content_height"),
            7.5,
        );

        let collapsed_sibling_tree = scroll_with_stable_tree(100.0);
        let sibling_layout = engine.layout(&collapsed_sibling_tree).unwrap();
        assert_num_approx(
            get_prop_num_from_layout(&sibling_layout, "_content_height"),
            2.5,
        );
    }

    #[test]
    fn scroll_state_uses_collapsed_tree_height_even_when_layout_is_stale() {
        let engine = LayoutEngine::new(80, 24, 1.0);
        let tree = scroll_with_stable_tree(300.0);
        let collapsed_layout = engine.layout(&tree).unwrap();
        let tree_node = collapsed_layout.children.first().expect("tree child");
        let _ = crate::widget_render::tree::TREE_WIDGET.key_event(
            tree_node,
            WidgetKeyEvent {
                code: KeyCode::Right,
                modifiers: KeyModifiers::empty(),
            },
        );

        let expanded_layout = engine.layout(&tree).unwrap();
        assert_num_approx(
            get_prop_num_from_layout(&expanded_layout, "_content_height"),
            7.5,
        );

        let expanded_tree_node = expanded_layout.children.first().expect("tree child");
        let _ = crate::widget_render::tree::TREE_WIDGET.key_event(
            expanded_tree_node,
            WidgetKeyEvent {
                code: KeyCode::Left,
                modifiers: KeyModifiers::empty(),
            },
        );

        let state = crate::widget_render::scroll::sync_node_state(&expanded_layout);
        assert_f32_approx(state.content_height, 2.5);
        assert_eq!(state.viewport_height, 3.0);
        assert_eq!(state.offset_y, 0.0);
    }

    #[test]
    fn sticky_scroll_starts_at_bottom_and_follows_content_growth() {
        let engine = LayoutEngine::new(80, 24, 1.0);
        let first = sticky_scroll_with_content_height(500.0, 8.0);
        let first_layout = engine.layout(&first).unwrap();
        let first_state = crate::widget_render::scroll::sync_node_state(&first_layout);

        assert_f32_approx(first_state.offset_y, 5.0);

        let second = sticky_scroll_with_content_height(500.0, 12.0);
        let second_layout = engine.layout(&second).unwrap();
        let second_state = crate::widget_render::scroll::sync_node_state(&second_layout);

        assert_f32_approx(second_state.offset_y, 9.0);
    }

    #[test]
    fn sticky_scroll_preserves_manual_scroll_when_not_at_bottom() {
        let engine = LayoutEngine::new(80, 24, 1.0);
        let first = sticky_scroll_with_content_height(501.0, 8.0);
        let first_layout = engine.layout(&first).unwrap();
        let mut first_state = crate::widget_render::scroll::sync_node_state(&first_layout);
        first_state.offset_y = 2.0;
        crate::widget_render::scroll::set_scroll_state(501, first_state);

        let second = sticky_scroll_with_content_height(501.0, 12.0);
        let second_layout = engine.layout(&second).unwrap();
        let second_state = crate::widget_render::scroll::sync_node_state(&second_layout);

        assert_f32_approx(second_state.offset_y, 2.0);
    }

    #[test]
    fn virtual_vstack_materializes_only_visible_children_in_scroll() {
        let engine = LayoutEngine::new(80, 24, 1.0);
        let tree = scroll_with_virtual_vstack(600.0, 601.0, 100, 2.0, 2.0, 0.0, false);
        let layout = engine.layout(&tree).unwrap();
        let stack = layout.children.first().expect("virtual stack child");

        assert_eq!(stack.widget_type, "virtual-v-stack");
        assert_eq!(
            get_prop_num_from_layout(&layout, "_content_height"),
            Some(200.0)
        );
        assert!(
            stack.children.len() < 100,
            "virtual stack should not materialize every child"
        );
        assert!(
            stack.children.iter().all(|child| child.rect.height > 0.0
                && child.rect.row >= 0.0
                && child.rect.row < 5.0),
            "visible children should have finite rects inside the scroll viewport"
        );
    }

    #[test]
    fn virtual_vstack_uses_scroll_offset_and_overscan_for_visible_window() {
        let engine = LayoutEngine::new(80, 24, 1.0);
        let tree = scroll_with_virtual_vstack(610.0, 611.0, 100, 2.0, 2.0, 1.0, false);
        crate::widget_render::scroll::set_scroll_state(
            610,
            crate::widget_render::scroll::ScrollState {
                offset_y: 40.0,
                content_height: 200.0,
                viewport_height: 5.0,
                synced_selection: None,
                applied_center_bits: None,
            },
        );
        let layout = engine.layout(&tree).unwrap();
        let stack = layout.children.first().expect("virtual stack child");
        let first = stack.children.first().expect("first materialized child");

        assert!(
            (first.rect.row - 38.0).abs() < 0.001,
            "one item of overscan should materialize just above the viewport"
        );
        assert!(
            stack.children.len() <= 6,
            "visible window should stay bounded by viewport plus overscan"
        );
    }

    #[test]
    fn virtual_vstack_updates_height_cache_after_visible_measurement() {
        let engine = LayoutEngine::new(80, 24, 1.0);
        let tree = scroll_with_virtual_vstack(620.0, 621.0, 3, 6.0, 2.0, 0.0, false);
        let first_layout = engine.layout(&tree).unwrap();
        assert_eq!(
            get_prop_num_from_layout(&first_layout, "_content_height"),
            Some(6.0),
            "first pass uses estimates before visible children are measured"
        );

        let second_layout = engine.layout(&tree).unwrap();
        assert_eq!(
            get_prop_num_from_layout(&second_layout, "_content_height"),
            Some(18.0),
            "second pass uses cached measured heights"
        );
    }

    #[test]
    fn sticky_scroll_follows_virtual_vstack_growth() {
        let engine = LayoutEngine::new(80, 24, 1.0);
        let first = scroll_with_virtual_vstack(630.0, 631.0, 5, 2.0, 2.0, 0.0, true);
        let first_layout = engine.layout(&first).unwrap();
        let first_state = crate::widget_render::scroll::sync_node_state(&first_layout);
        assert_f32_approx(first_state.offset_y, 5.0);

        let second = scroll_with_virtual_vstack(630.0, 631.0, 8, 2.0, 2.0, 0.0, true);
        let second_layout = engine.layout(&second).unwrap();
        let second_state = crate::widget_render::scroll::sync_node_state(&second_layout);
        assert_f32_approx(second_state.offset_y, 11.0);
    }

    #[test]
    fn virtual_vstack_materializes_bottom_window_after_sticky_scroll_growth() {
        let engine = LayoutEngine::new(80, 24, 1.0);
        let first = scroll_with_virtual_vstack(640.0, 641.0, 5, 2.0, 2.0, 0.0, true);
        let first_layout = engine.layout(&first).unwrap();
        let first_state = crate::widget_render::scroll::sync_node_state(&first_layout);
        assert_f32_approx(first_state.offset_y, 5.0);

        let second = scroll_with_virtual_vstack(640.0, 641.0, 20, 2.0, 2.0, 0.0, true);
        let second_layout = engine.layout(&second).unwrap();
        let stack = second_layout
            .children
            .first()
            .expect("virtual stack child after growth");
        let first_materialized = stack
            .children
            .first()
            .expect("bottom window should materialize at least one child");

        assert!(
            first_materialized.rect.row >= 34.0,
            "sticky bottom layout should materialize the bottom window before render offset; first materialized rect: {:?}",
            first_materialized.rect
        );
        assert!(
            stack
                .children
                .iter()
                .any(|child| child.stable_widget_id == Some(10_019)),
            "latest item should be present in the materialized bottom window"
        );
    }

    #[test]
    fn tree_selection_resyncs_when_items_change_but_selected_label_does_not() {
        let engine = LayoutEngine::new(80, 24, 1.0);
        let first =
            scroll_with_flat_selected_tree(400.0, &["a", "b", "c", "d", "shared", "e"], "shared");
        let first_layout = engine.layout(&first).unwrap();
        let first_state = crate::widget_render::scroll::sync_node_state(&first_layout);
        assert!(
            first_state.offset_y > 0.0,
            "selected row should scroll into view"
        );

        let second = scroll_with_flat_selected_tree(400.0, &["shared", "x", "y"], "shared");
        let second_layout = engine.layout(&second).unwrap();
        let second_state = crate::widget_render::scroll::sync_node_state(&second_layout);
        assert_eq!(second_state.offset_y, 0.0);
    }

    #[test]
    fn tree_without_external_selection_does_not_render_cursor_as_selected() {
        let engine = LayoutEngine::new(80, 24, 1.0);
        let tree = scroll_with_flat_selected_tree(410.0, &["a", "b", "c"], "");
        let layout = engine.layout(&tree).unwrap();

        assert_eq!(
            tree_row_selected_bg_count(&layout),
            0,
            "empty selected-label should not render the internal cursor as selected"
        );
    }

    #[test]
    fn tree_external_selection_still_renders_selected_row() {
        let engine = LayoutEngine::new(80, 24, 1.0);
        let tree = scroll_with_flat_selected_tree(420.0, &["a", "b", "c"], "b");
        let layout = engine.layout(&tree).unwrap();

        assert_eq!(
            tree_row_selected_bg_count(&layout),
            1,
            "non-empty selected-label should render exactly one selected row"
        );
    }

    #[test]
    fn tree_internal_selection_can_move_after_external_selection_syncs() {
        let engine = LayoutEngine::new(80, 24, 1.0);
        let tree = scroll_with_flat_selected_tree(500.0, &["a", "b", "c"], "a");
        let layout = engine.layout(&tree).unwrap();
        let tree_node = layout.children.first().expect("tree child");
        let _ = crate::widget_render::tree::TREE_WIDGET.key_event(
            tree_node,
            WidgetKeyEvent {
                code: KeyCode::Down,
                modifiers: KeyModifiers::empty(),
            },
        );

        let state = crate::widget_render::scroll::sync_node_state(&layout);
        assert_eq!(state.offset_y, 0.0);

        let _ = crate::widget_render::tree::TREE_WIDGET.key_event(
            tree_node,
            WidgetKeyEvent {
                code: KeyCode::Down,
                modifiers: KeyModifiers::empty(),
            },
        );
        let state = crate::widget_render::scroll::sync_node_state(&layout);
        assert_f32_approx(state.offset_y, 0.75);
    }

    #[test]
    fn tree_key_navigation_clamps_stale_cursor_after_items_shrink() {
        let engine = LayoutEngine::new(80, 24, 1.0);
        let first = scroll_with_flat_selected_tree(510.0, &["a", "b", "c", "d", "e", "f"], "");
        let first_layout = engine.layout(&first).unwrap();
        let first_tree_node = first_layout.children.first().expect("tree child");

        for _ in 0..5 {
            let _ = crate::widget_render::tree::TREE_WIDGET.key_event(
                first_tree_node,
                WidgetKeyEvent {
                    code: KeyCode::Down,
                    modifiers: KeyModifiers::empty(),
                },
            );
        }

        let second = scroll_with_flat_selected_tree(510.0, &["a", "b", "c"], "");
        let second_layout = engine.layout(&second).unwrap();
        let second_tree_node = second_layout.children.first().expect("tree child");
        let event = crate::widget_render::tree::TREE_WIDGET.key_event(
            second_tree_node,
            WidgetKeyEvent {
                code: KeyCode::Up,
                modifiers: KeyModifiers::empty(),
            },
        );

        assert!(
            matches!(event, Some(crate::widget_render::WidgetEvent::Custom(_))),
            "stale cursor should clamp to the shorter visible row set before handling Up"
        );
    }

    #[test]
    fn natural_width_simple_vstack_fits_viewport() {
        // A v-stack with children narrower than the 80-col viewport.
        let tree = vstack(1.0, 1.0, vec![label("hello", Some(10.0)), hslider()]);
        let engine = LayoutEngine::new(80, 24, 1.0);
        let natural = engine.natural_content_width(&tree);
        // hslider default width=16, plus vstack padding 1*2 = 18
        assert_eq!(natural, 18.0, "simple layout should fit in viewport");
        // max_scroll should be 0
        assert!(natural <= 80.0, "natural width should not exceed viewport");
    }

    #[test]
    fn natural_width_grid_16_cols() {
        // Grid with 16 columns, col-width 3 — mirrors the step sequencer grid
        let children: Vec<Value> = (0..16)
            .map(|i| {
                vstack(
                    0.0,
                    0.5,
                    vec![
                        vslider(4.0),
                        bx(Some(3.0), Some(1.5), vec![]),
                        label(&format!("{}", i + 1), None),
                    ],
                )
            })
            .collect();
        let tree = vstack(1.0, 1.0, vec![grid(16.0, 3.0, children)]);
        let engine = LayoutEngine::new(80, 24, 1.0);
        let natural = engine.natural_content_width(&tree);
        // grid: 16 * 3 = 48, + vstack padding 2 = 50
        assert_eq!(natural, 50.0, "grid 16x3 + padding should be 50");
    }

    /// `:col-gap` / `:row-gap` (each defaulting to `:gap`) space a grid's
    /// slots apart, between slots only: a grid of steps with a 1-cell gap
    /// lays out as columns a step plus 1 wide, and measures without a
    /// trailing gap.
    #[test]
    fn grid_gaps_space_slots_between_columns_and_rows() {
        let cell = || bx(Some(2.0), Some(1.0), vec![]);
        let gapped = |gaps: Vec<Value>| {
            let mut args = vec![
                kw("cols"),
                num(3.0),
                kw("col-width"),
                num(2.0),
                kw("row-height"),
                num(1.0),
            ];
            args.extend(gaps);
            args.extend((0..5).map(|_| cell()));
            build_widget("grid", args)
        };
        let engine = LayoutEngine::new(80, 24, 1.0);
        let wrap = |grid: Value| build_widget("v-stack", vec![kw("padding"), num(0.0), grid]);
        let child_offsets = |tree: &Value| {
            let layout = engine.layout(tree).expect("layout");
            let grid = &layout.children[0];
            grid.children
                .iter()
                .map(|child| (child.rect.col - grid.rect.col, child.rect.row - grid.rect.row))
                .collect::<Vec<_>>()
        };

        let both = wrap(gapped(vec![kw("col-gap"), num(1.0), kw("row-gap"), num(0.5)]));
        assert_eq!(
            child_offsets(&both),
            [(0.0, 0.0), (3.0, 0.0), (6.0, 0.0), (0.0, 1.5), (3.0, 1.5)]
        );
        assert_eq!(engine.natural_content_width(&both), 8.0, "3*2 + 2 gaps");

        // :gap sets both axes; an axis key overrides it.
        let gap = wrap(gapped(vec![kw("gap"), num(1.0), kw("row-gap"), num(0.0)]));
        assert_eq!(
            child_offsets(&gap),
            [(0.0, 0.0), (3.0, 0.0), (6.0, 0.0), (0.0, 1.0), (3.0, 1.0)]
        );
        let gap = wrap(gapped(vec![kw("gap"), num(1.0)]));
        assert_eq!(child_offsets(&gap)[3], (0.0, 2.0));

        // No gap: the old packed layout.
        let packed = wrap(gapped(vec![]));
        assert_eq!(child_offsets(&packed)[1], (2.0, 0.0));
        assert_eq!(engine.natural_content_width(&packed), 6.0);
    }

    #[test]
    fn natural_width_sequencer_layout_fits_wide_viewport() {
        // Mirrors the full sequencer layout from ui/main.lisp
        // at a wide viewport (content should fit → no scroll needed)
        let transport = hstack(
            1.0,
            vec![
                bx(Some(4.0), Some(3.0), vec![]), // play button
                bx(
                    Some(40.0),
                    Some(3.0),
                    vec![
                        // LED panel
                        label("1 | 4 | 4  BPM 120", Some(32.0)),
                    ],
                ),
            ],
        );
        let param_tabs = hstack(
            0.5,
            vec![
                bx(Some(8.0), Some(2.0), vec![label("vel", None)]),
                bx(Some(8.0), Some(2.0), vec![label("dur", None)]),
                bx(Some(8.0), Some(2.0), vec![label("xpose", None)]),
                bx(Some(8.0), Some(2.0), vec![label("pan", None)]),
            ],
        );
        let step_grid = grid(
            16.0,
            3.0,
            (0..16)
                .map(|i| {
                    vstack(
                        0.0,
                        0.5,
                        vec![
                            vslider(4.0),
                            bx(Some(3.0), Some(1.5), vec![]),
                            label(&format!("{}", i + 1), None),
                        ],
                    )
                })
                .collect(),
        );
        let mixer_rows: Vec<Value> = ["Kick", "Snare", "Hat"]
            .iter()
            .map(|name| {
                hstack(
                    1.0,
                    vec![
                        bx(Some(14.0), Some(1.0), vec![label(name, None)]),
                        bx(None, None, vec![hslider()]), // flex=1 in real code, natural = hslider width
                    ],
                )
            })
            .collect();
        let mixer = vstack(0.0, 0.5, mixer_rows);
        let effects = hstack(
            1.0,
            vec![
                bx(
                    Some(20.0),
                    None,
                    vec![vstack(
                        0.0,
                        0.5,
                        vec![
                            label("Filter", None),
                            hstack(
                                0.5,
                                vec![
                                    label("cutoff", Some(8.0)),
                                    bx(Some(10.0), None, vec![hslider()]),
                                ],
                            ),
                        ],
                    )],
                ),
                bx(
                    Some(20.0),
                    None,
                    vec![vstack(
                        0.0,
                        0.5,
                        vec![
                            label("Delay", None),
                            hstack(
                                0.5,
                                vec![
                                    label("wet", Some(8.0)),
                                    bx(Some(10.0), None, vec![hslider()]),
                                ],
                            ),
                        ],
                    )],
                ),
            ],
        );

        let tree = vstack(
            1.0,
            1.0,
            vec![transport, param_tabs, step_grid, mixer, effects],
        );

        let engine = LayoutEngine::new(80, 60, 1.0);
        let natural = engine.natural_content_width(&tree);

        // The widest row should be the grid: 16*3=48, + padding 2 = 50
        // Or transport: 4 + 40 + 1 gap = 45, + padding 2 = 47
        // Or effects: 20 + 20 + 1 gap = 41, + padding 2 = 43
        // Or param tabs: 8*4 + 0.5*3 gaps = 33.5, + padding 2 = 35.5
        // Or mixer: 14 + 16 + 1 gap = 31, + padding 2 = 33
        // So natural_width should be 50 (grid is widest)
        assert_eq!(natural, 50.0, "natural width should be driven by the grid");
        assert!(natural <= 80.0, "content should fit in 80-col viewport");
    }

    #[test]
    fn natural_width_exceeds_narrow_viewport() {
        // Same layout but in a narrow viewport — natural width > viewport → scroll needed
        let step_grid = grid(
            16.0,
            3.0,
            (0..16)
                .map(|i| {
                    vstack(
                        0.0,
                        0.5,
                        vec![
                            vslider(4.0),
                            bx(Some(3.0), Some(1.5), vec![]),
                            label(&format!("{}", i + 1), None),
                        ],
                    )
                })
                .collect(),
        );
        let tree = vstack(1.0, 1.0, vec![step_grid]);

        let engine = LayoutEngine::new(40, 24, 1.0);
        let natural = engine.natural_content_width(&tree);

        // grid: 48 + padding 2 = 50, viewport 40
        assert_eq!(natural, 50.0, "natural width same regardless of viewport");
        assert!(
            natural > 40.0,
            "content should exceed narrow viewport → scroll needed"
        );
    }

    #[test]
    fn label_bold_or_mono_toggle_is_a_size_change() {
        let props = |pairs: &[(&str, Value)]| -> HashMap<String, Value> {
            pairs
                .iter()
                .map(|(key, value)| (key.to_string(), value.clone()))
                .collect()
        };
        let plain = props(&[("text", s("name"))]);
        let bold = props(&[("text", s("name")), ("bold", Value::Bool(true))]);
        let bold_off = props(&[("text", s("name")), ("bold", Value::Bool(false))]);
        let mono = props(&[("text", s("name")), ("mono", Value::Bool(true))]);
        assert!(!size_affecting_props_equal("label", &plain, &bold));
        assert!(!size_affecting_props_equal("label", &bold, &bold_off));
        assert!(!size_affecting_props_equal("label", &plain, &mono));
        assert!(size_affecting_props_equal("label", &plain, &bold_off));
        assert!(size_affecting_props_equal("label", &bold, &bold));
    }

    #[test]
    fn natural_width_long_labels_do_not_inflate() {
        // Labels with long text inside fixed-width boxes should NOT inflate natural width
        // beyond what the layout structure specifies.
        // (In TUI mode, label measures as char count if no explicit width)
        let mixer_rows: Vec<Value> = [
            "LS301-808ii-FC-Maraca-3-Extended-Name-Very-Long",
            "_12'' Augustus Pablo - King Tubby Meets",
        ]
        .iter()
        .map(|name| {
            hstack(
                1.0,
                vec![
                    bx(Some(14.0), Some(1.0), vec![label(name, None)]),
                    bx(Some(20.0), None, vec![hslider()]),
                ],
            )
        })
        .collect();
        let tree = vstack(1.0, 0.5, mixer_rows);

        let engine = LayoutEngine::new(80, 24, 1.0);
        let natural = engine.natural_content_width(&tree);

        // box widths: 14 + 20 + 1 gap = 35, + padding 2 = 37
        // The long label text should NOT push beyond 37 because its box is fixed at 14
        assert_eq!(
            natural, 37.0,
            "fixed-width boxes should contain long labels"
        );
    }

    #[test]
    fn natural_width_label_without_box_uses_text_width() {
        // A bare label (not in a fixed-width box) SHOULD use its text width
        let tree = vstack(
            0.0,
            0.0,
            vec![
                label("short", None),
                label("a much longer label text here", None),
            ],
        );
        let engine = LayoutEngine::new(80, 24, 1.0);
        let natural = engine.natural_content_width(&tree);
        // In TUI mode (no TextMeasurer), label width = char count
        // "a much longer label text here" = 29 chars
        assert_eq!(
            natural, 29.0,
            "bare label should use text char count as width"
        );
    }

    #[test]
    fn wrapped_label_measures_multiple_lines_with_finite_width() {
        let tree = bx(
            Some(12.0),
            None,
            vec![wrapped_label(
                "Added a resonant low-pass filter after the carrier",
                None,
            )],
        );
        let engine = LayoutEngine::new(80, 24, 1.0);
        let layout = engine.layout(&tree).unwrap();
        let label = &layout.children[0];

        assert_eq!(label.rect.width, 12.0);
        assert!(
            label.rect.height > 1.0,
            "wrapped chat text should occupy multiple rows"
        );
    }

    #[test]
    fn width_fill_hstack_expands_to_parent_width() {
        let tree = bx(
            Some(40.0),
            None,
            vec![hstack_fill(
                1.0,
                vec![label("hello", None), label("world", None)],
            )],
        );
        let engine = LayoutEngine::new(80, 24, 1.0);
        let layout = engine.layout(&tree).unwrap();
        let stack = &layout.children[0];

        assert_eq!(layout.rect.width, 40.0);
        assert_eq!(stack.rect.width, 40.0);
    }

    #[test]
    fn width_fill_root_hstack_expands_to_viewport_width() {
        let tree = hstack_fill(1.0, vec![label("hello", None), label("world", None)]);
        let engine = LayoutEngine::new(80, 24, 1.0);
        let layout = engine.layout(&tree).unwrap();

        assert_eq!(layout.rect.width, 80.0);
    }

    #[test]
    fn height_fill_root_box_expands_to_viewport_height() {
        let tree = build_widget(
            "box",
            vec![
                kw("width"),
                kw("fill"),
                kw("height"),
                kw("fill"),
                label("centered", None),
            ],
        );
        let engine = LayoutEngine::new(80, 24, 1.0);
        let layout = engine.layout(&tree).unwrap();

        assert_eq!(layout.rect.height, 24.0);
        assert_eq!(layout.children[0].rect.height, 24.0);
    }

    #[test]
    fn height_fill_root_box_expands_to_fractional_viewport_height() {
        let tree = build_widget(
            "box",
            vec![
                kw("width"),
                kw("fill"),
                kw("height"),
                kw("fill"),
                label("centered", None),
            ],
        );
        let engine = LayoutEngine::new_exact(80.0, 23.72, 1.0);
        let layout = engine.layout(&tree).unwrap();

        assert_eq!(layout.rect.height, 23.72);
        assert_eq!(layout.children[0].rect.height, 23.72);
    }

    #[test]
    fn width_fill_hstack_gives_remaining_width_to_flex_child() {
        let tree = bx(
            Some(40.0),
            None,
            vec![hstack_fill(
                1.0,
                vec![flex_box(1.0, vec![label("hello", None)]), label("x", None)],
            )],
        );
        let engine = LayoutEngine::new(80, 24, 1.0);
        let layout = engine.layout(&tree).unwrap();
        let stack = &layout.children[0];
        let flex_child = &stack.children[0];
        let fixed_child = &stack.children[1];

        assert_eq!(stack.rect.width, 40.0);
        assert_eq!(fixed_child.rect.width, 1.0);
        assert_eq!(flex_child.rect.width, 38.0);
    }

    #[test]
    fn width_fill_hstack_reserves_fixed_buttons_before_flex_text_input() {
        let tree = bx(
            Some(40.0),
            None,
            vec![hstack_fill(
                0.5,
                vec![
                    flex_text_input(1.0, "Describe..."),
                    button("Send"),
                    button("Cancel"),
                ],
            )],
        );
        let engine = LayoutEngine::new(80, 24, 1.0);
        let layout = engine.layout(&tree).unwrap();
        let stack = &layout.children[0];
        let input = &stack.children[0];
        let send = &stack.children[1];
        let cancel = &stack.children[2];

        assert_eq!(stack.rect.width, 40.0);
        assert!(input.rect.width > 0.0);
        assert!(
            cancel.rect.col + cancel.rect.width <= stack.rect.col + stack.rect.width,
            "trailing button must stay inside h-stack; stack={:?} cancel={:?}",
            stack.rect,
            cancel.rect
        );
        assert!(
            send.rect.col >= input.rect.col + input.rect.width + 0.5 - 0.000_01,
            "fixed button should be laid out after flex input"
        );
    }

    #[test]
    fn width_fill_is_ignored_for_unbounded_natural_width() {
        let tree = hstack_fill(1.0, vec![label("hello", None), label("world", None)]);
        let engine = LayoutEngine::new(80, 24, 1.0);
        let natural = engine.natural_content_width(&tree);

        assert_eq!(natural, 11.0);
    }

    #[test]
    fn width_fill_child_does_not_inflate_vstack_natural_width() {
        let tree = vstack(
            0.0,
            0.0,
            vec![
                hstack_fill(1.0, vec![label("hello", None), label("world", None)]),
                label("body content is wider", None),
            ],
        );
        let engine = LayoutEngine::new(80, 24, 1.0);
        let layout = engine.layout(&tree).unwrap();

        assert_eq!(layout.rect.width, 21.0);
        assert_eq!(layout.children[0].rect.width, 21.0);
    }

    /// Regression: `:width N` on a v-stack must constrain `:width :fill`
    /// children to N (not let them inflate to the v-stack's parent's max).
    /// Otherwise a row of v-stack columns each width 22 ends up rendering
    /// each column at the FULL rack width because the panels inside grew
    /// past the column. Multi-column layouts collapse to one.
    #[test]
    fn v_stack_explicit_width_constrains_fill_children() {
        let fill_panel = build_widget("box", vec![kw("width"), kw("fill"), kw("height"), num(2.0)]);
        let column = build_widget(
            "v-stack",
            vec![kw("width"), num(22.0), kw("gap"), num(0.1), fill_panel],
        );
        // Outer h-stack with a wide parent — the v-stack's :width must NOT be
        // overridden by the wider max-width context.
        let outer = build_widget(
            "h-stack",
            vec![kw("width"), kw("fill"), kw("gap"), num(0.5), column],
        );
        let root = bx(Some(100.0), Some(20.0), vec![outer]);

        let engine = LayoutEngine::new(120, 24, 1.0);
        let layout = engine.layout(&root).expect("layout");

        let h_stack = &layout.children[0];
        let v_stack = &h_stack.children[0];
        let panel = &v_stack.children[0];

        assert!(
            (v_stack.rect.width - 22.0).abs() < 0.01,
            "v-stack rect.width should be 22, got {}",
            v_stack.rect.width
        );
        assert!(
            (panel.rect.width - 22.0).abs() < 0.01,
            "panel :width :fill inside v-stack :width 22 should be 22, got {}",
            panel.rect.width
        );
    }

    /// Regression: a `:height :fill` child should not inflate its h-stack's
    /// measured height to the parent's max. Otherwise a padded grandparent
    /// re-adds padding on top of the already-max height and overflows.
    #[test]
    fn h_stack_height_excludes_height_fill_children() {
        let fill_box = build_widget("box", vec![kw("width"), num(4.0), kw("height"), kw("fill")]);
        let fixed_box = bx(Some(4.0), Some(3.0), vec![]);
        let inner_hstack = hstack(0.0, vec![fill_box, fixed_box]);
        // Outer box uses :v-align :start so it respects the h-stack's
        // measured height (otherwise :align :stretch hides the measure bug).
        let outer = build_widget(
            "box",
            vec![
                kw("width"),
                num(40.0),
                kw("height"),
                num(10.0),
                kw("v-align"),
                kw("start"),
                kw("h-align"),
                kw("start"),
                inner_hstack,
            ],
        );
        let engine = LayoutEngine::new(80, 24, 1.0);
        let layout = engine.layout(&outer).expect("layout");
        let h_stack = &layout.children[0];

        assert!(
            h_stack.rect.height <= 3.5,
            "h-stack height={} should track non-fill child (3.0), not :fill",
            h_stack.rect.height
        );
    }

    /// `(box :overlay true base floating)`: the first child fills the box as
    /// ever; a later child sits over its top-left corner at its own size.
    /// Without :overlay the later child is not laid out at all.
    #[test]
    fn overlay_box_floats_later_children_over_the_first() {
        let build = |overlay: bool| {
            let mut args = vec![kw("width"), num(40.0), kw("height"), num(10.0), kw("padding"), num(1.0)];
            if overlay {
                args.extend([kw("overlay"), Value::Bool(true)]);
            }
            args.push(bx(None, None, vec![]));
            args.push(bx(Some(6.0), Some(2.0), vec![]));
            build_widget("box", args)
        };
        let engine = LayoutEngine::new(80, 24, 1.0);
        let layout = engine.layout(&build(true)).expect("layout");
        assert_eq!(layout.children.len(), 2);
        let (base, floating) = (&layout.children[0], &layout.children[1]);
        assert_eq!((base.rect.width, base.rect.height), (38.0, 8.0), "the base fills the inner area");
        assert_eq!((floating.rect.row, floating.rect.col), (base.rect.row, base.rect.col));
        assert_eq!((floating.rect.width, floating.rect.height), (6.0, 2.0));
        assert_eq!((layout.rect.width, layout.rect.height), (40.0, 10.0), "floating children do not size the box");

        let plain = engine.layout(&build(false)).expect("layout");
        assert_eq!(plain.children.len(), 1);
    }

    /// Regression: `:width :fill` on a box inside an unbounded-width container
    /// (h-stack without `:width :fill`) must NOT inflate to f32::MAX. The h-stack
    /// passes `max_width = f32::MAX` as an "unbounded" sentinel, but the box's
    /// `is_finite()` check treats MAX as bounded and explodes the layout.
    #[test]
    fn fill_box_in_unbounded_parent_does_not_explode() {
        // (h-stack (box :width :fill :height 0.5 (label "T")) (box :width 4 :height 2))
        // h-stack with no :width :fill → passes max_width = MAX to children.
        let filling_box = build_widget(
            "box",
            vec![
                kw("width"),
                kw("fill"),
                kw("height"),
                num(0.5),
                label("T", None),
            ],
        );
        let fixed_box = bx(Some(4.0), Some(2.0), vec![]);
        let tree = hstack(0.0, vec![filling_box, fixed_box]);
        let engine = LayoutEngine::new(80, 24, 1.0);
        let layout = engine.layout(&tree).expect("layout");

        let header = &layout.children[0];
        assert!(
            header.rect.width.is_finite() && header.rect.width < 1000.0,
            ":width :fill in unbounded parent must not inflate to MAX; got {}",
            header.rect.width
        );
    }

    /// Repro: panel box with no explicit width, containing a v-stack whose
    /// children include a `:width :fill` header and a fixed-width body row.
    /// The header should stretch to the body's width; the box should size to
    /// the body row. Mirrors the `ui-panel` helper used by instrument UIs.
    #[test]
    fn fill_header_above_fixed_body_inflates_panel_box() {
        // header: (box :width :fill :height 0.55 (label "TITLE"))
        let header = build_widget(
            "box",
            vec![
                kw("width"),
                kw("fill"),
                kw("height"),
                num(0.55),
                label("TITLE", None),
            ],
        );
        // body: h-stack of two fixed-width knob-shaped boxes (width 4, height 2)
        let body = hstack(
            0.2,
            vec![
                bx(Some(4.0), Some(2.0), vec![]),
                bx(Some(4.0), Some(2.0), vec![]),
                bx(Some(4.0), Some(2.0), vec![]),
                bx(Some(4.0), Some(2.0), vec![]),
            ],
        );
        // inner: (v-stack :gap 0 :align :start header body)
        let inner = vstack(0.0, 0.0, vec![header, body]);
        // panel: (box :height 2.7 :padding 0.15 inner)  -- no width
        let panel = build_widget(
            "box",
            vec![kw("height"), num(2.7), kw("padding"), num(0.15), inner],
        );
        // column: (v-stack :width 28 panel)
        let column = build_widget(
            "v-stack",
            vec![kw("width"), num(28.0), kw("gap"), num(0.0), panel],
        );

        let engine = LayoutEngine::new(80, 24, 1.0);
        let layout = engine.layout(&column).expect("layout column");

        let panel = &layout.children[0];
        assert!(
            panel.rect.width > 0.0,
            "panel width must be > 0, got {}",
            panel.rect.width
        );
        let inner = &panel.children[0];
        assert!(
            inner.rect.width > 0.0,
            "inner v-stack width must be > 0, got {}",
            inner.rect.width
        );
        let header = &inner.children[0];
        let body = &inner.children[1];
        assert!(
            header.rect.width > 0.0,
            "header should stretch to inner width, got {}",
            header.rect.width
        );
        assert!(
            body.rect.width > 0.0,
            "body row width must be > 0, got {}",
            body.rect.width
        );
        // Body should keep its natural content width (~17 cells), not collapse.
        assert!(
            body.rect.width >= 16.0,
            "body row should keep its natural knob row width, got {}",
            body.rect.width
        );
    }

    #[test]
    fn fill_content_root_widens_fill_rows_to_natural_content_width() {
        let row = build_widget(
            "box",
            vec![
                kw("width"),
                kw("fill"),
                hstack(
                    1.0,
                    vec![
                        bx(Some(60.0), Some(2.0), vec![]),
                        bx(Some(20.0), Some(2.0), vec![]),
                    ],
                ),
            ],
        );
        let tree = fill_content_root(vec![row]);
        let engine = LayoutEngine::new(80, 24, 1.0);
        let layout = engine.layout(&tree).expect("layout");
        let row = &layout.children[0];
        let trailing = &row.children[0].children[1];

        assert_eq!(layout.rect.width, 81.0);
        assert_eq!(row.rect.width, 81.0);
        assert!(
            trailing.rect.col + trailing.rect.width <= row.rect.col + row.rect.width,
            "trailing row chrome must remain inside its fill container"
        );
        assert!(layout_root_matches_viewport(&layout, 80.0, 24.0));
        assert!(layout_root_matches_viewport(&layout, 70.0, 24.0));
        assert!(!layout_root_matches_viewport(&layout, 90.0, 24.0));
    }

    #[test]
    fn fill_content_root_still_fills_viewport_when_content_is_narrower() {
        let row = build_widget(
            "box",
            vec![kw("width"), kw("fill"), bx(Some(40.0), Some(2.0), vec![])],
        );
        let tree = fill_content_root(vec![row]);
        let engine = LayoutEngine::new(100, 24, 1.0);
        let layout = engine.layout(&tree).expect("layout");

        assert_eq!(layout.rect.width, 100.0);
        assert_eq!(layout.children[0].rect.width, 100.0);
    }

    #[test]
    fn fill_content_root_targeted_relayout_keeps_widened_shared_width() {
        fn fixed_keyed_box(stable_id: f64, width: f64, height: f64) -> Value {
            build_widget(
                "box",
                vec![
                    kw("__stable-widget-id"),
                    num(stable_id),
                    kw("width"),
                    num(width),
                    kw("height"),
                    num(height),
                ],
            )
        }

        fn tree(target_height: f64) -> Value {
            let row = build_widget(
                "box",
                vec![
                    kw("width"),
                    kw("fill"),
                    hstack(
                        1.0,
                        vec![
                            fixed_keyed_box(1.0, 60.0, target_height),
                            fixed_keyed_box(2.0, 20.0, 2.0),
                        ],
                    ),
                ],
            );
            fill_content_root(vec![row])
        }

        let engine = LayoutEngine::new(80, 24, 1.0);
        let initial_tree = tree(1.0);
        let initial = engine.layout(&initial_tree).expect("initial layout");
        let changed_tree = tree(3.0);
        let expected = engine.layout(&changed_tree).expect("fresh changed layout");
        let mut dirty_widget_ids = Vec::new();
        let updated = relayout_subtree_path_result(
            &initial,
            &changed_tree,
            &[0, 0, 0],
            &mut dirty_widget_ids,
            &engine,
        )
        .expect("targeted relayout");

        assert_eq!(updated.rect.width, 81.0);
        assert_eq!(updated.children[0].rect.width, 81.0);
        assert!(
            same_layout_geometry(&updated, &expected),
            "targeted relayout must use the gated root width from a full layout"
        );
    }

    #[test]
    fn layout_width_clamps_to_viewport_but_natural_width_can_overflow() {
        let tree = hstack(
            1.0,
            vec![label("left", Some(60.0)), label("right", Some(60.0))],
        );
        let engine = LayoutEngine::new(80, 24, 1.0);
        let layout = engine.layout(&tree).unwrap();
        let natural = engine.natural_content_width(&tree);

        assert_eq!(layout.rect.width, 80.0);
        assert_eq!(natural, 121.0);
    }

    #[test]
    fn explicit_child_width_can_overflow_parent_viewport() {
        let tree = hstack(1.0, vec![bx(Some(120.0), Some(2.0), vec![])]);
        let engine = LayoutEngine::new(80, 24, 1.0);
        let layout = engine.layout(&tree).unwrap();

        assert_eq!(layout.rect.width, 80.0);
        assert_eq!(layout.children[0].rect.width, 120.0);
    }

    #[test]
    fn non_fill_hstack_positions_siblings_after_overflow_child() {
        let tree = hstack(
            1.0,
            vec![
                bx(None, Some(2.0), vec![bx(Some(120.0), Some(2.0), vec![])]),
                bx(Some(20.0), Some(2.0), vec![]),
            ],
        );
        let engine = LayoutEngine::new(80, 24, 1.0);
        let layout = engine.layout(&tree).unwrap();

        assert_eq!(layout.rect.width, 80.0);
        assert_eq!(layout.children[0].rect.width, 120.0);
        assert_eq!(layout.children[1].rect.col, 121.0);
    }

    #[test]
    fn fill_hstack_positions_trailing_flex_after_overflowing_nested_non_fill_hstack() {
        let trailing = build_widget(
            "box",
            vec![
                kw("flex"),
                num(1.0),
                kw("min-width"),
                num(18.0),
                kw("height"),
                num(2.0),
            ],
        );
        let overflow_group = hstack(
            1.0,
            vec![
                bx(Some(60.0), Some(2.0), vec![]),
                bx(Some(60.0), Some(2.0), vec![]),
            ],
        );
        let tree = hstack_fill(1.0, vec![overflow_group, trailing.clone()]);
        let engine = LayoutEngine::new(80, 24, 1.0);
        let layout = engine.layout(&tree).unwrap();

        assert_eq!(layout.rect.width, 80.0);
        assert_eq!(layout.children[0].rect.width, 121.0);
        assert_eq!(layout.children[1].rect.col, 122.0);
        assert_eq!(layout.children[1].rect.width, 18.0);

        // Same invariant when the overflowing non-fill h-stack sits inside an unsized box.
        let wrapped = hstack_fill(
            1.0,
            vec![
                bx(
                    None,
                    Some(2.0),
                    vec![hstack(
                        1.0,
                        vec![
                            bx(Some(60.0), Some(2.0), vec![]),
                            bx(Some(60.0), Some(2.0), vec![]),
                        ],
                    )],
                ),
                trailing,
            ],
        );
        let wrapped_layout = engine.layout(&wrapped).unwrap();
        assert_eq!(wrapped_layout.children[0].rect.width, 121.0);
        assert_eq!(wrapped_layout.children[1].rect.col, 122.0);
        assert_eq!(wrapped_layout.children[1].rect.width, 18.0);
    }

    #[test]
    fn reconcile_never_accepts_geometry_a_full_relayout_would_change() {
        // A child whose new content is wider than its old rect measures
        // clamped to max_width == the old rect's width (clamp_size_for_node),
        // so the size-changed guard in rebuild_layout_node_at_rect must not
        // trust a clamped measurement: accepting it rebuilds the subtree
        // confined to the stale rect while its content overflows over the
        // next sibling, which keeps its stale position.
        let chain = |inner_width: f64| {
            hstack(
                1.0,
                vec![
                    bx(
                        None,
                        Some(2.0),
                        vec![bx(Some(inner_width), Some(2.0), vec![])],
                    ),
                    bx(Some(10.0), Some(2.0), vec![]),
                ],
            )
        };
        let engine = LayoutEngine::new(80, 24, 1.0);
        let layout = engine.layout(&chain(10.0)).unwrap();
        assert_eq!(layout.children[1].rect.col, 11.0);

        let wider = chain(30.0);
        let mut dirty = Vec::new();
        if let Ok((reconciled, _)) = reconcile_layout_node(&layout, &wider, &engine, &mut dirty) {
            let fresh = engine.layout(&wider).unwrap();
            assert_eq!(
                reconciled.children[1].rect.col, fresh.children[1].rect.col,
                "reconcile accepted geometry that differs from a full relayout"
            );
            assert_eq!(
                reconciled.children[0].children[0].rect.width,
                fresh.children[0].children[0].rect.width,
            );
        }
    }

    #[test]
    fn reconcile_escalates_when_placeholder_box_becomes_height_fill_panel() {
        // Mirror `instance-view-frame`: a `:width :fill :height :fill :v-align :start`
        // outer box first renders `(nothing)` (`(box :width 0 :height 0)`), which
        // receives `rect.height == 0.0`. Replacing that child with a `:width :fill
        // :height :fill` box (including an unpadded one wrapping a `scroll` whose
        // unclamped `measure` also returns `height == 0.0`) must escalate rather
        // than rebuilding inside the stale `0.0` rect.
        let framed = |child: Value| {
            build_widget(
                "box",
                vec![
                    kw("width"),
                    kw("fill"),
                    kw("height"),
                    kw("fill"),
                    kw("padding"),
                    num(0.0),
                    kw("v-align"),
                    kw("start"),
                    child,
                ],
            )
        };
        let placeholder = framed(bx(Some(0.0), Some(0.0), vec![]));
        let engine = LayoutEngine::new(120, 44, 1.0);
        let initial = engine.layout(&placeholder).unwrap();
        assert_eq!(initial.rect.height, 44.0);
        assert_eq!(initial.children[0].rect.height, 0.0);

        for padding in [0.85, 0.0] {
            let scroll = build_widget(
                "scroll",
                vec![
                    kw("width"),
                    kw("fill"),
                    kw("height"),
                    kw("fill"),
                    bx(Some(60.0), Some(20.0), vec![]),
                ],
            );
            let panel = framed(build_widget(
                "box",
                vec![
                    kw("width"),
                    kw("fill"),
                    kw("height"),
                    kw("fill"),
                    kw("padding"),
                    num(padding),
                    scroll,
                ],
            ));
            let mut dirty = Vec::new();
            let fresh = engine.layout(&panel).unwrap();
            assert_eq!(fresh.children[0].rect.height, 44.0);
            if let Ok((reconciled, _)) = reconcile_layout_node(&initial, &panel, &engine, &mut dirty)
            {
                assert_eq!(
                    reconciled.children[0].rect, fresh.children[0].rect,
                    "placeholder -> :height :fill panel (padding={padding}) must not keep stale 0-height rect"
                );
                assert_eq!(
                    reconciled.children[0].children[0].rect,
                    fresh.children[0].children[0].rect,
                    "inner scroll (padding={padding}) must receive full inner height"
                );
            }
        }
    }

    #[test]
    fn reconcile_escalates_when_parent_facing_flex_prop_changes() {
        let make = |flex_a: f64| {
            build_widget(
                "h-stack",
                vec![
                    kw("width"),
                    kw("fill"),
                    kw("gap"),
                    num(0.0),
                    build_widget("box", vec![kw("flex"), num(flex_a), kw("height"), num(2.0)]),
                    build_widget("box", vec![kw("flex"), num(1.0), kw("height"), num(2.0)]),
                ],
            )
        };
        let engine = LayoutEngine::new(90, 20, 1.0);
        let initial = engine.layout(&make(1.0)).unwrap();
        assert_eq!(initial.children[0].rect.width, 45.0);

        let updated = make(2.0);
        let mut dirty = Vec::new();
        if let Ok((reconciled, _)) = reconcile_layout_node(&initial, &updated, &engine, &mut dirty) {
            let fresh = engine.layout(&updated).unwrap();
            assert_eq!(
                reconciled.children[0].rect.width, fresh.children[0].rect.width,
                "changing :flex must not keep the stale width"
            );
        }
    }

    #[test]
    fn vstack_hides_children_by_container_height_and_reconciles() {
        let make = |label: &str| {
            build_widget(
                "v-stack",
                vec![
                    kw("width"),
                    kw("fill"),
                    kw("height"),
                    kw("fill"),
                    kw("gap"),
                    num(1.0),
                    build_widget(
                        "box",
                        vec![
                            kw("key"),
                            Value::String("clips".into()),
                            kw("width"),
                            kw("fill"),
                            kw("flex"),
                            num(1.0),
                            kw("shrink"),
                            num(1.0),
                            kw("min-height"),
                            num(1.0),
                        ],
                    ),
                    build_widget(
                        "box",
                        vec![
                            kw("key"),
                            Value::String("sends".into()),
                            kw("width"),
                            kw("fill"),
                            kw("height"),
                            num(2.0),
                            kw("min-container-height"),
                            num(10.0),
                        ],
                    ),
                    build_widget(
                        "box",
                        vec![
                            kw("key"),
                            Value::String("full-btns".into()),
                            kw("width"),
                            kw("fill"),
                            kw("height"),
                            num(3.0),
                            kw("min-container-height"),
                            num(6.0),
                        ],
                    ),
                    build_widget(
                        "box",
                        vec![
                            kw("key"),
                            Value::String("compact-btns".into()),
                            kw("width"),
                            kw("fill"),
                            kw("height"),
                            num(2.0),
                            kw("min-container-height"),
                            num(4.0),
                            kw("max-container-height"),
                            num(6.0),
                        ],
                    ),
                    build_widget(
                        "box",
                        vec![
                            kw("key"),
                            Value::String("badge".into()),
                            kw("width"),
                            kw("fill"),
                            kw("height"),
                            num(1.0),
                            kw("debug-name"),
                            Value::String(label.into()),
                        ],
                    ),
                ],
            )
        };
        let keys = |node: &LayoutNode| -> Vec<String> {
            node.children
                .iter()
                .filter_map(|c| c.stable_key.clone())
                .collect()
        };

        // Tall (12 rows): clips, sends, full-btns, badge (compact-btns excluded).
        let tall = LayoutEngine::new(20, 12, 1.0).layout(&make("a")).unwrap();
        assert_eq!(keys(&tall), vec!["clips", "sends", "full-btns", "badge"]);
        assert!((tall.children[0].rect.height - 3.0).abs() < 0.01);

        // Medium (8 rows): sends hidden, no phantom gap left behind.
        let med = LayoutEngine::new(20, 8, 1.0).layout(&make("a")).unwrap();
        assert_eq!(keys(&med), vec!["clips", "full-btns", "badge"]);
        // 8 - 2 gaps - 3 (full-btns) - 1 (badge) = 2 for clips.
        assert!((med.children[0].rect.height - 2.0).abs() < 0.01);

        // Compact (5 rows): full-btns hidden, compact-btns shown.
        let compact = LayoutEngine::new(20, 5, 1.0).layout(&make("a")).unwrap();
        assert_eq!(keys(&compact), vec!["clips", "compact-btns", "badge"]);

        // Tiny (3 rows): only clips + badge remain.
        let tiny = LayoutEngine::new(20, 3, 1.0).layout(&make("a")).unwrap();
        assert_eq!(keys(&tiny), vec!["clips", "badge"]);
        assert!((tiny.children[0].rect.height - 1.0).abs() < 0.01);

        // Reuse & reconcile work in-place while children are hidden.
        let mut dirty = Vec::new();
        let reused = reuse_layout_node(&compact, &make("b"), &mut dirty)
            .expect("reuse should succeed with hidden responsive children");
        assert_eq!(keys(&reused), vec!["clips", "compact-btns", "badge"]);
    }

    #[test]
    fn relayout_subtree_paths_batches_multiple_resized_siblings() {
        let strip = |idx: usize, meter_h: f64| {
            build_widget(
                "v-stack",
                vec![
                    kw("key"),
                    Value::String(format!("strip-{idx}")),
                    kw("width"),
                    num(10.0),
                    kw("height"),
                    kw("fill"),
                    kw("gap"),
                    num(0.5),
                    build_widget(
                        "box",
                        vec![
                            kw("key"),
                            Value::String(format!("clips-{idx}")),
                            kw("width"),
                            kw("fill"),
                            kw("flex"),
                            num(1.0),
                            kw("shrink"),
                            num(1.0),
                            kw("min-height"),
                            num(1.0),
                        ],
                    ),
                    build_widget(
                        "box",
                        vec![
                            kw("key"),
                            Value::String(format!("meter-{idx}")),
                            kw("width"),
                            kw("fill"),
                            kw("height"),
                            num(meter_h),
                        ],
                    ),
                ],
            )
        };
        let make_row = |meter_h: f64| {
            build_widget(
                "h-stack",
                vec![
                    kw("width"),
                    kw("fill"),
                    kw("height"),
                    kw("fill"),
                    kw("gap"),
                    num(1.0),
                    strip(0, meter_h),
                    strip(1, meter_h),
                    strip(2, meter_h),
                ],
            )
        };

        let engine = LayoutEngine::new(40, 20, 1.0);
        let initial = engine.layout(&make_row(6.0)).unwrap();
        let updated_tree = make_row(4.0);
        let fresh = engine.layout(&updated_tree).unwrap();

        let paths: [&[usize]; 3] = [&[0, 1], &[1, 1], &[2, 1]];
        let mut dirty = Vec::new();
        let batched =
            relayout_subtree_paths_result(&initial, &updated_tree, &paths, &mut dirty, &engine)
                .expect("batched multi-path relayout should succeed");

        assert_eq!(batched.rect, fresh.rect);
        for i in 0..3 {
            assert_eq!(batched.children[i].rect, fresh.children[i].rect);
            assert_eq!(
                batched.children[i].children[0].rect,
                fresh.children[i].children[0].rect,
                "strip {i} flex clip box should grow to match fresh layout"
            );
            assert_eq!(
                batched.children[i].children[1].rect,
                fresh.children[i].children[1].rect,
                "strip {i} resized meter box should match fresh layout"
            );
        }
    }
}
