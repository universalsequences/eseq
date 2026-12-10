//! Offscreen preview capture planner and native tile-scroll bridge for `Editor`.
//!
//! Keeps hidden buffers asleep (`hidden_effect_buffer_names`), flushes them
//! one-shot only when a visible `(preview ...)` widget requests a stale target,
//! enforces per-frame capture budgets and recursion guards, and publishes live
//! native tile scroll metrics so `:show-viewport` / `:interactive-scroll`
//! previews run at 120fps without Lisp re-evaluation.

use std::collections::HashMap;
use std::sync::Arc;

use super::*;
use crate::backend::{TileFrame, TiledRenderFrame};
use crate::layout::{LayoutNode, Rect};
use crate::ui::offscreen_surface::{
    self, DEFAULT_UNMOUNTED_LAYOUT_CELLS, MAX_SURFACE_CAPTURES_PER_FRAME, OffscreenSurfaceJob,
    PreviewCaptureGuard, SURFACE_MAX_DIMENSION_PX, SurfaceCaptureRequest, SurfaceExtent,
    SurfaceKey, SurfaceRefresh, SurfaceStamp, SurfaceTarget, SurfaceViewportMetrics,
    cells_to_tenths, compute_surface_pixel_sizes,
};
use crate::widget_render::preview;

/// Synthetic tile-id base for offscreen preview frames, disjoint from real
/// `Editor` tile IDs so backend `retained_widget_scenes` can never collide.
const OFFSCREEN_TILE_ID_BASE: TileId = 0x8000_0000;

/// Maximum rows rendered for a text-only buffer in `:extent :content` mode so
/// huge files cannot allocate an unbounded cell grid in one pass.
const MAX_TEXT_CONTENT_PREVIEW_ROWS: usize = 200;

#[derive(Default)]
pub(super) struct OffscreenSurfacePlanner {
    /// Most recent stamp planned & sent to the GPU backend per surface key.
    last_stamps: HashMap<SurfaceKey, SurfaceStamp>,
    /// Last-known mounted tile viewport size `[cols, rows]` per buffer name.
    last_tile_sizes: HashMap<String, [f32; 2]>,
    /// Last published live tile metrics per buffer name (used to detect scroll
    /// or viewport changes and bump only watching `:show-viewport` previews).
    last_published_metrics: HashMap<String, SurfaceViewportMetrics>,
    /// Scratch layouts cached per `(SurfaceKey, widget_tree_revision)` so repeat
    /// captures with unchanged trees don't re-run layout unnecessarily.
    scratch_layouts: HashMap<SurfaceKey, (u64, u64, Arc<LayoutNode>)>,
    /// Active targets currently being built on the call stack (recursion guard).
    active_capture_stack: Vec<SurfaceTarget>,
    /// Monotonic counter for synthetic offscreen tile IDs.
    next_offscreen_tile_id: u32,
}

impl OffscreenSurfacePlanner {
    fn alloc_offscreen_tile_id(&mut self) -> TileId {
        let id = OFFSCREEN_TILE_ID_BASE | (self.next_offscreen_tile_id & 0x7FFF_FFFF);
        self.next_offscreen_tile_id = self.next_offscreen_tile_id.wrapping_add(1);
        id
    }

    pub(super) fn invalidate_all(&mut self) {
        self.last_stamps.clear();
        self.scratch_layouts.clear();
    }
}

fn collect_preview_requests_from_layout(
    node: &LayoutNode,
    cell_px: [f32; 2],
    active_stack: &[SurfaceTarget],
    out: &mut Vec<SurfaceCaptureRequest>,
) {
    if node.widget_type == "preview"
        && node.rect.width > 0.0
        && node.rect.height > 0.0
        && let Some(key) = preview::preview_surface_key(&node.props)
        && !active_stack.contains(&key.target)
    {
        out.push(SurfaceCaptureRequest {
            widget_id: node.widget_id,
            key,
            refresh: preview::preview_refresh_mode(&node.props),
            user_revision: preview::preview_user_revision(&node.props),
            display_px: [
                (node.rect.width * cell_px[0]).max(1.0),
                (node.rect.height * cell_px[1]).max(1.0),
            ],
        });
    }
    for child in &node.children {
        collect_preview_requests_from_layout(child, cell_px, active_stack, out);
    }
}

fn layout_contains_preview_key(node: &LayoutNode, key: &SurfaceKey) -> bool {
    if node.widget_type == "preview"
        && preview::preview_surface_key(&node.props).as_ref() == Some(key)
    {
        return true;
    }
    node.children
        .iter()
        .any(|child| layout_contains_preview_key(child, key))
}

fn collect_viewport_watcher_widget_ids(
    node: &LayoutNode,
    target_buffer: &str,
    out: &mut Vec<u64>,
) {
    if node.widget_type == "preview"
        && preview::preview_shows_viewport(&node.props)
        && let Some(key) = preview::preview_surface_key(&node.props)
        && key.target.buffer_name() == Some(target_buffer)
    {
        out.push(node.widget_id);
    }
    for child in &node.children {
        collect_viewport_watcher_widget_ids(child, target_buffer, out);
    }
}

