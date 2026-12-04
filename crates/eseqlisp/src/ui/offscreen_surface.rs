//! Backend-neutral descriptors, sizing, caching metadata, and live viewport
//! metrics for GPU-resident offscreen buffer/view render-target snapshots.
//!
//! Previews (`(preview ...)`) sample textures produced by [`OffscreenSurfaceJob`]s
//! attached to [`crate::backend::TiledRenderFrame`]. The GPU backend encodes
//! dirty jobs as pre-passes inside the same command buffer before the main
//! drawable pass, keeping textures strictly GPU-resident with zero CPU readback.

use std::cell::RefCell;
use std::collections::HashMap;

use crate::layout::Rect;
use crate::widget_render::ImageFit;

/// Maximum number of cold/stale offscreen surface passes encoded in a single
/// frame so opening a grid of many previews (e.g. Mission Control) streams in
/// smoothly at 60–120fps without hitching.
pub const MAX_SURFACE_CAPTURES_PER_FRAME: usize = 2;

/// Default total GPU memory budget for pooled offscreen preview textures.
pub const SURFACE_POOL_MAX_BYTES: usize = 48 * 1024 * 1024;

/// Maximum width or height (physical pixels) for an offscreen preview texture.
/// Well inside both Metal (16384) and wgpu (8192) 2D texture limits while
/// keeping thumbnails sharp and lightweight.
pub const SURFACE_MAX_DIMENSION_PX: u32 = 4096;

/// Quantization bucket for offscreen texture dimensions (physical pixels).
/// Bucketing prevents texture reallocation churn while resizing windows or
/// splitters; sampling clamps UVs to `content_px / target_px`.
pub const SURFACE_QUANT_STEP_PX: u32 = 64;

/// Supersampling multiplier relative to the preview's on-screen pixel size
/// (capped at native 1:1 scene resolution). Combined with hardware mipmaps,
/// 2x supersampling keeps miniaturized controls crisp and shimmer-free.
pub const SURFACE_SUPERSAMPLE: f32 = 2.0;

/// Default layout bounds (cells) when previewing a buffer that has never been
/// mounted in a tile and has no explicit `:layout-width`/`:layout-height`.
pub const DEFAULT_UNMOUNTED_LAYOUT_CELLS: [f32; 2] = [120.0, 32.0];

/// What an offscreen surface renders. Kept as an enum so whole-view targets can
/// be added later alongside single buffers without changing [`SurfaceKey`].
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum SurfaceTarget {
    Buffer(String),
}

impl SurfaceTarget {
    pub fn buffer_name(&self) -> Option<&str> {
        match self {
            Self::Buffer(name) => Some(name.as_str()),
        }
    }
}

/// Which spatial bounds of the target are captured.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SurfaceExtent {
    /// What the tile shows at its current viewport size and scroll offset.
    Viewport,
    /// The target's full laid-out content with `scroll = 0`.
    Content,
}

/// When an offscreen surface is eligible to re-capture.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SurfaceRefresh {
    /// Re-capture only on structural / layout / text / theme / `:revision`
    /// changes (ignores live bound floats, meters, playhead, hover, focus).
    OnChange,
    /// Re-capture only when the explicit `:revision` key (or texture size /
    /// theme) changes.
    Manual,
    /// Re-capture every frame (opt-in for live PiP previews; still budgeted).
    Live,
}

/// Canonical GPU texture cache key for a preview target.
///
/// Two `(preview ...)` widgets targeting the same buffer with the same extent
/// and preview-filtering options share a single GPU texture.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SurfaceKey {
    pub target: SurfaceTarget,
    pub extent: SurfaceExtent,
    /// Optional explicit layout hint in tenths of a cell (`[w*10, h*10]`) for
    /// unmounted buffers.
    pub layout_hint_tenths: Option<[u32; 2]>,
    pub omit_preview_hidden: bool,
}

/// Structural cache-validation stamp for an offscreen surface.
///
/// Deliberately excludes `time_seconds`, live audio meters, playhead, hover,
/// focus, and bound-float (`#'`) parameter animations so steady-state previews
/// cost a single textured quad draw.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SurfaceStamp {
    pub tree_revision: u64,
    pub layout_revision: u64,
    pub text_revision: u64,
    pub user_revision: u64,
    pub theme_revision: u64,
    pub target_px: [u32; 2],
    pub content_px: [u32; 2],
    pub scene_cells_tenths: [u32; 2],
}

/// Live scroll & geometry metrics of a target buffer's tile, updated every
/// frame so `(preview :show-viewport true :interactive-scroll true)` can paint
/// and scrub at 120fps without Lisp re-evaluation.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SurfaceViewportMetrics {
    pub mounted: bool,
    pub scroll_left: f32,
    pub scroll_top: f32,
    pub viewport_width: f32,
    pub viewport_height: f32,
    pub content_width: f32,
    pub content_height: f32,
}

