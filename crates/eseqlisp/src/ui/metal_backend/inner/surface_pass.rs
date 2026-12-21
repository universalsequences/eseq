//! GPU-resident offscreen render-target pool and pre-pass encoder for
//! `(preview ...)` surfaces in `MetalBackend`.
//!
//! Dirty [`OffscreenSurfaceJob`]s are encoded at the start of the frame's
//! `MTLCommandBuffer` before the main window pass begins:
//! - Textures live in `MTLStorageMode::Private` (GPU-only fast memory, zero
//!   CPU readback, zero `waitUntilCompleted()`).
//! - Dimensions are 64px-quantized and mipmapped (`generateMipmapsForTexture`)
//!   for shimmer-free minification and zero resize allocation churn.
//! - Rendering uses an ephemeral `draw_dynamic_segment_all` pass so live tiles'
//!   `retained_widget_scenes` caches are never invalidated or poisoned.
//! - Pool memory is bounded by [`SURFACE_POOL_MAX_BYTES`] with LRU eviction.

use std::collections::HashMap;

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_metal::{
    MTLBlitCommandEncoder, MTLClearColor, MTLCommandBuffer, MTLCommandEncoder, MTLDevice,
    MTLLoadAction, MTLPixelFormat, MTLRenderCommandEncoder, MTLRenderPassDescriptor,
    MTLRenderPipelineState, MTLStorageMode, MTLStoreAction, MTLTexture, MTLTextureDescriptor,
    MTLTextureUsage,
};

use super::{
    MetalBackend, ScissorRect, TextOffset, build_text_quads_offset, draw_vertices, mtl_scissor,
    offset_primitive, split_prim_segment_ranges,
};
use crate::theme;
use crate::ui::offscreen_surface::{
    OffscreenSurfaceJob, SURFACE_POOL_MAX_BYTES, SurfaceKey, SurfaceStamp,
};
use crate::widget_render::{self, GpuImageSource, GpuPrimitive, WidgetViewport};

type Texture = Retained<ProtocolObject<dyn MTLTexture>>;

struct SurfaceTextureEntry {
    texture: Texture,
    target_px: [u32; 2],
    content_px: [u32; 2],
    stamp: SurfaceStamp,
    bytes: usize,
    last_used_frame: u64,
}

#[derive(Default)]
pub(super) struct SurfacePassState {
    frame: u64,
    total_bytes: usize,
    entries: HashMap<SurfaceKey, SurfaceTextureEntry>,
}

impl SurfacePassState {
    pub(super) fn begin_frame(&mut self) {
        self.frame = self.frame.wrapping_add(1);
    }

    pub(super) fn texture_count(&self) -> usize {
        self.entries.len()
    }

    pub(super) fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    pub(super) fn evict_if_over_budget(&mut self) {
        while self.total_bytes > SURFACE_POOL_MAX_BYTES {
            let Some(victim_key) = self
                .entries
                .iter()
                .filter(|(_, entry)| entry.last_used_frame < self.frame)
                .min_by_key(|(_, entry)| entry.last_used_frame)
                .map(|(key, _)| key.clone())
            else {
                break;
            };
            if let Some(removed) = self.entries.remove(&victim_key) {
                self.total_bytes = self.total_bytes.saturating_sub(removed.bytes);
            }
        }
    }
}

fn mipmap_level_count(width: u32, height: u32) -> usize {
    let max_dim = width.max(height).max(1);
    (32 - max_dim.leading_zeros()) as usize
}

fn estimated_mipmapped_bytes(width: u32, height: u32) -> usize {
    // BGRA8 (4 bytes/px) * ~4/3 for full mipmap pyramid.
    let base = (width as usize)
        .saturating_mul(height as usize)
        .saturating_mul(4);
    base.saturating_mul(4) / 3
}