impl Editor {
    /// Compute live native tile scroll and content metrics for `buffer_name` if
    /// it is currently mounted in a tile.
    pub fn tile_scroll_metrics_for_buffer(&self, buffer_name: &str) -> Option<SurfaceViewportMetrics> {
        let buffer_idx = self.buffers.iter().position(|b| b.name == buffer_name)?;
        let leaf = self.tile_root.find_leaf_by_buffer_idx(buffer_idx)?;
        let tile_id = leaf.id;
        let is_active = tile_id == self.active_tile;

        let layout = if is_active {
            self.runtime
                .current_layout
                .as_deref()
                .or(leaf.cached_layout.as_deref())
        } else {
            leaf.cached_layout.as_deref()
        };

        let tile_rect = self.tile_rect(tile_id);
        let viewport_width = if leaf.widget_viewport_width > 0.0 {
            leaf.widget_viewport_width
        } else if is_active && self.runtime.layout_cols_exact() > 0.0 {
            self.runtime.layout_cols_exact()
        } else {
            tile_rect.map_or(0.0, |r| leaf.content_body_rect(r).width)
        };
        let viewport_height = if leaf.widget_viewport_height > 0.0 {
            leaf.widget_viewport_height
        } else if is_active && self.runtime.layout_rows_exact() > 0.0 {
            self.runtime.layout_rows_exact()
        } else {
            tile_rect.map_or(0.0, |r| leaf.content_body_rect(r).height)
        };

        let (content_width, content_height) = if let Some(layout) = layout {
            (
                max_layout_right(layout).max(viewport_width),
                max_layout_bottom(layout).max(viewport_height),
            )
        } else {
            let buf = &self.buffers[buffer_idx];
            let max_line = buf.lines.iter().map(|l| l.chars().count()).max().unwrap_or(0) as f32;
            (
                max_line.max(viewport_width),
                (buf.lines.len() as f32).max(viewport_height),
            )
        };

        Some(SurfaceViewportMetrics {
            mounted: true,
            scroll_left: leaf.widget_scroll_left,
            scroll_top: leaf.widget_scroll_top,
            viewport_width,
            viewport_height,
            content_width,
            content_height,
        })
    }

    /// Programmatically set the native tile scroll offsets of the tile showing
    /// `buffer_name`, clamped to its content bounds. Returns `true` if the
    /// tile existed and was updated (or clamped).
    pub fn set_tile_scroll_by_buffer_name(
        &mut self,
        buffer_name: &str,
        left: Option<f32>,
        top: Option<f32>,
    ) -> bool {
        let Some(metrics) = self.tile_scroll_metrics_for_buffer(buffer_name) else {
            return false;
        };
        let Some(buffer_idx) = self.buffers.iter().position(|b| b.name == buffer_name) else {
            return false;
        };
        let Some(tile_id) = self
            .tile_root
            .find_leaf_by_buffer_idx(buffer_idx)
            .map(|leaf| leaf.id)
        else {
            return false;
        };

        let max_left = metrics.max_scroll_left();
        let max_top = metrics.max_scroll_top();
        let mut changed = false;
        if let Some(leaf) = self.tile_root.find_leaf_mut(tile_id) {
            if let Some(target_left) = left {
                let clamped = target_left.clamp(0.0, max_left);
                if (leaf.widget_scroll_left - clamped).abs() > 1e-4 {
                    leaf.widget_scroll_left = clamped;
                    changed = true;
                }
            }
            if let Some(target_top) = top {
                let clamped = target_top.clamp(0.0, max_top);
                if (leaf.widget_scroll_top - clamped).abs() > 1e-4 {
                    leaf.widget_scroll_top = clamped;
                    changed = true;
                }
            }
            if changed {
                leaf.cached_inactive_frame = None;
            }
        }
        if changed {
            if let Some(updated) = self.tile_scroll_metrics_for_buffer(buffer_name) {
                self.publish_metrics_and_notify_watchers(buffer_name, updated);
            }
            self.mark_needs_redraw();
        }
        changed
    }

    /// Drain any native tile-scroll mutations queued by interactive
    /// `(preview :interactive-scroll true)` scrubbing.
    pub fn drain_pending_preview_scrolls(&mut self) -> bool {
        let pending = offscreen_surface::take_pending_tile_scrolls();
        let mut any = false;
        for req in pending {
            if self.set_tile_scroll_by_buffer_name(&req.buffer_name, req.left, req.top) {
                any = true;
            }
        }
        any
    }

    /// Queue a scroll-group reveal for `buffer_name` to run against its
    /// freshly laid-out widget tree at the end of the next frame build (before
    /// painting). Coalesces repeated requests for the same `(buffer, group)` so
    /// the reveal always uses exact post-resize / post-bank-switch geometry.
    pub fn scroll_group_reveal_keys(
        &mut self,
        buffer_name: String,
        group: String,
        keys: Vec<String>,
    ) {
        if buffer_name.is_empty() || group.is_empty() || keys.is_empty() {
            return;
        }
        let key_set: std::collections::HashSet<String> = keys.into_iter().collect();
        if let Some(existing) = self
            .pending_scroll_group_reveals
            .iter_mut()
            .find(|(b, g, _)| *b == buffer_name && *g == group)
        {
            existing.2 = key_set;
        } else {
            self.pending_scroll_group_reveals
                .push((buffer_name, group, key_set));
        }
        self.mark_needs_redraw();
    }

