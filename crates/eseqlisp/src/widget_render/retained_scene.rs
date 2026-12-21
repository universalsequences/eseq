//! Retained, backend-independent widget paint scene. Layout/topology, paint,
//! and presentation have distinct lifetimes: moving a viewport never changes
//! a run's geometry. Clip containers provide conservative subtree bounds, so
//! invisible panels are skipped before calling any widget's paint function.

use super::*;

mod paint_inputs;
mod profile;
use paint_inputs::PaintInputs;
use super::paint_resources::PaintDependencies;

static PAINT_REVISION: AtomicU64 = AtomicU64::new(1);

#[derive(Clone)]
pub struct PreparedRun {
    pub widget_id: u64,
    pub ordinal: u16,
    pub revision: u64,
    pub primitives: Rc<Vec<GpuPrimitive>>,
    /// Translation in layout cells, including nested scroll containers.
    pub translation: [f32; 2],
}

#[derive(Default)]
pub struct PreparedScene {
    pub runs: Vec<PreparedRun>,
    pub overlay: Vec<GpuPrimitive>,
    pub rebuilt_nodes: usize,
    pub visited_nodes: usize,
    pub reused_nodes: usize,
    pub culled_nodes: usize,
    pub reindexed_nodes: usize,
    pub bounds_refreshed_nodes: usize,
    pub paint_reasons: PaintReasons,
}

/// Nonexclusive causes: a node can have both new inputs and a state change.
#[derive(Clone, Copy, Debug, Default, serde::Serialize)]
pub struct PaintReasons {
    pub first_paint: usize,
    pub inputs: usize,
    pub animation: usize,
    pub shared_context: usize,
    pub widget_state: usize,
    pub focus_hover: usize,
    pub overlay: usize,
    pub scroll: usize,
    pub resource: usize,
}

impl PaintReasons {
    pub fn accumulate(&mut self, other: Self) {
        self.first_paint += other.first_paint;
        self.inputs += other.inputs;
        self.animation += other.animation;
        self.shared_context += other.shared_context;
        self.widget_state += other.widget_state;
        self.focus_hover += other.focus_hover;
        self.overlay += other.overlay;
        self.scroll += other.scroll;
        self.resource += other.resource;
    }
}

impl PreparedScene {
    pub fn flatten(&self, viewport: WidgetViewport) -> Vec<GpuPrimitive> {
        let mut result = Vec::new();
        for run in &self.runs {
            for primitive in run.primitives.iter() {
                let mut primitive = primitive.clone();
                offset_primitive_x_mut(&mut primitive, run.translation[0], viewport);
                offset_primitive_y_mut(&mut primitive, run.translation[1], viewport);
                let mut inner = &mut primitive;
                while let GpuPrimitive::ZLayer { primitive, .. } = inner { inner = primitive; }
                if let GpuPrimitive::WidgetInstance { instance, .. } = inner {
                    instance.itime = viewport.time_seconds;
                }
                result.push(primitive);
            }
        }
        result
    }
}

#[derive(Clone, Copy, PartialEq)]
struct PaintContext {
    epoch: u64,
    state_revision: u64,
    focused: bool,
    focused_branch: bool,
    inherited_hover: bool,
    /// Set only for widgets whose painter culls rows to `visible`
    /// (`WidgetDefinition::culls_to_visible_rows`), so scrolling repaints
    /// newly exposed rows without invalidating non-virtualizing widgets.
    cull_band: Option<[u32; 2]>,
}

#[derive(Clone, Copy, PartialEq)]
struct PresentationContext {
    epoch: u64,
    visible: Rect,
    translation: [f32; 2],
    scroll: [f32; 3],
    focus: Option<u64>,
    focused_branch: bool,
    inherited_hover: bool,
}

struct SceneNode {
    widget_id: u64,
    stable_widget_id: Option<u64>,
    needs_visit: bool,
    presentation: Option<PresentationContext>,
    // Offsets are relative to the parent run span, so copying a clean branch
    // never requires walking its descendants to adjust their cached spans.
    run_offset: usize,
    run_count: usize,
    children_prepared: bool,
    visible_nodes: usize,
    culled_nodes: usize,
    widget_type: String,
    layout_rect: Rect,
    box_background_rect: Option<Rect>,
    parent: Option<usize>,
    child_offset: usize,
    children: Vec<usize>,
    end: usize,
    bounds: Option<Rect>,
    has_overlay: bool,
    is_scroll: bool,
    dirty: bool,
    animation_dirty: bool,
    context: Option<PaintContext>,
    inputs: Option<PaintInputs>,
    resources: PaintDependencies,
    scroll_state: Option<scroll::ScrollState>,
    head: Rc<Vec<GpuPrimitive>>,
    tail: Rc<Vec<GpuPrimitive>>,
    head_revision: u64,
    tail_revision: u64,
}

#[derive(Default)]
pub struct RetainedScene {
    nodes: Vec<SceneNode>,
    by_id: HashMap<u64, usize>,
    state_owners: HashMap<u64, Vec<usize>>,
    state_cursor: u64,
    resource_nodes: std::collections::BTreeSet<usize>,
    /// Nodes whose painter owns an active overlay entry. They emit overlay
    /// primitives as a paint side effect, drained every frame, so they repaint
    /// every frame while open.
    overlay_owners: HashSet<usize>,
    /// Overlay owners plus their ancestors: never reused or culled, so the
    /// owner is always reached. Everything else keeps its retained paint.
    overlay_path: HashSet<usize>,
    previous_runs: Vec<PreparedRun>,
    layout_revision: u64,
    content_revision: u64,
    layout_identity: usize,
    metrics: Option<[u32; 5]>,
    shared_generation: u64,
    theme_generation: u64,
    shader_generation: u64,
    epoch: u64,
    profile: profile::PaintProfile,
}

impl RetainedScene {
    pub fn prepare(
        &mut self,
        layout: &LayoutNode,
        layout_revision: u64,
        content_revision: u64,
        dirty_ids: &[u64],
        viewport: WidgetViewport,
        visible: Rect,
    ) -> PreparedScene {
        let started = self.profile.start();
        let mut scene = PreparedScene::default();
        let identity = layout as *const LayoutNode as usize;
        let metrics = [viewport.cell_w.to_bits(), viewport.cell_h.to_bits(),
            viewport.vp_w.to_bits(), viewport.vp_h.to_bits(), ui_px_scale().to_bits()];
        let metrics_changed = self.metrics != Some(metrics);
        let content_changed = self.content_revision != content_revision;
        let shader_generation = sdf_widget::sdf_widget_registry_generation();
        let topology_changed = self.nodes.is_empty() || self.layout_revision != layout_revision
            || self.shader_generation != shader_generation
            || (self.content_revision != content_revision && dirty_ids.is_empty())
            || ((self.layout_identity != identity || content_changed) && !self.same_topology(layout, 0));
        if topology_changed || metrics_changed {
            self.nodes.clear();
            self.by_id.clear();
            self.state_owners.clear();
            self.resource_nodes.clear();
            self.previous_runs.clear();
            self.index(layout, viewport, None, 0);
            scene.reindexed_nodes = self.nodes.len();
        } else if !dirty_ids.is_empty() && (self.layout_identity != identity || content_changed) {
            scene.bounds_refreshed_nodes = self.refresh_dirty_bounds(layout, dirty_ids, viewport);
        }
        self.layout_identity = identity;
        self.layout_revision = layout_revision;
        self.content_revision = content_revision;
        self.metrics = Some(metrics);
        self.shader_generation = shader_generation;
        let shared_generation = widget_state_shared_generation();
        let theme_generation = theme::generation();
        if topology_changed || metrics_changed || self.shared_generation != shared_generation
            || self.theme_generation != theme_generation
        {
            self.epoch = self.epoch.wrapping_add(1);
        }
        self.shared_generation = shared_generation;
        self.theme_generation = theme_generation;
        for id in dirty_ids.iter().copied() {
            if let Some(&index) = self.by_id.get(&id) {
                // The editor includes scroll gestures in dirty IDs even when
                // authored content is unchanged. They move child runs without
                // invalidating their paint. Content updates still dirty the
                // complete subtree, including newly exposed children.
                let end = if self.nodes[index].is_scroll && !content_changed {
                    index + 1
                } else { self.nodes[index].end };
                for node in &mut self.nodes[index..end] { node.dirty = true; node.needs_visit = true; }
                self.mark_visit(index);
            }
        }
        // Time-dependent painters must run even when their authored props are
        // identical. Keep this invalidation pending while a subtree is culled.
        for id in active_animation_widget_ids(layout) {
            if let Some(&index) = self.by_id.get(&id) {
                let end = self.nodes[index].end;
                for node in &mut self.nodes[index..end] { node.animation_dirty = true; node.needs_visit = true; }
                self.mark_visit(index);
            }
        }
        let mut state_cursor = self.state_cursor;
        widget_state_changes_since(&mut state_cursor, |id| {
            if let Some(indices) = self.state_owners.get(&id).cloned() {
                for index in indices { self.mark_visit(index); }
            }
        });
        self.state_cursor = state_cursor;
        let changed_resources: Vec<_> = self.resource_nodes.iter().copied()
            .filter(|&index| self.nodes[index].resources.changed()).collect();
        for index in changed_resources { self.mark_visit(index); }
        self.overlay_owners.clear();
        self.overlay_path.clear();
        for id in overlay_owner_ids() {
            if let Some(&index) = self.by_id.get(&id) {
                self.overlay_owners.insert(index);
                let mut cursor = Some(index);
                while let Some(index) = cursor {
                    self.overlay_path.insert(index);
                    self.nodes[index].needs_visit = true;
                    cursor = self.nodes[index].parent;
                }
            }
        }
        self.visit(layout, 0, viewport, visible, [0.0, 0.0], Some(0), &mut scene);
        self.previous_runs.clone_from(&scene.runs);
        scene.overlay = drain_overlay_primitives();
        self.profile.record(layout.widget_id, started, &scene);
        scene
    }