impl SurfaceViewportMetrics {
    pub fn max_scroll_left(&self) -> f32 {
        (self.content_width - self.viewport_width).max(0.0)
    }

    pub fn max_scroll_top(&self) -> f32 {
        (self.content_height - self.viewport_height).max(0.0)
    }

    pub fn content_aspect(&self) -> Option<f32> {
        if self.content_width > 0.01 && self.content_height > 0.01 {
            Some(self.content_width / self.content_height)
        } else {
            None
        }
    }
}

/// A single dirty offscreen render pass to be executed by the GPU backend
/// before the main drawable pass in the same command buffer.
pub struct OffscreenSurfaceJob {
    pub key: SurfaceKey,
    pub stamp: SurfaceStamp,
    /// Logical cell bounds of the rendered scene (`[cols, rows]`).
    pub scene_cells: [f32; 2],
    /// Quantized physical pixel dimensions of the destination GPU texture.
    pub target_px: [u32; 2],
    /// Used content sub-rect in physical pixels (`<= target_px`).
    pub content_px: [u32; 2],
    /// Standalone frame containing the target buffer's tile(s).
    pub frame: crate::backend::TiledRenderFrame,
}

/// Programmatic tile scroll mutation queued by interactive `(preview ...)`
/// scrubbing and drained by [`crate::editor::Editor`] right after pointer
/// dispatch.
#[derive(Clone, Debug, PartialEq)]
pub struct PendingTileScroll {
    pub buffer_name: String,
    pub left: Option<f32>,
    pub top: Option<f32>,
}

/// Request collected from a visible `(preview ...)` widget while planning
/// offscreen captures for a frame.
#[derive(Clone, Debug)]
pub struct SurfaceCaptureRequest {
    pub widget_id: u64,
    pub key: SurfaceKey,
    pub refresh: SurfaceRefresh,
    pub user_revision: u64,
    /// Preview widget's on-screen box size in physical pixels (`[w, h]`).
    pub display_px: [f32; 2],
}

/// Round a positive pixel dimension up to [`SURFACE_QUANT_STEP_PX`], clamped to
/// `[SURFACE_QUANT_STEP_PX, max_dim]`.
pub fn quantize_surface_dim(px: u32, max_dim: u32) -> u32 {
    let max_dim = max_dim.max(1);
    let step = SURFACE_QUANT_STEP_PX.min(max_dim).max(1);
    let clamped = px.clamp(1, max_dim);
    let rounded = clamped.div_ceil(step).saturating_mul(step);
    rounded.min(max_dim)
}

/// Compute `(content_px, target_px)` for an offscreen surface given:
/// - `scene_cells`: logical cell dimensions `[cols, rows]` of the captured scene,
/// - `display_px`: on-screen display box `[w, h]` in physical pixels,
/// - `cell_px`: native grid cell dimensions `[cell_w, cell_h]` in physical pixels,
/// - `max_dim`: GPU/policy maximum dimension per axis.
///
/// Preserves the scene's exact pixel aspect ratio (`(cols * cell_w) / (rows * cell_h)`),
/// supersamples at [`SURFACE_SUPERSAMPLE`]x relative to `display_px`, never
/// upscales past native 1:1 scene pixels, and quantizes `target_px` to avoid
/// resize reallocation churn.
pub fn compute_surface_pixel_sizes(
    scene_cells: [f32; 2],
    display_px: [f32; 2],
    cell_px: [f32; 2],
    max_dim: u32,
) -> ([u32; 2], [u32; 2]) {
    let max_dim = max_dim.clamp(1, SURFACE_MAX_DIMENSION_PX);
    let native_w = (scene_cells[0].max(0.1) * cell_px[0].max(1.0)).max(1.0);
    let native_h = (scene_cells[1].max(0.1) * cell_px[1].max(1.0)).max(1.0);

    let desired_w = (display_px[0].max(1.0) * SURFACE_SUPERSAMPLE).min(native_w);
    let desired_h = (display_px[1].max(1.0) * SURFACE_SUPERSAMPLE).min(native_h);

    // Choose a uniform scale relative to native pixel size so aspect ratio stays
    // exact and both axes fit inside `max_dim`.
    let scale_for_display = (desired_w / native_w).max(desired_h / native_h);
    let scale_for_limit = (max_dim as f32 / native_w).min(max_dim as f32 / native_h);
    let scale = scale_for_display.min(1.0).min(scale_for_limit).max(1e-4);

    let content_w = (native_w * scale).round().clamp(1.0, max_dim as f32) as u32;
    let content_h = (native_h * scale).round().clamp(1.0, max_dim as f32) as u32;
    let target_w = quantize_surface_dim(content_w, max_dim);
    let target_h = quantize_surface_dim(content_h, max_dim);
    ([content_w, content_h], [target_w, target_h])
}