    /// Apply any deferred scroll-group reveal requests against the freshly built
    /// layouts in `tiles`, before the backend paints the frame.
    pub fn flush_pending_scroll_group_reveals(
        &mut self,
        tiles: &mut [crate::backend::TileFrame],
    ) {
        if self.pending_scroll_group_reveals.is_empty() {
            return;
        }
        let pending = std::mem::take(&mut self.pending_scroll_group_reveals);
        for (buffer_name, group, keys) in pending {
            let Some(tile) = tiles
                .iter_mut()
                .find(|t| t.frame.buffer_name == buffer_name)
            else {
                continue;
            };
            let Some(layout) = tile.frame.widget_layout.as_deref() else {
                continue;
            };
            let h_viewport = self.tile_root.find_leaf(tile.tile_id).and_then(|leaf| {
                let vw = if leaf.widget_viewport_width > 0.0 {
                    leaf.widget_viewport_width
                } else {
                    tile.rect.width as f32
                };
                (vw > 0.0).then_some((leaf.widget_scroll_left, leaf.widget_scroll_left + vw))
            });
            let moved = crate::widget_render::scroll::scroll_group_to_reveal_layout_keys(
                layout,
                &group,
                &keys,
                h_viewport,
            );
            for id in moved {
                if !tile.frame.dirty_widget_ids.contains(&id) {
                    tile.frame.dirty_widget_ids.push(id);
                }
            }
        }
    }

    fn invalidate_preview_layouts_for(&mut self, key: &SurfaceKey, tiles: &[TileFrame]) {
        let mut active_dirty = false;
        let mut inactive_buf_indices: Vec<usize> = Vec::new();
        for tile in tiles {
            let Some(layout) = tile.frame.widget_layout.as_deref() else {
                continue;
            };
            if !layout_contains_preview_key(layout, key) {
                continue;
            }
            if tile.tile_id == self.active_tile {
                active_dirty = true;
            } else if let Some(leaf) = self.tile_root.find_leaf_mut(tile.tile_id) {
                let buf_idx = leaf.buffer_idx;
                leaf.cached_layout = None;
                leaf.cached_layout_widget_tree_revision = 0;
                leaf.layout_frame_viewport = None;
                leaf.dirty_widget_ids.clear();
                leaf.cached_inactive_frame = None;
                if !inactive_buf_indices.contains(&buf_idx) {
                    inactive_buf_indices.push(buf_idx);
                }
            }
        }
        if active_dirty {
            self.runtime.current_layout = None;
        }
        for buf_idx in inactive_buf_indices {
            self.refresh_inactive_tile_layouts_for_buffer(buf_idx);
        }
    }

    fn bump_viewport_watchers(&self, buffer_name: &str) {
        let mut ids = Vec::new();
        if let Some(layout) = self.runtime.current_layout.as_deref() {
            collect_viewport_watcher_widget_ids(layout, buffer_name, &mut ids);
        }
        for tile_id in self.tile_root.leaf_ids() {
            if tile_id == self.active_tile {
                continue;
            }
            if let Some(layout) = self
                .tile_root
                .find_leaf(tile_id)
                .and_then(|leaf| leaf.cached_layout.as_deref())
            {
                collect_viewport_watcher_widget_ids(layout, buffer_name, &mut ids);
            }
        }
        for widget_id in ids {
            crate::widget_render::bump_widget_state_revision(widget_id);
        }
    }

    fn publish_metrics_and_notify_watchers(
        &mut self,
        buffer_name: &str,
        metrics: SurfaceViewportMetrics,
    ) {
        if metrics.viewport_width > 0.5 && metrics.viewport_height > 0.5 {
            self.offscreen_surfaces
                .last_tile_sizes
                .insert(buffer_name.to_string(), [metrics.viewport_width, metrics.viewport_height]);
        }
        let changed = self
            .offscreen_surfaces
            .last_published_metrics
            .get(buffer_name)
            .is_none_or(|prev| *prev != metrics);
        if changed {
            self.offscreen_surfaces
                .last_published_metrics
                .insert(buffer_name.to_string(), metrics);
            offscreen_surface::publish_buffer_metrics(buffer_name, metrics);
            self.bump_viewport_watchers(buffer_name);
        }
    }

    /// Sync live tile viewport & scroll metrics for all mounted tiles into the
    /// shared preview registry (and mark unmounted buffers as `mounted: false`).
    pub(crate) fn sync_live_surface_metrics(&mut self) {
        let mut mounted_names = Vec::new();
        for tile_id in self.tile_root.leaf_ids() {
            let Some(buffer_idx) = self.tile_root.find_leaf(tile_id).map(|l| l.buffer_idx) else {
                continue;
            };
            let Some(name) = self.buffers.get(buffer_idx).map(|b| b.name.clone()) else {
                continue;
            };
            mounted_names.push(name);
        }
        for name in &mounted_names {
            if let Some(metrics) = self.tile_scroll_metrics_for_buffer(name) {
                self.publish_metrics_and_notify_watchers(name, metrics);
            }
        }
        let previously_mounted: Vec<String> = self
            .offscreen_surfaces
            .last_published_metrics
            .iter()
            .filter(|(name, m)| m.mounted && !mounted_names.iter().any(|n| n == *name))
            .map(|(name, _)| name.clone())
            .collect();
        for name in previously_mounted {
            if let Some(mut prev) = self.offscreen_surfaces.last_published_metrics.get(&name).copied() {
                prev.mounted = false;
                self.publish_metrics_and_notify_watchers(&name, prev);
            }
        }
    }