    fn mark_visit(&mut self, mut index: usize) {
        loop {
            self.nodes[index].needs_visit = true;
            let Some(parent) = self.nodes[index].parent else { break; };
            index = parent;
        }
    }

    fn same_topology(&self, layout: &LayoutNode, index: usize) -> bool {
        let Some(node) = self.nodes.get(index) else { return false; };
        if node.widget_id != layout.widget_id
            || node.stable_widget_id != layout.stable_widget_id
            || node.widget_type != layout.widget_type
            || node.layout_rect != layout.rect
        {
            return false;
        }
        // Overlay panels (`context-menu`, `modal`, `popover`) paint their
        // children fresh through `collect_modal_overlay` and never store them
        // in `self.nodes`; opening/closing an overlay does not alter the
        // retained normal-flow topology of the tile beneath it.
        if is_overlay_panel_widget(&layout.widget_type) {
            return true;
        }
        node.children.len() == layout.children.len()
            && node.children.iter().zip(&layout.children)
                .all(|(&index, child)| self.same_topology(child, index))
    }

    fn layout_node_at<'a>(&self, root: &'a LayoutNode, mut index: usize) -> &'a LayoutNode {
        let mut path = Vec::new();
        while let Some(parent) = self.nodes[index].parent {
            path.push(self.nodes[index].child_offset);
            index = parent;
        }
        let mut layout = root;
        for offset in path.into_iter().rev() { layout = &layout.children[offset]; }
        layout
    }

    fn refresh_dirty_bounds(&mut self, root: &LayoutNode, dirty_ids: &[u64], viewport: WidgetViewport) -> usize {
        let mut affected = std::collections::BTreeSet::new();
        for id in dirty_ids {
            if let Some(&index) = self.by_id.get(id) {
                affected.extend(index..self.nodes[index].end);
                let mut parent = self.nodes[index].parent;
                while let Some(index) = parent {
                    affected.insert(index);
                    parent = self.nodes[index].parent;
                }
            }
        }
        // Preorder indices put children after parents. Recompute from leaves
        // upward so each ancestor sees its children's final paint bounds.
        for &index in affected.iter().rev() {
            let layout = self.layout_node_at(root, index);
            let node = &self.nodes[index];
            let bounds = conservative_bounds(layout, &node.children, &self.nodes, viewport, node.box_background_rect);
            let has_overlay = is_overlay_panel_widget(&layout.widget_type)
                || node.children.iter().any(|&child| self.nodes[child].has_overlay);
            self.nodes[index].bounds = bounds;
            self.nodes[index].has_overlay = has_overlay;
            self.nodes[index].is_scroll = layout.widget_type == "scroll";
        }
        affected.len()
    }

    fn index(&mut self, layout: &LayoutNode, viewport: WidgetViewport, parent: Option<usize>, child_offset: usize) -> usize {
        let index = self.nodes.len();
        let box_background_rect = (layout.widget_type == "box").then(|| box_widget::background_rect(layout));
        self.by_id.insert(layout.widget_id, index);
        self.state_owners.entry(layout.widget_id).or_default().push(index);
        if let Some(id) = layout.stable_widget_id.filter(|id| *id != layout.widget_id) {
            self.state_owners.entry(id).or_default().push(index);
        }
        if let Some(owner_key) = widget_state_owner_key(layout)
            .filter(|id| *id != layout.widget_id && Some(*id) != layout.stable_widget_id)
        {
            self.state_owners.entry(owner_key).or_default().push(index);
        }
        self.nodes.push(SceneNode {
            needs_visit: true, presentation: None, run_offset: 0, run_count: 0,
            children_prepared: false,
            visible_nodes: 0, culled_nodes: 0,
            stable_widget_id: layout.stable_widget_id,
            widget_id: layout.widget_id, parent, child_offset, children: Vec::new(), end: 0,
            widget_type: layout.widget_type.clone(), layout_rect: layout.rect, box_background_rect,
            bounds: None, has_overlay: is_overlay_panel_widget(&layout.widget_type),
            is_scroll: layout.widget_type == "scroll",
            dirty: true, animation_dirty: false, context: None, inputs: None,
            resources: PaintDependencies::default(),
            scroll_state: None, head: Rc::new(Vec::new()),
            tail: Rc::new(Vec::new()), head_revision: 0, tail_revision: 0,
        });
        let children: Vec<_> = if is_overlay_panel_widget(&layout.widget_type) {
            Vec::new()
        } else {
            layout.children.iter().enumerate().map(|(offset, child)|
                self.index(child, viewport, Some(index), offset)).collect()
        };
        let has_overlay = self.nodes[index].has_overlay
            || children.iter().any(|&child| self.nodes[child].has_overlay);
        let bounds = conservative_bounds(layout, &children, &self.nodes, viewport, box_background_rect);
        let end = self.nodes.len();
        self.nodes[index].children = children;
        self.nodes[index].end = end;
        self.nodes[index].bounds = bounds;
        self.nodes[index].has_overlay = has_overlay;
        index
    }

    fn visit(
        &mut self, layout: &LayoutNode, index: usize, viewport: WidgetViewport,
        visible: Rect, translation: [f32; 2],
        previous_start: Option<usize>, scene: &mut PreparedScene,
    ) {
        let presentation = PresentationContext {
            epoch: self.epoch, visible, translation,
            scroll: [viewport.scroll_top, viewport.scroll_left, viewport.overlay_viewport_bottom],
            focus: viewport.focused_widget_id, focused_branch: viewport.focused_branch,
            inherited_hover: viewport.inherited_hover,
        };
        let on_overlay_path = self.overlay_path.contains(&index);
        let overlay_owner = self.overlay_owners.contains(&index);
        let node = &self.nodes[index];
        if !on_overlay_path && !node.has_overlay && !node.needs_visit
            && node.presentation == Some(presentation)
            && let Some(previous_start) = previous_start
        {
            scene.runs.extend_from_slice(&self.previous_runs[previous_start..previous_start + node.run_count]);
            scene.reused_nodes += node.visible_nodes;
            scene.culled_nodes += node.culled_nodes;
            return;
        }
        scene.visited_nodes += 1;
        let run_start = scene.runs.len();
        let visible_before = scene.rebuilt_nodes + scene.reused_nodes;
        let culled_before = scene.culled_nodes;
        self.nodes[index].needs_visit = false;
        self.nodes[index].presentation = Some(presentation);
        let node = &self.nodes[index];
        if !on_overlay_path && !node.has_overlay
            && ((finite_bounds(visible) && (visible.width == 0.0 || visible.height == 0.0))
                || node.bounds.is_some_and(|bounds| !intersects(bounds, visible)))
        {
            scene.culled_nodes += node.end - index;
            let node = &mut self.nodes[index];
            node.run_count = 0; node.visible_nodes = 0; node.culled_nodes = node.end - index;
            node.children_prepared = false;
            return;
        }
        let focused = layout.focusable && viewport.focused_widget_id == Some(layout.widget_id);
        let viewport = WidgetViewport {
            focused_branch: viewport.focused_branch || focused, ..viewport
        };
        if is_overlay_panel_widget(&layout.widget_type) {
            collect_modal_overlay(layout, viewport, viewport.scroll_top,
                (viewport.vp_h / viewport.cell_h).ceil() as u16);
            return;
        }

        // Synchronize scroll state even on a paint-cache hit. Follow/centering
        // may change at render time; it is presentation state, not child paint.
        let scroll_state = (layout.widget_type == "scroll").then(|| scroll::sync_node_state(layout));
        let culls_rows = widget_definition(&layout.widget_type)
            .is_some_and(|definition| definition.culls_to_visible_rows());
        let cull_band_f32 = (culls_rows && finite_bounds(visible))
            .then_some((visible.row, visible.row + visible.height));
        let context = PaintContext {
            epoch: self.epoch, state_revision: widget_state_revision(layout.widget_id)
                .wrapping_add(layout.stable_widget_id.filter(|id| *id != layout.widget_id)
                    .map(widget_state_revision).unwrap_or(0))
                .wrapping_add(widget_state_owner_key(layout)
                    .filter(|id| *id != layout.widget_id && Some(*id) != layout.stable_widget_id)
                    .map(widget_state_revision).unwrap_or(0)),
            focused, focused_branch: viewport.focused_branch,
            inherited_hover: viewport.inherited_hover,
            cull_band: cull_band_f32.map(|(top, bottom)| [top.to_bits(), bottom.to_bits()]),
        };
        let unchanged_literal = node.dirty && node.inputs.as_ref().is_some_and(|inputs| inputs.matches_literal(layout));
        let mut inputs = (node.dirty && !unchanged_literal).then(|| PaintInputs::capture(layout)).flatten();
        let inputs_changed = node.dirty && !unchanged_literal
            && (inputs.is_none() || node.inputs.as_ref() != inputs.as_ref());
        if inputs_changed || node.animation_dirty || node.context != Some(context)
            || overlay_owner || node.scroll_state != scroll_state || node.resources.changed()
        {
            let reasons = &mut scene.paint_reasons;
            reasons.first_paint += usize::from(node.context.is_none());
            reasons.inputs += usize::from(inputs_changed);
            reasons.animation += usize::from(node.animation_dirty);
            reasons.shared_context += usize::from(node.context.is_some_and(|old| old.epoch != context.epoch));
            reasons.widget_state += usize::from(node.context.is_some_and(|old| old.state_revision != context.state_revision));
            reasons.focus_hover += usize::from(node.context.is_some_and(|old|
                old.focused != context.focused || old.focused_branch != context.focused_branch
                    || old.inherited_hover != context.inherited_hover));
            reasons.overlay += usize::from(overlay_owner);
            reasons.scroll += usize::from(
                node.scroll_state != scroll_state
                    || node.context.is_some_and(|old| old.cull_band != context.cull_band),
            );
            reasons.resource += usize::from(node.resources.changed());
            if !node.dirty || unchanged_literal { inputs = PaintInputs::capture(layout); }
            let frozen = inputs.as_ref().and_then(|inputs| inputs.frozen_layout(layout));
            let paint_layout = frozen.as_ref().unwrap_or(layout);
            let mut head = Vec::new();
            let mut tail = Vec::new();
            if focused && is_layout_widget_type(&layout.widget_type)
                && !suppresses_default_focus(layout)
            {
                head.push(GpuPrimitive::Rect(GpuRectPrimitive {
                    rect: layout.rect, color: theme::WIDGET_FOCUS_BG(),
                }));
            }
            if scroll_state.is_some() {
                head.push(GpuPrimitive::PushClipRect(layout.rect));
                tail.push(GpuPrimitive::PopClipRect);
                let (paint, resources) = PaintDependencies::capture(|| build_widget_primitives_for_node(paint_layout, viewport));
                tail.extend(paint);
                self.nodes[index].resources = resources;
            } else {
                let _cull_guard = ScrollCullBandGuard::push(cull_band_f32);
                let (paint, resources) = PaintDependencies::capture(|| build_widget_primitives_for_node(paint_layout, viewport));
                head.extend(paint);
                self.nodes[index].resources = resources;
                if layout.widget_type == "box"
                    && layout.props.contains_key("background")
                    && !layout.children.is_empty()
                {
                    head.push(GpuPrimitive::PushClipRect(
                        self.nodes[index].box_background_rect.unwrap_or(layout.rect)));
                    tail.push(GpuPrimitive::PopClipRect);
                }
            }
            let node = &mut self.nodes[index];
            retain_paint(&mut node.head, &mut node.head_revision, head);
            retain_paint(&mut node.tail, &mut node.tail_revision, tail);
            node.context = Some(context);
            node.inputs = inputs;
            node.scroll_state = scroll_state.clone();
            if node.resources.is_empty() { self.resource_nodes.remove(&index); }
            else { self.resource_nodes.insert(index); }
            scene.rebuilt_nodes += 1;
        } else {
            scene.reused_nodes += 1;
        }
        self.nodes[index].dirty = false;
        self.nodes[index].animation_dirty = false;
        self.push_run(index, 0, translation, scene);
        let mut child_translation = translation;
        let mut child_visible = visible;
        let mut child_viewport = viewport;
        if let Some(state) = scroll_state {
            child_visible = intersection(visible, layout.rect);
            child_visible.row += state.offset_y;
            child_translation[1] -= state.offset_y;
            // Overlay anchors are expressed in screen coordinates by painters.
            child_viewport.scroll_top += state.offset_y;
        } else if layout.widget_type == "box" && layout.props.contains_key("background") {
            child_visible = intersection(visible,
                self.nodes[index].box_background_rect.unwrap_or(layout.rect));
            child_viewport.inherited_hover |=
                sdf_widget::get_sdf_hit_state(layout.widget_id).hit_region >= 0;
        }
        for (child_offset, child) in layout.children.iter().enumerate() {
            let child_index = self.nodes[index].children[child_offset];
            // A culled parent emitted no descendant spans in the previous
            // frame. Its old offsets cannot refer to the current run buffer.
            let child_previous_start = previous_start.filter(|_| self.nodes[index].children_prepared)
                .map(|start| start + self.nodes[child_index].run_offset);
            let child_run_offset = scene.runs.len() - run_start;
            self.visit(child, child_index, child_viewport, child_visible,
                child_translation, child_previous_start, scene);
            self.nodes[child_index].run_offset = child_run_offset;
        }
        self.push_run(index, 1, translation, scene);
        let node = &mut self.nodes[index];
        node.children_prepared = true;
        node.run_count = scene.runs.len() - run_start;
        node.visible_nodes = scene.rebuilt_nodes + scene.reused_nodes - visible_before;
        node.culled_nodes = scene.culled_nodes - culled_before;
    }

    fn push_run(&self, index: usize, ordinal: u16, translation: [f32; 2], scene: &mut PreparedScene) {
        let node = &self.nodes[index];
        let primitives = if ordinal == 0 { &node.head } else { &node.tail };
        let revision = if ordinal == 0 { node.head_revision } else { node.tail_revision };
        if !primitives.is_empty() {
            scene.runs.push(PreparedRun {
                widget_id: node.widget_id, ordinal, revision,
                primitives: Rc::clone(primitives), translation,
            });
        }
    }
}