/// Apply uniform pixel-field scaling and strip any self-referential preview
/// primitive as a GPU-level recursion guard.
fn prepare_offscreen_primitive(
    prim: GpuPrimitive,
    col_off: f32,
    row_off: f32,
    cell_w: f32,
    cell_h: f32,
    vp_w: f32,
    vp_h: f32,
    px_scale: f32,
    current_key: &SurfaceKey,
) -> Option<GpuPrimitive> {
    let shifted = offset_primitive(prim, col_off, row_off, cell_w, cell_h, vp_w, vp_h);
    scale_and_filter_primitive(shifted, px_scale, current_key)
}

fn scale_and_filter_primitive(
    prim: GpuPrimitive,
    px_scale: f32,
    current_key: &SurfaceKey,
) -> Option<GpuPrimitive> {
    match prim {
        GpuPrimitive::ZLayer { z_index, primitive } => {
            let inner = scale_and_filter_primitive(*primitive, px_scale, current_key)?;
            Some(GpuPrimitive::ZLayer {
                z_index,
                primitive: Box::new(inner),
            })
        }
        GpuPrimitive::ProportionalText(mut run) => {
            run.scale = (run.scale * px_scale).max(0.01);
            Some(GpuPrimitive::ProportionalText(run))
        }
        GpuPrimitive::Image(mut image) => {
            if let GpuImageSource::OffscreenSurface(ref key) = image.source
                && key == current_key
            {
                return None;
            }
            image.radius_px *= px_scale;
            Some(GpuPrimitive::Image(image))
        }
        GpuPrimitive::PatchCable(mut cable) => {
            cable.radius_px = (cable.radius_px * px_scale).max(0.5);
            Some(GpuPrimitive::PatchCable(cable))
        }
        other => Some(other),
    }
}

impl MetalBackend {
    fn allocate_surface_texture(&self, width: u32, height: u32) -> Option<Texture> {
        let width = width.max(1);
        let height = height.max(1);
        let desc = MTLTextureDescriptor::new();
        desc.setPixelFormat(MTLPixelFormat::BGRA8Unorm);
        unsafe {
            desc.setWidth(width as usize);
            desc.setHeight(height as usize);
            desc.setMipmapLevelCount(mipmap_level_count(width, height));
        }
        desc.setStorageMode(MTLStorageMode::Private);
        desc.setUsage(MTLTextureUsage::RenderTarget | MTLTextureUsage::ShaderRead);
        self.device.newTextureWithDescriptor(&desc)
    }

    /// Look up a cached offscreen surface texture for sampling in the main pass.
    /// Returns `(texture, content_w, content_h, texture_w, texture_h)`.
    pub(super) fn surface_target_texture(
        &mut self,
        key: &SurfaceKey,
    ) -> Option<(Texture, u32, u32, u32, u32)> {
        let frame = self.surfaces.frame;
        let entry = self.surfaces.entries.get_mut(key)?;
        entry.last_used_frame = frame;
        Some((
            entry.texture.clone(),
            entry.content_px[0],
            entry.content_px[1],
            entry.target_px[0],
            entry.target_px[1],
        ))
    }