    fn resolve_reference_layout_cells(&self, key: &SurfaceKey, buffer_idx: usize) -> [f32; 2] {
        // 1. Active tile_root
        if let Some(leaf) = self.tile_root.find_leaf_by_buffer_idx(buffer_idx) {
            let w = if leaf.widget_viewport_width > 0.5 {
                leaf.widget_viewport_width
            } else {
                self.tile_rect(leaf.id)
                    .map_or(0.0, |r| leaf.content_body_rect(r).width)
            };
            let h = if leaf.widget_viewport_height > 0.5 {
                leaf.widget_viewport_height
            } else {
                self.tile_rect(leaf.id)
                    .map_or(0.0, |r| leaf.content_body_rect(r).height)
            };
            if w > 0.5 && h > 0.5 {
                return [w, h];
            }
        }
        // 2. Stashed view's tile leaf
        for stored in self.stored_views.values() {
            if let Some(leaf) = stored.content.find_leaf_by_buffer_idx(buffer_idx)
                && leaf.widget_viewport_width > 0.5
                && leaf.widget_viewport_height > 0.5
            {
                return [leaf.widget_viewport_width, leaf.widget_viewport_height];
            }
        }
        // 3. Explicit hint on the preview widget (if both axes provided)
        if let Some([wt, ht]) = key.layout_hint_tenths {
            let hw = wt as f32 / 10.0;
            let hh = ht as f32 / 10.0;
            let fallback = self
                .buffers
                .get(buffer_idx)
                .and_then(|b| self.offscreen_surfaces.last_tile_sizes.get(&b.name).copied())
                .unwrap_or(DEFAULT_UNMOUNTED_LAYOUT_CELLS);
            return [
                if hw > 0.5 { hw } else { fallback[0] },
                if hh > 0.5 { hh } else { fallback[1] },
            ];
        }
        // 4. Last-known mounted tile size
        if let Some(name) = self.buffers.get(buffer_idx).map(|b| b.name.as_str())
            && let Some(last) = self.offscreen_surfaces.last_tile_sizes.get(name).copied()
        {
            return last;
        }
        // 5. Fallback default
        DEFAULT_UNMOUNTED_LAYOUT_CELLS
    }

    fn flush_hidden_buffer_if_dirty(&mut self, buffer_name: &str) {
        if !self.runtime.has_dirty_effect_for_buffer(buffer_name) {
            return;
        }
        let _ = self.runtime.flush_hidden_effect_buffer(buffer_name);
        for pending in self.runtime.take_pending_buffer_widget_trees() {
            match pending {
                PendingUiUpdate::FullTree(full) => {
                    let target_idx = match full.target {
                        EffectTarget::BufferName(ref name) => {
                            self.buffers.iter().position(|b| b.name == *name)
                        }
                        EffectTarget::BufferId(Some(id)) => {
                            self.buffers.iter().position(|b| b.id == id)
                        }
                        _ => None,
                    };
                    if let Some(idx) = target_idx {
                        let source_id = full.source_buffer_id;
                        self.buffers[idx].set_widget_tree(Some(full.tree), source_id);
                        self.buffers[idx].view_mode = ViewMode::UiOnly;
                    }
                }
                PendingUiUpdate::ReplaceSubtree {
                    target,
                    subtree_root_id,
                    tree,
                    source_buffer_id,
                    reactive_dependencies,
                    ..
                } => {
                    let target_idx = match target {
                        EffectTarget::BufferName(ref name) => {
                            self.buffers.iter().position(|b| b.name == *name)
                        }
                        EffectTarget::BufferId(Some(id)) => {
                            self.buffers.iter().position(|b| b.id == id)
                        }
                        _ => None,
                    };
                    if let Some(idx) = target_idx {
                        self.buffers[idx].replace_widget_subtree(
                            subtree_root_id,
                            tree,
                            source_buffer_id,
                            reactive_dependencies,
                        );
                    }
                }
            }
        }
    }