fn retain_paint(previous: &mut Rc<Vec<GpuPrimitive>>, revision: &mut u64, mut painted: Vec<GpuPrimitive>) {
    for primitive in &mut painted {
        let mut inner = primitive;
        while let GpuPrimitive::ZLayer { primitive, .. } = inner { inner = primitive; }
        if let GpuPrimitive::WidgetInstance { instance, .. } = inner {
            // Frame time belongs to presentation. Metal supplies it in the
            // vertex shader; flatten supplies it to the wgpu instance stream.
            // All other uniforms (including transition start times) compare.
            instance.itime = 0.0;
        }
    }
    if previous.as_ref() != &painted {
        *previous = Rc::new(painted);
        *revision = PAINT_REVISION.fetch_add(1, Ordering::Relaxed);
    }
}

/// Unknown painters are deliberately unbounded. A parent's measured rect is
/// not a paint bound: children and text can overflow it. Clip containers are
/// different: they bound their children irrespective of those children's size.
fn conservative_bounds(layout: &LayoutNode, children: &[usize], nodes: &[SceneNode], viewport: WidgetViewport, box_background_rect: Option<Rect>) -> Option<Rect> {
    if !finite_bounds(layout.rect) { return None; }
    if layout.widget_type == "scroll" { return Some(layout.rect); }
    if layout.widget_type == "label" {
        // Vertically a label never draws beyond its laid-out row span plus
        // slight glyph ascender/descender overhang. Horizontally, wrapped or
        // faded labels stay inside `layout.rect`; unwrapped labels without fade
        // may extend past `layout.rect.width`, so widen conservatively along X
        // while keeping vertical bounds tight for vertical scroll culling.
        let mut rect = layout.rect;
        rect.row -= 0.5;
        rect.height += 1.0;
        let wrapped = matches!(layout.props.get("wrap"), Some(Value::Bool(true)));
        let faded = layout.props.contains_key("fade");
        if !wrapped && !faded {
            if let Some(Value::String(text)) = layout.props.get("text") {
                let font_size = layout
                    .props
                    .get("font-size")
                    .and_then(|v| match v {
                        Value::Number(n) => Some(*n as f32),
                        _ => None,
                    })
                    .unwrap_or(13.0);
                let max_char_cells = (font_size / viewport.cell_w.max(1.0)).max(1.2);
                let conservative_w = text.chars().count() as f32 * max_char_cells;
                rect.width = rect.width.max(conservative_w);
            }
        }
        return Some(rect);
    }
    if layout.widget_type == "button" {
        return Some(layout.rect);
    }
    if let Some(definition) = sdf_widget::sdf_widget_def(&layout.widget_type) {
        let mut bounds = sdf_widget::visual_style_paint_bounds(layout.widget_id, &layout.props,
            sdf_widget::sdf_widget_paint_rect(layout.rect, definition.paint_margin))?;
        for &child in children { bounds = union(bounds, nodes[child].bounds?); }
        return Some(bounds);
    }
    if layout.widget_type == "box" {
        let background = box_background_rect.unwrap_or(layout.rect);
        if layout.props.contains_key("background") {
            // Children are clipped to the background rect, so it bounds them too.
            let background = box_background_rect?;
            return box_widget::paint_bounds(layout, viewport, background).map(|paint| union(paint, background));
        }
        // Plain boxes without `:background` do not clip children, so union the
        // box's own paint bounds with every child's bounds (just like stacks).
        let mut bounds = box_widget::paint_bounds(layout, viewport, background)?;
        for &child in children { bounds = union(bounds, nodes[child].bounds?); }
        return Some(bounds);
    }
    if matches!(layout.widget_type.as_str(), "h-stack" | "hstack" | "v-stack" | "vstack"
        | "grid" | "wrap" | "virtual-v-stack")
    {
        let mut bounds = layout.rect;
        for &child in children { bounds = union(bounds, nodes[child].bounds?); }
        return Some(bounds);
    }
    None
}