/// Convert a logical cell size to tenths of a cell for stable equality/hashing.
pub fn cells_to_tenths(cells: [f32; 2]) -> [u32; 2] {
    [
        (cells[0].max(0.0) * 10.0).round() as u32,
        (cells[1].max(0.0) * 10.0).round() as u32,
    ]
}

/// Exact sub-rect (in layout cells) occupied by a fitted texture of pixel
/// aspect `src_aspect = (content_w / content_h)` inside `box_rect`.
///
/// Shared by both viewport-box rendering and interactive scrub hit-testing so
/// visual overlay and pointer mapping stay bit-for-bit aligned.
pub fn fitted_content_rect(
    box_rect: Rect,
    src_aspect: f32,
    fit: ImageFit,
    cell_w: f32,
    cell_h: f32,
) -> Rect {
    if box_rect.width <= 0.0 || box_rect.height <= 0.0 || src_aspect <= 0.0 {
        return box_rect;
    }
    let cell_w = cell_w.max(1.0);
    let cell_h = cell_h.max(1.0);
    let box_w_px = box_rect.width * cell_w;
    let box_h_px = box_rect.height * cell_h;
    let dst_aspect = box_w_px / box_h_px.max(0.001);
    match fit {
        ImageFit::Contain => {
            if src_aspect > dst_aspect {
                let target_h_cells = (box_w_px / src_aspect) / cell_h;
                let dy = (box_rect.height - target_h_cells) * 0.5;
                Rect {
                    col: box_rect.col,
                    row: box_rect.row + dy,
                    width: box_rect.width,
                    height: target_h_cells,
                }
            } else {
                let target_w_cells = (box_h_px * src_aspect) / cell_w;
                let dx = (box_rect.width - target_w_cells) * 0.5;
                Rect {
                    col: box_rect.col + dx,
                    row: box_rect.row,
                    width: target_w_cells,
                    height: box_rect.height,
                }
            }
        }
        ImageFit::Cover | ImageFit::Stretch => box_rect,
    }
}

/// Thread-local live runtime state shared between `Editor` (writer) and the
/// `preview` widget (reader during measure/paint/interaction), mirroring
/// `widget_render::scroll`'s zero-Lisp-eval state bridge.
#[derive(Default)]
struct LiveSurfaceRegistry {
    /// Latest known tile viewport & content metrics per buffer name.
    buffer_metrics: HashMap<String, SurfaceViewportMetrics>,
    /// Latest captured scene cell dimensions per surface key (used for elastic
    /// width/height derivation when a buffer is hidden or `:extent :content`).
    scene_cells: HashMap<SurfaceKey, [f32; 2]>,
    /// Last-seen native cell aspect ratio (`cell_w / cell_h`) for layout-time
    /// elastic aspect calculation.
    cell_aspect: Option<f32>,
    /// Interactive scrub scroll updates queued by `(preview :interactive-scroll true)`.
    pending_scrolls: Vec<PendingTileScroll>,
    /// Whether the preview widget should omit `:omit-in-preview true` subtrees
    /// during the current offscreen layout/paint pass.
    capturing_preview_depth: usize,
}

thread_local! {
    static LIVE_SURFACES: RefCell<LiveSurfaceRegistry> = RefCell::new(LiveSurfaceRegistry::default());
}

pub fn publish_buffer_metrics(buffer_name: &str, metrics: SurfaceViewportMetrics) {
    LIVE_SURFACES.with(|reg| {
        let mut reg = reg.borrow_mut();
        if let Some(slot) = reg.buffer_metrics.get_mut(buffer_name) {
            *slot = metrics;
        } else {
            reg.buffer_metrics.insert(buffer_name.to_string(), metrics);
        }
    });
}

pub fn buffer_metrics(buffer_name: &str) -> Option<SurfaceViewportMetrics> {
    LIVE_SURFACES.with(|reg| reg.borrow().buffer_metrics.get(buffer_name).copied())
}

pub fn publish_surface_scene_cells(key: &SurfaceKey, scene_cells: [f32; 2]) {
    LIVE_SURFACES.with(|reg| {
        reg.borrow_mut().scene_cells.insert(key.clone(), scene_cells);
    });
}

pub fn surface_scene_cells(key: &SurfaceKey) -> Option<[f32; 2]> {
    LIVE_SURFACES.with(|reg| reg.borrow().scene_cells.get(key).copied())
}