    /// Plan dirty [`OffscreenSurfaceJob`]s for all visible `(preview ...)`
    /// widgets in `tiles`, enforcing structural stamp caching, recursion guards,
    /// and the per-frame capture budget.
    pub(crate) fn plan_offscreen_surface_jobs(
        &mut self,
        tiles: &[TileFrame],
        cell_px: [f32; 2],
    ) -> Vec<OffscreenSurfaceJob> {
        offscreen_surface::publish_cell_aspect(cell_px[0], cell_px[1]);
        self.sync_live_surface_metrics();

        let mut raw_requests = Vec::new();
        for tile in tiles {
            if let Some(layout) = tile.frame.widget_layout.as_deref() {
                collect_preview_requests_from_layout(
                    layout,
                    cell_px,
                    &self.offscreen_surfaces.active_capture_stack,
                    &mut raw_requests,
                );
            }
        }
        if raw_requests.is_empty() {
            return Vec::new();
        }

        // Deduplicate by SurfaceKey, keeping the largest display_px and most
        // eager refresh mode if multiple previews share one target.
        let mut deduped: Vec<SurfaceCaptureRequest> = Vec::new();
        for req in raw_requests {
            if let Some(existing) = deduped.iter_mut().find(|r| r.key == req.key) {
                existing.display_px[0] = existing.display_px[0].max(req.display_px[0]);
                existing.display_px[1] = existing.display_px[1].max(req.display_px[1]);
                existing.user_revision ^= req.user_revision;
                if req.refresh == SurfaceRefresh::Live
                    || (req.refresh == SurfaceRefresh::OnChange
                        && existing.refresh == SurfaceRefresh::Manual)
                {
                    existing.refresh = req.refresh;
                }
            } else {
                deduped.push(req);
            }
        }

        let theme_revision = crate::theme::generation();
        let mut jobs = Vec::new();
        let mut remaining_dirty = false;

        for req in deduped {
            let Some(buffer_name) = req.key.target.buffer_name().map(str::to_string) else {
                continue;
            };
            let Some(buffer_idx) = self.buffers.iter().position(|b| b.name == buffer_name) else {
                continue;
            };

            // Determine whether this target might need work before waking a hidden buffer.
            let is_mounted = self.tile_root.find_leaf_by_buffer_idx(buffer_idx).is_some();
            let hidden_dirty =
                !is_mounted && self.runtime.has_dirty_effect_for_buffer(&buffer_name);
            let prev_stamp = self.offscreen_surfaces.last_stamps.get(&req.key).cloned();

            let quick_clean = !hidden_dirty
                && req.refresh != SurfaceRefresh::Live
                && prev_stamp.as_ref().is_some_and(|prev| {
                    let buf = &self.buffers[buffer_idx];
                    let live_layout_rev = self
                        .tile_root
                        .find_leaf_by_buffer_idx(buffer_idx)
                        .map_or(0, |leaf| {
                            if leaf.id == self.active_tile {
                                self.runtime.layout_revision()
                            } else {
                                leaf.layout_revision
                            }
                        });
                    let structural_match = match req.refresh {
                        SurfaceRefresh::Manual => prev.user_revision == req.user_revision,
                        SurfaceRefresh::OnChange => {
                            prev.tree_revision == buf.widget_tree_revision
                                && prev.text_revision == buf.revision
                                && prev.user_revision == req.user_revision
                                && (req.key.extent == SurfaceExtent::Content
                                    || prev.layout_revision == live_layout_rev)
                        }
                        SurfaceRefresh::Live => false,
                    };
                    if !structural_match || prev.theme_revision != theme_revision {
                        return false;
                    }
                    let prev_scene = [
                        prev.scene_cells_tenths[0] as f32 / 10.0,
                        prev.scene_cells_tenths[1] as f32 / 10.0,
                    ];
                    let (content_px, target_px) = compute_surface_pixel_sizes(
                        prev_scene,
                        req.display_px,
                        cell_px,
                        SURFACE_MAX_DIMENSION_PX,
                    );
                    prev.target_px == target_px && prev.content_px == content_px
                });

            if quick_clean {
                continue;
            }

            // Respect per-frame capture budget so bursts stream in smoothly.
            if jobs.len() >= MAX_SURFACE_CAPTURES_PER_FRAME {
                remaining_dirty = true;
                continue;
            }

            if hidden_dirty {
                self.flush_hidden_buffer_if_dirty(&buffer_name);
            }

            let Some(job) = self.build_buffer_surface_job(&req, buffer_idx, cell_px, theme_revision)
            else {
                continue;
            };

            let prev_scene = offscreen_surface::surface_scene_cells(&req.key);
            offscreen_surface::publish_surface_scene_cells(&req.key, job.scene_cells);
            if prev_scene.is_none_or(|p| {
                (p[0] - job.scene_cells[0]).abs() > 0.1 || (p[1] - job.scene_cells[1]).abs() > 0.1
            }) {
                // Elastic preview aspect ratio may have changed; invalidate any
                // active or inactive/docked tile holding this preview so the
                // next frame measures to the true content aspect ratio.
                self.invalidate_preview_layouts_for(&req.key, tiles);
                self.mark_needs_redraw();
            }

            self.offscreen_surfaces
                .last_stamps
                .insert(req.key.clone(), job.stamp.clone());
            jobs.push(job);
        }

        if remaining_dirty {
            self.mark_needs_redraw();
        }
        jobs
    }