    /// Encode all dirty [`OffscreenSurfaceJob`]s into their pooled `Private`
    /// textures at the beginning of `cmdbuf`, before the main window pass.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_offscreen_surface_jobs(
        &mut self,
        cmdbuf: &ProtocolObject<dyn MTLCommandBuffer>,
        jobs: &[OffscreenSurfaceJob],
        pipeline: &ProtocolObject<dyn MTLRenderPipelineState>,
        atlas_texture: &ProtocolObject<dyn MTLTexture>,
        native_cell_w: f32,
        native_cell_h: f32,
        image_load_budget: &mut usize,
        render_time_seconds: f32,
    ) {
        if jobs.is_empty() {
            return;
        }
        let frame_idx = self.surfaces.frame;
        for job in jobs {
            let [target_w, target_h] = job.target_px;
            let [content_w, content_h] = job.content_px;
            if target_w == 0 || target_h == 0 || content_w == 0 || content_h == 0 {
                continue;
            }

            // Skip re-rendering if the GPU pool already holds this exact stamp.
            if let Some(existing) = self.surfaces.entries.get_mut(&job.key)
                && existing.stamp == job.stamp
                && existing.target_px == job.target_px
            {
                existing.last_used_frame = frame_idx;
                continue;
            }

            // Reuse existing texture if quantized dimensions match, else allocate.
            let texture = match self.surfaces.entries.get(&job.key) {
                Some(existing) if existing.target_px == job.target_px => existing.texture.clone(),
                _ => {
                    let Some(tex) = self.allocate_surface_texture(target_w, target_h) else {
                        continue;
                    };
                    if let Some(old) = self.surfaces.entries.remove(&job.key) {
                        self.surfaces.total_bytes =
                            self.surfaces.total_bytes.saturating_sub(old.bytes);
                    }
                    let bytes = estimated_mipmapped_bytes(target_w, target_h);
                    self.surfaces.total_bytes = self.surfaces.total_bytes.saturating_add(bytes);
                    self.surfaces.entries.insert(
                        job.key.clone(),
                        SurfaceTextureEntry {
                            texture: tex.clone(),
                            target_px: job.target_px,
                            content_px: job.content_px,
                            stamp: job.stamp.clone(),
                            bytes,
                            last_used_frame: frame_idx,
                        },
                    );
                    tex
                }
            };

            let scaled_cell_w = (content_w as f32 / job.scene_cells[0].max(0.1)).max(0.1);
            let scaled_cell_h = (content_h as f32 / job.scene_cells[1].max(0.1)).max(0.1);
            let px_scale = (scaled_cell_h / native_cell_h.max(1.0))
                .min(scaled_cell_w / native_cell_w.max(1.0))
                .clamp(0.05, 1.0);
            let vp_w = target_w as f32;
            let vp_h = target_h as f32;

            let clear_color = job
                .frame
                .tiles
                .first()
                .and_then(|tile| {
                    tile.background_color_name
                        .as_deref()
                        .and_then(theme::named_color)
                        .or(tile.background_color)
                })
                .unwrap_or_else(theme::BG);

            let pass_desc = MTLRenderPassDescriptor::new();
            let attach = unsafe { pass_desc.colorAttachments().objectAtIndexedSubscript(0) };
            attach.setTexture(Some(&texture));
            self.attach_stencil(&pass_desc, texture.width(), texture.height());
            attach.setLoadAction(MTLLoadAction::Clear);
            attach.setClearColor(MTLClearColor {
                red: clear_color.r as f64,
                green: clear_color.g as f64,
                blue: clear_color.b as f64,
                alpha: clear_color.a as f64,
            });
            attach.setStoreAction(MTLStoreAction::Store);

            let Some(enc) = cmdbuf.renderCommandEncoderWithDescriptor(&pass_desc) else {
                continue;
            };

            let content_scissor = ScissorRect {
                x: 0,
                y: 0,
                width: content_w.min(target_w),
                height: content_h.min(target_h),
            };
            enc.setScissorRect(mtl_scissor(content_scissor));

            for tile in &job.frame.tiles {
                let tile_bg = tile
                    .background_color_name
                    .as_deref()
                    .and_then(theme::named_color)
                    .or(tile.background_color)
                    .unwrap_or_else(theme::BG);

                // 1. Text cells (for code/text buffers).
                if !tile.frame.lines.is_empty() {
                    let text_atlas_owned = self.text_atlas.as_ref().map(|a| a.texture.clone());
                    let text_verts = if let Some(text_atlas) = self.text_atlas.as_mut() {
                        build_text_quads_offset(
                            &tile.frame,
                            text_atlas,
                            scaled_cell_w,
                            scaled_cell_h,
                            vp_w,
                            vp_h,
                            TextOffset {
                                origin_col: tile.body_rect.col,
                                origin_row: tile.body_rect.row,
                                scroll_left: tile.frame.widget_scroll_left,
                            },
                            tile_bg,
                            false,
                        )
                    } else if let Some(atlas) = self.atlas.as_mut() {
                        build_text_quads_offset(
                            &tile.frame,
                            atlas,
                            scaled_cell_w,
                            scaled_cell_h,
                            vp_w,
                            vp_h,
                            TextOffset {
                                origin_col: tile.body_rect.col,
                                origin_row: tile.body_rect.row,
                                scroll_left: tile.frame.widget_scroll_left,
                            },
                            tile_bg,
                            false,
                        )
                    } else {
                        Vec::new()
                    };
                    if !text_verts.is_empty() {
                        let text_tex: &ProtocolObject<dyn MTLTexture> =
                            text_atlas_owned.as_deref().unwrap_or(atlas_texture);
                        draw_vertices(
                            &enc,
                            &self.device,
                            &mut self.upload_arena,
                            &mut self.stats,
                            pipeline,
                            text_tex,
                            &text_verts,
                        );
                    }
                }

                // 2. Widget primitives (ephemeral — never touches live RetainedScene).
                if let Some(ref layout) = tile.frame.widget_layout {
                    let combined_scroll =
                        tile.frame.text_scroll_top as f32 + tile.frame.widget_scroll_top;
                    let max_rows = ((job.scene_cells[1].ceil() as usize).max(1) + 2)
                        .min(u16::MAX as usize) as u16;
                    let viewport = WidgetViewport {
                        cell_w: scaled_cell_w,
                        cell_h: scaled_cell_h,
                        vp_w,
                        vp_h,
                        time_seconds: render_time_seconds,
                        focused_widget_id: None,
                        focused_branch: false,
                        overlay_viewport_bottom: job.scene_cells[1],
                        scroll_top: combined_scroll,
                        scroll_left: tile.frame.widget_layout_scroll_left,
                        inherited_hover: false,
                    };
                    // Discard overlay primitives so context menus / modals never
                    // clutter offscreen thumbnails.
                    let (raw_prims, _overlays) =
                        widget_render::collect_gpu_primitives(layout, viewport, combined_scroll, max_rows);

                    let col_off = tile.body_rect.col - tile.frame.widget_layout_scroll_left;
                    let row_off = tile.body_rect.row - combined_scroll;
                    let offset_prims: Vec<GpuPrimitive> = raw_prims
                        .into_iter()
                        .filter_map(|p| {
                            prepare_offscreen_primitive(
                                p,
                                col_off,
                                row_off,
                                scaled_cell_w,
                                scaled_cell_h,
                                vp_w,
                                vp_h,
                                px_scale,
                                &job.key,
                            )
                        })
                        .collect();

                    let segments = split_prim_segment_ranges(
                        &offset_prims,
                        content_scissor,
                        scaled_cell_w,
                        scaled_cell_h,
                    );
                    for (seg_scissor, seg_range) in &segments {
                        enc.setScissorRect(mtl_scissor(*seg_scissor));
                        self.draw_dynamic_segment_all(
                            &enc,
                            *seg_scissor,
                            &offset_prims[seg_range.clone()],
                            atlas_texture,
                            scaled_cell_w,
                            scaled_cell_h,
                            vp_w,
                            vp_h,
                            image_load_budget,
                            render_time_seconds,
                        );
                    }
                    enc.setScissorRect(mtl_scissor(content_scissor));
                }
            }

            enc.endEncoding();

            // Hardware mipmap generation inside the same command buffer.
            if texture.mipmapLevelCount() > 1
                && let Some(blit) = cmdbuf.blitCommandEncoder()
            {
                blit.generateMipmapsForTexture(&texture);
                blit.endEncoding();
            }

            if let Some(entry) = self.surfaces.entries.get_mut(&job.key) {
                entry.content_px = job.content_px;
                entry.stamp = job.stamp.clone();
                entry.last_used_frame = frame_idx;
            }
        }
    }
}