pub fn publish_cell_aspect(cell_w: f32, cell_h: f32) {
    if cell_w > 0.0 && cell_h > 0.0 {
        LIVE_SURFACES.with(|reg| {
            reg.borrow_mut().cell_aspect = Some(cell_w / cell_h);
        });
    }
}

pub fn cell_aspect() -> f32 {
    LIVE_SURFACES.with(|reg| reg.borrow().cell_aspect.unwrap_or(0.5))
}

pub fn queue_tile_scroll(buffer_name: String, left: Option<f32>, top: Option<f32>) {
    LIVE_SURFACES.with(|reg| {
        let mut reg = reg.borrow_mut();
        if let Some(existing) = reg
            .pending_scrolls
            .iter_mut()
            .find(|item| item.buffer_name == buffer_name)
        {
            if left.is_some() {
                existing.left = left;
            }
            if top.is_some() {
                existing.top = top;
            }
        } else {
            reg.pending_scrolls.push(PendingTileScroll {
                buffer_name,
                left,
                top,
            });
        }
    });
}

pub fn take_pending_tile_scrolls() -> Vec<PendingTileScroll> {
    LIVE_SURFACES.with(|reg| std::mem::take(&mut reg.borrow_mut().pending_scrolls))
}

/// RAII guard active while laying out or painting a buffer for an offscreen
/// preview pass. Used so layout omits `:omit-in-preview true` nodes cleanly.
pub struct PreviewCaptureGuard;

impl PreviewCaptureGuard {
    pub fn enter() -> Self {
        LIVE_SURFACES.with(|reg| {
            reg.borrow_mut().capturing_preview_depth += 1;
        });
        Self
    }
}

impl Drop for PreviewCaptureGuard {
    fn drop(&mut self) {
        LIVE_SURFACES.with(|reg| {
            let mut reg = reg.borrow_mut();
            reg.capturing_preview_depth = reg.capturing_preview_depth.saturating_sub(1);
        });
    }
}

pub fn is_capturing_preview() -> bool {
    LIVE_SURFACES.with(|reg| reg.borrow().capturing_preview_depth > 0)
}

/// Clear all thread-local live preview state (for deterministic unit tests).
#[cfg(test)]
pub fn reset_live_surface_registry_for_tests() {
    LIVE_SURFACES.with(|reg| {
        *reg.borrow_mut() = LiveSurfaceRegistry::default();
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quantize_surface_dim_buckets_to_64px_and_respects_max() {
        assert_eq!(quantize_surface_dim(1, 4096), 64);
        assert_eq!(quantize_surface_dim(64, 4096), 64);
        assert_eq!(quantize_surface_dim(65, 4096), 128);
        assert_eq!(quantize_surface_dim(5000, 4096), 4096);
    }

    #[test]
    fn compute_surface_pixel_sizes_supersamples_preserves_aspect_and_caps_at_native() {
        // Wide FX chain: 300x18 cells at 16x32px => native 4800x576 (aspect 8.333:1).
        // Displayed in a 400x48px strip: 2x supersample wants 800x96 => quantized 832x128.
        let (content, target) =
            compute_surface_pixel_sizes([300.0, 18.0], [400.0, 48.0], [16.0, 32.0], 4096);
        assert_eq!(content, [800, 96]);
        assert_eq!(target, [832, 128]);
        assert!(content[0] <= target[0] && content[1] <= target[1]);

        // Huge chain (2000x18 cells => native 32000x576) displayed wide: clamped <= 4096.
        let (content_big, target_big) =
            compute_surface_pixel_sizes([2000.0, 18.0], [3000.0, 400.0], [16.0, 32.0], 4096);
        assert!(content_big[0] <= 4096 && content_big[1] <= 4096);
        assert!(target_big[0] <= 4096 && target_big[1] <= 4096);

        // Small buffer never upscales beyond 1:1 native pixels.
        let (content_small, _) =
            compute_surface_pixel_sizes([10.0, 5.0], [500.0, 500.0], [16.0, 32.0], 4096);
        assert_eq!(content_small, [160, 160]);
    }

    #[test]
    fn fitted_content_rect_letterboxes_wide_content_inside_tall_box() {
        let box_rect = Rect { col: 10.0, row: 2.0, width: 20.0, height: 20.0 };
        // cell_w=10, cell_h=20 => box is 200x400px (aspect 0.5).
        // Content aspect 2.0 => fits full width (200px), height 100px = 5 cells, centered vertically.
        let fitted = fitted_content_rect(box_rect, 2.0, ImageFit::Contain, 10.0, 20.0);
        assert!((fitted.col - 10.0).abs() < 1e-4);
        assert!((fitted.width - 20.0).abs() < 1e-4);
        assert!((fitted.height - 5.0).abs() < 1e-4);
        assert!((fitted.row - 9.5).abs() < 1e-4);
    }
}