    fn build_buffer_surface_job(
        &mut self,
        req: &SurfaceCaptureRequest,
        buffer_idx: usize,
        cell_px: [f32; 2],
        theme_revision: u64,
    ) -> Option<OffscreenSurfaceJob> {
        let ref_cells = self.resolve_reference_layout_cells(&req.key, buffer_idx);
        let mounted_leaf = self.tile_root.find_leaf_by_buffer_idx(buffer_idx);
        let is_active = mounted_leaf.is_some_and(|l| l.id == self.active_tile);
        let mounted_scroll_left = mounted_leaf.map_or(0.0, |l| l.widget_scroll_left);
        let mounted_scroll_top = mounted_leaf.map_or(0.0, |l| l.widget_scroll_top);
        let mounted_layout_rev = mounted_leaf.map_or(0, |l| {
            if is_active {
                self.runtime.layout_revision()
            } else {
                l.layout_revision
            }
        });
        let mounted_bg = mounted_leaf.and_then(|l| l.background_color);
        let mounted_bg_name = mounted_leaf.and_then(|l| l.background_color_name.clone());

        let buf = &self.buffers[buffer_idx];
        let tree_revision = buf.widget_tree_revision;
        let text_revision = buf.revision;
        let buffer_id = buf.id;

        // Build or reuse the layout for this preview pass.
        let (layout, layout_rev_for_stamp) = if let Some(tree) = buf.widget_tree.clone() {
            let can_reuse_live = req.key.extent == SurfaceExtent::Viewport
                && !req.key.omit_preview_hidden
                && mounted_leaf.is_some();
            if can_reuse_live {
                let live = if is_active {
                    self.runtime.current_layout.clone()
                } else {
                    mounted_leaf.and_then(|l| l.cached_layout.clone())
                };
                if let Some(live) = live {
                    (Some(live), mounted_layout_rev)
                } else {
                    let built = self.layout_buffer_for_preview(
                        &req.key,
                        &tree,
                        tree_revision,
                        ref_cells,
                        buffer_id,
                    );
                    (built, tree_revision)
                }
            } else {
                let built = self.layout_buffer_for_preview(
                    &req.key,
                    &tree,
                    tree_revision,
                    ref_cells,
                    buffer_id,
                );
                (built, tree_revision)
            }
        } else {
            (None, 0)
        };

        // Determine scene cell bounds and scroll offsets for the capture.
        let (scene_cells, scroll_left, scroll_top) = match req.key.extent {
            SurfaceExtent::Viewport => (
                [ref_cells[0].max(1.0), ref_cells[1].max(1.0)],
                mounted_scroll_left,
                mounted_scroll_top,
            ),
            SurfaceExtent::Content => {
                if let Some(ref layout) = layout {
                    let content_w = max_layout_right(layout).max(1.0);
                    let content_h = max_layout_bottom(layout).max(1.0);
                    ([content_w, content_h], 0.0, 0.0)
                } else {
                    let buf = &self.buffers[buffer_idx];
                    let cols = ref_cells[0].max(1.0);
                    let rows = (buf.lines.len().clamp(1, MAX_TEXT_CONTENT_PREVIEW_ROWS)) as f32;
                    ([cols, rows], 0.0, 0.0)
                }
            }
        };

        let (content_px, target_px) =
            compute_surface_pixel_sizes(scene_cells, req.display_px, cell_px, SURFACE_MAX_DIMENSION_PX);
        let stamp = SurfaceStamp {
            tree_revision,
            layout_revision: layout_rev_for_stamp,
            text_revision,
            user_revision: req.user_revision,
            theme_revision,
            target_px,
            content_px,
            scene_cells_tenths: cells_to_tenths(scene_cells),
        };

        // Skip building if the computed stamp already matches what's cached.
        if req.refresh != SurfaceRefresh::Live
            && self
                .offscreen_surfaces
                .last_stamps
                .get(&req.key)
                .is_some_and(|prev| *prev == stamp)
        {
            return None;
        }

        // Push target onto the recursion guard stack while building the standalone frame.
        self.offscreen_surfaces
            .active_capture_stack
            .push(req.key.target.clone());

        let buf = &self.buffers[buffer_idx];
        let viewport_cols = scene_cells[0].ceil().max(1.0) as usize;
        let viewport_rows = scene_cells[1].ceil().max(1.0) as usize;
        let mut frame = crate::ui::frame::build_offscreen_buffer_frame(
            buf,
            scroll_top,
            scroll_left,
            layout_rev_for_stamp,
            layout,
            viewport_cols,
            viewport_rows,
            self.text_cell_width_scale,
            self.text_cell_height_scale,
            self.line_number_gutter_cols(buf),
        );
        // Never leak focus or overlays into preview snapshots.
        frame.focused_widget_id = None;

        self.offscreen_surfaces.active_capture_stack.pop();

        let offscreen_tile_id = self.offscreen_surfaces.alloc_offscreen_tile_id();
        let rect = Rect {
            col: 0.0,
            row: 0.0,
            width: scene_cells[0],
            height: scene_cells[1],
        };
        let tile = TileFrame {
            tile_id: offscreen_tile_id,
            rect,
            body_rect: rect,
            header_rows: 0.0,
            footer_rows: 0.0,
            tabs: Vec::new(),
            is_active: false,
            show_status: false,
            show_border: false,
            border_width_px: 0.0,
            border_radius_px: 0.0,
            background_color: mounted_bg,
            background_color_name: mounted_bg_name,
            inspect_overlay: None,
            host_chrome: None,
            frame,
        };
        let tiled = TiledRenderFrame {
            tiles: vec![tile],
            completion: None,
            toast: None,
            titlebar_tile: None,
            overlay_tile: None,
            palette: None,
            tile_drop_preview: None,
            tile_drag_ghost: None,
            offscreen_jobs: Vec::new(),
        };

        Some(OffscreenSurfaceJob {
            key: req.key.clone(),
            stamp,
            scene_cells,
            target_px,
            content_px,
            frame: tiled,
        })
    }