fn intersects(a: Rect, b: Rect) -> bool {
    // Non-finite bounds must never suppress drawing.
    if [a.col, a.row, a.width, a.height, b.col, b.row, b.width, b.height]
        .iter().any(|v| !v.is_finite()) { return true; }
    a.col + a.width > b.col && a.col < b.col + b.width
        && a.row + a.height > b.row && a.row < b.row + b.height
}

fn finite_bounds(rect: Rect) -> bool {
    [rect.col, rect.row, rect.width, rect.height, rect.col + rect.width, rect.row + rect.height]
        .iter().all(|v| v.is_finite()) && rect.width >= 0.0 && rect.height >= 0.0
}

fn union(a: Rect, b: Rect) -> Rect {
    if !finite_bounds(a) { return a; }
    if !finite_bounds(b) { return b; }
    let col = a.col.min(b.col);
    let row = a.row.min(b.row);
    Rect { col, row, width: (a.col + a.width).max(b.col + b.width) - col,
        height: (a.row + a.height).max(b.row + b.height) - row }
}

fn intersection(a: Rect, b: Rect) -> Rect {
    if !finite_bounds(a) { return b; }
    if !finite_bounds(b) { return a; }
    let col = a.col.max(b.col);
    let row = a.row.max(b.row);
    Rect { col, row, width: ((a.col + a.width).min(b.col + b.width) - col).max(0.0),
        height: ((a.row + a.height).min(b.row + b.height) - row).max(0.0) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(id: u64, kind: &str, rect: Rect, children: Vec<LayoutNode>) -> LayoutNode {
        LayoutNode { widget_id: id, stable_widget_id: None, subtree_root_id: None,
            parent_subtree_root_id: None, stable_key: None, widget_type: kind.into(), rect,
            props: HashMap::new(), children, focusable: false, animation: Default::default() }
    }

    fn rect(col: f32, row: f32, width: f32, height: f32) -> Rect {
        Rect { col, row, width, height }
    }

    fn viewport() -> WidgetViewport {
        WidgetViewport { cell_w: 10.0, cell_h: 20.0, vp_w: 400.0, vp_h: 400.0,
            time_seconds: 0.0, focused_widget_id: None, focused_branch: false,
            overlay_viewport_bottom: 20.0, scroll_top: 0.0, scroll_left: 0.0,
            inherited_hover: false }
    }

    fn panel(id: u64, col: f32) -> LayoutNode {
        let mut label = node(id + 1, "label", rect(col + 1.0, 1.0, 8.0, 1.0), vec![]);
        label.props.insert("text".into(), Value::String("control".into()));
        let mut panel = node(id, "box", rect(col, 0.0, 20.0, 10.0), vec![label]);
        panel.props.insert("background".into(), Value::String("unregistered-background".into()));
        panel
    }

    #[test]
    fn clean_subtrees_skip_visits_and_keep_run_offsets_after_sibling_changes() {
        let mut root = node(99100, "hstack", rect(0.0, 0.0, 40.0, 20.0),
            vec![panel(99110, 0.0), panel(99120, 20.0)]);
        root.children[1].children[0].stable_widget_id = Some(99199);
        let visible = rect(0.0, 0.0, 40.0, 20.0);
        let mut cache = RetainedScene::default();
        cache.prepare(&root, 1, 1, &[], viewport(), visible);
        assert_eq!(cache.prepare(&root, 1, 1, &[], viewport(), visible).visited_nodes, 0);
        for (index, text) in ["", "new label", "", "restored"].into_iter().enumerate() {
            root.children[0].children[0].props.insert("text".into(), Value::String(text.into()));
            let revision = index as u64 + 2;
            let prepared = cache.prepare(&root, 1, revision, &[99111], viewport(), visible);
            let fresh = RetainedScene::default().prepare(&root, 1, revision, &[], viewport(), visible);
            assert!(prepared.flatten(viewport()) == fresh.flatten(viewport()), "retained sibling run offsets");
            assert!(prepared.visited_nodes < fresh.visited_nodes, "unrelated branch stays resident");
            assert_eq!(cache.prepare(&root, 1, revision, &[], viewport(), visible).visited_nodes, 0);
        }
        bump_widget_state_revision(99199);
        let changed = cache.prepare(&root, 1, 5, &[], viewport(), visible);
        assert_eq!(changed.rebuilt_nodes, 1, "stable interaction identity invalidates its paint owner");
    }

    #[test]
    fn clean_subtree_reentry_does_not_reuse_a_culled_run_span() {
        let root = node(99200, "hstack", rect(0.0, 0.0, 160.0, 20.0),
            vec![panel(99210, 0.0), panel(99220, 100.0)]);
        let mut cache = RetainedScene::default();
        for col in [0.0, 100.0, 0.0, 100.0, 0.0] {
            let visible = rect(col, 0.0, 40.0, 20.0);
            let prepared = cache.prepare(&root, 1, 1, &[], viewport(), visible);
            let fresh = RetainedScene::default().prepare(&root, 1, 1, &[], viewport(), visible);
            assert!(prepared.flatten(viewport()) == fresh.flatten(viewport()));
        }
        let visible = rect(0.0, 0.0, 40.0, 20.0);
        assert_eq!(cache.prepare(&root, 1, 1, &[], viewport(), visible).visited_nodes, 0);
    }

    /// Layout caps a box at the viewport width while its children run past
    /// it, and the background paints over the children. Scrolled sideways,
    /// a child past that capped rect must still paint, clipped to what the
    /// background covers rather than to the capped rect.
    #[test]
    fn background_box_wider_than_its_rect_keeps_children_past_the_rect() {
        let row = node(99310, "hstack", rect(0.0, 0.0, 40.0, 10.0),
            vec![panel(99320, 0.0), panel(99330, 60.0)]);
        let mut root = node(99300, "box", rect(0.0, 0.0, 40.0, 10.0), vec![row]);
        root.props.insert("background".into(), Value::String("unregistered-background".into()));
        let mut vp = viewport();
        vp.scroll_left = 50.0;
        let scene = RetainedScene::default().prepare(&root, 1, 1, &[], vp, rect(50.0, 0.0, 40.0, 20.0));
        assert!(scene.runs.iter().any(|run| run.widget_id == 99331), "label past the box's rect is culled");
        let clip = scene.runs.iter().filter(|run| run.widget_id == 99300)
            .flat_map(|run| run.primitives.iter())
            .find_map(|primitive| match primitive { GpuPrimitive::PushClipRect(clip) => Some(*clip), _ => None })
            .expect("background box clips its children");
        assert!(clip.col + clip.width >= 80.0, "clip stops at the box's rect: {clip:?}");
    }

    #[test]
    fn scroll_culls_panels_before_paint_and_reuses_resident_geometry() {
        let root = node(80001, "hstack", rect(0.0, 0.0, 400.0, 10.0),
            vec![panel(80010, 0.0), panel(80020, 100.0)]);
        let mut cache = RetainedScene::default();
        let first = cache.prepare(&root, 1, 1, &[], viewport(), rect(0.0, 0.0, 40.0, 20.0));
        assert_eq!(first.culled_nodes, 2);
        assert!(!first.runs.iter().any(|run| run.widget_id == 80021));
        let first_label = first.runs.iter().find(|run| run.widget_id == 80011).unwrap();
        let mut vp = viewport();
        vp.scroll_left = 2.0;
        let moved = cache.prepare(&root, 1, 1, &[], vp, rect(2.0, 0.0, 40.0, 20.0));
        assert_eq!(moved.rebuilt_nodes, 0);
        let moved_label = moved.runs.iter().find(|run| run.widget_id == 80011).unwrap();
        assert!(Rc::ptr_eq(&first_label.primitives, &moved_label.primitives));
        let entered = cache.prepare(&root, 1, 1, &[], vp, rect(100.0, 0.0, 40.0, 20.0));
        assert!(entered.runs.iter().any(|run| run.widget_id == 80021));
    }

    #[test]
    fn vertical_scroll_culls_offscreen_plain_box_and_label_messages() {
        let mut msg1_label = node(80051, "label", rect(0.0, 0.0, 30.0, 2.0), vec![]);
        msg1_label.props.insert("text".into(), Value::String("top message".into()));
        msg1_label.props.insert("wrap".into(), Value::Bool(true));
        let msg1 = node(80050, "box", rect(0.0, 0.0, 30.0, 2.0), vec![msg1_label]);

        let mut msg2_label = node(80061, "label", rect(0.0, 80.0, 30.0, 2.0), vec![]);
        msg2_label.props.insert("text".into(), Value::String("bottom message".into()));
        msg2_label.props.insert("wrap".into(), Value::Bool(true));
        let msg2 = node(80060, "box", rect(0.0, 80.0, 30.0, 2.0), vec![msg2_label]);

        let stack = node(80045, "v-stack", rect(0.0, 0.0, 30.0, 82.0), vec![msg1, msg2]);
        let scroll = node(80040, "scroll", rect(0.0, 0.0, 30.0, 20.0), vec![stack]);

        let mut cache = RetainedScene::default();
        let prepared = cache.prepare(&scroll, 1, 1, &[], viewport(), rect(0.0, 0.0, 30.0, 20.0));
        assert!(prepared.culled_nodes >= 2, "offscreen message box + label must be culled, got {}", prepared.culled_nodes);
        assert!(prepared.runs.iter().any(|run| run.widget_id == 80051));
        assert!(!prepared.runs.iter().any(|run| run.widget_id == 80061));
    }

    #[test]
    fn offscreen_dirty_content_is_refreshed_when_it_enters() {
        let mut root = node(80101, "hstack", rect(0.0, 0.0, 400.0, 10.0),
            vec![panel(80110, 0.0), panel(80120, 100.0)]);
        let mut cache = RetainedScene::default();
        cache.prepare(&root, 1, 1, &[], viewport(), rect(100.0, 0.0, 40.0, 20.0));
        root.children[1].children[0].props.insert("text".into(), Value::String("changed".into()));
        cache.prepare(&root, 1, 2, &[80121], viewport(), rect(0.0, 0.0, 40.0, 20.0));
        let entered = cache.prepare(&root, 1, 2, &[], viewport(), rect(100.0, 0.0, 40.0, 20.0));
        assert!(entered.flatten(viewport()).iter().any(|p|
            matches!(p, GpuPrimitive::ProportionalText(text) if text.text == "changed")
            || matches!(p, GpuPrimitive::GlyphRun(text) if text.text == "changed")));
    }

    #[test]
    fn ordinary_parent_does_not_cull_overflowing_children() {
        let root = node(80201, "hstack", rect(-100.0, 0.0, 10.0, 10.0),
            vec![panel(80210, 0.0)]);
        let frame = RetainedScene::default().prepare(&root, 1, 1, &[], viewport(),
            rect(0.0, 0.0, 40.0, 20.0));
        assert!(frame.runs.iter().any(|run| run.widget_id == 80211));
    }

    #[test]
    fn resource_publication_only_repaints_its_readers_including_missing_resources() {
        use crate::sound_glyph_data::{publish_sound_glyph_frame, retain_sound_glyph_frames, SoundGlyphFrame};
        let key = "retained-resource-test:glyph";
        let mut glyph = node(80350, "sound-glyph", rect(0.0, 0.0, 5.0, 5.0), vec![]);
        glyph.props.insert("source".into(), Value::String(key.into()));
        let root = node(80340, "hstack", rect(0.0, 0.0, 40.0, 20.0), vec![panel(80360, 0.0), glyph]);
        let mut cache = RetainedScene::default();
        cache.prepare(&root, 1, 1, &[], viewport(), root.rect);
        publish_sound_glyph_frame(key, SoundGlyphFrame {
            revision: 1, cols: 1, rows: 1, substrate: vec![1], pieces: vec![], anchor: false, incompatible: false,
        });
        let published = cache.prepare(&root, 1, 1, &[], viewport(), root.rect);
        assert_eq!(published.rebuilt_nodes, 1);
        assert_eq!(published.paint_reasons.resource, 1);
        assert_eq!(published.paint_reasons.shared_context, 0);
        assert!(published.runs.iter().any(|run| run.widget_id == 80350));
        retain_sound_glyph_frames("retained-resource-test:", &Default::default());
        let removed = cache.prepare(&root, 1, 1, &[], viewport(), root.rect);
        assert_eq!(removed.rebuilt_nodes, 1);
        assert!(!removed.runs.iter().any(|run| run.widget_id == 80350));
        clear_overlay();
        let unchanged = cache.prepare(&root, 1, 1, &[], viewport(), root.rect);
        assert_eq!(unchanged.rebuilt_nodes, 0, "clearing an empty overlay must not invalidate paint");
    }

    #[test]
    fn reactive_paint_consumes_the_compared_snapshot_even_if_live_slot_changes() {
        let slot = std::sync::Arc::new(AtomicU64::new(0.25f64.to_bits()));
        let mut knob = node(80380, "knob", rect(0.0, 0.0, 5.0, 5.0), vec![]);
        knob.props.insert("value".into(), Value::ReactiveRef {
            namespace: "TEST".into(), field: "value".into(), index: None,
            kind: crate::vm::BindingKind::Float, slot: slot.clone(),
        });
        let observed = PaintInputs::capture(&knob).unwrap();
        let expected = build_widget_primitives_for_node(&knob, viewport());
        slot.store(0.75f64.to_bits(), Ordering::Relaxed);
        let frozen = observed.frozen_layout(&knob).unwrap();
        assert_eq!(get_f32_prop(&frozen.props, "value", 0.0), 0.25);
        assert!(build_widget_primitives_for_node(&frozen, viewport()) == expected);
        assert!(observed != PaintInputs::capture(&knob).unwrap());
        slot.store(0.25f64.to_bits(), Ordering::Relaxed);
        assert!(observed == PaintInputs::capture(&knob).unwrap());
    }

    #[test]
    fn widget_revision_does_not_repaint_an_unrelated_scene() {
        let root = panel(80310, 0.0);
        let mut cache = RetainedScene::default();
        cache.prepare(&root, 1, 1, &[], viewport(), rect(0.0, 0.0, 40.0, 20.0));
        bump_widget_state_revision(80399);
        let next = cache.prepare(&root, 1, 1, &[], viewport(), rect(0.0, 0.0, 40.0, 20.0));
        assert_eq!(next.rebuilt_nodes, 0);
        bump_widget_state_revision(80311);
        let next = cache.prepare(&root, 1, 1, &[], viewport(), rect(0.0, 0.0, 40.0, 20.0));
        assert_eq!(next.rebuilt_nodes, 1);
    }

    #[test]
    fn nested_scroll_moves_runs_without_changing_child_geometry() {
        let mut root = node(80401, "scroll", rect(0.0, 0.0, 40.0, 10.0), vec![panel(80410, 0.0)]);
        root.props.insert("_content_height".into(), Value::Number(100.0));
        let mut cache = RetainedScene::default();
        let first = cache.prepare(&root, 1, 1, &[], viewport(), rect(0.0, 0.0, 40.0, 20.0));
        let first_label = first.runs.iter().find(|run| run.widget_id == 80411).unwrap();
        let mut state = scroll::get_scroll_state(80401);
        state.offset_y = 2.0;
        scroll::set_scroll_state(80401, state);
        let next = cache.prepare(&root, 1, 1, &[80401], viewport(), rect(0.0, 0.0, 40.0, 20.0));
        let next_label = next.runs.iter().find(|run| run.widget_id == 80411).unwrap();
        assert!(Rc::ptr_eq(&first_label.primitives, &next_label.primitives));
        assert_eq!(next_label.translation, [0.0, -2.0]);
    }
    #[test]
    fn nested_clips_cull_in_their_own_content_coordinates() {
        fn move_down(node: &mut LayoutNode, rows: f32) {
            node.rect.row += rows;
            for child in &mut node.children { move_down(child, rows); }
        }
        let mut lower = panel(80520, 0.0);
        move_down(&mut lower, 20.0);
        let mut inner = node(80502, "scroll", rect(0.0, 0.0, 40.0, 40.0),
            vec![panel(80510, 0.0), lower]);
        inner.props.insert("_content_height".into(), Value::Number(100.0));
        let mut root = node(80501, "scroll", rect(0.0, 0.0, 40.0, 10.0), vec![inner]);
        root.props.insert("_content_height".into(), Value::Number(100.0));
        let mut cache = RetainedScene::default();
        let visible = rect(0.0, 0.0, 40.0, 20.0);
        let first = cache.prepare(&root, 1, 1, &[], viewport(), visible);
        assert!(!first.runs.iter().any(|run| run.widget_id == 80521));
        for (id, offset) in [(80501, 15.0), (80502, 3.0)] {
            let mut state = scroll::get_scroll_state(id);
            state.offset_y = offset;
            scroll::set_scroll_state(id, state);
        }
        let moved = cache.prepare(&root, 1, 1, &[80501, 80502], viewport(), visible);
        let lower = moved.runs.iter().find(|run| run.widget_id == 80521).unwrap();
        assert_eq!(lower.translation, [0.0, -18.0]);
        assert!(!moved.runs.iter().any(|run| run.widget_id == 80511));
        let primitives = moved.flatten(viewport());
        assert_eq!(primitives.iter().filter(|p| matches!(p, GpuPrimitive::PushClipRect(_))).count(),
            primitives.iter().filter(|p| matches!(p, GpuPrimitive::PopClipRect)).count());
    }

    #[test]
    fn offscreen_reactive_control_reads_latest_value_when_revealed() {
        use std::sync::Arc;
        let slot = Arc::new(AtomicU64::new(0.25_f64.to_bits()));
        let mut root = panel(80610, 100.0);
        root.children[0].widget_type = "knob".into();
        root.children[0].props.insert("value".into(), Value::ReactiveRef {
            namespace: "TEST".into(), field: "value".into(), index: None,
            kind: crate::vm::BindingKind::Float, slot: Arc::clone(&slot),
        });
        let mut cache = RetainedScene::default();
        cache.prepare(&root, 1, 1, &[], viewport(), rect(100.0, 0.0, 40.0, 20.0));
        slot.store(0.75_f64.to_bits(), Ordering::Release);
        cache.prepare(&root, 1, 2, &[80611], viewport(), rect(0.0, 0.0, 40.0, 20.0));
        let shown = cache.prepare(&root, 1, 2, &[], viewport(), rect(100.0, 0.0, 40.0, 20.0));
        assert!(shown.flatten(viewport()).iter().any(|primitive| matches!(primitive,
            GpuPrimitive::WidgetInstance { instance, .. } if (instance.value_t - 0.75).abs() < 0.001)));
    }

    #[test]
    fn hover_focus_and_shared_state_have_explicit_invalidation() {
        let mut root = panel(80710, 0.0);
        root.children[0].focusable = true;
        let visible = rect(0.0, 0.0, 40.0, 20.0);
        let mut cache = RetainedScene::default();
        cache.prepare(&root, 1, 1, &[], viewport(), visible);
        sdf_widget::set_sdf_hit_state(80710, sdf_widget::SdfHitState { hit_region: 0, hit_pressed: false });
        let hover = cache.prepare(&root, 1, 1, &[], viewport(), visible);
        assert_eq!(hover.rebuilt_nodes, 2, "inherited hover reaches child painters");
        let mut vp = viewport();
        vp.focused_widget_id = Some(80711);
        assert_eq!(cache.prepare(&root, 1, 1, &[], vp, visible).rebuilt_nodes, 1);
        bump_widget_state_generation();
        assert_eq!(cache.prepare(&root, 1, 1, &[], vp, visible).rebuilt_nodes, 2);
        theme::set_current(theme::default_theme());
        assert_eq!(cache.prepare(&root, 1, 1, &[], vp, visible).rebuilt_nodes, 2);
        vp.vp_w = 800.0;
        assert_eq!(cache.prepare(&root, 1, 1, &[], vp, visible).rebuilt_nodes, 2);
    }

    #[test]
    fn overlay_owners_are_visited_outside_the_normal_viewport() {
        let root = panel(80810, 100.0);
        let mut cache = RetainedScene::default();
        set_overlay(80811, rect(1.0, 1.0, 10.0, 10.0));
        let scene = cache.prepare(&root, 1, 1, &[], viewport(), rect(0.0, 0.0, 40.0, 20.0));
        assert!(scene.runs.iter().any(|run| run.widget_id == 80811));
        clear_overlay();
    }

    #[test]
    fn open_overlay_repaints_only_its_owner() {
        let root = node(80850, "hstack", rect(0.0, 0.0, 40.0, 20.0),
            vec![panel(80860, 0.0), panel(80870, 20.0)]);
        let visible = rect(0.0, 0.0, 40.0, 20.0);
        let mut cache = RetainedScene::default();
        set_overlay(80861, rect(1.0, 1.0, 10.0, 10.0));
        let first = cache.prepare(&root, 1, 1, &[], viewport(), visible);
        let bystander = first.runs.iter().find(|run| run.widget_id == 80871).unwrap().primitives.clone();
        for _ in 0..2 {
            let frame = cache.prepare(&root, 1, 1, &[], viewport(), visible);
            assert_eq!(frame.rebuilt_nodes, 1, "only the overlay owner repaints");
            assert_eq!(frame.paint_reasons.overlay, 1);
            assert_eq!(frame.visited_nodes, 3, "root, owner's panel, owner");
            let run = frame.runs.iter().find(|run| run.widget_id == 80871).unwrap();
            assert!(Rc::ptr_eq(&bystander, &run.primitives), "bystander paint is retained");
            assert!(frame.runs.iter().any(|run| run.widget_id == 80861));
        }
        clear_overlay();
        let closed = cache.prepare(&root, 1, 1, &[], viewport(), visible);
        assert!(closed.runs.iter().any(|run| run.widget_id == 80871));
    }

    #[test]
    fn paint_bounds_include_shadows_and_hover_growth() {
        sdf_widget::register_sdf_widget(sdf_widget::SdfWidgetDef {
            name: "retained-shadow".into(), shader_source: String::new(),
            sdf_expr: crate::parser::Expression::Number(0.0), state_uniforms: vec![],
            state: Default::default(), region_count: 0, width: 1.0, height: 1.0,
            paint_margin: 2.0, animates: false, arrays: Vec::new(),
        });
        let shadow = node(80901, "retained-shadow", rect(41.0, 0.0, 2.0, 2.0), vec![]);
        let scene = RetainedScene::default().prepare(&shadow, 1, 1, &[], viewport(), rect(0.0, 0.0, 40.0, 20.0));
        assert!(!scene.runs.is_empty(), "shadow overlaps the viewport");
        let mut growing = panel(80910, 41.0);
        growing.props.insert("background".into(), Value::String("retained-shadow".into()));
        let value = |v| Rc::new(std::cell::RefCell::new(v));
        growing.props.insert("style".into(), Value::Map(HashMap::from([
            ("hover".into(), value(Value::Map(HashMap::from([("scale".into(), value(Value::Number(2.0)))])))),
        ])));
        let scene = RetainedScene::default().prepare(&growing, 1, 1, &[], viewport(), rect(0.0, 0.0, 40.0, 20.0));
        assert!(scene.runs.iter().any(|run| run.widget_id == 80910),
            "the growing background remains drawable even when its child clip is offscreen");
    }

    #[test]
    fn clipped_box_keeps_its_background_over_overflowing_content() {
        sdf_widget::register_sdf_widget(sdf_widget::SdfWidgetDef {
            name: "retained-expanded-background".into(), shader_source: String::new(),
            sdf_expr: crate::parser::Expression::Number(0.0), state_uniforms: vec![],
            state: Default::default(), region_count: 0, width: 1.0, height: 1.0,
            paint_margin: 0.0, animates: false, arrays: Vec::new(),
        });
        let mut root = node(81001, "box", rect(0.0, 0.0, 20.0, 2.0), vec![
            node(81002, "label", rect(1.0, 8.0, 18.0, 2.0), vec![]),
        ]);
        root.props.insert("background".into(), Value::String("retained-expanded-background".into()));
        let frame = RetainedScene::default().prepare(&root, 1, 1, &[], viewport(), rect(0.0, 8.0, 40.0, 10.0));
        assert!(frame.runs.iter().any(|run| run.widget_id == 81001),
            "the background extends below the measured box even though children remain clipped");
        assert!(!frame.runs.iter().any(|run| run.widget_id == 81002),
            "an empty ancestor clip excludes even painters without a known bound");
        assert!(frame.flatten(viewport()).iter().any(|primitive| matches!(primitive,
            GpuPrimitive::WidgetInstance { widget_type, .. } if widget_type == "retained-expanded-background")));
    }

    #[test]
    fn a_widget_theme_slot_paints_box_backgrounds_with_the_widget() {
        sdf_widget::register_sdf_widget(sdf_widget::SdfWidgetDef {
            name: "retained-themed-cell".into(), shader_source: String::new(),
            sdf_expr: crate::parser::Expression::Number(0.0), state_uniforms: vec![],
            state: Default::default(), region_count: 0, width: 1.0, height: 1.0,
            paint_margin: 0.0, animates: false, arrays: Vec::new(),
        });
        let value = |v| Rc::new(std::cell::RefCell::new(v));
        let set_slot = |slot_value: Value| {
            crate::theme::sync_from_value(&Value::Map(HashMap::from([(
                "instrument-group-selected-bg".to_string(),
                value(slot_value),
            )])));
        };
        let restore = crate::theme::current();
        let mut root = node(81101, "box", rect(0.0, 0.0, 20.0, 4.0), vec![]);
        root.props.insert(
            "background-color".into(),
            Value::Keyword("instrument-group-selected-bg".into()),
        );
        let painted_widget = |root: &LayoutNode| {
            RetainedScene::default()
                .prepare(root, 1, 1, &[], viewport(), rect(0.0, 0.0, 40.0, 20.0))
                .flatten(viewport())
                .iter()
                .any(|primitive| matches!(primitive,
                    GpuPrimitive::WidgetInstance { widget_type, .. }
                        if widget_type == "retained-themed-cell"))
        };

        set_slot(Value::List(vec![
            value(Value::Keyword("widget".into())),
            value(Value::String("retained-themed-cell".into())),
        ]));
        assert!(painted_widget(&root), "the slot's widget paints the box background");

        set_slot(Value::List(vec![
            value(Value::Number(0.2)), value(Value::Number(0.2)), value(Value::Number(0.2)),
        ]));
        assert!(!painted_widget(&root), "a color slot paints flat again");
        crate::theme::set_current(restore);
    }

    #[test]
    fn a_containers_faces_repaint_a_theme_slot_only_inside_it() {
        sdf_widget::register_sdf_widget(sdf_widget::SdfWidgetDef {
            name: "retained-scoped-well".into(), shader_source: String::new(),
            sdf_expr: crate::parser::Expression::Number(0.0), state_uniforms: vec![],
            state: Default::default(), region_count: 0, width: 1.0, height: 1.0,
            paint_margin: 0.0, animates: false, arrays: Vec::new(),
        });
        let well = |id, x| {
            let mut well = node(id, "box", rect(x, 0.0, 10.0, 4.0), vec![]);
            well.props.insert("background-color".into(), Value::Keyword("mixer-control-bg".into()));
            well
        };
        let faces = sdf_widget::faces_with(None, &Value::Map(HashMap::from([(
            "mixer-control-bg".to_string(),
            Rc::new(std::cell::RefCell::new(Value::String("retained-scoped-well".into()))),
        )])));
        let mut inside = well(81202, 0.0);
        inside.props.insert(sdf_widget::INHERITED_FACES_PROP.into(), faces.unwrap());
        let root = node(81201, "hstack", rect(0.0, 0.0, 20.0, 4.0), vec![inside, well(81203, 10.0)]);

        let frame = RetainedScene::default().prepare(&root, 1, 1, &[], viewport(), rect(0.0, 0.0, 40.0, 20.0));
        let painted = |id| frame.runs.iter().find(|run| run.widget_id == id).unwrap().primitives.iter()
            .any(|primitive| matches!(primitive,
                GpuPrimitive::WidgetInstance { widget_type, .. } if widget_type == "retained-scoped-well"));
        assert!(painted(81202), "the slot paints with the widget under the container's :faces");
        assert!(!painted(81203), "the same slot elsewhere keeps its theme colour");
    }

    #[test]
    fn dirty_control_refreshes_only_its_ancestor_bounds() {
        let mut root = node(82000, "hstack", rect(0.0, 0.0, 3000.0, 10.0),
            (0..100).map(|i| panel(82010 + i * 10, i as f32 * 30.0)).collect());
        let visible = rect(0.0, 0.0, 40.0, 20.0);
        let mut cache = RetainedScene::default();
        let first = cache.prepare(&root, 1, 1, &[], viewport(), visible);
        let bystander = first.runs.iter().find(|run| run.widget_id == 82021).unwrap();
        root.children[0].children[0].props.insert("text".into(), Value::String("updated".into()));
        let changed = cache.prepare(&root, 1, 2, &[82011], viewport(), visible);
        assert_eq!(changed.reindexed_nodes, 0);
        assert_eq!(changed.bounds_refreshed_nodes, 3, "one control, its box, and the root");
        assert_eq!(changed.rebuilt_nodes, 1);
        let unchanged = changed.runs.iter().find(|run| run.widget_id == 82021).unwrap();
        assert!(Rc::ptr_eq(&bystander.primitives, &unchanged.primitives));
        assert!(changed.flatten(viewport()).iter().any(|primitive| matches!(primitive,
            GpuPrimitive::ProportionalText(text) if text.text == "updated")));
        // A content update may also replace/reorder nodes at the same measured
        // positions. Validate topology before using retained index paths.
        root.children.swap(0, 1);
        let reordered = cache.prepare(&root, 1, 3, &[82000], viewport(), visible);
        assert_eq!(reordered.reindexed_nodes, 201);
        assert!(reordered.runs.iter().any(|run| run.widget_id == 82011));
    }

    #[test]
    fn dirty_parent_preserves_unchanged_descendants_across_layout_allocations() {
        let mut root = node(83000, "vstack", rect(0.0, 0.0, 40.0, 20.0),
            (0..96).map(|i| {
                let mut knob = node(83001 + i, "knob", rect(0.0, 0.0, 4.0, 4.0), vec![]);
                knob.props.insert("value".into(), Value::Number(0.25));
                knob.props.insert("on-change".into(), Value::Closure(1, vec![]));
                knob
            }).collect());
        let mut cache = RetainedScene::default();
        let first = cache.prepare(&root, 1, 1, &[], viewport(), root.rect);
        root = root.clone();
        root.children[42].props.insert("value".into(), Value::Number(0.75));
        for child in &mut root.children {
            child.props.insert("on-change".into(), Value::Closure(2, vec![]));
        }
        let changed = cache.prepare(&root, 1, 2, &[83000], viewport(), root.rect);
        assert_eq!(changed.reindexed_nodes, 0);
        assert_eq!(changed.rebuilt_nodes, 2, "root and the single changed control");
        assert_eq!(changed.reused_nodes, 95);
        for (old, new) in first.runs.iter().zip(&changed.runs) {
            if old.widget_id == 83043 {
                assert_ne!(old.revision, new.revision);
            } else {
                assert_eq!(old.revision, new.revision);
                assert!(Rc::ptr_eq(&old.primitives, &new.primitives));
            }
        }
    }

    #[test]
    fn changed_inputs_with_identical_output_keep_paint_revision() {
        let mut root = node(84001, "knob", rect(0.0, 0.0, 4.0, 4.0), vec![]);
        root.props.insert("value".into(), Value::Number(1.1));
        let mut cache = RetainedScene::default();
        let first = cache.prepare(&root, 1, 1, &[], viewport(), root.rect);
        root.props.insert("value".into(), Value::Number(1.2));
        let changed = cache.prepare(&root, 1, 2, &[84001], viewport(), root.rect);
        assert_eq!(changed.rebuilt_nodes, 1, "changed input is painted before comparing output");
        assert_eq!(first.runs[0].revision, changed.runs[0].revision, "both values clamp to one");
        assert!(Rc::ptr_eq(&first.runs[0].primitives, &changed.runs[0].primitives));
        assert_eq!(cache.prepare(&root, 1, 3, &[84001], viewport(), root.rect).rebuilt_nodes, 0);
        root.props.insert("opaque-paint-input".into(), Value::Closure(0, vec![]));
        assert_eq!(cache.prepare(&root, 1, 4, &[84001], viewport(), root.rect).rebuilt_nodes, 1);
        let opaque = cache.prepare(&root, 1, 5, &[84001], viewport(), root.rect);
        assert_eq!(opaque.rebuilt_nodes, 1, "unobservable props never take the input shortcut");
        assert_eq!(first.runs[0].revision, opaque.runs[0].revision);
    }

    #[test]
    fn dirty_parent_observes_reactive_values_and_mutated_list_cells() {
        use std::cell::RefCell;
        let slot = std::sync::Arc::new(AtomicU64::new(0.25f64.to_bits()));
        let value = Rc::new(RefCell::new(Value::ReactiveRef {
            namespace: "SEQ".into(), field: "paint-test".into(), index: None,
            kind: crate::vm::BindingKind::Float, slot: slot.clone(),
        }));
        let mut graph = node(85001, "linegraph", rect(0.0, 0.0, 20.0, 10.0), vec![]);
        graph.props.insert("values".into(), Value::List(vec![
            Rc::new(RefCell::new(Value::Number(0.0))), value.clone(),
            Rc::new(RefCell::new(Value::Number(1.0))),
        ]));
        let root = node(85000, "vstack", graph.rect, vec![graph]);
        let mut cache = RetainedScene::default();
        let first = cache.prepare(&root, 1, 1, &[], viewport(), root.rect);
        let unchanged = cache.prepare(&root, 1, 2, &[85000], viewport(), root.rect);
        assert_eq!(unchanged.rebuilt_nodes, 1, "unchanged frozen inputs skip the linegraph painter");
        assert_eq!(first.runs[0].revision, unchanged.runs[0].revision);
        slot.store(0.75f64.to_bits(), Ordering::Relaxed);
        let reactive = cache.prepare(&root, 1, 3, &[85000], viewport(), root.rect);
        assert_ne!(first.runs[0].revision, reactive.runs[0].revision);
        *value.borrow_mut() = Value::Number(0.5);
        let mutated = cache.prepare(&root, 1, 4, &[85000], viewport(), root.rect);
        assert_ne!(reactive.runs[0].revision, mutated.runs[0].revision);
        let reference = RetainedScene::default().prepare(&root, 1, 4, &[], viewport(), root.rect);
        assert!(mutated.flatten(viewport()) == reference.flatten(viewport()));
    }

    #[test]
    fn scrolling_preserves_clip_run_while_updating_scrollbar() {
        let mut root = node(86001, "scroll", rect(0.0, 0.0, 40.0, 10.0), vec![panel(86010, 0.0)]);
        root.props.insert("_content_height".into(), Value::Number(100.0));
        let mut cache = RetainedScene::default();
        let first = cache.prepare(&root, 1, 1, &[], viewport(), root.rect);
        let mut state = scroll::get_scroll_state(86001);
        state.offset_y = 2.0;
        scroll::set_scroll_state(86001, state);
        let changed = cache.prepare(&root, 1, 1, &[86001], viewport(), root.rect);
        for ordinal in [0, 1] {
            let old = first.runs.iter().find(|run| run.widget_id == 86001 && run.ordinal == ordinal).unwrap();
            let new = changed.runs.iter().find(|run| run.widget_id == 86001 && run.ordinal == ordinal).unwrap();
            assert_eq!(old.revision == new.revision, ordinal == 0);
            assert_eq!(Rc::ptr_eq(&old.primitives, &new.primitives), ordinal == 0);
        }
    }

    #[test]
    fn animation_bypasses_input_reuse_and_frame_time_is_not_paint() {
        sdf_widget::register_sdf_widget(sdf_widget::SdfWidgetDef {
            name: "retained-animated-paint".into(), shader_source: String::new(),
            sdf_expr: crate::parser::Expression::Number(0.0), state_uniforms: vec![],
            state: Default::default(), region_count: 0, width: 1.0, height: 1.0,
            paint_margin: 0.0, animates: true, arrays: Vec::new(),
        });
        let mut root = node(87001, "box", rect(0.0, 0.0, 10.0, 10.0), vec![]);
        root.props.insert("background".into(), Value::String("retained-animated-paint".into()));
        let mut cache = RetainedScene::default();
        let first = cache.prepare(&root, 1, 1, &[], viewport(), root.rect);
        let vp = WidgetViewport { time_seconds: 10.0, ..viewport() };
        let advanced = cache.prepare(&root, 1, 1, &[], vp, root.rect);
        assert_eq!(advanced.rebuilt_nodes, 1, "animation must still invoke its painter");
        assert_eq!(first.runs[0].revision, advanced.runs[0].revision);
        assert!(advanced.flatten(vp).iter().any(|primitive| matches!(primitive,
            GpuPrimitive::WidgetInstance { instance, .. } if instance.itime == 10.0)));
    }

    #[test]
    fn dirty_paint_observes_mutation_inside_shared_style_maps() {
        use std::cell::RefCell;
        sdf_widget::register_sdf_widget(sdf_widget::SdfWidgetDef {
            name: "retained-mutable-style".into(), shader_source: String::new(),
            sdf_expr: crate::parser::Expression::Number(0.0), state_uniforms: vec![],
            state: Default::default(), region_count: 0, width: 1.0, height: 1.0,
            paint_margin: 0.0, animates: false, arrays: Vec::new(),
        });
        let brightness = Rc::new(RefCell::new(Value::Number(1.0)));
        let mut root = node(88001, "box", rect(0.0, 0.0, 10.0, 10.0), vec![]);
        root.props.insert("background".into(), Value::String("retained-mutable-style".into()));
        root.props.insert("style".into(), Value::Map(HashMap::from([
            ("hover".into(), Rc::new(RefCell::new(Value::Map(HashMap::from([
                ("brightness".into(), brightness.clone()),
            ]))))),
        ])));
        sdf_widget::set_sdf_hit_state(88001, sdf_widget::SdfHitState { hit_region: 0, hit_pressed: false });
        let mut cache = RetainedScene::default();
        let first = cache.prepare(&root, 1, 1, &[], viewport(), root.rect);
        assert_eq!(cache.prepare(&root, 1, 2, &[88001], viewport(), root.rect).rebuilt_nodes, 0);
        *brightness.borrow_mut() = Value::Number(2.0);
        let changed = cache.prepare(&root, 1, 3, &[88001], viewport(), root.rect);
        assert_eq!(changed.rebuilt_nodes, 1);
        assert_ne!(first.runs[0].revision, changed.runs[0].revision);
        let reference = RetainedScene::default().prepare(&root, 1, 3, &[], viewport(), root.rect);
        assert!(changed.flatten(viewport()) == reference.flatten(viewport()));
        root.props.remove("style");
        let removed = cache.prepare(&root, 1, 4, &[88001], viewport(), root.rect);
        assert!(removed.flatten(viewport()) == first.flatten(viewport()));
    }

    #[test]
    fn opaque_or_cyclic_props_decline_input_reuse_without_losing_output_reuse() {
        use std::cell::RefCell;
        let cycle = Rc::new(RefCell::new(Value::Nil));
        *cycle.borrow_mut() = Value::List(vec![cycle.clone()]);
        let mut root = node(89001, "button", rect(0.0, 0.0, 10.0, 2.0), vec![]);
        root.props.insert("opaque".into(), Value::List(vec![cycle.clone()]));
        let mut cache = RetainedScene::default();
        let first = cache.prepare(&root, 1, 1, &[], viewport(), root.rect);
        let vp = WidgetViewport { time_seconds: 10.0, ..viewport() };
        let unchanged = cache.prepare(&root, 1, 2, &[89001], vp, root.rect);
        assert_eq!(unchanged.rebuilt_nodes, 1);
        assert_eq!(first.runs[0].revision, unchanged.runs[0].revision);
        assert!(Rc::ptr_eq(&first.runs[0].primitives, &unchanged.runs[0].primitives));
        *cycle.borrow_mut() = Value::Nil;
    }

    #[test]
    fn wavetable_paint_tracks_immutable_bank_identity_and_revision() {
        let mut wave = GpuWavetablePrimitive {
            rect: rect(0.0, 0.0, 10.0, 10.0), bank_key: "paint-test".into(),
            data: std::sync::Arc::new(vec![0.0, f32::NAN, 1.0]), data_revision: 1,
            frame_len: 3, set_base: 0, waves_in_set: 1, wave_pos: 0.0,
            warp: 0.0, fold: 0.0, domain: 0,
            selected_color: Color::rgb(1.0, 1.0, 1.0),
            inactive_color: Color::rgb(0.5, 0.5, 0.5), bg_color: Color::rgb(0.0, 0.0, 0.0),
        };
        let mut paint = Rc::new(Vec::new());
        let mut revision = 0;
        retain_paint(&mut paint, &mut revision, vec![GpuPrimitive::Wavetable(wave.clone())]);
        let first = revision;
        retain_paint(&mut paint, &mut revision, vec![GpuPrimitive::Wavetable(wave.clone())]);
        assert_eq!(revision, first, "bank samples are not scanned, even when they contain NaN");
        wave.data_revision += 1;
        retain_paint(&mut paint, &mut revision, vec![GpuPrimitive::Wavetable(wave.clone())]);
        assert_ne!(revision, first);
        let revised = revision;
        std::sync::Arc::make_mut(&mut wave.data)[0] = 0.5;
        retain_paint(&mut paint, &mut revision, vec![GpuPrimitive::Wavetable(wave)]);
        assert_ne!(revision, revised, "copy-on-write bank replacement changes the paint");
    }

    #[test]
    fn opening_context_menu_preserves_retained_scene_of_siblings() {
        let sibling_a = node(91001, "box", rect(0.0, 0.0, 10.0, 10.0), vec![]);
        let sibling_b = node(91002, "box", rect(10.0, 0.0, 10.0, 10.0), vec![]);
        let mut closed_menu = node(91003, "context-menu", rect(0.0, 0.0, 0.0, 0.0), vec![]);
        closed_menu.props.insert("is-open".into(), Value::Bool(false));
        let closed_root = node(
            91000,
            "h-stack",
            rect(0.0, 0.0, 20.0, 10.0),
            vec![sibling_a.clone(), sibling_b.clone(), closed_menu],
        );

        let mut cache = RetainedScene::default();
        let first = cache.prepare(&closed_root, 1, 1, &[], viewport(), closed_root.rect);
        assert_eq!(first.reindexed_nodes, 4);

        // Open the context-menu with two menu items: same layout_revision,
        // dirty_ids contains the context-menu root. Sibling boxes must neither
        // reindex nor repaint.
        let mut item1 = node(91004, "menu-item", rect(2.0, 2.0, 8.0, 1.0), vec![]);
        item1.props.insert("label".into(), Value::String("Clips".into()));
        let mut item2 = node(91005, "menu-item", rect(2.0, 3.0, 8.0, 1.0), vec![]);
        item2.props.insert("label".into(), Value::String("Devices".into()));
        let mut open_menu = node(91003, "context-menu", rect(0.0, 0.0, 0.0, 0.0), vec![item1, item2]);
        open_menu.props.insert("is-open".into(), Value::Bool(true));
        open_menu.props.insert("anchor-col".into(), Value::Number(2.0));
        open_menu.props.insert("anchor-row".into(), Value::Number(2.0));
        open_menu.props.extend(modal::injected_layout_props(
            rect(0.0, 0.0, 20.0, 10.0),
            rect(2.0, 2.0, 8.0, 2.0),
        ));
        let open_root = node(
            91000,
            "h-stack",
            rect(0.0, 0.0, 20.0, 10.0),
            vec![sibling_a, sibling_b, open_menu],
        );

        let opened = cache.prepare(&open_root, 1, 2, &[91003], viewport(), open_root.rect);
        assert_eq!(opened.reindexed_nodes, 0, "opening context-menu must not reindex tile");
        assert_eq!(opened.rebuilt_nodes, 0, "opening context-menu must not repaint sibling widgets");
        assert!(!opened.overlay.is_empty(), "open context-menu must emit overlay primitives");

        let closed_again = cache.prepare(&closed_root, 1, 3, &[91003], viewport(), closed_root.rect);
        assert_eq!(closed_again.reindexed_nodes, 0, "closing context-menu must not reindex tile");
        assert_eq!(closed_again.rebuilt_nodes, 0, "closing context-menu must not repaint sibling widgets");
        assert!(closed_again.overlay.is_empty(), "closed context-menu must emit no overlay primitives");
    }

}