    fn layout_buffer_for_preview(
        &mut self,
        key: &SurfaceKey,
        tree: &Value,
        tree_revision: u64,
        ref_cells: [f32; 2],
        buffer_id: BufferId,
    ) -> Option<Arc<LayoutNode>> {
        let dims_key = ((cells_to_tenths(ref_cells)[0] as u64) << 32)
            | (cells_to_tenths(ref_cells)[1] as u64);
        if let Some((cached_tree_rev, cached_dims, cached_layout)) =
            self.offscreen_surfaces.scratch_layouts.get(key)
            && *cached_tree_rev == tree_revision
            && *cached_dims == dims_key
        {
            return Some(cached_layout.clone());
        }

        let _guard = key.omit_preview_hidden.then(PreviewCaptureGuard::enter);
        let built = self
            .runtime
            .layout_snapshot_for_tree_with_geometry_and_offset(
                tree,
                Some((ref_cells[0].max(1.0), ref_cells[1].max(1.0))),
                None,
                (0.0, 0.0),
                (buffer_id as u64) * 100_000,
            );
        if let Some(ref layout) = built {
            self.offscreen_surfaces
                .scratch_layouts
                .insert(key.clone(), (tree_revision, dims_key, layout.clone()));
        }
        built
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::build_tiled_render_frame;
    use crate::runtime::Runtime;
    use crate::ui::offscreen_surface::MAX_SURFACE_CAPTURES_PER_FRAME;

    fn test_editor() -> Editor {
        offscreen_surface::reset_live_surface_registry_for_tests();
        let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
        editor.set_layout_viewport(120, 40);
        editor.runtime_mut().set_layout_cell_dimensions(10.0, 20.0);
        editor
    }

    fn eval_and_flush(editor: &mut Editor, code: &str) {
        editor.runtime_mut().eval_str(code).expect("eval");
        editor.runtime_mut().run_reactive_cycle();
        editor.refresh_runtime_side_effects();
    }

    #[test]
    fn hidden_effect_buffer_flushes_once_on_demand_and_caches_at_steady_state() {
        let mut editor = test_editor();
        eval_and_flush(
            &mut editor,
            r#"
            (defstate card-width 20)
            (effect-buffer "*hidden-card*"
              (box :width card-width :height 10 :background-color :blue))
            (effect-buffer "*viewer*"
              (preview "*hidden-card*" :extent :content :width 24 :height 8))
            (set-layout (list :buf "*viewer*" :hide-status true))
            "#,
        );

        // First frame captures the hidden buffer once.
        let frame1 = build_tiled_render_frame(&mut editor, 120, 40);
        assert_eq!(frame1.offscreen_jobs.len(), 1);
        assert_eq!(
            frame1.offscreen_jobs[0].key.target.buffer_name(),
            Some("*hidden-card*")
        );
        assert!((frame1.offscreen_jobs[0].scene_cells[0] - 20.0).abs() < 0.2);

        // Steady state: identical second frame emits 0 offscreen jobs.
        let frame2 = build_tiled_render_frame(&mut editor, 120, 40);
        assert_eq!(frame2.offscreen_jobs.len(), 0);

        // Structural mutation on hidden buffer invalidates stamp and re-captures once.
        eval_and_flush(&mut editor, "(set! card-width 45)");
        let frame3 = build_tiled_render_frame(&mut editor, 120, 40);
        assert_eq!(frame3.offscreen_jobs.len(), 1);
        assert!((frame3.offscreen_jobs[0].scene_cells[0] - 45.0).abs() < 0.2);

        // Back to steady state: 0 offscreen jobs.
        let frame4 = build_tiled_render_frame(&mut editor, 120, 40);
        assert_eq!(frame4.offscreen_jobs.len(), 0);
    }

    #[test]
    fn omit_in_preview_excludes_child_and_gap_from_content_capture_only() {
        let mut editor = test_editor();
        eval_and_flush(
            &mut editor,
            r#"
            (effect-buffer "*fx-sim*"
              (h-stack :gap 2
                (box :width 30 :height 10 :background-color :red)
                (box :width 40 :height 10 :omit-in-preview true :background-color :blue)))
            (effect-buffer "*strip*"
              (preview "*fx-sim*" :extent :content :height 2 :max-width 40))
            (set-layout (list :rows 0.7 (list :buf "*fx-sim*" :hide-status true)
                                    0.3 (list :buf "*strip*" :hide-status true)))
            "#,
        );

        let frame = build_tiled_render_frame(&mut editor, 120, 40);
        assert_eq!(frame.offscreen_jobs.len(), 1);
        let job = &frame.offscreen_jobs[0];
        // Live tile includes both boxes + gap = 72 cells; preview omits the 40-cell box and gap.
        let live_metrics = editor
            .tile_scroll_metrics_for_buffer("*fx-sim*")
            .expect("live metrics");
        assert!(live_metrics.content_width >= 71.5);
        assert!(
            (job.scene_cells[0] - 30.0).abs() < 0.5,
            "expected omitted preview width ~30, got {}",
            job.scene_cells[0]
        );
    }

    #[test]
    fn mission_control_grid_streams_captures_under_per_frame_budget() {
        let mut editor = test_editor();
        eval_and_flush(
            &mut editor,
            r#"
            (effect-buffer "*p1*" (box :width 20 :height 10 :background-color :red))
            (effect-buffer "*p2*" (box :width 20 :height 10 :background-color :green))
            (effect-buffer "*p3*" (box :width 20 :height 10 :background-color :blue))
            (effect-buffer "*p4*" (box :width 20 :height 10 :background-color :yellow))
            (effect-buffer "*p5*" (box :width 20 :height 10 :background-color :cyan))
            (def cards (list "*p1*" "*p2*" "*p3*" "*p4*" "*p5*"))
            (effect-buffer "*mc*"
              (h-stack :gap 1
                (each cards |buf|
                  (box :padding 0.5 (preview buf :width 16 :height 8)))))
            (set-layout (list :buf "*mc*" :hide-status true))
            "#,
        );

        let mut total_captured = 0usize;
        for step in 0..4 {
            let frame = build_tiled_render_frame(&mut editor, 120, 40);
            assert!(frame.offscreen_jobs.len() <= MAX_SURFACE_CAPTURES_PER_FRAME);
            total_captured += frame.offscreen_jobs.len();
            if step == 3 {
                assert_eq!(frame.offscreen_jobs.len(), 0, "all 5 cards should be warm by frame 4");
            }
        }
        assert_eq!(total_captured, 5);
    }

    #[test]
    fn self_referential_preview_does_not_recurse() {
        let mut editor = test_editor();
        eval_and_flush(
            &mut editor,
            r#"
            (effect-buffer "*self*"
              (v-stack
                (box :width 20 :height 4 :background-color :red)
                (preview "*self*" :width 16 :height 6)))
            (set-layout (list :buf "*self*" :hide-status true))
            "#,
        );

        let frame = build_tiled_render_frame(&mut editor, 120, 40);
        assert_eq!(frame.offscreen_jobs.len(), 1);
        assert!(frame.offscreen_jobs[0].frame.offscreen_jobs.is_empty());
    }

    #[test]
    fn native_tile_scroll_natives_read_clamp_and_do_not_recapture_preview() {
        let mut editor = test_editor();
        eval_and_flush(
            &mut editor,
            r#"
            (effect-buffer "*wide*"
              (h-stack :gap 0
                (box :width 100 :height 10 :background-color :red)
                (box :width 100 :height 10 :background-color :blue)))
            (effect-buffer "*strip*"
              (preview "*wide*" :extent :content :width 40 :height 3 :show-viewport true))
            (set-layout (list :rows 0.7 (list :buf "*wide*" :hide-status true)
                                    0.3 (list :buf "*strip*" :hide-status true)))
            "#,
        );

        // Warm frame
        let f1 = build_tiled_render_frame(&mut editor, 80, 30);
        assert_eq!(f1.offscreen_jobs.len(), 1);

        // Read native metrics via Lisp native
        let info = editor
            .runtime_mut()
            .eval_str(r#"(tile-scroll-info "*wide*")"#)
            .expect("tile-scroll-info");
        let Some(Value::Map(map)) = info else {
            panic!("expected dict from tile-scroll-info");
        };
        let max_left = match *map["max-scroll-left"].borrow() {
            Value::Number(n) => n,
            _ => panic!("expected max-scroll-left number"),
        };
        assert!(max_left > 100.0, "expected overflowing content, got max_left={max_left}");

        // Programmatically scroll past the end -> clamped to max_left.
        eval_and_flush(&mut editor, r#"(set-tile-scroll! "*wide*" :left 9999)"#);
        let metrics = editor
            .tile_scroll_metrics_for_buffer("*wide*")
            .expect("metrics");
        assert!((metrics.scroll_left - metrics.max_scroll_left()).abs() < 0.01);

        // Scrolling MUST NOT re-capture the offscreen preview texture!
        let f2 = build_tiled_render_frame(&mut editor, 80, 30);
        assert_eq!(
            f2.offscreen_jobs.len(),
            0,
            "tile scrolling must not re-render offscreen preview texture"
        );
    }

    #[test]
    fn elastic_preview_invalidates_inactive_tile_layout_when_target_aspect_changes() {
        let mut editor = test_editor();
        eval_and_flush(
            &mut editor,
            r#"
            (effect-buffer "*main*" (box :width 40 :height 10))
            (effect-buffer "*hidden-wide*"
              (box :width 160 :height 10 :background-color :blue))
            (effect-buffer "*bar*"
              (preview "*hidden-wide*" :extent :content :height 2 :min-width 6 :max-width 40))
            (set-layout (list :buf "*main*" :hide-status true))
            (set-bottom-bar "*bar*" :height 2.5)
            "#,
        );
        let bar_id = editor.tile_root.bottom_bar_id().expect("bottom bar");

        // Frame 1: target hasn't been captured yet, so elastic preview falls back
        // to 16:9 (~7.1 cells). Frame 1 captures *hidden-wide* (160x10 cells =
        // 8:1 pixel aspect -> width 32 cells at height 2) and invalidates *bar*.
        let f1 = build_tiled_render_frame(&mut editor, 120, 40);
        assert_eq!(f1.offscreen_jobs.len(), 1);
        let w1 = f1
            .tiles
            .iter()
            .find(|t| t.tile_id == bar_id)
            .and_then(|t| t.frame.widget_layout.as_ref())
            .expect("frame 1 bar layout")
            .rect
            .width;

        // Frame 2: *bar* re-measured to the captured 160x10 aspect ratio (~32 cells).
        let f2 = build_tiled_render_frame(&mut editor, 120, 40);
        let w2 = f2
            .tiles
            .iter()
            .find(|t| t.tile_id == bar_id)
            .and_then(|t| t.frame.widget_layout.as_ref())
            .expect("frame 2 bar layout")
            .rect
            .width;
        assert!(
            w2 > w1 + 15.0,
            "expected inactive docked preview to grow to true content aspect (w1={w1}, w2={w2})"
        );
    }
}
