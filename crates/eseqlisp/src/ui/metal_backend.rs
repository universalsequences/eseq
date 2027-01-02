/// Metal GPU backend for eseqlisp.
#[cfg(target_os = "macos")]
mod inner {
    use std::collections::hash_map::DefaultHasher;
    use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
    use std::fs;
    use std::hash::{Hash, Hasher};
    use std::ops::Range;
    use std::path::PathBuf;
    use std::ptr::NonNull;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, mpsc};
    use std::time::{Duration, Instant};

    use crossterm::event::{
        Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent,
        MouseEventKind,
    };
    use objc2::rc::Retained;
    use objc2::runtime::ProtocolObject;
    use objc2_app_kit::NSView;
    use objc2_core_foundation::CGSize;
    use objc2_foundation::NSString;
    use objc2_metal::{
        MTLBlendFactor, MTLBuffer, MTLClearColor, MTLCommandBuffer, MTLCommandBufferStatus,
        MTLCommandEncoder, MTLCommandQueue, MTLCreateSystemDefaultDevice, MTLDevice, MTLLibrary,
        MTLLoadAction, MTLOrigin, MTLPixelFormat, MTLPrimitiveType, MTLRegion,
        MTLRenderCommandEncoder, MTLRenderPassDescriptor, MTLRenderPipelineDescriptor,
        MTLRenderPipelineState, MTLResourceOptions, MTLScissorRect, MTLSize, MTLStorageMode,
        MTLStoreAction, MTLTexture, MTLTextureDescriptor, MTLTextureUsage,
        MTLBlitCommandEncoder, MTLCompareFunction, MTLDepthStencilDescriptor,
        MTLDepthStencilState, MTLStencilDescriptor, MTLStencilOperation,
    };
    use objc2_quartz_core::{CAMetalDrawable, CAMetalLayer};
    use winit::{
        dpi::{LogicalSize, PhysicalPosition},
        event::{
            DeviceEvent, ElementState, Event as WEvent, MouseButton as WMouseButton, TouchPhase,
            WindowEvent,
        },
        event_loop::{ControlFlow, EventLoop},
        keyboard::{Key, KeyCode as WinitKeyCode, NamedKey, PhysicalKey},
        platform::{
            macos::WindowBuilderExtMacOS, pump_events::EventLoopExtPumpEvents,
            run_on_demand::EventLoopExtRunOnDemand,
        },
        raw_window_handle::{HasWindowHandle, RawWindowHandle},
        window::{CursorIcon, Window},
    };

    use crate::ui::pointer_input::HiddenDrag;
    use crate::ui::metal_buffer_pool::{BufferLease, MetalBufferPool};

    use crate::audio::sample::get_registered_sample;
    use crate::backend::{
        AUTOCOMPLETE_ANCHOR_GAP_PX, AUTOCOMPLETE_PANEL_BORDER_WIDTH_PX,
        AUTOCOMPLETE_PANEL_CORNER_RADIUS_PX, AUTOCOMPLETE_ROW_CORNER_RADIUS_PX,
        AUTOCOMPLETE_TEXT_CELL_SCALE, Backend, BackendError, BackendEvent, Color, RenderFrame,
        TOAST_BORDER_WIDTH_PX, TOAST_CORNER_RADIUS_PX, TiledRenderFrame, completion_panel_columns,
        toast_colors, toast_loading_shapes, toast_placement, toast_shadow_shapes, TOAST_CLOSE_GLYPH,
    };
    use crate::glyph_atlas::{
        MetalGlyphAtlas as GlyphAtlas,
        MetalProportionalGlyphAtlas as ProportionalGlyphAtlas,
        FaceFonts, TextFace,
    };
    use crate::layout::{LayoutNode, Rect, TextMeasurer};
    use crate::live_audio;
    use crate::theme;
    use crate::ui::gpu_geometry::{
        ClipStack, ImageVertex, LiveSpectrogramInstance, PATCH_CABLE_STYLE_PATCHER,
        PatchCableInstance, SOLID_CABLE_RADIUS_DESIGN_PX, SOLID_CABLE_TENSION, ScissorRect,
        SolidCablePath, Vertex, WaveformInstance, WavetableInstance, push_solid_quad_vertices,
        push_solid_rect_vertices, solid_cable_instance,
    };
    use crate::vm::Value;
    use crate::widget_render::{self, WidgetInstance, WidgetViewport};

    /// Lightweight TextMeasurer that delegates to `SizedFontCache` for font
    /// metrics without needing a GPU atlas. Used by the layout engine.
    ///
    /// The effective scale (`window_scale_factor * ui_zoom`) is shared with the
    /// backend through an atomic so layout metrics track runtime zoom and
    /// monitor DPI changes without re-registering the measurer.
    pub(crate) struct PropTextMeasurer {
        fonts: std::cell::RefCell<FaceFonts>,
        scale_bits: Arc<AtomicU64>,
        built_scale_bits: std::cell::Cell<u64>,
    }

    impl PropTextMeasurer {
        pub(crate) fn new(scale_bits: Arc<AtomicU64>) -> Option<Self> {
            let bits = scale_bits.load(Ordering::Relaxed);
            let fonts = FaceFonts::new(f64::from_bits(bits))?;
            Some(Self {
                fonts: std::cell::RefCell::new(fonts),
                scale_bits,
                built_scale_bits: std::cell::Cell::new(bits),
            })
        }

        fn sync_scale(&self) {
            let bits = self.scale_bits.load(Ordering::Relaxed);
            if bits == self.built_scale_bits.get() {
                return;
            }
            if let Some(fonts) = FaceFonts::new(f64::from_bits(bits)) {
                *self.fonts.borrow_mut() = fonts;
            }
            self.built_scale_bits.set(bits);
        }
    }

    impl TextMeasurer for PropTextMeasurer {
        fn measure_text_px(&self, text: &str, font_size: f32) -> f32 {
            if text.is_empty() {
                return 0.0;
            }
            self.sync_scale();
            let size_tenths = (font_size * 10.0).round() as u16;
            self.fonts.borrow_mut().regular.measure_text(text, size_tenths)
        }

        fn line_height_px(&self, font_size: f32) -> f32 {
            self.sync_scale();
            let size_tenths = (font_size * 10.0).round() as u16;
            self.fonts.borrow_mut().regular.line_height(size_tenths)
        }

        fn cap_height_px(&self, font_size: f32) -> f32 {
            self.sync_scale();
            let size_tenths = (font_size * 10.0).round() as u16;
            self.fonts.borrow_mut().regular.cap_height(size_tenths)
        }
        fn descent_px(&self, font_size: f32) -> f32 {
            self.sync_scale();
            let size_tenths = (font_size * 10.0).round() as u16;
            self.fonts.borrow_mut().regular.descent(size_tenths)
        }
        fn text_ink_extents_px(&self, text: &str, font_size: f32) -> (f32, f32) {
            self.sync_scale();
            let size_tenths = (font_size * 10.0).round() as u16;
            self.fonts.borrow().regular.text_ink_extents(text, size_tenths)
        }
        fn measure_text_face_px(&self, text: &str, font_size: f32, face: TextFace) -> f32 {
            if text.is_empty() {
                return 0.0;
            }
            self.sync_scale();
            let size_tenths = (font_size * 10.0).round() as u16;
            self.fonts.borrow_mut().get_mut(face).measure_text(text, size_tenths)
        }
        fn char_advance_face_px(&self, ch: char, font_size: f32, face: TextFace) -> f32 {
            self.sync_scale();
            let size_tenths = (font_size * 10.0).round() as u16;
            self.fonts.borrow_mut().get_mut(face).char_advance(ch, size_tenths)
        }
        fn cap_height_face_px(&self, font_size: f32, face: TextFace) -> f32 {
            self.sync_scale();
            let size_tenths = (font_size * 10.0).round() as u16;
            self.fonts.borrow_mut().get_mut(face).cap_height(size_tenths)
        }
    }

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub enum TiledRenderStatus {
        Presented,
        NotPresented,
    }

    /// Reusable offscreen destination for the production tiled render path.
    pub struct TiledCaptureTarget {
        texture: Retained<ProtocolObject<dyn MTLTexture>>,
    }

    #[derive(Clone, Copy, Debug, Default, serde::Serialize)]
    pub struct TiledCaptureTiming {
        /// CPU preparation and submission, excluding the GPU completion wait.
        pub cpu_ms: f64,
        pub scene_ms: f64,
        pub gpu_ms: f64,
        pub static_allocations: u64,
        pub gpu_buffer_allocations: u64,
        pub storage_reuses: u64,
        pub geometry_upload_bytes: usize,
        pub storage_spare_bytes: usize,
        pub storage_in_flight_frames: usize,
        pub storage_wait_ms: f64,
        pub primitives: u64,
        pub draw_commands: u64,
        pub visited_nodes: usize,
        pub rebuilt_nodes: usize,
        pub reused_nodes: usize,
        pub culled_nodes: usize,
        pub reindexed_nodes: usize,
        pub bounds_refreshed_nodes: usize,
        pub paint_reasons: crate::widget_render::retained_scene::PaintReasons,
        pub cache_hits: u64,
        pub cache_misses: u64,
        /// Only the changed rectangles were redrawn.
        pub partial: bool,
        pub damage_rects: usize,
    }

    /// What one encoding of a tiled frame came to.
    enum TiledPass {
        Done((TiledRenderStatus, TiledCaptureTiming, Option<Retained<ProtocolObject<dyn MTLCommandBuffer>>>)),
        /// A partial frame that kept stale pixels: not shown, draw it in full.
        Stale,
    }

    impl MetalBackend {
        pub fn create_tiled_capture_target(
            &self, width: u32, height: u32,
        ) -> Result<TiledCaptureTarget, BackendError> {
            if width == 0 || height == 0 {
                return Err(BackendError::MetalError);
            }
            let desc = MTLTextureDescriptor::new();
            desc.setPixelFormat(MTLPixelFormat::BGRA8Unorm);
            unsafe {
                desc.setWidth(width as usize);
                desc.setHeight(height as usize);
            }
            desc.setStorageMode(MTLStorageMode::Shared);
            desc.setUsage(MTLTextureUsage::RenderTarget | MTLTextureUsage::ShaderRead);
            let texture = self.device.newTextureWithDescriptor(&desc)
                .ok_or(BackendError::MetalError)?;
            Ok(TiledCaptureTarget { texture })
        }

        /// Uses the live tiled renderer, then waits so readback and GPU timing
        /// are valid. No drawable, window, audio device, or alternate renderer.
        pub fn render_tiled_capture(
            &mut self, tiled: &TiledRenderFrame, target: &TiledCaptureTarget,
        ) -> Result<TiledCaptureTiming, BackendError> {
            let (status, mut timing, command_buffer) = self.render_tiled_target(tiled, Some(target))?;
            if status != TiledRenderStatus::Presented {
                return Err(BackendError::MetalError);
            }
            let command_buffer = command_buffer.ok_or(BackendError::MetalError)?;
            command_buffer.waitUntilCompleted();
            if command_buffer.status() == MTLCommandBufferStatus::Error {
                return Err(BackendError::MetalError);
            }
            timing.gpu_ms = (command_buffer.GPUEndTime() - command_buffer.GPUStartTime()) * 1000.0;
            Ok(timing)
        }
    }

    impl MetalBackend {
        /// [`Self::render_tiled_capture`] with damage tracking bypassed: the
        /// whole frame is redrawn. A partial frame must match it exactly.
        pub fn render_tiled_capture_full(
            &mut self, tiled: &TiledRenderFrame, target: &TiledCaptureTarget,
        ) -> Result<TiledCaptureTiming, BackendError> {
            let TiledPass::Done((status, timing, command_buffer)) =
                self.render_tiled_pass(tiled, Some(target), true)?
            else {
                return Err(BackendError::MetalError);
            };
            if status != TiledRenderStatus::Presented {
                return Err(BackendError::MetalError);
            }
            let command_buffer = command_buffer.ok_or(BackendError::MetalError)?;
            command_buffer.waitUntilCompleted();
            if command_buffer.status() == MTLCommandBufferStatus::Error {
                return Err(BackendError::MetalError);
            }
            Ok(timing)
        }
    }

    impl TiledCaptureTarget {
        pub fn rgba(&self) -> Vec<u8> {
            let (width, height) = (self.texture.width() as u32, self.texture.height() as u32);
            self.rgba_region(crate::ui::capture::PixelRegion { x: 0, y: 0, width, height }).1
        }

        /// The target's RGBA pixels in `region`, clamped to the target, and
        /// the clamped region.
        pub fn rgba_region(
            &self,
            region: crate::ui::capture::PixelRegion,
        ) -> (crate::ui::capture::PixelRegion, Vec<u8>) {
            let (width, height) = (self.texture.width() as u32, self.texture.height() as u32);
            let x = region.x.min(width);
            let y = region.y.min(height);
            let region = crate::ui::capture::PixelRegion {
                x, y, width: region.width.min(width - x), height: region.height.min(height - y),
            };
            let mut pixels = vec![0u8; region.width as usize * region.height as usize * 4];
            if !pixels.is_empty() {
                unsafe {
                    self.texture.getBytes_bytesPerRow_fromRegion_mipmapLevel(
                        NonNull::new(pixels.as_mut_ptr().cast()).unwrap(), region.width as usize * 4,
                        MTLRegion {
                            origin: MTLOrigin { x: x as usize, y: y as usize, z: 0 },
                            size: MTLSize { width: region.width as usize, height: region.height as usize, depth: 1 },
                        }, 0,
                    );
                }
            }
            for pixel in pixels.chunks_exact_mut(4) {
                pixel.swap(0, 2);
            }
            (region, pixels)
        }

        /// The target's pixels in `region` as a PNG, each PNG pixel `scale`
        /// target pixels across.
        pub fn region_png(&self, region: crate::ui::capture::PixelRegion, scale: u32) -> Result<Vec<u8>, String> {
            let (region, pixels) = self.rgba_region(region);
            let image = image::RgbaImage::from_raw(region.width, region.height, pixels)
                .ok_or("the region's pixels do not fit its size")?;
            let scale = scale.max(1);
            let image = if scale > 1 {
                image::imageops::resize(&image, (image.width() / scale).max(1), (image.height() / scale).max(1),
                    image::imageops::FilterType::Triangle)
            } else {
                image
            };
            let mut png = Vec::new();
            image::DynamicImage::ImageRgba8(image)
                .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
                .map_err(|error| error.to_string())?;
            Ok(png)
        }

        pub fn save_png(&self, path: &std::path::Path) -> Result<(), image::ImageError> {
            image::save_buffer_with_format(path, &self.rgba(),
                self.texture.width() as u32, self.texture.height() as u32,
                image::ColorType::Rgba8, image::ImageFormat::Png)
        }
    }

    // ── Shader source ─────────────────────────────────────────────────────────
    //
    // Buffer-based vertex input: no vertex descriptor needed.
    // Glyph atlas pixels and UVs use the same explicit top-left, Y-down
    // convention as Metal textures; no backend-specific flip is required.
    pub const SHADER_SRC: &str = r#"
#include <metal_stdlib>
using namespace metal;

struct Vertex {
    float2 position;
    float2 uv;
    float4 fg;
    float4 bg;
};

struct Varyings {
    float4 position [[position]];
    float2 uv;
    float4 fg;
    float4 bg;
};

vertex Varyings vert(
    uint                    vid   [[vertex_id]],
    device const Vertex*    verts [[buffer(0)]],
    constant float4& frame [[buffer(1)]])
{
    Vertex v = verts[vid];
    Varyings out;
    out.position = float4(v.position + frame.xy, 0.0, 1.0);
    out.uv  = v.uv;
    out.fg  = v.fg;
    out.bg  = v.bg;
    return out;
}

fragment float4 frag(
    Varyings              in    [[stage_in]],
    texture2d<float>      atlas [[texture(0)]])
{
    constexpr sampler s(filter::nearest);
    float coverage = atlas.sample(s, in.uv).r;
    return mix(in.bg, in.fg, coverage);
}
"#;

    /// Fragment shader for proportional text — identical to the main text shader
    /// but uses bilinear filtering instead of nearest-neighbor. Proportional glyphs
    /// land on sub-pixel boundaries, so linear filtering produces smooth edges.
    /// Fragment shader for proportional text. Uses linear filtering and alpha
    /// blending so that glyph quads overlay each other without clipping.
    /// The background rect is drawn separately; glyphs are composited on top.
    pub const PROP_FRAG_SRC: &str = r#"
#include <metal_stdlib>
using namespace metal;

struct Varyings {
    float4 position [[position]];
    float2 uv;
    float4 fg;
    float4 bg;
};

fragment float4 prop_frag(
    Varyings              in    [[stage_in]],
    texture2d<float>      atlas [[texture(0)]])
{
    constexpr sampler s(filter::linear);
    float coverage = atlas.sample(s, in.uv).r;
    // Output foreground color with coverage as alpha.
    // The pipeline uses standard alpha blending (srcAlpha, 1-srcAlpha)
    // so glyphs composite over the background rect without clipping neighbors.
    // bg.a is how far a run that overruns its width has faded out here.
    return float4(in.fg.rgb, in.fg.a * coverage * (1.0 - in.bg.a));
}
"#;

    pub const IMAGE_SHADER_SRC: &str = r#"
#include <metal_stdlib>
using namespace metal;

struct ImageVertex {
    packed_float2 position;
    packed_float2 uv;
    float  opacity;
    packed_float2 local_pos;
    packed_float2 half_size;
    float  radius;
    float  rotation;
    float  clip_circle;
};

struct ImageVaryings {
    float4 position [[position]];
    float2 uv;
    float  opacity;
    float2 local_pos;
    float2 half_size;
    float  radius;
    float  rotation;
    float  clip_circle;
};

vertex ImageVaryings image_vert(
    uint vid [[vertex_id]],
    device const ImageVertex* verts [[buffer(0)]])
{
    ImageVertex v = verts[vid];
    ImageVaryings out;
    out.position = float4(v.position, 0.0, 1.0);
    out.uv = v.uv;
    out.opacity = v.opacity;
    out.local_pos = v.local_pos;
    out.half_size = v.half_size;
    out.radius = v.radius;
    out.rotation = v.rotation;
    out.clip_circle = v.clip_circle;
    return out;
}

float image_rounded_rect_sdf(float2 p, float2 half_size, float radius) {
    float2 q = abs(p) - half_size + radius;
    return length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - radius;
}

fragment float4 image_frag(
    ImageVaryings in [[stage_in]],
    texture2d<float> image_tex [[texture(0)]])
{
    constexpr sampler s(address::clamp_to_edge, filter::linear, mip_filter::linear);
    float2 uv = in.uv;
    if (abs(in.rotation) > 0.0001) {
        float c = cos(in.rotation);
        float sn = sin(in.rotation);
        float2 p = uv - float2(0.5, 0.5);
        uv = float2(c * p.x - sn * p.y, sn * p.x + c * p.y) + float2(0.5, 0.5);
    }
    float4 color = image_tex.sample(s, uv);
    if (in.clip_circle > 0.5) {
        float d = length(in.local_pos) - min(in.half_size.x, in.half_size.y);
        float aa = max(fwidth(d), 0.001);
        color.a *= smoothstep(aa, -aa, d);
    } else if (in.radius > 0.0) {
        float radius = min(in.radius, min(in.half_size.x, in.half_size.y));
        float d = image_rounded_rect_sdf(in.local_pos, in.half_size, radius);
        float aa = max(fwidth(d), 0.001);
        color.a *= smoothstep(aa, -aa, d);
    }
    color.a *= in.opacity;
    return color;
}
"#;

    pub const PATCH_CABLE_SHADER_SRC: &str = r#"
#include <metal_stdlib>
using namespace metal;

struct PatchCableInstance {
    packed_float2 ndc_min;
    packed_float2 ndc_max;
    packed_float2 bounds_min;
    packed_float2 bounds_max;
    packed_float2 start;
    packed_float2 control1;
    packed_float2 control2;
    packed_float2 end;
    float4 color;
    float radius_px;
    float is_segmented;
    float segment_y_px;
    float corner_radius_px;
    float style;
    float plug_radius_px;
    packed_float2 plug_levels;
    packed_float4 end_plug_color;
    packed_float4 dash_px;
    packed_float4 alt_color;
};

struct PatchCableVaryings {
    float4 position [[position]];
    float2 pixel_pos;
    float2 start;
    float2 control1;
    float2 control2;
    float2 end;
    float4 color;
    float radius_px;
    float is_segmented;
    float segment_y_px;
    float corner_radius_px;
    float style;
    float plug_radius_px;
    float2 plug_levels;
    float4 end_plug_color;
    float2 dash_px;
    float4 alt_color;
};

float2 patch_cable_quad_corner(uint vid) {
    switch (vid) {
        case 0: return float2(0.0, 0.0);
        case 1: return float2(0.0, 1.0);
        case 2: return float2(1.0, 0.0);
        case 3: return float2(1.0, 0.0);
        case 4: return float2(0.0, 1.0);
        default: return float2(1.0, 1.0);
    }
}

vertex PatchCableVaryings patch_cable_vert(
    uint vid [[vertex_id]],
    uint iid [[instance_id]],
    device const PatchCableInstance* instances [[buffer(0)]])
{
    PatchCableInstance cable = instances[iid];
    float2 uv = patch_cable_quad_corner(vid);
    PatchCableVaryings out;
    float2 ndc_pos = mix(float2(cable.ndc_min), float2(cable.ndc_max), uv);
    out.position = float4(ndc_pos, 0.0, 1.0);
    out.pixel_pos = mix(float2(cable.bounds_min), float2(cable.bounds_max), uv);
    out.start = float2(cable.start);
    out.control1 = float2(cable.control1);
    out.control2 = float2(cable.control2);
    out.end = float2(cable.end);
    out.color = cable.color;
    out.radius_px = cable.radius_px;
    out.is_segmented = cable.is_segmented;
    out.segment_y_px = cable.segment_y_px;
    out.corner_radius_px = cable.corner_radius_px;
    out.style = cable.style;
    out.plug_radius_px = cable.plug_radius_px;
    out.plug_levels = float2(cable.plug_levels);
    out.end_plug_color = float4(cable.end_plug_color);
    out.dash_px = float4(cable.dash_px).xy;
    out.alt_color = float4(cable.alt_color);
    return out;
}

float2 patch_cable_bezier(float2 p0, float2 p1, float2 p2, float2 p3, float t) {
    float u = 1.0 - t;
    float tt = t * t;
    float uu = u * u;
    return (uu * u) * p0
        + (3.0 * uu * t) * p1
        + (3.0 * u * tt) * p2
        + (tt * t) * p3;
}

float patch_cable_curve_distance(
    float2 p,
    float2 p0,
    float2 p1,
    float2 p2,
    float2 p3)
{
    float min_dist = 1.0e6;
    for (int i = 0; i < 24; i++) {
        float t1 = float(i) / 24.0;
        float t2 = float(i + 1) / 24.0;
        float2 seg_start = patch_cable_bezier(p0, p1, p2, p3, t1);
        float2 seg_end = patch_cable_bezier(p0, p1, p2, p3, t2);
        float2 seg_vec = seg_end - seg_start;
        float seg_len_sq = max(dot(seg_vec, seg_vec), 0.0001);
        float t = clamp(dot(p - seg_start, seg_vec) / seg_len_sq, 0.0, 1.0);
        min_dist = min(min_dist, length(p - (seg_start + t * seg_vec)));
    }
    return min_dist;
}

float patch_cable_segment_distance(float2 point, float2 seg_start, float2 seg_end) {
    float2 seg_vec = seg_end - seg_start;
    float seg_len_sq = dot(seg_vec, seg_vec);
    if (seg_len_sq < 0.00001) {
        return length(point - seg_start);
    }
    float t = clamp(dot(point - seg_start, seg_vec) / seg_len_sq, 0.0, 1.0);
    return length(point - (seg_start + t * seg_vec));
}

float patch_cable_arc_distance(float2 point, float2 center, float radius, float2 corner) {
    float2 to_corner = corner - center;
    float2 to_point = point - center;
    bool valid_x = (to_corner.x > 0.0) ? (to_point.x >= 0.0) : (to_point.x <= 0.0);
    bool valid_y = (to_corner.y > 0.0) ? (to_point.y >= 0.0) : (to_point.y <= 0.0);
    if (valid_x && valid_y) {
        return abs(length(to_point) - radius);
    }
    return 1000000.0;
}

float patch_cable_segmented_distance_y_up(
    float2 p,
    float2 start,
    float2 end,
    float segment_y,
    float corner_radius)
{
    bool needs_five = end.y > segment_y;
    if (!needs_five) {
        bool going_down1 = start.y > segment_y;
        bool going_right = end.x > start.x;
        bool going_down2 = end.y < segment_y;
        float2 corner1 = float2(start.x, segment_y);
        float2 corner2 = float2(end.x, segment_y);
        float2 corner1_center;
        float2 corner2_center;
        if (going_down1) {
            corner1_center = going_right
                ? float2(start.x + corner_radius, segment_y + corner_radius)
                : float2(start.x - corner_radius, segment_y + corner_radius);
        } else {
            corner1_center = going_right
                ? float2(start.x + corner_radius, segment_y - corner_radius)
                : float2(start.x - corner_radius, segment_y - corner_radius);
        }
        if (going_down2) {
            corner2_center = going_right
                ? float2(end.x - corner_radius, segment_y - corner_radius)
                : float2(end.x + corner_radius, segment_y - corner_radius);
        } else {
            corner2_center = going_right
                ? float2(end.x - corner_radius, segment_y + corner_radius)
                : float2(end.x + corner_radius, segment_y + corner_radius);
        }
        float2 seg1_end = float2(start.x, going_down1 ? segment_y + corner_radius : segment_y - corner_radius);
        float2 seg3_start = float2(end.x, going_down2 ? segment_y - corner_radius : segment_y + corner_radius);
        float2 seg2_start = float2(going_right ? start.x + corner_radius : start.x - corner_radius, segment_y);
        float2 seg2_end = float2(going_right ? end.x - corner_radius : end.x + corner_radius, segment_y);
        return min(
            min(min(patch_cable_segment_distance(p, start, seg1_end), patch_cable_segment_distance(p, seg2_start, seg2_end)),
                min(patch_cable_segment_distance(p, seg3_start, end), patch_cable_arc_distance(p, corner1_center, corner_radius, corner1))),
            patch_cable_arc_distance(p, corner2_center, corner_radius, corner2));
    }

    bool going_right = end.x > start.x;
    float clearance = corner_radius * 2.0;
    float turnaround_y = end.y + clearance;
    float turnaround_x = end.x - clearance;
    bool seg4_going_right = end.x > turnaround_x;
    float2 corner1 = float2(start.x, segment_y);
    float2 corner1_center = going_right
        ? float2(start.x + corner_radius, segment_y + corner_radius)
        : float2(start.x - corner_radius, segment_y + corner_radius);
    float2 seg1_end = float2(start.x, segment_y + corner_radius);
    float2 corner2 = float2(turnaround_x, segment_y);
    float2 corner2_center = going_right
        ? float2(turnaround_x - corner_radius, segment_y + corner_radius)
        : float2(turnaround_x + corner_radius, segment_y + corner_radius);
    float2 seg2_start = float2(going_right ? start.x + corner_radius : start.x - corner_radius, segment_y);
    float2 seg2_end = float2(going_right ? turnaround_x - corner_radius : turnaround_x + corner_radius, segment_y);
    float2 corner3 = float2(turnaround_x, turnaround_y);
    float2 corner3_center = seg4_going_right
        ? float2(turnaround_x + corner_radius, turnaround_y - corner_radius)
        : float2(turnaround_x - corner_radius, turnaround_y - corner_radius);
    float2 seg3_start = float2(turnaround_x, segment_y + corner_radius);
    float2 seg3_end = float2(turnaround_x, turnaround_y - corner_radius);
    float2 corner4 = float2(end.x, turnaround_y);
    float2 corner4_center = seg4_going_right
        ? float2(end.x - corner_radius, turnaround_y - corner_radius)
        : float2(end.x + corner_radius, turnaround_y - corner_radius);
    float2 seg4_start = float2(seg4_going_right ? turnaround_x + corner_radius : turnaround_x - corner_radius, turnaround_y);
    float2 seg4_end = float2(seg4_going_right ? end.x - corner_radius : end.x + corner_radius, turnaround_y);
    float2 seg5_start = float2(end.x, turnaround_y - corner_radius);
    float min_seg = min(
        min(min(patch_cable_segment_distance(p, start, seg1_end), patch_cable_segment_distance(p, seg2_start, seg2_end)),
            min(patch_cable_segment_distance(p, seg3_start, seg3_end), patch_cable_segment_distance(p, seg4_start, seg4_end))),
        patch_cable_segment_distance(p, seg5_start, end));
    float min_corner = min(
        min(patch_cable_arc_distance(p, corner1_center, corner_radius, corner1),
            patch_cable_arc_distance(p, corner2_center, corner_radius, corner2)),
        min(patch_cable_arc_distance(p, corner3_center, corner_radius, corner3),
            patch_cable_arc_distance(p, corner4_center, corner_radius, corner4)));
    return min(min_seg, min_corner);
}

float patch_cable_segmented_distance(
    float2 p,
    float2 start,
    float2 end,
    float segment_y_px,
    float corner_radius)
{
    return patch_cable_segmented_distance_y_up(
        float2(p.x, -p.y),
        float2(start.x, -start.y),
        float2(end.x, -end.y),
        -segment_y_px,
        corner_radius);
}

// Dashed cables need the arc length from `start` at the closest point, not
// just the distance. These variants walk the same geometry as the plain
// distance functions above, accumulating length piece by piece; solid cables
// never call them, so they pay nothing for dashes.
struct PatchCableArcProbe {
    float best;
    float best_s;
    float acc;
};

void patch_cable_probe_segment(thread PatchCableArcProbe &probe, float2 p, float2 a, float2 b) {
    float2 v = b - a;
    float len_sq = dot(v, v);
    float len = sqrt(len_sq);
    float t = len_sq < 0.00001 ? 0.0 : clamp(dot(p - a, v) / len_sq, 0.0, 1.0);
    float d = length(p - (a + t * v));
    if (d < probe.best) {
        probe.best = d;
        probe.best_s = probe.acc + t * len;
    }
    probe.acc += len;
}

void patch_cable_probe_arc(
    thread PatchCableArcProbe &probe,
    float2 p,
    float2 center,
    float radius,
    float2 corner,
    float2 from)
{
    float d = patch_cable_arc_distance(p, center, radius, corner);
    if (d < probe.best) {
        float2 a = from - center;
        float2 b = p - center;
        float denom = max(length(a) * length(b), 0.0001);
        float angle = acos(clamp(dot(a, b) / denom, -1.0, 1.0));
        probe.best = d;
        probe.best_s = probe.acc + min(angle, M_PI_2_F) * radius;
    }
    probe.acc += M_PI_2_F * radius;
}

float2 patch_cable_curve_distance_arc(float2 p, float2 p0, float2 p1, float2 p2, float2 p3)
{
    PatchCableArcProbe probe = { 1.0e6, 0.0, 0.0 };
    float2 seg_start = p0;
    for (int i = 0; i < 24; i++) {
        float2 seg_end = patch_cable_bezier(p0, p1, p2, p3, float(i + 1) / 24.0);
        patch_cable_probe_segment(probe, p, seg_start, seg_end);
        seg_start = seg_end;
    }
    return float2(probe.best, probe.best_s);
}

float2 patch_cable_segmented_distance_arc_y_up(
    float2 p,
    float2 start,
    float2 end,
    float segment_y,
    float corner_radius)
{
    PatchCableArcProbe probe = { 1.0e6, 0.0, 0.0 };
    bool needs_five = end.y > segment_y;
    if (!needs_five) {
        bool going_down1 = start.y > segment_y;
        bool going_right = end.x > start.x;
        bool going_down2 = end.y < segment_y;
        float2 corner1 = float2(start.x, segment_y);
        float2 corner2 = float2(end.x, segment_y);
        float2 corner1_center;
        float2 corner2_center;
        if (going_down1) {
            corner1_center = going_right
                ? float2(start.x + corner_radius, segment_y + corner_radius)
                : float2(start.x - corner_radius, segment_y + corner_radius);
        } else {
            corner1_center = going_right
                ? float2(start.x + corner_radius, segment_y - corner_radius)
                : float2(start.x - corner_radius, segment_y - corner_radius);
        }
        if (going_down2) {
            corner2_center = going_right
                ? float2(end.x - corner_radius, segment_y - corner_radius)
                : float2(end.x + corner_radius, segment_y - corner_radius);
        } else {
            corner2_center = going_right
                ? float2(end.x - corner_radius, segment_y + corner_radius)
                : float2(end.x + corner_radius, segment_y + corner_radius);
        }
        float2 seg1_end = float2(start.x, going_down1 ? segment_y + corner_radius : segment_y - corner_radius);
        float2 seg3_start = float2(end.x, going_down2 ? segment_y - corner_radius : segment_y + corner_radius);
        float2 seg2_start = float2(going_right ? start.x + corner_radius : start.x - corner_radius, segment_y);
        float2 seg2_end = float2(going_right ? end.x - corner_radius : end.x + corner_radius, segment_y);
        patch_cable_probe_segment(probe, p, start, seg1_end);
        patch_cable_probe_arc(probe, p, corner1_center, corner_radius, corner1, seg1_end);
        patch_cable_probe_segment(probe, p, seg2_start, seg2_end);
        patch_cable_probe_arc(probe, p, corner2_center, corner_radius, corner2, seg2_end);
        patch_cable_probe_segment(probe, p, seg3_start, end);
        return float2(probe.best, probe.best_s);
    }

    bool going_right = end.x > start.x;
    float clearance = corner_radius * 2.0;
    float turnaround_y = end.y + clearance;
    float turnaround_x = end.x - clearance;
    bool seg4_going_right = end.x > turnaround_x;
    float2 corner1 = float2(start.x, segment_y);
    float2 corner1_center = going_right
        ? float2(start.x + corner_radius, segment_y + corner_radius)
        : float2(start.x - corner_radius, segment_y + corner_radius);
    float2 seg1_end = float2(start.x, segment_y + corner_radius);
    float2 corner2 = float2(turnaround_x, segment_y);
    float2 corner2_center = going_right
        ? float2(turnaround_x - corner_radius, segment_y + corner_radius)
        : float2(turnaround_x + corner_radius, segment_y + corner_radius);
    float2 seg2_start = float2(going_right ? start.x + corner_radius : start.x - corner_radius, segment_y);
    float2 seg2_end = float2(going_right ? turnaround_x - corner_radius : turnaround_x + corner_radius, segment_y);
    float2 corner3 = float2(turnaround_x, turnaround_y);
    float2 corner3_center = seg4_going_right
        ? float2(turnaround_x + corner_radius, turnaround_y - corner_radius)
        : float2(turnaround_x - corner_radius, turnaround_y - corner_radius);
    float2 seg3_start = float2(turnaround_x, segment_y + corner_radius);
    float2 seg3_end = float2(turnaround_x, turnaround_y - corner_radius);
    float2 corner4 = float2(end.x, turnaround_y);
    float2 corner4_center = seg4_going_right
        ? float2(end.x - corner_radius, turnaround_y - corner_radius)
        : float2(end.x + corner_radius, turnaround_y - corner_radius);
    float2 seg4_start = float2(seg4_going_right ? turnaround_x + corner_radius : turnaround_x - corner_radius, turnaround_y);
    float2 seg4_end = float2(seg4_going_right ? end.x - corner_radius : end.x + corner_radius, turnaround_y);
    float2 seg5_start = float2(end.x, turnaround_y - corner_radius);
    patch_cable_probe_segment(probe, p, start, seg1_end);
    patch_cable_probe_arc(probe, p, corner1_center, corner_radius, corner1, seg1_end);
    patch_cable_probe_segment(probe, p, seg2_start, seg2_end);
    patch_cable_probe_arc(probe, p, corner2_center, corner_radius, corner2, seg2_end);
    patch_cable_probe_segment(probe, p, seg3_start, seg3_end);
    patch_cable_probe_arc(probe, p, corner3_center, corner_radius, corner3, seg3_end);
    patch_cable_probe_segment(probe, p, seg4_start, seg4_end);
    patch_cable_probe_arc(probe, p, corner4_center, corner_radius, corner4, seg4_end);
    patch_cable_probe_segment(probe, p, seg5_start, end);
    return float2(probe.best, probe.best_s);
}

float2 patch_cable_segmented_distance_arc(
    float2 p,
    float2 start,
    float2 end,
    float segment_y_px,
    float corner_radius)
{
    return patch_cable_segmented_distance_arc_y_up(
        float2(p.x, -p.y),
        float2(start.x, -start.y),
        float2(end.x, -end.y),
        -segment_y_px,
        corner_radius);
}

fragment float4 patch_cable_frag(PatchCableVaryings in [[stage_in]])
{
    bool dashed = in.dash_px.x > 0.0 && in.dash_px.y > 0.0;
    float min_dist_to_line;
    // Dashed (multichannel) cables: 1 inside a primary-colour run, 0 inside
    // an alternate-colour run. The stroke itself never breaks.
    float primary = 1.0;
    if (dashed) {
        float2 probe = in.is_segmented > 0.5
            ? patch_cable_segmented_distance_arc(
                in.pixel_pos,
                in.start,
                in.end,
                in.segment_y_px,
                in.corner_radius_px)
            : patch_cable_curve_distance_arc(
                in.pixel_pos,
                in.start,
                in.control1,
                in.control2,
                in.end);
        // Signed arc distance to the nearest seam: positive inside a primary
        // run. A pixel-wide ramp keeps the seam antialiased.
        float period = in.dash_px.x + in.dash_px.y;
        float u = probe.y - period * floor(probe.y / period);
        float seam = u <= in.dash_px.x
            ? min(u, in.dash_px.x - u)
            : -min(u - in.dash_px.x, period - u);
        primary = smoothstep(-0.75, 0.75, seam);
        min_dist_to_line = probe.x;
    } else {
        min_dist_to_line = in.is_segmented > 0.5
            ? patch_cable_segmented_distance(
                in.pixel_pos,
                in.start,
                in.end,
                in.segment_y_px,
                in.corner_radius_px)
            : patch_cable_curve_distance(
                in.pixel_pos,
                in.start,
                in.control1,
                in.control2,
                in.end);
    }

    float sdf = min_dist_to_line - in.radius_px;
    bool solid = in.style > 0.5;
    // Solid style: a plug disc over each port, with a dark hole in its
    // centre like a jack, unioned into the body so they share one rim.
    float plug_dist = 1.0e6;
    float plug_level = 0.0;
    bool at_end_plug = false;
    if (solid && in.plug_radius_px > 0.0) {
        float start_dist = length(in.pixel_pos - in.start);
        float end_dist = length(in.pixel_pos - in.end);
        plug_dist = min(start_dist, end_dist);
        at_end_plug = end_dist <= start_dist;
        plug_level = start_dist < end_dist ? in.plug_levels.x : in.plug_levels.y;
        sdf = min(sdf, plug_dist - in.plug_radius_px);
    }
    float derivative = max(fwidth(sdf), 0.0001);
    float alpha = smoothstep(derivative * 0.5, -derivative * 0.5, sdf);

    if (alpha <= 0.0) {
        discard_fragment();
    }

    if (solid) {
        // One flat colour with a thin dark rim so the cable reads over any
        // strip colour.
        float rim_width = max(in.radius_px * 0.34, 0.75);
        float rim_blend = smoothstep(-rim_width - derivative, -rim_width + derivative, sdf);
        // The input end's plug takes the input port's colour.
        float end_plug = (at_end_plug && in.end_plug_color.a > 0.0)
            ? 1.0 - smoothstep(in.plug_radius_px - derivative, in.plug_radius_px + derivative, plug_dist)
            : 0.0;
        float3 base_color = mix(in.color.rgb, in.end_plug_color.rgb, end_plug);
        float3 rim_color = base_color * 0.42;
        float3 cable_color = mix(base_color, rim_color, rim_blend);
        float hole_radius = in.plug_radius_px * 0.40;
        float hole_blend = 1.0 - smoothstep(hole_radius - derivative, hole_radius + derivative, plug_dist);
        // The hole is a jack LED: dark at rest, glowing past the cable's
        // own colour toward white with the port's live signal.
        float3 lit_color = mix(base_color, float3(1.0, 1.0, 1.0), 0.45);
        float3 hole_color = mix(float3(0.04, 0.045, 0.05), lit_color, clamp(plug_level, 0.0, 1.0));
        cable_color = mix(cable_color, hole_color, hole_blend);
        return float4(cable_color, in.color.a * alpha);
    }

    float core_radius = in.radius_px * 0.48;
    float core_blend = 1.0 - smoothstep(
        max(core_radius - derivative, 0.0),
        core_radius + derivative,
        min_dist_to_line);
    float4 base = dashed ? mix(in.alt_color, in.color, primary) : in.color;
    float3 edge_color = base.rgb * 0.58;
    // A dashed (multichannel) cable keeps more of its own colours in the
    // core, so the two-colour stroke reads at a glance rather than as white.
    // Only the primary dashes get the highlight: the alternate dashes keep
    // their theme colour, so a dark alternate (Max mc style) stays dark.
    float core_whiten = dashed ? 0.35 * primary : 0.78;
    float3 core_color = mix(base.rgb, float3(1.0, 1.0, 1.0), core_whiten);
    float3 cable_color = mix(edge_color, core_color, core_blend);
    float edge_alpha_scale = 0.62;
    float alpha_scale = mix(edge_alpha_scale, 1.0, core_blend);

    return float4(cable_color, base.a * alpha * alpha_scale);
}
"#;

    // ── Widget shader source ────────────────────────────────────────────────
    //
    // SDF-based rendering for sliders and toggles. Each widget is one instanced
    // quad (6 vertices from vertex_id). The fragment shader decides color per
    // pixel using UV coordinates and per-instance data.
    // ── Shared shader preamble (instance struct, varyings, SDF utils) ──────

    pub const WIDGET_SHADER_PREAMBLE: &str = r#"
#include <metal_stdlib>
using namespace metal;

// Packed types match Rust's #[repr(C)] layout (4-byte alignment).
struct WidgetInstance {
    packed_float2 ndc_min;
    packed_float2 ndc_max;
    float         value_t;
    float         orientation;
    float         itime;
    packed_float4 uniform_a;
    packed_float4 uniform_b;
    packed_float4 uniform_c;
    packed_float4 uniform_d;
    packed_float4 color_a;
    packed_float4 color_b;
    packed_float4 color_c;
    packed_float4 color_d;
    float         corner_radius;
    float         pixel_aspect;
};

struct WidgetVaryings {
    float4 position [[position]];
    float2 uv;
    float  value_t       [[flat]];
    float  itime         [[flat]];
    float4 uniform_a     [[flat]];
    float4 uniform_b     [[flat]];
    float4 uniform_c     [[flat]];
    float4 uniform_d     [[flat]];
    float4 color_a       [[flat]];
    float4 color_b       [[flat]];
    float4 color_c       [[flat]];
    float4 color_d       [[flat]];
    float  aspect        [[flat]];
    float  corner_radius [[flat]];
    // An SDF widget painting a rounded box's background: the box's
    // normalized corner radius, its output clipped to that shape; 0 = none.
    float  box_clip      [[flat]];
};

float sdf_rounded_rect(float2 p, float2 half_size, float radius) {
    float2 d = abs(p) - half_size + radius;
    return length(max(d, 0.0)) + min(max(d.x, d.y), 0.0) - radius;
}

// Which way a rounded rect's nearest edge faces vertically: +1 on the top
// edge, -1 on the bottom, rolling through the corner arcs. `q` is
// abs(p) - (half_size - radius); uv.y points up, so p.y > 0 is the top.
float rounded_rect_facing(float2 p, float2 q) {
    float2 qc = max(q, 0.0);
    float l = length(qc);
    float ny = l > 1e-5 ? qc.y / l : (q.x > q.y ? 0.0 : 1.0);
    return p.y > 0.0 ? ny : -ny;
}

float compute_border_mask(float2 localPos, float2 outerSize, float cornerRadius,
                          float borderPixels, thread float& outerMask) {
    float outerDist = sdf_rounded_rect(localPos, outerSize, cornerRadius);
    // Isotropic pixel size: fwidth(outerDist) grows up to ~1.41x where the
    // corner arc runs diagonally, fattening the stroke there.
    float pixel = max(max(fwidth(localPos.x), fwidth(localPos.y)), 0.001);
    // Euclidean SDF: the inner contour is the outer one offset inward,
    // uniform thickness by construction.
    float innerDist = outerDist + borderPixels * pixel;
    outerMask = smoothstep(pixel, -pixel, outerDist);
    float innerMask = smoothstep(pixel, -pixel, innerDist);
    return outerMask * (1.0 - innerMask);
}
"#;

    pub const DEFAULT_WIDGET_VERTEX_SHADER: &str = r#"
vertex WidgetVaryings widget_vert(
    uint vid [[vertex_id]],
    uint iid [[instance_id]],
    device const WidgetInstance* instances [[buffer(0)]],
    constant float4& frame [[buffer(1)]])
{
    float2 corners[6] = {
        float2(0, 0), float2(0, 1), float2(1, 0),
        float2(1, 0), float2(0, 1), float2(1, 1)
    };
    float2 corner = corners[vid];
    WidgetInstance inst = instances[iid];
    float2 ndc = mix(inst.ndc_min, inst.ndc_max, corner);
    // Hover/press scale is presentation state. Keep the original quad resident
    // and evaluate its transition from the same frame time as the fragment.
    if (inst.color_d.w < 0.0) {
        float duration = -inst.color_d.w;
        float t = clamp((frame.z - inst.color_d.z) / duration, 0.0, 1.0);
        float eased = fabs(inst.color_b.z - 2.0) < 0.5 ? t * t * (3.0 - 2.0 * t)
            : (fabs(inst.color_b.z - 3.0) < 0.5 ? t : 1.0 - pow(1.0 - t, 3.0));
        float scale = duration <= 0.0001 ? inst.color_d.y : mix(inst.color_d.x, inst.color_d.y, eased);
        float2 center = (inst.ndc_min + inst.ndc_max) * 0.5;
        ndc = center + (ndc - center) * scale;
    }

    WidgetVaryings out;
    out.position = float4(ndc + frame.xy, 0.0, 1.0);
    out.uv = corner;
    out.value_t = inst.value_t;
    out.itime = frame.z;
    out.uniform_a = inst.uniform_a;
    out.uniform_b = inst.uniform_b;
    out.uniform_c = inst.uniform_c;
    out.uniform_d = inst.uniform_d;
    out.color_a = inst.color_a;
    out.color_b = inst.color_b;
    out.color_c = inst.color_c;
    out.color_d = inst.color_d.w < 0.0 ? float4(0.0) : inst.color_d;
    out.aspect = inst.pixel_aspect;
    out.corner_radius = inst.corner_radius;
    out.box_clip = inst.orientation;
    return out;
}
"#;

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::lang::sdf_codegen::{compile_sdf_to_metal, compile_sdf_to_metal_with_state};

        fn parse_one_expr(src: &str) -> crate::parser::Expression {
            let tokens = crate::parser::Parser::new(src.to_string()).parse().unwrap();
            let mut ast = crate::parser::ASTParser::new(tokens);
            ast.parse().unwrap().into_iter().next().unwrap()
        }

        fn compile_widget_shader_source_with_metal(
            vertex_src: Option<&str>,
            fragment_src: &str,
        ) -> Result<(), String> {
            let device = MTLCreateSystemDefaultDevice().ok_or("no Metal device".to_string())?;
            let full_src = format!(
                "{}{}{}",
                WIDGET_SHADER_PREAMBLE,
                vertex_src.unwrap_or(DEFAULT_WIDGET_VERTEX_SHADER),
                fragment_src
            );
            let src_ns = NSString::from_str(&full_src);
            device
                .newLibraryWithSource_options_error(&src_ns, None)
                .map(|_| ())
                .map_err(|err| format!("{:?}", err))
        }

        fn compile_widget_shader_with_metal(shader_src: &str) -> Result<(), String> {
            compile_widget_shader_source_with_metal(None, shader_src)
        }

        #[test]
        fn wavetable_shader_compiles_with_metal() {
            let Some(device) = MTLCreateSystemDefaultDevice() else {
                return; // headless CI without a Metal device
            };
            let src_ns = NSString::from_str(WAVETABLE_SHADER_SRC);
            device
                .newLibraryWithSource_options_error(&src_ns, None)
                .map(|_| ())
                .unwrap_or_else(|err| panic!("wavetable shader failed to compile: {err:?}"));
        }

        fn prop_text_run(text: &str) -> widget_render::GpuProportionalTextPrimitive {
            widget_render::GpuProportionalTextPrimitive {
                row: 2.0,
                col: 3.0,
                align_width: 8.0,
                h_align: 0.5,
                text: text.to_string(),
                font_size: 12.0,
                scale: 1.0,
                fg: Color::rgba(0.8, 0.7, 0.6, 1.0),
                bg: Color::rgba(0.0, 0.0, 0.0, 0.0),
                face: TextFace::Regular,
                fade_width: 0.0,
            }
        }

        #[test]
        fn proportional_text_vertex_key_reuses_unchanged_label() {
            let first = prop_text_run("track");
            let second = prop_text_run("track");

            assert_eq!(
                ProportionalTextVertexKey::new(&first, 10.0, 20.0, 1000.0, 700.0),
                ProportionalTextVertexKey::new(&second, 10.0, 20.0, 1000.0, 700.0)
            );
        }

        #[test]
        fn proportional_text_vertex_key_invalidates_when_text_changes() {
            let first = prop_text_run("1");
            let second = prop_text_run("17");

            assert_ne!(
                ProportionalTextVertexKey::new(&first, 10.0, 20.0, 1000.0, 700.0),
                ProportionalTextVertexKey::new(&second, 10.0, 20.0, 1000.0, 700.0)
            );
        }

        #[test]
        fn proportional_text_vertex_key_invalidates_render_inputs() {
            let base = prop_text_run("track");
            let base_key = ProportionalTextVertexKey::new(&base, 10.0, 20.0, 1000.0, 700.0);

            let mut moved = base.clone();
            moved.col = 4.0;
            assert_ne!(
                base_key,
                ProportionalTextVertexKey::new(&moved, 10.0, 20.0, 1000.0, 700.0)
            );

            let mut resized = base.clone();
            resized.font_size = 13.0;
            assert_ne!(
                base_key,
                ProportionalTextVertexKey::new(&resized, 10.0, 20.0, 1000.0, 700.0)
            );

            let mut recolored = base.clone();
            recolored.fg = Color::rgba(0.2, 0.7, 0.6, 1.0);
            assert_ne!(
                base_key,
                ProportionalTextVertexKey::new(&recolored, 10.0, 20.0, 1000.0, 700.0)
            );

            assert_ne!(
                base_key,
                ProportionalTextVertexKey::new(&base, 11.0, 20.0, 1000.0, 700.0)
            );
        }

        #[test]
        fn registered_widget_shaders_compile_in_metal() {
            for (widget_type, vertex_src, fragment_src) in widget_render::widget_shader_sources(
                widget_render::ShaderBackend::Msl,
            ) {
                compile_widget_shader_source_with_metal(vertex_src, fragment_src)
                    .unwrap_or_else(|err| panic!("{widget_type} widget shader failed: {err}"));
            }
        }

        #[test]
        fn editable_button_surface_shader_compiles_in_metal() {
            compile_widget_shader_with_metal(include_str!("../../shaders/button_surface.metal"))
                .unwrap();
        }

        #[test]
        fn generated_top_level_let_layer_shader_compiles_in_metal() {
            let output = compile_sdf_to_metal(&parse_one_expr(
                "(let ((shape (- (length (vec2 x y)) 0.5)))
                   (sdf/layer
                     (sdf/fill shape
                       (material
                         :color (mix :accent :white (smoothstep -0.1 0.03 d))))))",
            ))
            .unwrap();
            compile_widget_shader_with_metal(&output.shader_source).unwrap();
        }

        /// The theme wash the rack pad and clip cell shaders use: a slot's
        /// alpha read with `dot`, a color rebound in the same `let`, and an
        /// rgb mask that keeps it opaque.
        #[test]
        fn generated_theme_wash_shader_compiles_in_metal() {
            let output = compile_sdf_to_metal_with_state(
                &parse_one_expr(
                    "(let ((wash-k (* wash (dot :accent (vec4 0 0 0 1))))
                           (inner (rgba 0.1 0.1 0.1 1))
                           (inner (+ (* (mix inner :accent wash-k) (vec4 1 1 1 0)) (vec4 0 0 0 1))))
                       (sdf/layer
                         (sdf/fill (- (length (vec2 x y)) 0.5)
                           (material :color inner))))",
                ),
                &["wash".to_string()],
            )
            .unwrap();
            compile_widget_shader_with_metal(&output.shader_source).unwrap();
        }

        #[test]
        fn generated_shadow_material_shader_compiles_in_metal() {
            let output = compile_sdf_to_metal(&parse_one_expr(
                "(let ((shape (- (length (vec2 x y)) 0.5)))
                   (sdf/layer
                     (sdf/fill shape
                       (material
                         :color :accent
                         :shadow (shadow :color (rgba 0 0 0 0.2)
                                         :blur 0.18
                                         :offset (vec2 0 0.05))))))",
            ))
            .unwrap();
            compile_widget_shader_with_metal(&output.shader_source).unwrap();
        }
    }

    pub const WAVETABLE_SHADER_SRC: &str = r#"
#include <metal_stdlib>
using namespace metal;

struct WavetableInstance {
    packed_float2 ndc_min;
    packed_float2 ndc_max;
    float widget_px_w;
    float widget_px_h;
    uint frame_len;
    uint set_base;
    uint waves_in_set;
    float wave_pos;
    float warp;
    float fold;
    uint domain;
    packed_float4 selected_color;
    packed_float4 inactive_color;
    packed_float4 bg_color;
};

struct WavetableVaryings {
    float4 position [[position]];
    float2 uv;
    float widget_px_w [[flat]];
    float widget_px_h [[flat]];
    uint frame_len [[flat]];
    uint set_base [[flat]];
    uint waves_in_set [[flat]];
    float wave_pos [[flat]];
    float warp [[flat]];
    float fold [[flat]];
    uint domain [[flat]];
    float4 selected_color [[flat]];
    float4 inactive_color [[flat]];
    float4 bg_color [[flat]];
};

vertex WavetableVaryings wavetable_vert(
    uint vid [[vertex_id]],
    device const WavetableInstance* instances [[buffer(0)]])
{
    float2 corners[6] = {
        float2(0, 0), float2(0, 1), float2(1, 0),
        float2(1, 0), float2(0, 1), float2(1, 1)
    };
    float2 corner = corners[vid];
    WavetableInstance inst = instances[0];
    float2 ndc = mix(inst.ndc_min, inst.ndc_max, corner);

    WavetableVaryings out;
    out.position = float4(ndc, 0.0, 1.0);
    out.uv = corner; // uv.y is up: (0,0) = bottom-left of the widget
    out.widget_px_w = inst.widget_px_w;
    out.widget_px_h = inst.widget_px_h;
    out.frame_len = inst.frame_len;
    out.set_base = inst.set_base;
    out.waves_in_set = inst.waves_in_set;
    out.wave_pos = inst.wave_pos;
    out.warp = inst.warp;
    out.fold = inst.fold;
    out.domain = inst.domain;
    out.selected_color = inst.selected_color;
    out.inactive_color = inst.inactive_color;
    out.bg_color = inst.bg_color;
    return out;
}

// Mobius phase bend — keep in sync with the wavetable dsp.lisp warp math.
float wt_warp_phase(float p, float warp) {
    float k = 1.0 + 6.0 * warp;
    return (k * p) / (1.0 + (k - 1.0) * p);
}

// Triangle wavefolder — keep in sync with the wavetable dsp.lisp fold math.
float wt_fold(float y, float fold) {
    float g = 1.0 + 6.0 * fold;
    float v = fmod(y * g + 1.0, 4.0);
    if (v < 0.0) { v += 4.0; }
    return 1.0 - fabs(v - 2.0);
}

float wt_sample(device const float* bank, uint base, uint frame_len,
                float phase, float warp, float fold, uint domain)
{
    float p = domain == 1u
        ? clamp(phase, 0.0, 1.0)
        : wt_warp_phase(clamp(phase, 0.0, 1.0), warp);
    float pos = p * float(frame_len - (domain == 1u ? 1u : 0u));
    uint i0 = min(uint(pos), frame_len - 1);
    uint i1 = domain == 1u ? min(i0 + 1, frame_len - 1) : (i0 + 1) % frame_len;
    float y = mix(bank[base + i0], bank[base + i1], pos - float(i0));
    return domain == 1u ? max(y, 0.0) : wt_fold(y, fold);
}

fragment float4 wavetable_frag(
    WavetableVaryings in [[stage_in]],
    device const float* bank [[buffer(1)]])
{
    const float PAD_X = 0.03;
    const float PAD_Y = 0.10;

    uint n = max(in.waves_in_set, 1u);
    uint display_n = min(n, 16u);
    float plot_h = 1.0 - PAD_Y * 2.0;
    float amp_half = plot_h / float(max(display_n, 2u)) * 0.85;
    float plot_px_w = in.widget_px_w * (1.0 - PAD_X * 2.0);

    float u = (in.uv.x - PAD_X) / (1.0 - PAD_X * 2.0);
    bool in_plot = u >= 0.0 && u <= 1.0;
    u = clamp(u, 0.0, 1.0);
    float du = max(fwidth(u), 1e-5);

    float4 col = in.bg_color;

    if (in_plot && in.frame_len >= 2u) {
        // ── inactive waves: wave 0 at the bottom, last at the top ──
        float inactive_acc = 0.0;
        for (uint row = 0; row < display_n; row++) {
            float t = display_n > 1u ? float(row) / float(display_n - 1u) : 0.5;
            uint w = n > 1u ? uint(round(t * float(n - 1u))) : 0u;
            float rowc = PAD_Y + plot_h * t;
            uint base = (in.set_base + w) * in.frame_len;
            float s0 = wt_sample(bank, base, in.frame_len, u, in.warp, in.fold, in.domain);
            float s1 = wt_sample(bank, base, in.frame_len, u + du, in.warp, in.fold, in.domain);
            float y0_px = (rowc + s0 * amp_half) * in.widget_px_h;
            float dy_px = in.uv.y * in.widget_px_h - y0_px;
            float slope = (s1 - s0) * amp_half * in.widget_px_h / (du * plot_px_w);
            float d = fabs(dy_px) / sqrt(1.0 + slope * slope);
            inactive_acc = max(inactive_acc, 1.0 - smoothstep(0.45, 1.35, d));
        }
        col.rgb = mix(col.rgb, in.inactive_color.rgb, inactive_acc * in.inactive_color.a);
        col.a = max(col.a, inactive_acc * in.inactive_color.a);

        // ── selected wave: morph-interpolated at the fractional position ──
        float pos = clamp(in.wave_pos, 0.0, float(n - 1u));
        uint w0 = uint(pos);
        uint w1 = min(w0 + 1u, n - 1u);
        float ft = pos - float(w0);
        float t = n > 1u ? pos / float(n - 1u) : 0.5;
        float rowc = PAD_Y + plot_h * t;
        uint b0 = (in.set_base + w0) * in.frame_len;
        uint b1 = (in.set_base + w1) * in.frame_len;
        float s0 = mix(wt_sample(bank, b0, in.frame_len, u, in.warp, in.fold, in.domain),
                       wt_sample(bank, b1, in.frame_len, u, in.warp, in.fold, in.domain), ft);
        float s1 = mix(wt_sample(bank, b0, in.frame_len, u + du, in.warp, in.fold, in.domain),
                       wt_sample(bank, b1, in.frame_len, u + du, in.warp, in.fold, in.domain), ft);
        float y0_px = (rowc + s0 * amp_half) * in.widget_px_h;
        float dy_px = in.uv.y * in.widget_px_h - y0_px;
        float slope = (s1 - s0) * amp_half * in.widget_px_h / (du * plot_px_w);
        float d = fabs(dy_px) / sqrt(1.0 + slope * slope);
        // soft dark halo behind the selected line so it reads over the grays
        float halo = 1.0 - smoothstep(1.2, 3.2, d);
        col.rgb = mix(col.rgb, in.bg_color.rgb, halo * 0.65);
        float line = 1.0 - smoothstep(0.85, 2.0, d);
        col.rgb = mix(col.rgb, in.selected_color.rgb, line * in.selected_color.a);
        col.a = max(col.a, line * in.selected_color.a);
    }
    return col;
}
"#;

    pub const WAVEFORM_SHADER_SRC: &str = r#"
#include <metal_stdlib>
using namespace metal;

struct WaveformInstance {
    packed_float2 ndc_min;
    packed_float2 ndc_max;
    float sample_start;
    float sample_end;
    uint bucket_count;
    float aspect_ratio;
    float selection_start;
    float selection_end;
    int show_selection_start;
    int show_selection_end;
    float playhead_position;
    int show_playhead;
    packed_float4 waveform_color;
    packed_float4 inactive_waveform_color;
    packed_float4 marker_color;
    packed_float4 active_marker_color;
    int active_selection_start;
    int active_selection_end;
    packed_float4 selection_color;
    packed_float4 bg_color;
    packed_float4 border_color;
    float gain;
    float px_scale;
};

struct WaveformVaryings {
    float4 position [[position]];
    float2 uv;
    float sample_start [[flat]];
    float sample_end [[flat]];
    uint bucket_count [[flat]];
    float aspect_ratio [[flat]];
    float selection_start [[flat]];
    float selection_end [[flat]];
    int show_selection_start [[flat]];
    int show_selection_end [[flat]];
    float playhead_position [[flat]];
    int show_playhead [[flat]];
    float4 waveform_color [[flat]];
    float4 inactive_waveform_color [[flat]];
    float4 marker_color [[flat]];
    float4 active_marker_color [[flat]];
    int active_selection_start [[flat]];
    int active_selection_end [[flat]];
    float4 selection_color [[flat]];
    float4 bg_color [[flat]];
    float4 border_color [[flat]];
    float gain [[flat]];
    float px_scale [[flat]];
};

vertex WaveformVaryings waveform_vert(
    uint vid [[vertex_id]],
    device const WaveformInstance* instances [[buffer(0)]])
{
    float2 corners[6] = {
        float2(0, 0), float2(0, 1), float2(1, 0),
        float2(1, 0), float2(0, 1), float2(1, 1)
    };
    float2 corner = corners[vid];
    WaveformInstance inst = instances[0];
    float2 ndc = mix(inst.ndc_min, inst.ndc_max, corner);

    WaveformVaryings out;
    out.position = float4(ndc, 0.0, 1.0);
    out.uv = corner;
    out.sample_start = inst.sample_start;
    out.sample_end = inst.sample_end;
    out.bucket_count = inst.bucket_count;
    out.aspect_ratio = inst.aspect_ratio;
    out.selection_start = inst.selection_start;
    out.selection_end = inst.selection_end;
    out.show_selection_start = inst.show_selection_start;
    out.show_selection_end = inst.show_selection_end;
    out.playhead_position = inst.playhead_position;
    out.show_playhead = inst.show_playhead;
    out.waveform_color = inst.waveform_color;
    out.inactive_waveform_color = inst.inactive_waveform_color;
    out.marker_color = inst.marker_color;
    out.active_marker_color = inst.active_marker_color;
    out.active_selection_start = inst.active_selection_start;
    out.active_selection_end = inst.active_selection_end;
    out.selection_color = inst.selection_color;
    out.bg_color = inst.bg_color;
    out.border_color = inst.border_color;
    out.gain = inst.gain;
    out.px_scale = inst.px_scale;
    return out;
}

inline float wf_monotone_cubic(float v0, float v1, float v2, float v3, float t) {
    float d0 = v1 - v0;
    float d1 = v2 - v1;
    float d2 = v3 - v2;
    float m1 = (d0 * d1 > 1e-12) ? (2.0 * d0 * d1 / (d0 + d1)) : 0.0;
    float m2 = (d1 * d2 > 1e-12) ? (2.0 * d1 * d2 / (d1 + d2)) : 0.0;
    float t2 = t * t;
    float t3 = t2 * t;
    return (2.0 * t3 - 3.0 * t2 + 1.0) * v1
         + (t3 - 2.0 * t2 + t) * m1
         + (-2.0 * t3 + 3.0 * t2) * v2
         + (t3 - t2) * m2;
}

inline float2 wf_sample_envelope(
    device const float* waveform_data,
    int last_bucket,
    float idx)
{
    float clamped = clamp(idx, 0.0, float(last_bucket));
    int i1 = clamp(int(floor(clamped)), 0, last_bucket);
    float t = clamped - float(i1);
    int i0 = max(i1 - 1, 0);
    int i2 = min(i1 + 1, last_bucket);
    int i3 = min(i1 + 2, last_bucket);
    float mn = wf_monotone_cubic(
        waveform_data[i0 * 2],
        waveform_data[i1 * 2],
        waveform_data[i2 * 2],
        waveform_data[i3 * 2],
        t);
    float mx = wf_monotone_cubic(
        waveform_data[i0 * 2 + 1],
        waveform_data[i1 * 2 + 1],
        waveform_data[i2 * 2 + 1],
        waveform_data[i3 * 2 + 1],
        t);
    return float2(min(mn, mx), max(mn, mx));
}

inline float2 wf_bin_minmax(
    device const float* waveform_data,
    int last_bucket,
    int bin_idx,
    int stride)
{
    int lo_i = clamp(bin_idx * stride, 0, last_bucket);
    int hi_i = clamp((bin_idx + 1) * stride - 1, 0, last_bucket);
    int count = hi_i - lo_i + 1;
    int step = max(1, (count + 15) / 16);
    float mn = waveform_data[lo_i * 2];
    float mx = waveform_data[lo_i * 2 + 1];
    for (int i = lo_i + step; i <= hi_i; i += step) {
        mn = min(mn, waveform_data[i * 2]);
        mx = max(mx, waveform_data[i * 2 + 1]);
    }
    mn = min(mn, waveform_data[hi_i * 2]);
    mx = max(mx, waveform_data[hi_i * 2 + 1]);
    return float2(mn, mx);
}

inline float wf_to_rel_px(float val, float gain, float frag_uv_y, float inv_px_y) {
    float uv_y = 0.5 + clamp(val * gain, -1.0, 1.0) * 0.5;
    return (uv_y - frag_uv_y) * inv_px_y;
}

inline float wf_dist_to_seg(float2 a, float2 b) {
    float2 ab = b - a;
    float len2 = dot(ab, ab);
    float t = len2 > 1e-8 ? clamp(-dot(a, ab) / len2, 0.0, 1.0) : 0.0;
    return length(a + ab * t);
}

inline void wf_update_sdf_seg(
    float x0,
    float2 y0,
    float x1,
    float2 y1,
    thread bool& inside,
    thread float& min_d)
{
    float xa = x0;
    float xb = x1;
    float2 ya = y0;
    float2 yb = y1;
    if (xa > xb) {
        xa = x1;
        xb = x0;
        ya = y1;
        yb = y0;
    }
    if (xa <= 0.0 && 0.0 <= xb) {
        float span = xb - xa;
        float t = span > 1e-6 ? clamp(-xa / span, 0.0, 1.0) : 0.5;
        float lo = mix(ya.x, yb.x, t);
        float hi = mix(ya.y, yb.y, t);
        if (0.0 >= lo && 0.0 <= hi) {
            inside = true;
        }
    }
    min_d = min(min_d, wf_dist_to_seg(float2(xa, ya.y), float2(xb, yb.y)));
    min_d = min(min_d, wf_dist_to_seg(float2(xa, ya.x), float2(xb, yb.x)));
}

inline void wf_over(thread float3& acc_rgb, thread float& acc_a, float3 src_rgb, float src_a) {
    float a = clamp(src_a, 0.0, 1.0);
    acc_rgb = src_rgb * a + acc_rgb * (1.0 - a);
    acc_a = a + acc_a * (1.0 - a);
}

fragment float4 waveform_frag(
    WaveformVaryings in [[stage_in]],
    device const float* waveform_data [[buffer(1)]])
{
    if (in.bucket_count < 2) {
        discard_fragment();
    }

    float2 content_uv = in.uv;
    float d_uv_x = max(fwidth(content_uv.x), 1e-6);
    float px_y = max(fwidth(content_uv.y), 1e-5);
    float inv_px_y = 1.0 / px_y;

    float3 acc_rgb = float3(0.0);
    float acc_a = 0.0;

    bool has_selection = in.selection_end > in.selection_start + 0.001;
    if (has_selection &&
        content_uv.x >= in.selection_start &&
        content_uv.x <= in.selection_end) {
        wf_over(acc_rgb, acc_a, in.selection_color.rgb, 0.018 * in.selection_color.a);
    }

    float center_line = 1.0 - smoothstep(0.0, 0.004, abs(content_uv.y - 0.5));
    float3 center_rgb = mix(in.bg_color.rgb, in.border_color.rgb, 0.5);
    wf_over(acc_rgb, acc_a, center_rgb, center_line * 0.18);

    float boundary_width = max(d_uv_x * 0.9, 0.0015);
    float boundary_aa = max(d_uv_x * 0.75, 0.00075);
    float start_dist = abs(content_uv.x - in.selection_start);
    float end_dist = abs(content_uv.x - in.selection_end);
    float start_boundary = has_selection && in.show_selection_start == 1
        ? 1.0 - smoothstep(boundary_width, boundary_width + boundary_aa, start_dist)
        : 0.0;
    float end_boundary = has_selection && in.show_selection_end == 1
        ? 1.0 - smoothstep(boundary_width, boundary_width + boundary_aa, end_dist)
        : 0.0;
    float3 start_marker_rgb = in.active_selection_start == 1
        ? in.active_marker_color.rgb
        : in.marker_color.rgb;
    float3 end_marker_rgb = in.active_selection_end == 1
        ? in.active_marker_color.rgb
        : in.marker_color.rgb;
    wf_over(acc_rgb, acc_a, start_marker_rgb, start_boundary * 0.75);
    wf_over(acc_rgb, acc_a, end_marker_rgb, end_boundary * 0.75);
    float boundary_mask = max(start_boundary, end_boundary);

    float flag_height = 0.1575;
    float flag_width = flag_height / max(in.aspect_ratio, 0.0001);
    float flag_y = 1.0 - content_uv.y;
    float flag_taper = 1.0 - clamp(flag_y / flag_height, 0.0, 1.0);
    float start_flag_dx = content_uv.x - in.selection_start;
    float start_flag = has_selection && in.show_selection_start == 1 && flag_y <= flag_height &&
        start_flag_dx >= 0.0 && start_flag_dx <= flag_width * flag_taper
        ? 1.0
        : 0.0;
    float end_flag_dx = in.selection_end - content_uv.x;
    float end_flag = has_selection && in.show_selection_end == 1 && flag_y <= flag_height &&
        end_flag_dx >= 0.0 && end_flag_dx <= flag_width * flag_taper
        ? 1.0
        : 0.0;
    wf_over(acc_rgb, acc_a, start_marker_rgb, start_flag);
    wf_over(acc_rgb, acc_a, end_marker_rgb, end_flag);

    // Logical-pixel min/max envelope with 2D Euclidean round-join stroke:
    // sparse/low-frequency coils resolve individually, while dense
    // high-frequency content naturally coalesces into a smooth, solid fill.
    // Sample-anchored power-of-2 trilinear blending keeps scrolling swim-free
    // and zooming C^0-continuous across mip boundaries.
    int last_bucket = int(in.bucket_count - 1u);
    float last_idx = float(last_bucket);
    float sample_t = clamp(mix(in.sample_start, in.sample_end, content_uv.x), 0.0, 1.0);
    float exact_idx = sample_t * last_idx;
    float idx_dx = (in.sample_end - in.sample_start) * last_idx * d_uv_x;
    float d_idx = abs(idx_dx);
    float gain = max(in.gain, 0.0);
    float scale = max(in.px_scale, 0.5);

    const float BIN_WIDTH_LPX = 1.15;
    const float STROKE_RADIUS_LPX = 0.52;
    float bin_px = BIN_WIDTH_LPX * scale;
    float stroke_r = STROKE_RADIUS_LPX * scale;
    float reach_px = stroke_r + 1.0;

    float desired_stride = bin_px * d_idx;
    bool inside = false;
    float min_d = 1e6;

    if (desired_stride <= 1.0 || d_idx < 1e-6) {
        // Zoomed in: individual buckets are already wider than one envelope
        // bin, so trace the smooth monotone cubic curve across [-reach_px, +reach_px].
        float du = (2.0 * reach_px) / 10.0;
        float u_prev = -reach_px;
        float idx_prev = exact_idx + u_prev * idx_dx;
        float2 env_prev = wf_sample_envelope(waveform_data, last_bucket, idx_prev);
        float2 y_prev = float2(
            wf_to_rel_px(env_prev.x, gain, content_uv.y, inv_px_y),
            wf_to_rel_px(env_prev.y, gain, content_uv.y, inv_px_y));

        for (int k = 0; k < 10; ++k) {
            float u_curr = -reach_px + float(k + 1) * du;
            float idx_curr = exact_idx + u_curr * idx_dx;
            float2 env_curr = wf_sample_envelope(waveform_data, last_bucket, idx_curr);
            float2 y_curr = float2(
                wf_to_rel_px(env_curr.x, gain, content_uv.y, inv_px_y),
                wf_to_rel_px(env_curr.y, gain, content_uv.y, inv_px_y));
            wf_update_sdf_seg(u_prev, y_prev, u_curr, y_curr, inside, min_d);
            u_prev = u_curr;
            y_prev = y_curr;
        }
    } else {
        float lod = log2(desired_stride);
        int lod_lo = clamp(int(floor(lod)), 0, 20);
        float lod_frac = clamp(lod - float(lod_lo), 0.0, 1.0);
        int stride_lo = 1 << lod_lo;
        int stride_hi = stride_lo * 2;
        int max_lo = last_bucket / stride_lo;
        int max_hi = last_bucket / stride_hi;
        float inv_idx_dx = idx_dx >= 0.0 ? (1.0 / idx_dx) : (1.0 / min(idx_dx, -1e-6));

        float idx_l = exact_idx - reach_px * d_idx;
        float idx_r = exact_idx + reach_px * d_idx;
        int m_start = clamp(int(floor(idx_l / float(stride_hi))) - 1, 0, max_hi);
        int m_end = clamp(int(floor(idx_r / float(stride_hi))) + 1, m_start, min(max_hi, m_start + 8));

        int prev_m = max(m_start - 1, 0);
        float2 p_lo0 = wf_bin_minmax(waveform_data, last_bucket, min(2 * prev_m, max_lo), stride_lo);
        float2 p_lo1 = wf_bin_minmax(waveform_data, last_bucket, min(2 * prev_m + 1, max_lo), stride_lo);
        float2 hi_prev = float2(min(p_lo0.x, p_lo1.x), max(p_lo0.y, p_lo1.y));

        float2 lo0 = wf_bin_minmax(waveform_data, last_bucket, min(2 * m_start, max_lo), stride_lo);
        float2 lo1 = wf_bin_minmax(waveform_data, last_bucket, min(2 * m_start + 1, max_lo), stride_lo);
        float2 hi_curr = float2(min(lo0.x, lo1.x), max(lo0.y, lo1.y));

        bool has_prev = false;
        float x_prev = 0.0;
        float2 y_prev = float2(0.0);

        for (int m = m_start; m <= m_end; ++m) {
            int next_m = min(m + 1, max_hi);
            float2 next_lo0 = wf_bin_minmax(waveform_data, last_bucket, min(2 * next_m, max_lo), stride_lo);
            float2 next_lo1 = wf_bin_minmax(waveform_data, last_bucket, min(2 * next_m + 1, max_lo), stride_lo);
            float2 hi_next = float2(min(next_lo0.x, next_lo1.x), max(next_lo0.y, next_lo1.y));

            float x_2m = min(float(2 * m * stride_lo) + 0.5 * float(stride_lo - 1), last_idx);
            float x_m = min(float(m * stride_hi) + 0.5 * float(stride_hi - 1), last_idx);
            float x_2m1 = min(float((2 * m + 1) * stride_lo) + 0.5 * float(stride_lo - 1), last_idx);

            float2 hi_at_2m = mix(hi_curr, hi_prev, 0.25);
            float2 lo_at_m = 0.5 * (lo0 + lo1);
            float2 hi_at_2m1 = mix(hi_curr, hi_next, 0.25);

            float2 env0 = mix(lo0, hi_at_2m, lod_frac);
            float2 env1 = mix(lo_at_m, hi_curr, lod_frac);
            float2 env2 = mix(lo1, hi_at_2m1, lod_frac);

            float rx0 = (x_2m - exact_idx) * inv_idx_dx;
            float rx1 = (x_m - exact_idx) * inv_idx_dx;
            float rx2 = (x_2m1 - exact_idx) * inv_idx_dx;

            float2 py0 = float2(
                wf_to_rel_px(env0.x, gain, content_uv.y, inv_px_y),
                wf_to_rel_px(env0.y, gain, content_uv.y, inv_px_y));
            float2 py1 = float2(
                wf_to_rel_px(env1.x, gain, content_uv.y, inv_px_y),
                wf_to_rel_px(env1.y, gain, content_uv.y, inv_px_y));
            float2 py2 = float2(
                wf_to_rel_px(env2.x, gain, content_uv.y, inv_px_y),
                wf_to_rel_px(env2.y, gain, content_uv.y, inv_px_y));

            if (!has_prev) {
                if (m == 0) {
                    min_d = min(min_d, wf_dist_to_seg(float2(rx0, py0.x), float2(rx0, py0.y)));
                }
                has_prev = true;
            } else {
                wf_update_sdf_seg(x_prev, y_prev, rx0, py0, inside, min_d);
            }
            wf_update_sdf_seg(rx0, py0, rx1, py1, inside, min_d);
            wf_update_sdf_seg(rx1, py1, rx2, py2, inside, min_d);
            x_prev = rx2;
            y_prev = py2;

            hi_prev = hi_curr;
            hi_curr = hi_next;
            lo0 = next_lo0;
            lo1 = next_lo1;
        }
        if (has_prev && m_end == max_hi) {
            min_d = min(min_d, wf_dist_to_seg(float2(x_prev, y_prev.x), float2(x_prev, y_prev.y)));
        }
    }

    float sd = (inside ? -min_d : min_d) - stroke_r;
    float wave_cov = clamp(0.5 - sd, 0.0, 1.0);

    bool in_selection = has_selection &&
        content_uv.x >= in.selection_start &&
        content_uv.x <= in.selection_end;
    float4 wave_rgba = in_selection ? in.waveform_color : in.inactive_waveform_color;
    wf_over(acc_rgb, acc_a, wave_rgba.rgb, wave_cov * wave_rgba.a);

    if (in.show_playhead == 1) {
        float playhead_dist = abs(content_uv.x - in.playhead_position);
        float playhead_width = 0.003;
        float playhead_aa = max(d_uv_x * 1.5, 0.001);
        float playhead_alpha = 1.0 - smoothstep(playhead_width - playhead_aa, playhead_width + playhead_aa, playhead_dist);
        bool playhead_overlaps_selection_boundary =
            has_selection && (playhead_dist <= boundary_width + boundary_aa) &&
            ((in.show_selection_start == 1 &&
              abs(in.playhead_position - in.selection_start) <= boundary_width + boundary_aa) ||
             (in.show_selection_end == 1 &&
              abs(in.playhead_position - in.selection_end) <= boundary_width + boundary_aa));
        float3 playhead_color = playhead_overlaps_selection_boundary
            ? in.selection_color.rgb
            : float3(0.2, 0.9, 1.0);
        float playhead_mix = playhead_overlaps_selection_boundary
            ? max(playhead_alpha, boundary_mask)
            : playhead_alpha * 0.95;
        wf_over(acc_rgb, acc_a, playhead_color, playhead_mix);
    }

    // border_color.a: bit 0 leaves the left side open, bit 1 the right
    // (where another piece of a warped waveform continues).
    uint open_edges = uint(in.border_color.a + 0.5);
    float border_x = min((open_edges & 1u) != 0u ? 1.0 : content_uv.x,
                         (open_edges & 2u) != 0u ? 1.0 : 1.0 - content_uv.x);
    float border = min(border_x, min(content_uv.y, 1.0 - content_uv.y));
    float border_mask = 1.0 - smoothstep(0.0, 0.004, border);
    wf_over(acc_rgb, acc_a, in.border_color.rgb, border_mask * 0.7);

    if (acc_a < 0.001) {
        discard_fragment();
    }
    return float4(acc_rgb / acc_a, acc_a);
}
"#;

    pub const LIVE_SPECTROGRAM_SHADER_SRC: &str = r#"
#include <metal_stdlib>
using namespace metal;

struct LiveSpectrogramInstance {
    float2 ndc_min;
    float2 ndc_max;
    float widget_px_w;
    float widget_px_h;
    uint bins;
    uint time_slices;
    uint write_head;
    uint mode;
    uint freq_scale;
    float sample_rate;
    float2 display_hz;
    float2 scroll;
    float4 min_color;
    float4 mid_color;
    float4 max_color;
    float4 eq_line_color;
    float4 eq_fill_color;
    float4 background_color;
};

struct LiveSpectrogramVaryings {
    float4 position [[position]];
    float2 uv;
    float widget_px_w [[flat]];
    float widget_px_h [[flat]];
    uint bins [[flat]];
    uint time_slices [[flat]];
    uint write_head [[flat]];
    uint mode [[flat]];
    uint freq_scale [[flat]];
    float sample_rate [[flat]];
    float min_hz [[flat]];
    float max_hz [[flat]];
    float scroll [[flat]];
    float4 min_color [[flat]];
    float4 mid_color [[flat]];
    float4 max_color [[flat]];
    float4 eq_line_color [[flat]];
    float4 eq_fill_color [[flat]];
    float4 background_color [[flat]];
};

vertex LiveSpectrogramVaryings live_spectrogram_vert(
    uint vid [[vertex_id]],
    device const LiveSpectrogramInstance* instances [[buffer(0)]])
{
    float2 corners[6] = {
        float2(0, 0), float2(0, 1), float2(1, 0),
        float2(1, 0), float2(0, 1), float2(1, 1)
    };
    float2 corner = corners[vid];
    LiveSpectrogramInstance inst = instances[0];
    float2 ndc = mix(inst.ndc_min, inst.ndc_max, corner);

    LiveSpectrogramVaryings out;
    out.position = float4(ndc, 0.0, 1.0);
    out.uv = corner;
    out.widget_px_w = inst.widget_px_w;
    out.widget_px_h = inst.widget_px_h;
    out.bins = inst.bins;
    out.time_slices = inst.time_slices;
    out.write_head = inst.write_head;
    out.mode = inst.mode;
    out.freq_scale = inst.freq_scale;
    out.sample_rate = inst.sample_rate;
    out.min_hz = inst.display_hz.x;
    out.max_hz = inst.display_hz.y;
    out.scroll = inst.scroll.x;
    out.min_color = inst.min_color;
    out.mid_color = inst.mid_color;
    out.max_color = inst.max_color;
    out.eq_line_color = inst.eq_line_color;
    out.eq_fill_color = inst.eq_fill_color;
    out.background_color = inst.background_color;
    return out;
}

static inline float spectrogram_bin_for_uv(
    float freq_t,
    uint freq_scale,
    uint bins,
    float sample_rate,
    float min_hz,
    float max_hz)
{
    float max_bin = float(max(bins, 1u) - 1u);
    if (freq_scale == 1u || sample_rate <= 1.0 || bins < 2u) {
        return clamp(freq_t, 0.0, 1.0) * max_bin;
    }
    float nyquist = max(sample_rate * 0.5, 160.0);
    float hi_hz = clamp(max_hz, 2.0, nyquist);
    float lo_hz = clamp(min_hz, 1.0, hi_hz * 0.5);
    float hz = lo_hz * exp2(log2(hi_hz / lo_hz) * clamp(freq_t, 0.0, 1.0));
    return clamp(hz / nyquist, 0.0, 1.0) * max_bin;
}

static inline float sample_bin(device const float* data, uint bins, uint row, float bin) {
    uint lo = uint(floor(clamp(bin, 0.0, float(bins - 1u))));
    uint hi = min(lo + 1u, bins - 1u);
    float t = fract(bin);
    return mix(data[row * bins + lo], data[row * bins + hi], t);
}

static inline float sample_bin_cubic(device const float* data, uint bins, uint row, float bin) {
    float max_bin = float(bins - 1u);
    float x = clamp(bin, 0.0, max_bin);
    int i1 = int(floor(x));
    int i0 = max(i1 - 1, 0);
    int i2 = min(i1 + 1, int(bins - 1u));
    int i3 = min(i1 + 2, int(bins - 1u));
    float t = x - float(i1);
    float t2 = t * t;
    float t3 = t2 * t;
    float p0 = data[row * bins + uint(i0)];
    float p1 = data[row * bins + uint(i1)];
    float p2 = data[row * bins + uint(i2)];
    float p3 = data[row * bins + uint(i3)];
    float value = 0.5 * (
        2.0 * p1
        + (-p0 + p2) * t
        + (2.0 * p0 - 5.0 * p1 + 4.0 * p2 - p3) * t2
        + (-p0 + 3.0 * p1 - 3.0 * p2 + p3) * t3);
    return clamp(value, 0.0, 1.0);
}

static inline float sample_bin_range(device const float* data, uint bins, uint row, float bin, float bin_width) {
    float max_bin = float(bins - 1u);
    float half_width = max(bin_width * 0.5, 0.5);
    int lo = int(floor(clamp(bin - half_width, 0.0, max_bin)));
    int hi = int(ceil(clamp(bin + half_width, 0.0, max_bin)));
    int span = max(hi - lo + 1, 1);

    if (span <= 1) {
        return sample_bin(data, bins, row, bin);
    }

    float peak = 0.0;
    float sum = 0.0;
    int sample_count = 0;
    if (span <= 64) {
        for (int idx = lo; idx <= hi; idx++) {
            float v = data[row * bins + uint(idx)];
            peak = max(peak, v);
            sum += v;
            sample_count += 1;
        }
    } else {
        for (int i = 0; i < 64; i++) {
            int idx = lo + int(round(float(i) * float(span - 1) / 63.0));
            float v = data[row * bins + uint(idx)];
            peak = max(peak, v);
            sum += v;
            sample_count += 1;
        }
    }
    float average = sum / float(max(sample_count, 1));
    return max(peak, average);
}

static inline float spectrogram_display_value(float value) {
    float v = clamp(value, 0.0, 1.0);
    const float noise_floor = 0.025;
    if (v <= noise_floor) {
        return 0.0;
    }
    return pow((v - noise_floor) / (1.0 - noise_floor), 0.68);
}

static inline float eq_spectrum_display_value(float value) {
    float v = clamp(value, 0.0, 1.0);
    return pow(smoothstep(0.0, 1.0, v), 0.72);
}

static inline float sample_eq_spectrum_curve(
    device const float* data,
    uint bins,
    float freq_t,
    uint freq_scale,
    float sample_rate,
    float min_hz,
    float max_hz,
    float widget_px_w)
{
    constexpr int radius = 6;
    float px = 1.0 / max(widget_px_w, 1.0);
    float weighted = 0.0;
    float peak = 0.0;
    float total_weight = 0.0;
    for (int i = -radius; i <= radius; i++) {
        float offset_px = float(i);
        float t = clamp(freq_t + offset_px * px, 0.0, 1.0);
        float bin = spectrogram_bin_for_uv(t, freq_scale, bins, sample_rate, min_hz, max_hz);
        float value = sample_bin_cubic(data, bins, 0u, bin);
        float weight = exp(-0.5 * (offset_px * offset_px) / 6.25);
        weighted += value * weight;
        peak = max(peak, value);
        total_weight += weight;
    }
    float averaged = weighted / max(total_weight, 0.0001);
    return eq_spectrum_display_value(mix(averaged, peak, 0.18));
}

static inline float3 heat_color(float value, float3 low, float3 mid, float3 high) {
    float v = clamp(value, 0.0, 1.0);
    float3 lower = mix(low, mid, smoothstep(0.0, 0.55, v));
    float3 upper = mix(mid, high, smoothstep(0.45, 1.0, v));
    return v < 0.55 ? lower : upper;
}

fragment float4 live_spectrogram_frag(
    LiveSpectrogramVaryings in [[stage_in]],
    device const float* waterfall [[buffer(1)]],
    device const float* smoothed [[buffer(2)]])
{
    if (in.bins < 2u || in.time_slices < 1u) {
        discard_fragment();
    }

    float2 uv = clamp(in.uv, float2(0.0), float2(1.0));
    float bin = spectrogram_bin_for_uv(
        uv.y,
        in.freq_scale,
        in.bins,
        in.sample_rate,
        in.min_hz,
        in.max_hz);
    float border = min(min(uv.x, 1.0 - uv.x), min(uv.y, 1.0 - uv.y));
    float border_mask = 1.0 - smoothstep(0.0, max(fwidth(border) * 1.5, 0.002), border);

    if (in.mode == 1u) {
        float value = sample_eq_spectrum_curve(
            smoothed,
            in.bins,
            uv.x,
            in.freq_scale,
            in.sample_rate,
            in.min_hz,
            in.max_hz,
            in.widget_px_w);
        float y = clamp(value, 0.0, 1.0);
        float fill = smoothstep(-0.004, 0.010, y - uv.y);
        float line_width = max(1.35 / max(in.widget_px_h, 1.0), 0.003);
        float aa = max(fwidth(uv.y - y), line_width * 0.65);
        float line = 1.0 - smoothstep(line_width, line_width + aa, abs(uv.y - y));
        float3 rgb = in.background_color.rgb;
        rgb = mix(rgb, in.eq_fill_color.rgb, fill * in.eq_fill_color.a);
        rgb = mix(rgb, in.eq_line_color.rgb, line * in.eq_line_color.a);
        rgb = mix(rgb, in.eq_line_color.rgb, border_mask * 0.45);
        float alpha = max(max(fill * in.eq_fill_color.a, line * in.eq_line_color.a), border_mask * 0.35);
        return float4(rgb, alpha);
    }

    float x = clamp(uv.x, 0.0, 0.999999);
    // Slices are blended along time and shifted by the audio's progress into
    // the next one, so the picture slides evenly instead of stepping a slice
    // at a time.
    float newest = float(in.time_slices - 1u);
    float slice = min(x * float(in.time_slices) + in.scroll, newest);
    uint older = uint(floor(slice));
    uint newer = min(older + 1u, in.time_slices - 1u);
    float bin_width = max(fwidth(bin), 1.0);
    float value = spectrogram_display_value(mix(
        sample_bin_range(waterfall, in.bins, (in.write_head + older) % in.time_slices, bin, bin_width),
        sample_bin_range(waterfall, in.bins, (in.write_head + newer) % in.time_slices, bin, bin_width),
        slice - floor(slice)));
    float3 heat = heat_color(value, in.min_color.rgb, in.mid_color.rgb, in.max_color.rgb);
    float3 rgb = mix(in.background_color.rgb, heat, smoothstep(0.02, 0.95, value));
    rgb = mix(rgb, in.max_color.rgb, border_mask * 0.28);
    float alpha = max(smoothstep(0.005, 0.12, value), border_mask * 0.30);
    return float4(rgb, alpha);
}
"#;

    // ── Vertex type ───────────────────────────────────────────────────────────

    struct UploadedBufferSlice {
        buffer: Retained<ProtocolObject<dyn MTLBuffer>>,
        offset: usize,
    }

    struct GpuUploadFrame {
        buffer: Option<Retained<ProtocolObject<dyn MTLBuffer>>>,
        capacity: usize,
        cursor: usize,
        in_flight: Option<Retained<ProtocolObject<dyn MTLCommandBuffer>>>,
    }

    impl GpuUploadFrame {
        fn new() -> Self {
            Self {
                buffer: None,
                capacity: 0,
                cursor: 0,
                in_flight: None,
            }
        }

        fn is_available(&self) -> bool {
            self.in_flight.as_ref().is_none_or(|cmd| {
                matches!(
                    cmd.status(),
                    MTLCommandBufferStatus::Completed | MTLCommandBufferStatus::Error
                )
            })
        }
    }

    // ── Damage-limited redraw ─────────────────────────────────────────────
    // A frame is the previous frame except where something changed. The
    // previous frame is kept in a backing texture; a frame whose only changes
    // are retained widget runs redraws just those runs' rectangles, masked by
    // the stencil buffer, while every draw call is still issued. Everything
    // that is not a retained run (tile chrome, text, tabs, overlays, toasts)
    // is covered by a signature of its uploaded geometry: when that differs
    // from the previous frame's, the frame is drawn again in full.
    thread_local! {
        /// `(recording, hash)` of this frame's non-run geometry uploads.
        static FRAME_SIGNATURE: std::cell::Cell<(bool, u64)> =
            const { std::cell::Cell::new((false, 0)) };
    }

    fn frame_signature_mix_u64(value: u64) {
        FRAME_SIGNATURE.with(|cell| {
            let (recording, hash) = cell.get();
            if recording {
                let hash = (hash ^ value).wrapping_mul(0x9E37_79B9_7F4A_7C15);
                cell.set((true, hash ^ (hash >> 29)));
            }
        });
    }

    fn frame_signature_mix(bytes: &[u8]) {
        FRAME_SIGNATURE.with(|cell| {
            let (recording, mut hash) = cell.get();
            if !recording { return; }
            hash = (hash ^ bytes.len() as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
            let mut chunks = bytes.chunks_exact(8);
            for chunk in &mut chunks {
                let word = u64::from_le_bytes(chunk.try_into().unwrap());
                hash = (hash ^ word).wrapping_mul(0x9E37_79B9_7F4A_7C15);
                hash ^= hash >> 29;
            }
            for &byte in chunks.remainder() {
                hash = (hash ^ byte as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
            }
            cell.set((true, hash ^ (hash >> 32)));
        });
    }

    /// Turn recording on or off; returns whether it was on.
    fn frame_signature_record(recording: bool) -> bool {
        FRAME_SIGNATURE.with(|cell| {
            let (was, hash) = cell.get();
            cell.set((recording, hash));
            was
        })
    }

    fn frame_signature_begin() {
        FRAME_SIGNATURE.with(|cell| cell.set((true, 0x5EED_DA3A_6E5E_ED01)));
    }

    fn frame_signature_end() -> u64 {
        FRAME_SIGNATURE.with(|cell| {
            let (_, hash) = cell.get();
            cell.set((false, 0));
            hash
        })
    }

    /// The damage of the partial frame being encoded.
    struct DamageClip {
        /// The damaged rectangles `[x0, y0, x1, y1]`, in pixels.
        rects: Vec<[usize; 4]>,
        /// A pixel outside every one of them.
        dead: [usize; 2],
    }

    thread_local! {
        static DAMAGE_CLIP: std::cell::RefCell<Option<DamageClip>> = const { std::cell::RefCell::new(None) };
        /// The encoder's scissor misses every damaged rectangle: draws
        /// under it reach no pixel and are skipped.
        static DAMAGE_CULLED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }

    /// Clears the damage clip when the pass that set it ends, however it ends.
    struct DamageClipGuard;

    impl Drop for DamageClipGuard {
        fn drop(&mut self) {
            DAMAGE_CLIP.with(|clip| *clip.borrow_mut() = None);
            DAMAGE_CULLED.with(|culled| culled.set(false));
        }
    }

    /// Whether the scissor last set leaves the draws under it no damaged
    /// pixel to reach. Geometry is still built and uploaded, so the frame
    /// signature does not depend on what a frame culls.
    fn damage_culled() -> bool { DAMAGE_CULLED.with(|culled| culled.get()) }

    /// `setScissorRect`, narrowed on a partial frame to the damage inside
    /// it, so the GPU neither bins nor rasterizes geometry elsewhere. The
    /// stencil mask picks the exact rectangles inside that box. A scissor
    /// that misses all damage becomes the one pixel known to be unmasked
    /// (Metal rejects an empty scissor) and culls the draws under it.
    fn set_damage_scissor(enc: &ProtocolObject<dyn MTLRenderCommandEncoder>, rect: MTLScissorRect) {
        let (rect, culled) = DAMAGE_CLIP.with(|clip| match &*clip.borrow() {
            None => (rect, false),
            Some(clip) => {
                let (right, bottom) = (rect.x + rect.width, rect.y + rect.height);
                let mut hit = [usize::MAX, usize::MAX, 0, 0];
                for damaged in &clip.rects {
                    let x0 = rect.x.max(damaged[0]);
                    let y0 = rect.y.max(damaged[1]);
                    let x1 = right.min(damaged[2]);
                    let y1 = bottom.min(damaged[3]);
                    if x1 > x0 && y1 > y0 {
                        hit = [hit[0].min(x0), hit[1].min(y0), hit[2].max(x1), hit[3].max(y1)];
                    }
                }
                if hit[2] > hit[0] {
                    (MTLScissorRect { x: hit[0], y: hit[1], width: hit[2] - hit[0], height: hit[3] - hit[1] }, false)
                } else {
                    (MTLScissorRect { x: clip.dead[0], y: clip.dead[1], width: 1, height: 1 }, true)
                }
            }
        });
        DAMAGE_CULLED.with(|flag| flag.set(culled));
        enc.setScissorRect(rect);
    }

    /// The clip of a partial frame over `rects`, or `None` when every frame
    /// corner is damaged and no pixel is left to park an empty scissor on.
    fn damage_clip(rects: &[[f32; 4]], width: usize, height: usize) -> Option<DamageClip> {
        let covered = |x: usize, y: usize| rects.iter().any(|rect|
            (x as f32) >= rect[0] && (x as f32) < rect[2] && (y as f32) >= rect[1] && (y as f32) < rect[3]);
        let (right, bottom) = (width.saturating_sub(1), height.saturating_sub(1));
        let dead = [[0, 0], [right, 0], [0, bottom], [right, bottom]].into_iter()
            .find(|&[x, y]| !covered(x, y))?;
        let rects = rects.iter().map(|rect| [
            rect[0].max(0.0).floor() as usize, rect[1].max(0.0).floor() as usize,
            (rect[2].ceil() as usize).min(width), (rect[3].ceil() as usize).min(height),
        ]).collect();
        Some(DamageClip { rects, dead })
    }

    /// A partial frame redraws at most this many rectangles, …
    const DAMAGE_MAX_RECTS: usize = 384;
    /// … covering at most this share of the frame; past either, a full
    /// redraw costs about the same.
    const DAMAGE_MAX_AREA: f32 = 0.6;
    /// A full redraw at least this often bounds how long any pixel the
    /// damage tracking misjudged can stay stale.
    const DAMAGE_REFRESH_FRAMES: u32 = 120;
    /// Full redraws after non-run content changed, before a partial frame is
    /// tried again: content that changes every frame never pays for two.
    const DAMAGE_COOLDOWN_FRAMES: u32 = 20;

    struct DamageState {
        /// `ESEQ_UI_DAMAGE=0` turns partial redraw off.
        enabled: bool,
        backing: Option<Retained<ProtocolObject<dyn MTLTexture>>>,
        scratch: Option<Retained<ProtocolObject<dyn MTLTexture>>>,
        stencils: HashMap<(usize, usize), Retained<ProtocolObject<dyn MTLTexture>>>,
        mask_write: Option<Retained<ProtocolObject<dyn MTLDepthStencilState>>>,
        mask_test: Option<Retained<ProtocolObject<dyn MTLDepthStencilState>>>,
        /// The backing holds the previous frame, drawn under `globals`.
        valid: bool,
        /// A shader-time transition was running when the last frame was planned.
        animating: bool,
        globals: u64,
        signature: u64,
        frames_since_full: u32,
        cooldown: u32,
        /// Consecutive frames that had to be redrawn in full.
        full_streak: u32,
        /// The shader-array store generation the last frame drew.
        arrays: u64,
        /// Frames by how they were drawn, and why when drawn in full.
        outcomes: std::collections::BTreeMap<&'static str, u64>,
        /// Presented frames whose GPU time has not been read yet.
        pending: std::collections::VecDeque<Retained<ProtocolObject<dyn MTLCommandBuffer>>>,
        pub(super) partial_frames: u64,
        pub(super) full_frames: u64,
        pub(super) redrawn_frames: u64,
    }

    impl DamageState {
        fn new() -> Self {
            Self {
                enabled: std::env::var("ESEQ_UI_DAMAGE").map_or(true, |value| value != "0"),
                backing: None, scratch: None, stencils: HashMap::new(), mask_write: None, mask_test: None,
                valid: false, animating: false, globals: 0, signature: 0, frames_since_full: 0, cooldown: 0, full_streak: 0, arrays: 0, outcomes: Default::default(), pending: Default::default(),
                partial_frames: 0, full_frames: 0, redrawn_frames: 0,
            }
        }
    }

    struct GpuUploadArena {
        frames: Vec<GpuUploadFrame>,
        current: usize,
    }

    impl GpuUploadArena {
        const INITIAL_FRAMES: usize = 3;
        const INITIAL_CAPACITY: usize = 1024 * 1024;
        const ALIGNMENT: usize = 256;

        fn new() -> Self {
            Self {
                frames: (0..Self::INITIAL_FRAMES)
                    .map(|_| GpuUploadFrame::new())
                    .collect(),
                current: 0,
            }
        }

        fn begin_frame(&mut self, stats: &mut RenderStats) {
            let start = (self.current + 1) % self.frames.len();
            let mut selected = None;
            for offset in 0..self.frames.len() {
                let idx = (start + offset) % self.frames.len();
                if self.frames[idx].is_available() {
                    selected = Some(idx);
                    break;
                }
            }

            let idx = if let Some(idx) = selected {
                idx
            } else {
                self.frames.push(GpuUploadFrame::new());
                stats.note_upload_frame_grow();
                self.frames.len() - 1
            };

            self.current = idx;
            let frame = &mut self.frames[self.current];
            frame.cursor = 0;
            frame.in_flight = None;
        }

        fn finish_frame(&mut self, command_buffer: Retained<ProtocolObject<dyn MTLCommandBuffer>>) {
            self.frames[self.current].in_flight = Some(command_buffer);
        }

        fn upload_slice<T>(
            &mut self,
            device: &ProtocolObject<dyn MTLDevice>,
            data: &[T],
            stats: &mut RenderStats,
        ) -> Option<UploadedBufferSlice> {
            let byte_len = std::mem::size_of_val(data);
            if byte_len == 0 {
                return None;
            }
            let frame = &mut self.frames[self.current];
            let offset = align_up(frame.cursor, Self::ALIGNMENT);
            let required = offset.checked_add(byte_len)?;
            if required > frame.capacity {
                let capacity = next_power_of_two_at_least(required.max(Self::INITIAL_CAPACITY));
                let options = MTLResourceOptions::StorageModeShared
                    | MTLResourceOptions::CPUCacheModeWriteCombined;
                frame.buffer = device.newBufferWithLength_options(capacity, options);
                frame.capacity = if frame.buffer.is_some() { capacity } else { 0 };
                stats.note_upload_buffer_allocation(capacity);
            }
            let buffer = frame.buffer.as_ref()?.clone();
            frame_signature_mix(unsafe {
                std::slice::from_raw_parts(data.as_ptr().cast::<u8>(), byte_len)
            });
            unsafe {
                let dst = buffer.contents().as_ptr().cast::<u8>().add(offset);
                std::ptr::copy_nonoverlapping(data.as_ptr().cast::<u8>(), dst, byte_len);
            }
            frame.cursor = required;
            stats.note_upload_bytes(byte_len);
            Some(UploadedBufferSlice { buffer, offset })
        }

        fn upload_one<T>(
            &mut self,
            device: &ProtocolObject<dyn MTLDevice>,
            value: &T,
            stats: &mut RenderStats,
        ) -> Option<UploadedBufferSlice> {
            self.upload_slice(device, std::slice::from_ref(value), stats)
        }
    }

    fn align_up(value: usize, alignment: usize) -> usize {
        debug_assert!(alignment.is_power_of_two());
        (value + alignment - 1) & !(alignment - 1)
    }

    fn next_power_of_two_at_least(value: usize) -> usize {
        value.checked_next_power_of_two().unwrap_or(value)
    }

    #[derive(Clone, Hash, PartialEq, Eq)]
    struct ProportionalTextLayoutKey {
        text: String,
        size_tenths: u16,
        face: TextFace,
    }

    #[derive(Clone, Copy)]
    struct CachedGlyphPlacement {
        pen_x: f32,
        advance: f32,
        offset_x: f32,
        raster_w: usize,
        raster_h: usize,
        uv_min: [f32; 2],
        uv_max: [f32; 2],
    }

    struct CachedProportionalTextLayout {
        text_width_px: f32,
        line_height_px: f32,
        descent_px: f32,
        cap_height_px: f32,
        glyphs: Vec<CachedGlyphPlacement>,
        last_used_frame: u64,
    }

    #[derive(Clone, Debug, Hash, PartialEq, Eq)]
    struct ProportionalTextVertexKey {
        text: String,
        size_tenths: u16,
        face: TextFace,
        row_bits: u32,
        col_bits: u32,
        align_width_bits: u32,
        h_align_bits: u32,
        scale_bits: u32,
        fade_width_bits: u32,
        fg_bits: [u32; 4],
        mono_cell_w_bits: u32,
        mono_cell_h_bits: u32,
        vp_w_bits: u32,
        vp_h_bits: u32,
    }

    impl ProportionalTextVertexKey {
        fn new(
            run: &widget_render::GpuProportionalTextPrimitive,
            mono_cell_w: f32,
            mono_cell_h: f32,
            vp_w: f32,
            vp_h: f32,
        ) -> Self {
            let fg = run.fg.to_rgba();
            Self {
                text: run.text.clone(),
                size_tenths: (run.font_size * 10.0).round() as u16,
                face: run.face,
                row_bits: run.row.to_bits(),
                col_bits: run.col.to_bits(),
                align_width_bits: run.align_width.to_bits(),
                h_align_bits: run.h_align.to_bits(),
                scale_bits: run.scale.to_bits(),
                fade_width_bits: run.fade_width.to_bits(),
                fg_bits: [
                    fg[0].to_bits(),
                    fg[1].to_bits(),
                    fg[2].to_bits(),
                    fg[3].to_bits(),
                ],
                mono_cell_w_bits: mono_cell_w.to_bits(),
                mono_cell_h_bits: mono_cell_h.to_bits(),
                vp_w_bits: vp_w.to_bits(),
                vp_h_bits: vp_h.to_bits(),
            }
        }
    }

    struct CachedProportionalTextVertices {
        vertices: Vec<Vertex>,
        glyph_count: usize,
        quad_count: usize,
        last_used_frame: u64,
    }

    struct ProportionalTextLayoutCache {
        layouts: HashMap<ProportionalTextLayoutKey, CachedProportionalTextLayout>,
        vertex_runs: HashMap<ProportionalTextVertexKey, CachedProportionalTextVertices>,
        frame_index: u64,
    }

    impl ProportionalTextLayoutCache {
        const MAX_ENTRIES: usize = 8192;
        const MAX_UNUSED_FRAMES: u64 = 600;

        fn new() -> Self {
            Self {
                layouts: HashMap::new(),
                vertex_runs: HashMap::new(),
                frame_index: 0,
            }
        }

        fn begin_frame(&mut self) {
            self.frame_index = self.frame_index.wrapping_add(1);
            if self.layouts.len() > Self::MAX_ENTRIES {
                let cutoff = self.frame_index.saturating_sub(Self::MAX_UNUSED_FRAMES);
                self.layouts
                    .retain(|_, layout| layout.last_used_frame >= cutoff);
                if self.layouts.len() > Self::MAX_ENTRIES {
                    self.layouts.clear();
                }
            }
            if self.vertex_runs.len() > Self::MAX_ENTRIES {
                let cutoff = self.frame_index.saturating_sub(Self::MAX_UNUSED_FRAMES);
                self.vertex_runs
                    .retain(|_, run| run.last_used_frame >= cutoff);
                if self.vertex_runs.len() > Self::MAX_ENTRIES {
                    self.vertex_runs.clear();
                }
            }
        }

        fn layout_for_run(
            &mut self,
            run: &widget_render::GpuProportionalTextPrimitive,
            prop_atlas: &mut ProportionalGlyphAtlas,
        ) -> Option<&CachedProportionalTextLayout> {
            let key = ProportionalTextLayoutKey {
                text: run.text.clone(),
                size_tenths: (run.font_size * 10.0).round() as u16,
                face: run.face,
            };
            if !self.layouts.contains_key(&key) {
                let mut pen_x = 0.0_f32;
                let mut glyphs = Vec::new();
                for ch in key.text.chars() {
                    let Some(entry) =
                        prop_atlas.get_or_rasterize_face(ch, key.size_tenths, key.face)
                    else {
                        continue;
                    };
                    glyphs.push(CachedGlyphPlacement {
                        pen_x,
                        advance: entry.advance,
                        offset_x: entry.offset_x,
                        raster_w: entry.raster_w,
                        raster_h: entry.raster_h,
                        uv_min: entry.uv_min,
                        uv_max: entry.uv_max,
                    });
                    pen_x += entry.advance;
                }
                let layout = CachedProportionalTextLayout {
                    text_width_px: pen_x,
                    line_height_px: prop_atlas.line_height_face(key.size_tenths, key.face),
                    descent_px: prop_atlas.descent_face(key.size_tenths, key.face),
                    cap_height_px: prop_atlas.cap_height_face(key.size_tenths, key.face),
                    glyphs,
                    last_used_frame: self.frame_index,
                };
                self.layouts.insert(key.clone(), layout);
            }

            let frame = self.frame_index;
            let layout = self.layouts.get_mut(&key)?;
            layout.last_used_frame = frame;
            Some(layout)
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum WidgetRunCommandPhase {
        BackgroundInstances,
        MainVertices,
        ForegroundInstances,
        CircleVertices,
        ForegroundRectVertices,
        ProportionalTextVertices,
    }

    #[derive(Clone, PartialEq, Eq)]
    enum CompiledWidgetRunPipeline {
        MainText,
        ProportionalText,
        Widget(String),
    }

    #[derive(Default)]
    struct EncodedWidgetState {
        translation: Option<[f32; 2]>,
        pipeline: Option<CompiledWidgetRunPipeline>,
    }

    #[derive(Clone)]
    struct CompiledWidgetRunCommand {
        phase: WidgetRunCommandPhase,
        pipeline: CompiledWidgetRunPipeline,
        buffer: BufferLease,
        count: usize,
    }

    #[derive(Clone)]
    struct CompiledWidgetRun {
        commands: Vec<CompiledWidgetRunCommand>,
    }

    struct OffsetGpuPrimitiveRun {
        scene_id: u32,
        source: widget_render::retained_scene::PreparedRun,
        primitive_start: usize,
        translation: [f32; 2],
        fill_extra_cols: f32,
        layout_width: f32,
        unsupported: Vec<usize>,
        /// Local primitive index and un-offset rect (`Some` = PushClipRect, `None` = PopClipRect).
        clips: Vec<(usize, Option<Rect>)>,
        /// Draws a widget whose shader reads the frame time: its pixels
        /// change every frame though the run does not.
        animates: bool,
        /// Live spectrograms the run draws, each with the stamp of the data
        /// it last drew: new audio data changes its pixels though the run
        /// does not.
        spectrograms: Vec<(String, (u64, u32))>,
    }

    /// What a live spectrogram's pixels depend on besides its primitive: the
    /// published frame's revision and the waterfall's scroll phase.
    fn live_spectrogram_stamp(data_key: &str) -> (u64, u32) {
        (
            live_audio::spectrogram_frame(data_key).map_or(u64::MAX, |frame| frame.revision),
            live_audio::spectrogram_scroll_phase(data_key).to_bits(),
        )
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    struct BatchSourceStamp {
        widget_id: u64,
        ordinal: u16,
        revision: u64,
        start: usize,
        end: usize,
    }

    /// One side (before or after) of a retained run whose pixels may differ
    /// from the previous frame: what it drew and where.
    struct ChangedRun {
        primitives: std::rc::Rc<Vec<widget_render::GpuPrimitive>>,
        translation: [f32; 2],
        layout_width: f32,
        fill_extra_cols: f32,
        /// The run's clip rectangles differ from the previous frame's.
        clips_changed: bool,
    }

    #[derive(Default)]
    struct RetainedTilePrimitives {
        runs: Vec<OffsetGpuPrimitiveRun>,
        run_indices: Vec<usize>,
        total_primitives: usize,
    }

    impl RetainedTilePrimitives {
        fn scan_run_metadata(
            primitives: &[widget_render::GpuPrimitive],
        ) -> (Vec<usize>, Vec<(usize, Option<Rect>)>, bool, Vec<(String, (u64, u32))>) {
            let mut unsupported = Vec::new();
            let mut clips = Vec::new();
            let mut animates = false;
            let mut spectrograms = Vec::new();
            for (offset, primitive) in primitives.iter().enumerate() {
                if let widget_render::GpuPrimitive::LiveSpectrogram(spectrogram) =
                    widget_render::innermost_primitive(primitive)
                {
                    spectrograms.push((
                        spectrogram.data_key.clone(),
                        live_spectrogram_stamp(&spectrogram.data_key),
                    ));
                }
                if let widget_render::GpuPrimitive::WidgetInstance { widget_type, .. } =
                    widget_render::innermost_primitive(primitive)
                {
                    animates |= widget_render::sdf_widget::sdf_widget_def(widget_type)
                        .is_some_and(|definition| definition.animates);
                }
                if !primitive_run_supported_for_cache(std::slice::from_ref(primitive)) {
                    unsupported.push(offset);
                }
                match primitive {
                    widget_render::GpuPrimitive::PushClipRect(rect) => {
                        clips.push((offset, Some(*rect)));
                    }
                    widget_render::GpuPrimitive::PopClipRect => {
                        clips.push((offset, None));
                    }
                    _ => {}
                }
            }
            (unsupported, clips, animates, spectrograms)
        }

        fn update(
            &mut self,
            scene_id: u32,
            runs: Vec<widget_render::retained_scene::PreparedRun>,
            origin: [f32; 2],
            layout_width: f32,
            fill_extra_cols: f32,
            changed: &mut Vec<ChangedRun>,
        ) -> bool {
            // The same runs in the same order can be compared one to one,
            // even when a run's primitive count moved.
            let same_runs = self.runs.len() == runs.len()
                && self.runs.iter().zip(&runs).all(|(old, run)| {
                    old.source.widget_id == run.widget_id && old.source.ordinal == run.ordinal
                });
            let same_shape = same_runs
                && self.runs.iter().zip(&runs).all(|(old, run)|
                    old.source.primitives.len() == run.primitives.len());
            if same_runs {
                for (old, run) in self.runs.iter().zip(&runs) {
                    let translation = [origin[0] + run.translation[0], origin[1] + run.translation[1]];
                    let repainted = old.source.revision != run.revision || old.scene_id != scene_id;
                    if !repainted && old.translation == translation
                        && old.fill_extra_cols.to_bits() == fill_extra_cols.to_bits()
                        && old.layout_width.to_bits() == layout_width.to_bits()
                    {
                        continue;
                    }
                    // A clip that moved or resized changes what other runs
                    // show; one that kept its rect changes nothing.
                    let clips_changed = repainted && !run.primitives.iter().enumerate()
                        .filter_map(|(offset, primitive)| match primitive {
                            widget_render::GpuPrimitive::PushClipRect(rect) => Some((offset, Some(*rect))),
                            widget_render::GpuPrimitive::PopClipRect => Some((offset, None)),
                            _ => None,
                        })
                        .eq(old.clips.iter().copied());
                    // Where the run was, and where it is now.
                    changed.push(ChangedRun {
                        primitives: std::rc::Rc::clone(&old.source.primitives),
                        translation: old.translation,
                        layout_width: old.layout_width,
                        fill_extra_cols: old.fill_extra_cols,
                        clips_changed,
                    });
                    changed.push(ChangedRun {
                        primitives: std::rc::Rc::clone(&run.primitives),
                        translation, layout_width, fill_extra_cols, clips_changed,
                    });
                }
            }
            if !same_shape {
                self.runs.clear();
                self.run_indices.clear();
                self.total_primitives = 0;
            }
            for (index, run) in runs.into_iter().enumerate() {
                let translation = [origin[0] + run.translation[0], origin[1] + run.translation[1]];
                if same_shape {
                    let old = &mut self.runs[index];
                    if old.source.revision == run.revision && old.scene_id == scene_id {
                        old.translation = translation;
                        old.fill_extra_cols = fill_extra_cols;
                        old.layout_width = layout_width;
                    } else {
                        let (unsupported, clips, animates, spectrograms) = Self::scan_run_metadata(&run.primitives);
                        let start = old.primitive_start;
                        *old = OffsetGpuPrimitiveRun {
                            scene_id,
                            source: run,
                            primitive_start: start,
                            translation,
                            fill_extra_cols,
                            layout_width,
                            unsupported,
                            clips,
                            animates,
                            spectrograms,
                        };
                    }
                } else {
                    let start = self.total_primitives;
                    let len = run.primitives.len();
                    let (unsupported, clips, animates, spectrograms) = Self::scan_run_metadata(&run.primitives);
                    self.run_indices.resize(start + len, index);
                    self.total_primitives = start + len;
                    self.runs.push(OffsetGpuPrimitiveRun {
                        scene_id,
                        source: run,
                        primitive_start: start,
                        translation,
                        fill_extra_cols,
                        layout_width,
                        unsupported,
                        clips,
                        animates,
                        spectrograms,
                    });
                }
            }
            // Stamps are refreshed even when the runs were reshaped: that
            // frame is redrawn in full and shows the current data.
            for run in &mut self.runs {
                let mut fresh: Vec<&str> = Vec::new();
                for (data_key, stamp) in &mut run.spectrograms {
                    let now = live_spectrogram_stamp(data_key);
                    if std::mem::replace(stamp, now) != now { fresh.push(data_key); }
                }
                if !(same_runs && (run.animates || !fresh.is_empty())) { continue; }
                // Only the spectrograms with new data are damaged, not the
                // run: a patcher's run holds cables, which have no bounds
                // and would redraw the whole window for every slice.
                let primitives = if run.animates {
                    std::rc::Rc::clone(&run.source.primitives)
                } else {
                    std::rc::Rc::new(run.source.primitives.iter().filter(|primitive| matches!(
                        widget_render::innermost_primitive(primitive),
                        widget_render::GpuPrimitive::LiveSpectrogram(spectrogram)
                            if fresh.contains(&spectrogram.data_key.as_str())
                    )).cloned().collect())
                };
                changed.push(ChangedRun {
                    primitives,
                    translation: run.translation,
                    layout_width: run.layout_width,
                    fill_extra_cols: run.fill_extra_cols,
                    clips_changed: false,
                });
            }
            same_runs
        }

        fn split_segment_ranges(
            &self,
            base_scissor: ScissorRect,
            cell_w: f32,
            cell_h: f32,
        ) -> Vec<(ScissorRect, Range<usize>)> {
            if !self.runs.iter().any(|run| !run.clips.is_empty()) {
                return vec![(base_scissor, 0..self.total_primitives)];
            }
            let mut segments = Vec::new();
            let mut clips = ClipStack::new(base_scissor);
            let mut seg_start = 0;
            for run in &self.runs {
                if run.clips.is_empty() {
                    continue;
                }
                for &(local_offset, clip_rect) in &run.clips {
                    let global_idx = run.primitive_start + local_offset;
                    if global_idx > seg_start {
                        segments.push((clips.current(), seg_start..global_idx));
                    }
                    match clip_rect {
                        Some(mut rect) => {
                            if run.fill_extra_cols > 0.001
                                && run.layout_width > 0.0
                                && (rect.col + rect.width - run.layout_width).abs() <= 0.01
                            {
                                rect.width += run.fill_extra_cols;
                            }
                            rect.col += run.translation[0];
                            rect.row += run.translation[1];
                            clips.push_cells(rect, cell_w, cell_h);
                        }
                        None => {
                            clips.pop();
                        }
                    }
                    seg_start = global_idx + 1;
                }
            }
            if seg_start < self.total_primitives {
                segments.push((clips.current(), seg_start..self.total_primitives));
            }
            segments
        }

        fn materialize_offset_primitives(
            &self,
            range: Range<usize>,
            cell_w: f32,
            cell_h: f32,
            vp_w: f32,
            vp_h: f32,
        ) -> Vec<widget_render::GpuPrimitive> {
            self.materialize_offset_primitives_where(range, cell_w, cell_h, vp_w, vp_h, |_| true)
        }

        /// Clone and offset only the primitives in `range` that `keep` accepts,
        /// so callers that want a few special kinds skip cloning the rest.
        fn materialize_offset_primitives_where(
            &self,
            range: Range<usize>,
            cell_w: f32,
            cell_h: f32,
            vp_w: f32,
            vp_h: f32,
            keep: impl Fn(&widget_render::GpuPrimitive) -> bool,
        ) -> Vec<widget_render::GpuPrimitive> {
            let mut out = Vec::with_capacity(range.len());
            let mut cursor = range.start;
            while cursor < range.end {
                let run_index = self.run_indices[cursor];
                let run = &self.runs[run_index];
                let local_start = cursor - run.primitive_start;
                let local_end = (range.end - run.primitive_start).min(run.source.primitives.len());
                for primitive in &run.source.primitives[local_start..local_end] {
                    if !keep(primitive) {
                        continue;
                    }
                    out.push(offset_primitive(
                        extend_right_edge_primitive(
                            primitive.clone(),
                            run.layout_width,
                            run.fill_extra_cols,
                            cell_w,
                            vp_w,
                        ),
                        run.translation[0],
                        run.translation[1],
                        cell_w,
                        cell_h,
                        vp_w,
                        vp_h,
                    ));
                }
                cursor = run.primitive_start + local_end;
            }
            out
        }
    }

    impl OffsetGpuPrimitiveRun {
        fn supports(&self, range: Range<usize>) -> bool {
            let first = self.unsupported.partition_point(|&offset| offset < range.start);
            self.unsupported.get(first).is_none_or(|&offset| offset >= range.end)
        }
    }

    #[derive(Clone, Copy, Hash, PartialEq, Eq)]
    struct RetainedRunKey {
        batch: bool,
        scene_id: u32,
        widget_id: u64,
        ordinal: u16,
        start: usize,
        end: usize,
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    struct RetainedRunStamp {
        paint_revision: u64,
        shader_generation: u64,
        theme_generation: u64,
        mono_atlas_generation: u64,
        prop_atlas_generation: u64,
        metrics: [u32; 4],
        fill_extra_cols_bits: u32,
        layout_width_bits: u32,
    }

    struct RetainedCompiledRun {
        stamp: RetainedRunStamp,
        sources: Vec<BatchSourceStamp>,
        compiled: Option<std::rc::Rc<CompiledWidgetRun>>,
        last_used_frame: u64,
        bytes: usize,
    }

    #[derive(Clone, Copy)]
    struct PatchCableDrawInstance {
        instance: PatchCableInstance,
        clip: ScissorRect,
    }

    struct WaveformGpuResource {
        bucket_count: u32,
        buffer: Retained<ProtocolObject<dyn MTLBuffer>>,
    }

    struct WavetableGpuResource {
        revision: u64,
        buffer: Retained<ProtocolObject<dyn MTLBuffer>>,
    }

    struct LiveSpectrogramGpuResource {
        revision: u64,
        bins: u32,
        time_slices: u32,
        write_head: u32,
        sample_rate: f32,
        waterfall_buffer: BufferLease,
        smoothed_buffer: BufferLease,
    }

    /// Layout + colour context threaded into `rasterize_char`.
    struct CharCtx {
        cell_w: f32,
        cell_h: f32,
        vp_w: f32,
        vp_h: f32,
        fg: [f32; 4],
        bg: [f32; 4],
    }

    /// Text placement in layout-cell coordinates. The origin is in the normal
    /// widget/status grid; text rows and columns advance by the zoomed text
    /// atlas cell dimensions.
    #[derive(Clone, Copy, Default)]
    struct TextOffset {
        origin_col: f32,
        origin_row: f32,
        scroll_left: f32,
    }

    #[derive(Clone)]
    struct CachedWidgetScene {
        primitives: Vec<widget_render::GpuPrimitive>,
    }

    #[derive(Clone)]
    struct CachedWidgetRunScene {
        runs: Vec<widget_render::GpuPrimitiveRun>,
        run_indices: widget_render::GpuPrimitiveRunIndex,
    }

    struct ImageTextureResource {
        texture: Retained<ProtocolObject<dyn MTLTexture>>,
        width: u32,
        height: u32,
        modified: Option<std::time::SystemTime>,
    }

    struct ImageDecodeJob {
        path: PathBuf,
        modified: Option<std::time::SystemTime>,
    }

    struct DecodedImageData {
        width: u32,
        height: u32,
        bgra: Vec<u8>,
    }

    struct ImageDecodeResult {
        path: PathBuf,
        modified: Option<std::time::SystemTime>,
        image: Option<DecodedImageData>,
    }

    struct ImageRotationState {
        source: widget_render::GpuImageSource,
        angle: f32,
        speed: f32,
        time_seconds: f32,
    }

    fn decode_image_job(job: ImageDecodeJob) -> ImageDecodeResult {
        let path = job.path;
        let modified = job.modified;
        let image = decode_image_path(&path);
        ImageDecodeResult {
            path,
            modified,
            image,
        }
    }

    fn decode_image_path(path: &PathBuf) -> Option<DecodedImageData> {
        // Conservative 2D texture limit supported by macOS Metal devices.
        let rgba = crate::widget_render::image::decode_image_file(path, 8192)?;
        let (width, height) = rgba.dimensions();
        if width == 0 || height == 0 {
            return None;
        }
        let mut bgra = rgba.into_raw();
        for px in bgra.chunks_exact_mut(4) {
            px.swap(0, 2);
        }
        Some(DecodedImageData {
            width,
            height,
            bgra,
        })
    }

    #[derive(Clone, Copy, Hash, PartialEq, Eq)]
    struct WidgetSceneCacheKey {
        owner_frame_key: u64,
        layout_identity: usize,
        layout_cache_key: u64,
        widget_state_generation: u64,
        theme_generation: u64,
        focused_widget_id: Option<u64>,
        scroll_top_bits: u32,
        max_rows: u16,
        cell_w_bits: u32,
        cell_h_bits: u32,
        vp_w_bits: u32,
        vp_h_bits: u32,
        overlay_viewport_bottom_bits: u32,
    }

    const MONOSPACE_FONT_NAME: &str = "JetBrainsMono-Regular";
    use crate::ui::DEFAULT_MONOSPACE_FONT_SIZE_PT;

    /// Where a tile's chrome and content sit in the frame, in pixels.
    struct TileFrameGeometry {
        frame_left_px: f32, frame_top_px: f32, frame_width_px: f32, frame_height_px: f32,
        tile_top_px: f32, tile_height_px: f32, border_inset_px: f32,
        content_left_px: f32, content_top_px: f32, content_right_px: f32, content_bottom_px: f32,
        content_col: f32, content_row: f32,
        tile_scissor: ScissorRect, content_scissor: ScissorRect,
    }

    fn tile_frame_geometry(tile: &crate::backend::TileFrame, cell_w: f32, cell_h: f32) -> TileFrameGeometry {
        let frame_left_px = tile.body_rect.col * cell_w;
        let frame_top_px = tile.body_rect.row * cell_h;
        let frame_width_px = tile.body_rect.width * cell_w;
        let frame_height_px = tile.body_rect.height * cell_h;
        let tile_left_px = tile.body_rect.col * cell_w;
        let tile_top_px = tile.body_rect.row * cell_h;
        let tile_width_px = tile.body_rect.width * cell_w;
        let tile_height_px = tile.body_rect.height * cell_h;
        let border_inset_px = if tile.show_border {
            widget_render::ui_design_px(tile.border_width_px)
                .max(0.0)
                .min(tile_width_px * 0.5)
                .min(tile_height_px * 0.5)
        } else {
            0.0
        };
        let content_left_px = tile_left_px + border_inset_px;
        // The header band (its own tile frame) owns the first rows.
        let content_top_px =
            tile_top_px + border_inset_px + tile.header_rows * cell_h;
        let content_right_px =
            (tile_left_px + tile_width_px - border_inset_px).max(content_left_px);
        let content_bottom_px = if tile.show_status {
            (tile_top_px + tile_height_px - border_inset_px - cell_h).max(content_top_px)
        } else {
            (tile_top_px + tile_height_px - border_inset_px).max(content_top_px)
        };
        // The footer band (its own tile frame) owns the rows above that.
        let content_bottom_px =
            (content_bottom_px - tile.footer_rows * cell_h).max(content_top_px);
        let content_col = content_left_px / cell_w;
        let content_row = content_top_px / cell_h;

        let tile_scissor_left = frame_left_px.floor().max(0.0);
        let tile_scissor_top = frame_top_px.floor().max(0.0);
        let tile_scissor_right = (frame_left_px + frame_width_px)
            .ceil()
            .max(tile_scissor_left);
        let tile_scissor_bottom = (frame_top_px + frame_height_px)
            .ceil()
            .max(tile_scissor_top);
        let tile_scissor = ScissorRect {
            x: tile_scissor_left.min(u32::MAX as f32) as u32,
            y: tile_scissor_top.min(u32::MAX as f32) as u32,
            width: (tile_scissor_right - tile_scissor_left).min(u32::MAX as f32) as u32,
            height: (tile_scissor_bottom - tile_scissor_top).min(u32::MAX as f32) as u32,
        };

        // Set scissor rect to clip to tile content area (exclude border and status row)
        let scissor_left = content_left_px.floor().max(0.0);
        let scissor_top = content_top_px.floor().max(0.0);
        let scissor_right = content_right_px.ceil().max(scissor_left);
        let scissor_bottom = content_bottom_px.ceil().max(scissor_top);
        let content_scissor = ScissorRect {
            x: scissor_left.min(u32::MAX as f32) as u32,
            y: scissor_top.min(u32::MAX as f32) as u32,
            width: (scissor_right - scissor_left).min(u32::MAX as f32) as u32,
            height: (scissor_bottom - scissor_top).min(u32::MAX as f32) as u32,
        };
        TileFrameGeometry {
            frame_left_px, frame_top_px, frame_width_px, frame_height_px, tile_top_px, tile_height_px, border_inset_px, content_left_px, content_top_px, content_right_px, content_bottom_px, content_col, content_row, tile_scissor, content_scissor,
        }
    }

    fn primitive_run_supported_for_cache(primitives: &[widget_render::GpuPrimitive]) -> bool {
        !primitives.is_empty()
            && primitives.iter().all(|primitive| {
                matches!(
                    widget_render::innermost_primitive(primitive),
                    widget_render::GpuPrimitive::Rect(_)
                        | widget_render::GpuPrimitive::ForegroundRect(_)
                        | widget_render::GpuPrimitive::ForegroundMesh(_)
                        | widget_render::GpuPrimitive::Quad(_)
                        | widget_render::GpuPrimitive::Triangle(_)
                        | widget_render::GpuPrimitive::GlyphRun(_)
                        | widget_render::GpuPrimitive::ProportionalText(_)
                        | widget_render::GpuPrimitive::Circle(_)
                        | widget_render::GpuPrimitive::WidgetInstance { .. }
                )
            })
    }

    // ── Backend ───────────────────────────────────────────────────────────────

    struct BackendPollProfile {
        enabled: bool,
        window_start: Instant,
        calls: u64,
        immediate_events: u64,
        pump_calls: u64,
        delivered_events: u64,
        requested_wait: Duration,
        pump_wall: Duration,
    }

    impl BackendPollProfile {
        fn new() -> Self {
            Self {
                enabled: std::env::var_os("ESEQ_DEBUG_BACKEND_POLL").is_some(),
                window_start: Instant::now(),
                calls: 0,
                immediate_events: 0,
                pump_calls: 0,
                delivered_events: 0,
                requested_wait: Duration::ZERO,
                pump_wall: Duration::ZERO,
            }
        }

        fn note_immediate(&mut self) {
            if !self.enabled {
                return;
            }
            self.calls += 1;
            self.immediate_events += 1;
            self.report_if_due();
        }

        fn note_pump(&mut self, timeout: Duration, elapsed: Duration, delivered: bool) {
            if !self.enabled {
                return;
            }
            self.calls += 1;
            self.pump_calls += 1;
            self.delivered_events += u64::from(delivered);
            self.requested_wait += timeout;
            self.pump_wall += elapsed;
            self.report_if_due();
        }

        fn report_if_due(&mut self) {
            let window = self.window_start.elapsed();
            if window < Duration::from_secs(1) {
                return;
            }
            eprintln!(
                "[backend-poll] window_ms={:.1} calls={} immediate={} pump_calls={} delivered={} requested_wait_ms={:.1} pump_wall_ms={:.1}",
                window.as_secs_f64() * 1000.0,
                self.calls,
                self.immediate_events,
                self.pump_calls,
                self.delivered_events,
                self.requested_wait.as_secs_f64() * 1000.0,
                self.pump_wall.as_secs_f64() * 1000.0,
            );
            self.window_start = Instant::now();
            self.calls = 0;
            self.immediate_events = 0;
            self.pump_calls = 0;
            self.delivered_events = 0;
            self.requested_wait = Duration::ZERO;
            self.pump_wall = Duration::ZERO;
        }
    }

    /// The titlebar band of the last presented frame, kept so a press can be
    /// classified synchronously inside the event pump: AppKit's window drag
    /// needs the mouse-down that is current at that moment.
    struct TitlebarDragTarget {
        /// Band height from the window top, in cells.
        band_rows: f32,
        /// The titlebar tile's body rect and widget layout, if one is mounted.
        titlebar: Option<(Rect, std::sync::Arc<LayoutNode>)>,
        /// Content tiles that reach up into the band (`set-titlebar :corner`):
        /// a press on one belongs to the tile, not to a window drag.
        band_tiles: Vec<Rect>,
    }

    impl TitlebarDragTarget {
        fn from_frame(tiled: &TiledRenderFrame) -> Option<Self> {
            let native_rows = crate::ui::window_chrome::current().titlebar_rows;
            let tile = tiled
                .titlebar_tile
                .and_then(|id| tiled.tiles.iter().find(|tile| tile.tile_id == id));
            let band_rows = tile.map_or(native_rows, |tile| tile.rect.height.max(native_rows));
            let band_tiles = tiled
                .tiles
                .iter()
                .filter(|frame| {
                    Some(frame.tile_id) != tiled.titlebar_tile
                        && Some(frame.tile_id) != tiled.overlay_tile
                        && frame.rect.row < band_rows
                })
                .map(|frame| frame.rect)
                .collect();
            (band_rows > 0.0).then(|| Self {
                band_rows,
                band_tiles,
                titlebar: tile.and_then(|tile| {
                    Some((tile.body_rect, tile.frame.widget_layout.clone()?))
                }),
            })
        }

        /// A press at (col, row) cells drags the window: it is in the band and
        /// lands on nothing that takes pointer input.
        fn drags_window(&self, col: f32, row: f32) -> bool {
            if row >= self.band_rows || widget_render::topmost_overlay().is_some() {
                return false;
            }
            if self.band_tiles.iter().any(|rect| {
                col >= rect.col
                    && col < rect.col + rect.width
                    && row >= rect.row
                    && row < rect.row + rect.height
            }) {
                return false;
            }
            let Some((rect, layout)) = &self.titlebar else {
                return true;
            };
            if col < rect.col || col >= rect.col + rect.width {
                return true;
            }
            crate::layout::hit_test_layout(layout, row - rect.row, col - rect.col)
                .is_none_or(|node| !widget_render::node_handles_pointer_events(node))
        }
    }

    pub struct MetalBackend {
        // Metal state
        device: Retained<ProtocolObject<dyn MTLDevice>>,
        command_queue: Retained<ProtocolObject<dyn MTLCommandQueue>>,
        layer: Retained<CAMetalLayer>,
        // Text render pipeline (compiled from SHADER_SRC, nearest-neighbor filtering)
        pipeline: Option<Retained<ProtocolObject<dyn MTLRenderPipelineState>>>,
        // Proportional text pipeline (linear filtering for sub-pixel positioned glyphs)
        prop_pipeline: Option<Retained<ProtocolObject<dyn MTLRenderPipelineState>>>,
        // Per-widget-type GPU pipelines (hslider, vslider, toggle)
        widget_pipelines: HashMap<String, Retained<ProtocolObject<dyn MTLRenderPipelineState>>>,
        button_surface_override_watch: Option<super::super::shader_watch::ShaderFileWatch>,
        sdf_widget_pipeline_sources: HashMap<String, String>,
        sdf_widget_pipeline_registry_generation: u64,
        waveform_pipeline: Option<Retained<ProtocolObject<dyn MTLRenderPipelineState>>>,
        wavetable_pipeline: Option<Retained<ProtocolObject<dyn MTLRenderPipelineState>>>,
        live_spectrogram_pipeline: Option<Retained<ProtocolObject<dyn MTLRenderPipelineState>>>,
        image_pipeline: Option<Retained<ProtocolObject<dyn MTLRenderPipelineState>>>,
        patch_cable_pipeline: Option<Retained<ProtocolObject<dyn MTLRenderPipelineState>>>,
        waveform_buffers: HashMap<(String, u32), WaveformGpuResource>,
        wavetable_buffers: HashMap<String, WavetableGpuResource>,
        live_spectrogram_buffers: HashMap<String, LiveSpectrogramGpuResource>,
        image_textures: HashMap<PathBuf, ImageTextureResource>,
        damage: DamageState,
        image_decode_tx: mpsc::Sender<ImageDecodeJob>,
        image_decode_rx: mpsc::Receiver<ImageDecodeResult>,
        image_decode_in_flight: HashSet<PathBuf>,
        /// Files that did not decode, by the modification time that failed, so
        /// a broken image is not asked for again every frame.
        image_decode_failed: HashMap<PathBuf, Option<std::time::SystemTime>>,
        pending_image_loads: bool,
        image_load_suspended_until: Option<Instant>,
        image_last_decode_at: Option<Instant>,
        image_decode_min_interval: Duration,
        // Glyph atlases
        atlas: Option<GlyphAtlas>,
        text_atlas: Option<GlyphAtlas>,
        text_atlas_zoom: f32,
        prop_atlas: Option<ProportionalGlyphAtlas>,
        cached_text_key: Option<u64>,
        cached_text_quads: Vec<Vertex>,
        cached_text_buffer: Option<Retained<ProtocolObject<dyn MTLBuffer>>>,
        cached_text_vertex_count: usize,
        upload_arena: GpuUploadArena,
        prop_text_layout_cache: ProportionalTextLayoutCache,
        mono_atlas_generation: u64,
        prop_atlas_generation: u64,
        compiled_widget_run_frame: u64,
        retained_tile_primitives: HashMap<u32, RetainedTilePrimitives>,
        mod_patch_indices: HashMap<u32, crate::ui::patch_port_index::PatchPortIndex>,
        retained_widget_scenes: HashMap<u32, widget_render::retained_scene::RetainedScene>,
        retained_compiled_runs: HashMap<RetainedRunKey, RetainedCompiledRun>,
        retained_compiled_bytes: usize,
        measure_frame: bool,
        presentation_observer: Option<crate::ui::presentation_timing::PresentationObserver>,
        geometry_pool: MetalBufferPool,
        #[cfg(test)]
        force_dynamic_runs: bool,
        cached_widget_scenes: HashMap<u64, CachedWidgetScene>,
        cached_widget_run_scenes: HashMap<u64, CachedWidgetRunScene>,
        widget_scene_last_keys: HashMap<usize, WidgetSceneCacheKey>,
        image_rotation_states: HashMap<u64, ImageRotationState>,
        /// Mesh widgets' pipelines, geometry and offscreen targets.
        mesh: mesh_pass::MeshPassState,
        /// Pooled GPU-resident offscreen buffer preview textures.
        surfaces: surface_pass::SurfacePassState,
        sdf_arrays: sdf_arrays_pass::SdfArraysState,
        stats: RenderStats,
        backend_poll_profile: BackendPollProfile,
        // Winit
        event_loop: Option<EventLoop<()>>,
        window: Option<Window>,
        window_occluded: Option<bool>,
        pending: VecDeque<Event>,
        pending_drag: Option<Event>,
        pending_move: Option<Event>,
        pending_magnify: VecDeque<(f64, (f32, f32))>,
        pending_scroll: VecDeque<((f32, f32), (f32, f32))>,
        pending_file_drops: VecDeque<(Vec<PathBuf>, Option<(f32, f32)>)>,
        close_requested: bool,
        suppress_scroll_until: Option<Instant>,
        modifiers: KeyModifiers,
        pressed_mouse_button: Option<MouseButton>,
        cursor_cell: (u16, u16),
        cursor_pos: (f32, f32),
        /// Last known pointer position in physical pixels. Tracked separately
        /// from `cursor_pos` (cells) because the hidden-drag warp-back needs
        /// the exact press pixel.
        cursor_physical: PhysicalPosition<f64>,
        /// True while the pointer has crossed outside the window's content
        /// bounds (via `CursorLeft` or an out-of-bounds `CursorMoved`). Used to
        /// hand off file-backed drags to the OS when the pointer exits the app.
        cursor_outside_window: bool,
        /// Physical-pixel position captured at the most recent button press.
        /// The hidden-drag anchor must be the press pixel, not wherever the
        /// pointer had reached by the time the app loop starts the drag.
        press_physical: Option<PhysicalPosition<f64>>,
        hidden_drag: Option<HiddenDrag>,
        last_precise_mouse: Option<(f32, f32)>,
        /// Where a press drags the window instead of reaching the editor: the
        /// titlebar band, as of the last presented frame.
        titlebar_drag: Option<TitlebarDragTarget>,
        /// The release of a press handed to the window server as a drag.
        swallow_release: Option<MouseButton>,
        /// Time and cell of the last titlebar press, for double-click zoom.
        last_titlebar_press: Option<(Instant, (f32, f32))>,
        last_window_bg: Option<Color>,
        last_chrome_stamp: std::cell::Cell<Option<(u32, u32, u64, usize, usize, bool)>>,
        start_time: Instant,
        initial_window_size: LogicalSize<f64>,
        initial_window_visible: bool,
        monospace_font_size_pt: f64,
        monospace_font_path: Option<PathBuf>,
        /// Pixels per point when there is no winit window: the capture
        /// scale, or the host view's backing scale when embedded.
        embed_scale: f64,
        /// Last observed OS window (or offscreen/embed) backing scale factor.
        window_scale_factor: f64,
        /// User-controlled global UI zoom multiplier (1.0 = 100%).
        ui_zoom: f32,
        /// Effective scale (`window_scale_factor * ui_zoom`) the current glyph
        /// atlases were built for.
        atlas_effective_scale: f64,
        /// Live effective scale (f64 bits) shared with `PropTextMeasurer`.
        prop_text_scale_bits: Arc<AtomicU64>,
    }

    impl MetalBackend {
        /// Drop every cached widget scene, so the next frame rebuilds them.
        fn clear_widget_scene_caches(&mut self) {
            self.cached_widget_scenes.clear();
            self.cached_widget_run_scenes.clear();
            self.widget_scene_last_keys.clear();
            self.stats.note_widget_scene_cache_clear();
        }

        pub fn new() -> Result<Self, BackendError> {
            Self::new_with_size(1350, 900)
        }

        pub fn new_with_size(width: u32, height: u32) -> Result<Self, BackendError> {
            Self::new_with_size_and_font_size(width, height, DEFAULT_MONOSPACE_FONT_SIZE_PT)
        }

        pub fn new_with_size_and_font_size(
            width: u32,
            height: u32,
            monospace_font_size_pt: f64,
        ) -> Result<Self, BackendError> {
            Self::new_with_size_font_size_and_visibility(
                width,
                height,
                monospace_font_size_pt,
                true,
            )
        }

        pub fn new_capture(width: u32, height: u32) -> Result<Self, BackendError> {
            Self::new_capture_with_font_size(width, height, DEFAULT_MONOSPACE_FONT_SIZE_PT)
        }

        pub fn new_capture_with_font_size(
            width: u32,
            height: u32,
            monospace_font_size_pt: f64,
        ) -> Result<Self, BackendError> {
            Self::new_with_size_font_size_and_visibility(
                width,
                height,
                monospace_font_size_pt,
                false,
            )
        }

        /// Initialize textures and pipelines for explicit capture targets,
        /// without constructing an AppKit window or a winit event loop.
        /// `scale` is pixels per logical point in the requested capture.
        pub fn initialize_offscreen(&mut self, scale: f64) -> Result<(), BackendError> {
            if !scale.is_finite() || scale <= 0.0 { return Err(BackendError::MetalError); }
            self.embed_scale = scale;
            self.layer.setContentsScale(scale);
            self.initialize_graphics(scale)
        }

        /// Draw into a view someone else owns — a plugin host's editor
        /// window — instead of a winit window: the view becomes layer-backed
        /// by this backend's Metal layer. Initialize with
        /// [`Self::initialize_offscreen`] at the view's backing scale first,
        /// then size the drawable with [`Self::set_drawable_pixel_size`].
        ///
        /// # Safety
        /// `ns_view` must be a live `NSView` used on the main thread.
        pub unsafe fn attach_to_ns_view(&mut self, ns_view: *mut std::ffi::c_void) {
            let Some(view) = (unsafe { (ns_view as *const NSView).as_ref() }) else {
                return;
            };
            view.setWantsLayer(true);
            view.setLayer(Some(&self.layer));
            // While the host resizes the view, show the last frame pinned to
            // its corner instead of stretched to the new bounds.
            let gravity = NSString::from_str("topLeft");
            let _: () = unsafe { objc2::msg_send![&*self.layer, setContentsGravity: &*gravity] };
        }

        /// The drawable size in pixels of an embedded backend.
        pub fn set_drawable_pixel_size(&mut self, width: u32, height: u32) {
            self.layer.setDrawableSize(CGSize {
                width: width.max(1) as f64,
                height: height.max(1) as f64,
            });
        }

        fn new_with_size_font_size_and_visibility(
            width: u32,
            height: u32,
            monospace_font_size_pt: f64,
            visible: bool,
        ) -> Result<Self, BackendError> {
            if !monospace_font_size_pt.is_finite() || monospace_font_size_pt <= 0.0 {
                return Err(BackendError::MetalError);
            }
            let device = MTLCreateSystemDefaultDevice().ok_or(BackendError::MetalError)?;
            let command_queue = device.newCommandQueue().ok_or(BackendError::MetalError)?;
            let layer = CAMetalLayer::new();
            let (image_decode_tx, image_decode_job_rx) = mpsc::channel::<ImageDecodeJob>();
            let (image_decode_result_tx, image_decode_rx) = mpsc::channel::<ImageDecodeResult>();
            std::thread::Builder::new()
                .name("eseqlisp-image-decoder".to_string())
                .spawn(move || {
                    while let Ok(job) = image_decode_job_rx.recv() {
                        let decoded = decode_image_job(job);
                        if image_decode_result_tx.send(decoded).is_err() {
                            break;
                        }
                    }
                })
                .map_err(|_| BackendError::MetalError)?;
            layer.setDevice(Some(&device));
            layer.setPixelFormat(MTLPixelFormat::BGRA8Unorm);
            layer.setFramebufferOnly(false); // atlas upload needs non-framebuffer-only
            Ok(Self {
                device,
                command_queue,
                layer,
                pipeline: None,
                prop_pipeline: None,
                widget_pipelines: HashMap::new(),
                button_surface_override_watch: None,
                sdf_widget_pipeline_sources: HashMap::new(),
                sdf_widget_pipeline_registry_generation: 0,
                waveform_pipeline: None,
                wavetable_pipeline: None,
                live_spectrogram_pipeline: None,
                image_pipeline: None,
                patch_cable_pipeline: None,
                waveform_buffers: HashMap::new(),
                wavetable_buffers: HashMap::new(),
                live_spectrogram_buffers: HashMap::new(),
                image_textures: HashMap::new(),
                damage: DamageState::new(),
                image_decode_tx,
                image_decode_rx,
                image_decode_in_flight: HashSet::new(),
                image_decode_failed: HashMap::new(),
                pending_image_loads: false,
                image_load_suspended_until: None,
                image_last_decode_at: None,
                image_decode_min_interval: Duration::ZERO,
                atlas: None,
                text_atlas: None,
                text_atlas_zoom: 0.0,
                prop_atlas: None,
                cached_text_key: None,
                cached_text_quads: Vec::new(),
                cached_text_buffer: None,
                cached_text_vertex_count: 0,
                upload_arena: GpuUploadArena::new(),
                prop_text_layout_cache: ProportionalTextLayoutCache::new(),
                mono_atlas_generation: 0,
                prop_atlas_generation: 0,
                compiled_widget_run_frame: 0,
                retained_tile_primitives: HashMap::new(),
                mod_patch_indices: HashMap::new(),
                retained_widget_scenes: HashMap::new(),
                retained_compiled_runs: HashMap::new(),
                retained_compiled_bytes: 0,
                measure_frame: false,
                presentation_observer: None,
                geometry_pool: MetalBufferPool::new(),
                #[cfg(test)]
                force_dynamic_runs: false,
                cached_widget_scenes: HashMap::new(),
                cached_widget_run_scenes: HashMap::new(),
                widget_scene_last_keys: HashMap::new(),
                image_rotation_states: HashMap::new(),
                mesh: Default::default(),
                surfaces: Default::default(),
                sdf_arrays: Default::default(),
                stats: RenderStats::new(),
                backend_poll_profile: BackendPollProfile::new(),
                event_loop: None,
                window: None,
                window_occluded: None,
                pending: VecDeque::new(),
                pending_drag: None,
                pending_move: None,
                pending_magnify: VecDeque::new(),
                pending_scroll: VecDeque::new(),
                pending_file_drops: VecDeque::new(),
                close_requested: false,
                suppress_scroll_until: None,
                modifiers: KeyModifiers::NONE,
                pressed_mouse_button: None,
                cursor_cell: (0, 0),
                cursor_pos: (0.0, 0.0),
                cursor_physical: PhysicalPosition::new(0.0, 0.0),
                cursor_outside_window: false,
                press_physical: None,
                hidden_drag: None,
                last_precise_mouse: None,
                titlebar_drag: None,
                swallow_release: None,
                last_titlebar_press: None,
                last_window_bg: None,
                last_chrome_stamp: std::cell::Cell::new(None),
                start_time: Instant::now(),
                initial_window_size: LogicalSize::new(width as f64, height as f64),
                initial_window_visible: visible,
                monospace_font_size_pt,
                monospace_font_path: None,
                embed_scale: 1.0,
                window_scale_factor: 1.0,
                ui_zoom: crate::editor::DEFAULT_UI_ZOOM,
                atlas_effective_scale: 0.0,
                prop_text_scale_bits: Arc::new(AtomicU64::new(1.0f64.to_bits())),
            })
        }

        /// Select an exact application-owned monospace face. This must be set
        /// before initialization; the file is loaded directly rather than by
        /// PostScript name so user-installed fonts and CoreText substitution
        /// cannot alter the layout cell grid.
        pub fn set_monospace_font_path(
            &mut self,
            path: impl Into<PathBuf>,
        ) -> Result<(), BackendError> {
            if self.window.is_some() {
                return Err(BackendError::MetalError);
            }
            self.monospace_font_path = Some(path.into());
            Ok(())
        }

        fn base_scale_factor(&self) -> f64 {
            self.window
                .as_ref()
                .map(|w| w.scale_factor())
                .unwrap_or(self.embed_scale)
        }

        fn effective_scale(&self) -> f64 {
            let base = if self.window_scale_factor.is_finite() && self.window_scale_factor > 0.0 {
                self.window_scale_factor
            } else {
                self.base_scale_factor()
            };
            let base = if base.is_finite() && base > 0.0 { base } else { 1.0 };
            let zoom = if self.ui_zoom.is_finite() && self.ui_zoom > 0.0 {
                self.ui_zoom as f64
            } else {
                1.0
            };
            (base * zoom).max(0.25)
        }

        fn rebuild_scale_dependent_resources(
            &mut self,
            effective_scale: f64,
        ) -> Result<bool, BackendError> {
            if !effective_scale.is_finite() || effective_scale <= 0.0 {
                return Ok(false);
            }
            if self.atlas.is_some() && (effective_scale - self.atlas_effective_scale).abs() < 1e-4 {
                return Ok(false);
            }
            let atlas = self.create_monospace_atlas(self.monospace_font_size_pt * effective_scale)?;
            let text_zoom = if self.text_atlas_zoom.is_finite() && self.text_atlas_zoom > 0.0 {
                self.text_atlas_zoom
            } else {
                1.0
            };
            let text_atlas = self.create_monospace_atlas(
                self.monospace_font_size_pt * text_zoom as f64 * effective_scale,
            )?;
            let (cell_w, cell_h) = (atlas.cell_w.max(1) as f64, atlas.cell_h.max(1) as f64);
            self.atlas = Some(atlas);
            self.text_atlas = Some(text_atlas);
            self.text_atlas_zoom = text_zoom;
            self.prop_atlas = ProportionalGlyphAtlas::new(&self.device, effective_scale);
            self.atlas_effective_scale = effective_scale;
            self.prop_text_scale_bits
                .store(effective_scale.to_bits(), Ordering::Relaxed);
            widget_render::set_ui_scale_factor(effective_scale as f32);
            self.mono_atlas_generation = self.mono_atlas_generation.wrapping_add(1);
            self.prop_atlas_generation = self.prop_atlas_generation.wrapping_add(1);
            self.cached_text_key = None;
            self.cached_text_quads.clear();
            self.cached_text_buffer = None;
            self.cached_text_vertex_count = 0;
            self.prop_text_layout_cache = ProportionalTextLayoutCache::new();
            self.retained_tile_primitives.clear();
            self.retained_widget_scenes.clear();
            self.retained_compiled_runs.clear();
            self.retained_compiled_bytes = 0;
            self.clear_widget_scene_caches();
            self.last_chrome_stamp.set(None);
            let exact_col = (self.cursor_physical.x / cell_w).max(0.0) as f32;
            let exact_row = (self.cursor_physical.y / cell_h).max(0.0) as f32;
            self.cursor_pos = (exact_col, exact_row);
            self.cursor_cell = (exact_col.floor() as u16, exact_row.floor() as u16);
            Ok(true)
        }

        fn initialize_graphics(&mut self, scale: f64) -> Result<(), BackendError> {
            self.window_scale_factor = if scale.is_finite() && scale > 0.0 {
                scale
            } else {
                1.0
            };
            let effective_scale = self.window_scale_factor * self.ui_zoom as f64;
            self.atlas_effective_scale = 0.0;
            self.rebuild_scale_dependent_resources(effective_scale)?;

            // ── Render pipeline ──────────────────────────────────────────────
            let src = NSString::from_str(SHADER_SRC);
            let library = self
                .device
                .newLibraryWithSource_options_error(&src, None)
                .map_err(|_| BackendError::MetalError)?;

            let vert_fn = library
                .newFunctionWithName(&NSString::from_str("vert"))
                .ok_or(BackendError::MetalError)?;
            let frag_fn = library
                .newFunctionWithName(&NSString::from_str("frag"))
                .ok_or(BackendError::MetalError)?;

            let desc = MTLRenderPipelineDescriptor::new();
            desc.setStencilAttachmentPixelFormat(MTLPixelFormat::Stencil8);
            desc.setVertexFunction(Some(&vert_fn));
            desc.setFragmentFunction(Some(&frag_fn));
            let attach = unsafe { desc.colorAttachments().objectAtIndexedSubscript(0) };
            attach.setPixelFormat(MTLPixelFormat::BGRA8Unorm);
            attach.setBlendingEnabled(true);
            attach.setSourceRGBBlendFactor(MTLBlendFactor::SourceAlpha);
            attach.setDestinationRGBBlendFactor(MTLBlendFactor::OneMinusSourceAlpha);
            attach.setSourceAlphaBlendFactor(MTLBlendFactor::One);
            attach.setDestinationAlphaBlendFactor(MTLBlendFactor::OneMinusSourceAlpha);

            self.pipeline = Some(
                self.device
                    .newRenderPipelineStateWithDescriptor_error(&desc)
                    .map_err(|_| BackendError::MetalError)?,
            );

            // ── Proportional text pipeline (linear filtering) ────────────────
            {
                // Compile the proportional fragment shader alongside the shared
                // vertex shader (reuse from the main library).
                // Compile PROP_FRAG_SRC as its own library,
                // reuse the vertex function from the main library.
                let prop_lib = self
                    .device
                    .newLibraryWithSource_options_error(&NSString::from_str(PROP_FRAG_SRC), None)
                    .map_err(|_| BackendError::MetalError)?;
                let prop_frag_fn = prop_lib
                    .newFunctionWithName(&NSString::from_str("prop_frag"))
                    .ok_or(BackendError::MetalError)?;

                let prop_desc = MTLRenderPipelineDescriptor::new();
                prop_desc.setStencilAttachmentPixelFormat(MTLPixelFormat::Stencil8);
                prop_desc.setVertexFunction(Some(&vert_fn));
                prop_desc.setFragmentFunction(Some(&prop_frag_fn));
                let prop_attach =
                    unsafe { prop_desc.colorAttachments().objectAtIndexedSubscript(0) };
                prop_attach.setPixelFormat(MTLPixelFormat::BGRA8Unorm);
                // Enable alpha blending: src * srcAlpha + dst * (1 - srcAlpha).
                // This lets glyph quads overlap without clipping each other.
                prop_attach.setBlendingEnabled(true);
                prop_attach.setSourceRGBBlendFactor(MTLBlendFactor::SourceAlpha);
                prop_attach.setDestinationRGBBlendFactor(MTLBlendFactor::OneMinusSourceAlpha);
                prop_attach.setSourceAlphaBlendFactor(MTLBlendFactor::One);
                prop_attach.setDestinationAlphaBlendFactor(MTLBlendFactor::OneMinusSourceAlpha);

                self.prop_pipeline = Some(
                    self.device
                        .newRenderPipelineStateWithDescriptor_error(&prop_desc)
                        .map_err(|_| BackendError::MetalError)?,
                );
            }

            // ── Image pipeline ───────────────────────────────────────────────
            {
                let image_lib = self
                    .device
                    .newLibraryWithSource_options_error(&NSString::from_str(IMAGE_SHADER_SRC), None)
                    .map_err(|_| BackendError::MetalError)?;
                let image_vert = image_lib
                    .newFunctionWithName(&NSString::from_str("image_vert"))
                    .ok_or(BackendError::MetalError)?;
                let image_frag = image_lib
                    .newFunctionWithName(&NSString::from_str("image_frag"))
                    .ok_or(BackendError::MetalError)?;
                let image_desc = MTLRenderPipelineDescriptor::new();
                image_desc.setStencilAttachmentPixelFormat(MTLPixelFormat::Stencil8);
                image_desc.setVertexFunction(Some(&image_vert));
                image_desc.setFragmentFunction(Some(&image_frag));
                let image_attach =
                    unsafe { image_desc.colorAttachments().objectAtIndexedSubscript(0) };
                image_attach.setPixelFormat(MTLPixelFormat::BGRA8Unorm);
                image_attach.setBlendingEnabled(true);
                image_attach.setSourceRGBBlendFactor(MTLBlendFactor::SourceAlpha);
                image_attach.setDestinationRGBBlendFactor(MTLBlendFactor::OneMinusSourceAlpha);
                image_attach.setSourceAlphaBlendFactor(MTLBlendFactor::One);
                image_attach.setDestinationAlphaBlendFactor(MTLBlendFactor::OneMinusSourceAlpha);
                self.image_pipeline = Some(
                    self.device
                        .newRenderPipelineStateWithDescriptor_error(&image_desc)
                        .map_err(|_| BackendError::MetalError)?,
                );
            }

            // ── Patch cable pipeline ────────────────────────────────────────
            {
                let cable_lib = self
                    .device
                    .newLibraryWithSource_options_error(
                        &NSString::from_str(PATCH_CABLE_SHADER_SRC),
                        None,
                    )
                    .map_err(|err| {
                        eprintln!("Metal patch cable shader compile failed: {err:?}");
                        BackendError::MetalError
                    })?;
                let cable_vert = cable_lib
                    .newFunctionWithName(&NSString::from_str("patch_cable_vert"))
                    .ok_or(BackendError::MetalError)?;
                let cable_frag = cable_lib
                    .newFunctionWithName(&NSString::from_str("patch_cable_frag"))
                    .ok_or(BackendError::MetalError)?;
                let cable_desc = MTLRenderPipelineDescriptor::new();
                cable_desc.setStencilAttachmentPixelFormat(MTLPixelFormat::Stencil8);
                cable_desc.setVertexFunction(Some(&cable_vert));
                cable_desc.setFragmentFunction(Some(&cable_frag));
                let cable_attach =
                    unsafe { cable_desc.colorAttachments().objectAtIndexedSubscript(0) };
                cable_attach.setPixelFormat(MTLPixelFormat::BGRA8Unorm);
                cable_attach.setBlendingEnabled(true);
                cable_attach.setSourceRGBBlendFactor(MTLBlendFactor::SourceAlpha);
                cable_attach.setDestinationRGBBlendFactor(MTLBlendFactor::OneMinusSourceAlpha);
                cable_attach.setSourceAlphaBlendFactor(MTLBlendFactor::One);
                cable_attach.setDestinationAlphaBlendFactor(MTLBlendFactor::OneMinusSourceAlpha);
                self.patch_cable_pipeline = Some(
                    self.device
                        .newRenderPipelineStateWithDescriptor_error(&cable_desc)
                        .map_err(|err| {
                            eprintln!("Metal patch cable pipeline creation failed: {err:?}");
                            BackendError::MetalError
                        })?,
                );
            }

            // ── Widget render pipelines (one per widget type) ────────────────
            // Each widget gets its own fragment shader but shares the vertex
            // shader and SDF utilities from the preamble.
            for (widget_type, vertex_src, fragment_src) in widget_render::widget_shader_sources(
                widget_render::ShaderBackend::Msl,
            ) {
                let pipeline_state =
                    self.compile_widget_pipeline_source(widget_type, vertex_src, fragment_src)?;
                self.widget_pipelines
                    .insert(widget_type.to_string(), pipeline_state);
            }
            self.compile_pending_button_surface_override();

            let waveform_src = NSString::from_str(WAVEFORM_SHADER_SRC);
            let waveform_lib = self
                .device
                .newLibraryWithSource_options_error(&waveform_src, None)
                .map_err(|_| BackendError::MetalError)?;
            let waveform_vert = waveform_lib
                .newFunctionWithName(&NSString::from_str("waveform_vert"))
                .ok_or(BackendError::MetalError)?;
            let waveform_frag = waveform_lib
                .newFunctionWithName(&NSString::from_str("waveform_frag"))
                .ok_or(BackendError::MetalError)?;
            let waveform_desc = MTLRenderPipelineDescriptor::new();
            waveform_desc.setStencilAttachmentPixelFormat(MTLPixelFormat::Stencil8);
            waveform_desc.setVertexFunction(Some(&waveform_vert));
            waveform_desc.setFragmentFunction(Some(&waveform_frag));
            let waveform_attach =
                unsafe { waveform_desc.colorAttachments().objectAtIndexedSubscript(0) };
            waveform_attach.setPixelFormat(MTLPixelFormat::BGRA8Unorm);
            waveform_attach.setBlendingEnabled(true);
            {
                use objc2_metal::{MTLBlendFactor, MTLBlendOperation};
                waveform_attach.setSourceRGBBlendFactor(MTLBlendFactor::SourceAlpha);
                waveform_attach.setDestinationRGBBlendFactor(MTLBlendFactor::OneMinusSourceAlpha);
                waveform_attach.setRgbBlendOperation(MTLBlendOperation::Add);
                waveform_attach.setSourceAlphaBlendFactor(MTLBlendFactor::One);
                waveform_attach.setDestinationAlphaBlendFactor(MTLBlendFactor::OneMinusSourceAlpha);
                waveform_attach.setAlphaBlendOperation(MTLBlendOperation::Add);
            }
            self.waveform_pipeline = Some(
                self.device
                    .newRenderPipelineStateWithDescriptor_error(&waveform_desc)
                    .map_err(|_| BackendError::MetalError)?,
            );

            let wavetable_src = NSString::from_str(WAVETABLE_SHADER_SRC);
            let wavetable_lib = self
                .device
                .newLibraryWithSource_options_error(&wavetable_src, None)
                .map_err(|_| BackendError::MetalError)?;
            let wavetable_vert = wavetable_lib
                .newFunctionWithName(&NSString::from_str("wavetable_vert"))
                .ok_or(BackendError::MetalError)?;
            let wavetable_frag = wavetable_lib
                .newFunctionWithName(&NSString::from_str("wavetable_frag"))
                .ok_or(BackendError::MetalError)?;
            let wavetable_desc = MTLRenderPipelineDescriptor::new();
            wavetable_desc.setStencilAttachmentPixelFormat(MTLPixelFormat::Stencil8);
            wavetable_desc.setVertexFunction(Some(&wavetable_vert));
            wavetable_desc.setFragmentFunction(Some(&wavetable_frag));
            let wavetable_attach = unsafe {
                wavetable_desc
                    .colorAttachments()
                    .objectAtIndexedSubscript(0)
            };
            wavetable_attach.setPixelFormat(MTLPixelFormat::BGRA8Unorm);
            wavetable_attach.setBlendingEnabled(true);
            {
                use objc2_metal::{MTLBlendFactor, MTLBlendOperation};
                wavetable_attach.setSourceRGBBlendFactor(MTLBlendFactor::SourceAlpha);
                wavetable_attach.setDestinationRGBBlendFactor(MTLBlendFactor::OneMinusSourceAlpha);
                wavetable_attach.setRgbBlendOperation(MTLBlendOperation::Add);
                wavetable_attach.setSourceAlphaBlendFactor(MTLBlendFactor::One);
                wavetable_attach
                    .setDestinationAlphaBlendFactor(MTLBlendFactor::OneMinusSourceAlpha);
                wavetable_attach.setAlphaBlendOperation(MTLBlendOperation::Add);
            }
            self.wavetable_pipeline = Some(
                self.device
                    .newRenderPipelineStateWithDescriptor_error(&wavetable_desc)
                    .map_err(|_| BackendError::MetalError)?,
            );

            let live_spectrogram_src = NSString::from_str(LIVE_SPECTROGRAM_SHADER_SRC);
            let live_spectrogram_lib = self
                .device
                .newLibraryWithSource_options_error(&live_spectrogram_src, None)
                .map_err(|_| BackendError::MetalError)?;
            let live_spectrogram_vert = live_spectrogram_lib
                .newFunctionWithName(&NSString::from_str("live_spectrogram_vert"))
                .ok_or(BackendError::MetalError)?;
            let live_spectrogram_frag = live_spectrogram_lib
                .newFunctionWithName(&NSString::from_str("live_spectrogram_frag"))
                .ok_or(BackendError::MetalError)?;
            let live_spectrogram_desc = MTLRenderPipelineDescriptor::new();
            live_spectrogram_desc.setStencilAttachmentPixelFormat(MTLPixelFormat::Stencil8);
            live_spectrogram_desc.setVertexFunction(Some(&live_spectrogram_vert));
            live_spectrogram_desc.setFragmentFunction(Some(&live_spectrogram_frag));
            let live_spectrogram_attach = unsafe {
                live_spectrogram_desc
                    .colorAttachments()
                    .objectAtIndexedSubscript(0)
            };
            live_spectrogram_attach.setPixelFormat(MTLPixelFormat::BGRA8Unorm);
            live_spectrogram_attach.setBlendingEnabled(true);
            {
                use objc2_metal::{MTLBlendFactor, MTLBlendOperation};
                live_spectrogram_attach.setSourceRGBBlendFactor(MTLBlendFactor::SourceAlpha);
                live_spectrogram_attach
                    .setDestinationRGBBlendFactor(MTLBlendFactor::OneMinusSourceAlpha);
                live_spectrogram_attach.setRgbBlendOperation(MTLBlendOperation::Add);
                live_spectrogram_attach.setSourceAlphaBlendFactor(MTLBlendFactor::One);
                live_spectrogram_attach
                    .setDestinationAlphaBlendFactor(MTLBlendFactor::OneMinusSourceAlpha);
                live_spectrogram_attach.setAlphaBlendOperation(MTLBlendOperation::Add);
            }
            self.live_spectrogram_pipeline = Some(
                self.device
                    .newRenderPipelineStateWithDescriptor_error(&live_spectrogram_desc)
                    .map_err(|_| BackendError::MetalError)?,
            );

            Ok(())
        }

        fn create_monospace_atlas(&self, font_size: f64) -> Result<GlyphAtlas, BackendError> {
            if let Some(path) = &self.monospace_font_path {
                return GlyphAtlas::new_from_file(
                    &self.device,
                    path,
                    MONOSPACE_FONT_NAME,
                    font_size,
                )
                .map_err(|error| {
                    eprintln!("[glyph_atlas] {error}");
                    BackendError::MetalError
                });
            }
            GlyphAtlas::new(&self.device, MONOSPACE_FONT_NAME, font_size)
                .ok_or(BackendError::MetalError)
        }

        fn elapsed_time_seconds(&self) -> f32 {
            self.start_time.elapsed().as_secs_f32()
        }

        pub fn time_seconds(&self) -> f32 {
            self.elapsed_time_seconds()
        }

        fn widget_scene_cache_parts(
            &self,
            owner_frame_key: u64,
            layout: &crate::layout::LayoutNode,
            layout_cache_key: u64,
            viewport: WidgetViewport,
            scroll_top: f32,
            max_rows: u16,
        ) -> WidgetSceneCacheKey {
            WidgetSceneCacheKey {
                owner_frame_key,
                layout_identity: layout as *const crate::layout::LayoutNode as usize,
                layout_cache_key,
                widget_state_generation: widget_render::widget_state_generation(),
                theme_generation: theme::generation(),
                focused_widget_id: viewport.focused_widget_id,
                scroll_top_bits: scroll_top.to_bits(),
                max_rows,
                cell_w_bits: viewport.cell_w.to_bits(),
                cell_h_bits: viewport.cell_h.to_bits(),
                vp_w_bits: viewport.vp_w.to_bits(),
                vp_h_bits: viewport.vp_h.to_bits(),
                overlay_viewport_bottom_bits: viewport.overlay_viewport_bottom.to_bits(),
            }
        }

        fn widget_scene_cache_key(&self, key: WidgetSceneCacheKey) -> u64 {
            let mut hasher = DefaultHasher::new();
            key.hash(&mut hasher);
            hasher.finish()
        }

        fn refresh_widget_scene_time(
            primitives: &mut [widget_render::GpuPrimitive],
            time_seconds: f32,
        ) {
            for primitive in primitives {
                if let widget_render::GpuPrimitive::ZLayer { primitive, .. } = primitive {
                    Self::refresh_widget_scene_time(std::slice::from_mut(primitive), time_seconds);
                } else if let widget_render::GpuPrimitive::WidgetInstance { instance, .. } = primitive {
                    instance.itime = time_seconds;
                }
            }
        }

        /// Returns the tile scene primitives plus any overlay primitives
        /// (dropdown menus, etc.) drained during collection. Overlay prims are
        /// only produced on collecting paths; cache hits return an empty
        /// overlay, which is correct because caches are bypassed whenever an
        /// overlay is open.
        fn widget_scene_for_layout(
            &mut self,
            owner_frame_key: u64,
            layout_cache_key: u64,
            layout: &crate::layout::LayoutNode,
            dirty_widget_ids: &[u64],
            viewport: WidgetViewport,
            scroll_top: f32,
            max_rows: u16,
        ) -> (
            Vec<widget_render::GpuPrimitive>,
            Vec<widget_render::GpuPrimitive>,
        ) {
            if widget_render::any_overlay_active() {
                self.stats.note_widget_scene_overlay_bypass();
                let (mut primitives, overlay) =
                    widget_render::collect_gpu_primitives(layout, viewport, scroll_top, max_rows);
                Self::refresh_widget_scene_time(&mut primitives, viewport.time_seconds);
                self.stats.note_widget_primitives(primitives.len());
                return (primitives, overlay);
            }
            let active_animation_widget_ids = widget_render::active_animation_widget_ids(layout);
            if !active_animation_widget_ids.is_empty() {
                let mut refresh_widget_ids = dirty_widget_ids.to_vec();
                refresh_widget_ids.extend(active_animation_widget_ids);
                refresh_widget_ids.sort_unstable();
                refresh_widget_ids.dedup();
                let (cache_key, overlay) = self.refresh_widget_run_scene_for_dirty_layout(
                    owner_frame_key,
                    layout_cache_key,
                    layout,
                    &refresh_widget_ids,
                    viewport,
                    scroll_top,
                    max_rows,
                );
                let mut primitives = self
                    .cached_widget_run_scenes
                    .get(&cache_key)
                    .map(|scene| widget_render::flatten_gpu_primitive_runs(&scene.runs))
                    .unwrap_or_default();
                Self::refresh_widget_scene_time(&mut primitives, viewport.time_seconds);
                self.stats.note_widget_primitives(primitives.len());
                return (primitives, overlay);
            }

            let cache_parts = self.widget_scene_cache_parts(
                owner_frame_key,
                layout,
                layout_cache_key,
                viewport,
                scroll_top,
                max_rows,
            );
            let layout_identity = cache_parts.layout_identity;
            let cache_key = self.widget_scene_cache_key(cache_parts);
            if dirty_widget_ids.is_empty()
                && let Some(scene) = self.cached_widget_scenes.get(&cache_key)
            {
                self.stats.note_widget_scene_cache_hit();
                let mut primitives = scene.primitives.clone();
                Self::refresh_widget_scene_time(&mut primitives, viewport.time_seconds);
                self.stats.note_widget_primitives(primitives.len());
                return (primitives, Vec::new());
            }
            if dirty_widget_ids.is_empty()
                && let Some(scene) = self.cached_widget_run_scenes.get(&cache_key)
            {
                self.stats.note_widget_scene_cache_hit();
                let mut primitives = widget_render::flatten_gpu_primitive_runs(&scene.runs);
                if self.cached_widget_scenes.len() >= 128 {
                    self.clear_widget_scene_caches();
                } else {
                    self.cached_widget_scenes.insert(
                        cache_key,
                        CachedWidgetScene {
                            primitives: primitives.clone(),
                        },
                    );
                }
                Self::refresh_widget_scene_time(&mut primitives, viewport.time_seconds);
                self.stats.note_widget_primitives(primitives.len());
                return (primitives, Vec::new());
            }

            if dirty_widget_ids.is_empty() {
                let previous = self
                    .widget_scene_last_keys
                    .insert(layout_identity, cache_parts);
                self.stats
                    .note_widget_scene_cache_miss(previous, cache_parts);
            } else {
                self.widget_scene_last_keys
                    .insert(layout_identity, cache_parts);
                self.stats
                    .note_widget_scene_dirty_bypass(dirty_widget_ids.len());
            }

            let (runs, overlay) =
                widget_render::collect_gpu_primitive_runs(layout, viewport, scroll_top, max_rows);
            let mut primitives = widget_render::flatten_gpu_primitive_runs(&runs);
            if self.cached_widget_scenes.len() >= 128 {
                self.clear_widget_scene_caches();
            }
            self.cached_widget_scenes.insert(
                cache_key,
                CachedWidgetScene {
                    primitives: primitives.clone(),
                },
            );
            let run_indices = widget_render::build_gpu_primitive_run_index(&runs);
            self.cached_widget_run_scenes
                .insert(cache_key, CachedWidgetRunScene { runs, run_indices });
            Self::refresh_widget_scene_time(&mut primitives, viewport.time_seconds);
            self.stats.note_widget_primitives(primitives.len());
            (primitives, overlay)
        }

        fn update_widget_scene_cache_from_primitive_runs(
            &mut self,
            owner_frame_key: u64,
            layout_cache_key: u64,
            layout: &crate::layout::LayoutNode,
            viewport: WidgetViewport,
            scroll_top: f32,
            max_rows: u16,
            runs: &[widget_render::GpuPrimitiveRun],
        ) {
            if widget_render::any_overlay_active() {
                return;
            }
            let cache_parts = self.widget_scene_cache_parts(
                owner_frame_key,
                layout,
                layout_cache_key,
                viewport,
                scroll_top,
                max_rows,
            );
            let layout_identity = cache_parts.layout_identity;
            let cache_key = self.widget_scene_cache_key(cache_parts);
            self.widget_scene_last_keys
                .insert(layout_identity, cache_parts);
            if self.cached_widget_scenes.len() >= 128 {
                self.clear_widget_scene_caches();
            }
            let primitives = widget_render::flatten_gpu_primitive_runs(runs);
            self.cached_widget_scenes
                .insert(cache_key, CachedWidgetScene { primitives });
            let run_indices = widget_render::build_gpu_primitive_run_index(runs);
            self.cached_widget_run_scenes.insert(
                cache_key,
                CachedWidgetRunScene {
                    runs: runs.to_vec(),
                    run_indices,
                },
            );
        }

        fn refresh_widget_run_scene_for_dirty_layout(
            &mut self,
            owner_frame_key: u64,
            layout_cache_key: u64,
            layout: &crate::layout::LayoutNode,
            dirty_widget_ids: &[u64],
            viewport: WidgetViewport,
            scroll_top: f32,
            max_rows: u16,
        ) -> (u64, Vec<widget_render::GpuPrimitive>) {
            let cache_parts = self.widget_scene_cache_parts(
                owner_frame_key,
                layout,
                layout_cache_key,
                viewport,
                scroll_top,
                max_rows,
            );
            self.widget_scene_last_keys
                .insert(cache_parts.layout_identity, cache_parts);
            self.stats
                .note_widget_scene_dirty_bypass(dirty_widget_ids.len());

            let cache_key = self.widget_scene_cache_key(cache_parts);
            self.cached_widget_scenes.remove(&cache_key);
            if let Some(scene) = self.cached_widget_run_scenes.get_mut(&cache_key) {
                let (overlay, retained_stats) =
                    widget_render::refresh_gpu_primitive_runs_retained_in_place(
                        layout,
                        viewport,
                        scroll_top,
                        max_rows,
                        &mut scene.runs,
                        &scene.run_indices,
                        dirty_widget_ids,
                    );
                let should_rebuild_full = retained_stats.missing_previous_runs > 0
                    || retained_stats.invalid_previous_runs > 0;
                self.stats.note_widget_retained_run_collection(
                    retained_stats.reused_runs,
                    retained_stats.rebuilt_runs,
                    retained_stats.missing_previous_runs,
                    retained_stats.invalid_previous_runs,
                );
                if should_rebuild_full {
                    let (runs, overlay) = widget_render::collect_gpu_primitive_runs(
                        layout, viewport, scroll_top, max_rows,
                    );
                    scene.run_indices = widget_render::build_gpu_primitive_run_index(&runs);
                    scene.runs = runs;
                    return (cache_key, overlay);
                }
                return (cache_key, overlay);
            }

            self.stats.note_widget_retained_run_collection_miss();
            let (runs, overlay) =
                widget_render::collect_gpu_primitive_runs(layout, viewport, scroll_top, max_rows);
            let run_indices = widget_render::build_gpu_primitive_run_index(&runs);
            if self.cached_widget_run_scenes.len() >= 128 {
                self.clear_widget_scene_caches();
            }
            self.cached_widget_run_scenes
                .insert(cache_key, CachedWidgetRunScene { runs, run_indices });
            (cache_key, overlay)
        }

        fn begin_compiled_widget_run_frame(&mut self) {
            self.compiled_widget_run_frame = self.compiled_widget_run_frame.wrapping_add(1);
            // One entry per logical run, never per scroll position. Evict
            // oldest entries only when the bounded resource budget is exceeded.
            const MAX_RUNS: usize = 8192;
            const MAX_BYTES: usize = 64 * 1024 * 1024;
            if self.retained_compiled_runs.len() > MAX_RUNS || self.retained_compiled_bytes > MAX_BYTES {
                let mut oldest: Vec<_> = self.retained_compiled_runs.iter()
                    .map(|(&key, entry)| (key, entry.last_used_frame)).collect();
                oldest.sort_unstable_by_key(|(_, frame)| *frame);
                for (key, _) in oldest {
                    if self.retained_compiled_runs.len() <= MAX_RUNS && self.retained_compiled_bytes <= MAX_BYTES {
                        break;
                    }
                    if let Some(entry) = self.retained_compiled_runs.remove(&key) {
                        self.retained_compiled_bytes -= entry.bytes;
                    }
                }
            }
            // Bank keys are per-publisher and never reused (the Filter Table
            // keys its bank by node id), so an unpublished key's GPU buffer
            // would otherwise live until the process exits.
            for key in widget_render::wavetable_viewer::take_retired_bank_keys() {
                self.wavetable_buffers.remove(&key);
            }
        }

        fn upload_retained_geometry<T: Copy>(&mut self, data: &[T]) -> Option<BufferLease> {
            let before = self.geometry_pool.stats();
            let buffer = self.geometry_pool.upload(&self.device, data)?;
            let after = self.geometry_pool.stats();
            if after.allocations != before.allocations {
                self.stats.note_widget_run_static_allocation(after.allocated_bytes - before.allocated_bytes);
            }
            self.stats.widget_run_storage_reuses += after.reuses - before.reuses;
            self.stats.widget_run_upload_bytes += std::mem::size_of_val(data);
            Some(buffer)
        }

        fn compile_simple_widget_run(
            &mut self,
            primitives: &[widget_render::GpuPrimitive],
            cell_w: f32,
            cell_h: f32,
            vp_w: f32,
            vp_h: f32,
        ) -> Option<CompiledWidgetRun> {
            let mut commands = Vec::new();
            let (bg_runs, fg_runs) = partition_widget_instance_runs(primitives);
            for (widget_type, instances) in bg_runs {
                let buffer = self.upload_retained_geometry(instances.as_slice())?;
                commands.push(CompiledWidgetRunCommand {
                    phase: WidgetRunCommandPhase::BackgroundInstances,
                    pipeline: CompiledWidgetRunPipeline::Widget(widget_type),
                    buffer,
                    count: instances.len(),
                });
            }

            let main_vertices = {
                let atlas = self.atlas.as_mut()?;
                build_widget_primitive_quads(primitives, atlas, cell_w, cell_h, vp_w, vp_h)
            };
            if !main_vertices.is_empty() {
                let buffer = self.upload_retained_geometry(main_vertices.as_slice())?;
                commands.push(CompiledWidgetRunCommand {
                    phase: WidgetRunCommandPhase::MainVertices,
                    pipeline: CompiledWidgetRunPipeline::MainText,
                    buffer,
                    count: main_vertices.len(),
                });
            }

            for (widget_type, instances) in fg_runs {
                let buffer = self.upload_retained_geometry(instances.as_slice())?;
                commands.push(CompiledWidgetRunCommand {
                    phase: WidgetRunCommandPhase::ForegroundInstances,
                    pipeline: CompiledWidgetRunPipeline::Widget(widget_type),
                    buffer,
                    count: instances.len(),
                });
            }

            let circle_vertices = build_circle_quads(primitives, cell_w, cell_h, vp_w, vp_h);
            if !circle_vertices.is_empty() {
                let buffer = self.upload_retained_geometry(circle_vertices.as_slice())?;
                commands.push(CompiledWidgetRunCommand {
                    phase: WidgetRunCommandPhase::CircleVertices,
                    pipeline: CompiledWidgetRunPipeline::MainText,
                    buffer,
                    count: circle_vertices.len(),
                });
            }

            let foreground_rect_vertices =
                build_foreground_rect_quads(primitives, cell_w, cell_h, vp_w, vp_h);
            if !foreground_rect_vertices.is_empty() {
                let buffer = self.upload_retained_geometry(foreground_rect_vertices.as_slice())?;
                commands.push(CompiledWidgetRunCommand {
                    phase: WidgetRunCommandPhase::ForegroundRectVertices,
                    pipeline: CompiledWidgetRunPipeline::MainText,
                    buffer,
                    count: foreground_rect_vertices.len(),
                });
            }

            if self.prop_pipeline.is_some() {
                let prop_vertices = if let Some(prop_atlas) = self.prop_atlas.as_mut() {
                    build_proportional_text_quads_cached(
                        primitives,
                        prop_atlas,
                        &mut self.prop_text_layout_cache,
                        &mut self.stats,
                        cell_w,
                        cell_h,
                        vp_w,
                        vp_h,
                    )
                } else {
                    Vec::new()
                };
                if !prop_vertices.is_empty() {
                    let buffer = self.upload_retained_geometry(prop_vertices.as_slice())?;
                    commands.push(CompiledWidgetRunCommand {
                        phase: WidgetRunCommandPhase::ProportionalTextVertices,
                        pipeline: CompiledWidgetRunPipeline::ProportionalText,
                        buffer,
                        count: prop_vertices.len(),
                    });
                }
            }

            if commands.is_empty() {
                return None;
            }

            Some(CompiledWidgetRun {
                commands,
            })
        }

        fn compiled_retained_widget_run(
            &mut self, run: &OffsetGpuPrimitiveRun, range: Range<usize>,
            cell_w: f32, cell_h: f32, vp_w: f32, vp_h: f32,
        ) -> Option<std::rc::Rc<CompiledWidgetRun>> {
            let primitives = &run.source.primitives[range.clone()];
            let key = RetainedRunKey {
                batch: false,
                scene_id: run.scene_id, widget_id: run.source.widget_id,
                ordinal: run.source.ordinal, start: range.start, end: range.end,
            };
            let stamp = RetainedRunStamp {
                paint_revision: run.source.revision,
                shader_generation: widget_render::sdf_widget::sdf_widget_registry_generation(),
                theme_generation: theme::generation(),
                mono_atlas_generation: self.mono_atlas_generation,
                prop_atlas_generation: self.prop_atlas_generation,
                metrics: [cell_w.to_bits(), cell_h.to_bits(), vp_w.to_bits(), vp_h.to_bits()],
                fill_extra_cols_bits: run.fill_extra_cols.to_bits(),
                layout_width_bits: run.layout_width.to_bits(),
            };
            if let Some(entry) = self.retained_compiled_runs.get_mut(&key)
                && entry.stamp == stamp
            {
                entry.last_used_frame = self.compiled_widget_run_frame;
                if entry.compiled.is_some() { self.stats.note_widget_run_cache_hit(); }
                return entry.compiled.clone();
            }
            // Release the obsolete cache owner before allocating its replacement.
            // Encoded/in-flight frames still own independent immutable leases.
            if let Some(previous) = self.retained_compiled_runs.remove(&key) {
                self.retained_compiled_bytes -= previous.bytes;
            }
            if !run.supports(range) {
                self.stats.note_widget_run_cache_bypass_complex();
                self.retained_compiled_runs.insert(key, RetainedCompiledRun {
                    stamp, sources: Vec::new(), compiled: None, last_used_frame: self.compiled_widget_run_frame, bytes: 0,
                });
                return None;
            }
            let primitives: Vec<_> = primitives.iter().cloned().map(|primitive|
                extend_right_edge_primitive(primitive, run.layout_width,
                    run.fill_extra_cols, cell_w, vp_w)).collect();
            let compiled = std::rc::Rc::new(self.compile_simple_widget_run(
                &primitives, cell_w, cell_h, vp_w, vp_h)?);
            self.stats.note_widget_run_cache_miss();
            let bytes = compiled.commands.iter().map(|command| command.buffer.capacity()).sum();
            self.retained_compiled_bytes += bytes;
            self.retained_compiled_runs.insert(key, RetainedCompiledRun {
                stamp, sources: Vec::new(), compiled: Some(std::rc::Rc::clone(&compiled)),
                last_used_frame: self.compiled_widget_run_frame,
                bytes,
            });
            Some(compiled)
        }

        fn compiled_widget_batch(
            &mut self,
            runs: &[OffsetGpuPrimitiveRun],
            run_range: Range<usize>,
            range: Range<usize>,
            cell_w: f32,
            cell_h: f32,
            vp_w: f32,
            vp_h: f32,
        ) -> Option<std::rc::Rc<CompiledWidgetRun>> {
            let first = &runs[run_range.start];
            let first_local_start = range.start - first.primitive_start;
            // Key by batch-local start and primitive count rather than global
            // flattened offset so culling an offscreen sibling never shifts keys.
            let key = RetainedRunKey {
                batch: true,
                scene_id: first.scene_id,
                widget_id: first.source.widget_id,
                ordinal: first.source.ordinal,
                start: first_local_start,
                end: range.len(),
            };
            let stamp = RetainedRunStamp {
                paint_revision: first.source.revision,
                shader_generation: widget_render::sdf_widget::sdf_widget_registry_generation(),
                theme_generation: theme::generation(),
                mono_atlas_generation: self.mono_atlas_generation,
                prop_atlas_generation: self.prop_atlas_generation,
                metrics: [cell_w.to_bits(), cell_h.to_bits(), vp_w.to_bits(), vp_h.to_bits()],
                fill_extra_cols_bits: first.fill_extra_cols.to_bits(),
                layout_width_bits: first.layout_width.to_bits(),
            };
            let run_local_slice = |run: &OffsetGpuPrimitiveRun| -> Range<usize> {
                let start = range.start.saturating_sub(run.primitive_start);
                let end = (range.end - run.primitive_start).min(run.source.primitives.len());
                start..end
            };
            let source_stamp = |run: &OffsetGpuPrimitiveRun| {
                let slice = run_local_slice(run);
                BatchSourceStamp {
                    widget_id: run.source.widget_id,
                    ordinal: run.source.ordinal,
                    revision: run.source.revision,
                    start: slice.start,
                    end: slice.end,
                }
            };
            if let Some(entry) = self.retained_compiled_runs.get_mut(&key)
                && entry.stamp == stamp
                && entry.sources.iter().cloned().eq(runs[run_range.clone()].iter().map(source_stamp))
            {
                entry.last_used_frame = self.compiled_widget_run_frame;
                self.stats.note_widget_run_cache_hit();
                return entry.compiled.clone();
            }
            if let Some(previous) = self.retained_compiled_runs.remove(&key) {
                self.retained_compiled_bytes -= previous.bytes;
            }
            // Compile un-offset primitives so the batch translates on the GPU via
            // `set_render_translation` and stays cached across scroll positions.
            let mut batch_primitives = Vec::with_capacity(range.len());
            for run in &runs[run_range.clone()] {
                let slice = run_local_slice(run);
                for primitive in &run.source.primitives[slice] {
                    batch_primitives.push(extend_right_edge_primitive(
                        primitive.clone(),
                        run.layout_width,
                        run.fill_extra_cols,
                        cell_w,
                        vp_w,
                    ));
                }
            }
            let compiled = std::rc::Rc::new(self.compile_simple_widget_run(
                &batch_primitives,
                cell_w,
                cell_h,
                vp_w,
                vp_h,
            )?);
            self.stats.note_widget_run_cache_miss();
            let bytes = compiled.commands.iter().map(|command| command.buffer.capacity()).sum();
            self.retained_compiled_bytes += bytes;
            self.retained_compiled_runs.insert(
                key,
                RetainedCompiledRun {
                    stamp,
                    sources: runs[run_range].iter().map(source_stamp).collect(),
                    compiled: Some(std::rc::Rc::clone(&compiled)),
                    last_used_frame: self.compiled_widget_run_frame,
                    bytes,
                },
            );
            Some(compiled)
        }

        fn draw_compiled_widget_run_phase(
            &mut self,
            enc: &ProtocolObject<dyn MTLRenderCommandEncoder>,
            compiled: &CompiledWidgetRun,
            phase: WidgetRunCommandPhase,
            atlas_texture: &ProtocolObject<dyn MTLTexture>,
            prop_atlas_texture: Option<&ProtocolObject<dyn MTLTexture>>,
            translation: [f32; 2],
            state: &mut EncodedWidgetState,
        ) {
            let mut commands = compiled.commands.iter().filter(|command| command.phase == phase).peekable();
            if commands.peek().is_none() { return; }
            if state.translation != Some(translation) {
                set_render_translation(enc, translation);
                state.translation = Some(translation);
            }
            for command in commands {
                self.geometry_pool.pin(&command.buffer);
                match &command.pipeline {
                    CompiledWidgetRunPipeline::MainText => {
                        let Some(pipeline) = self.pipeline.as_ref() else {
                            continue;
                        };
                        if state.pipeline.as_ref() != Some(&command.pipeline) {
                            enc.setRenderPipelineState(pipeline);
                            unsafe { enc.setFragmentTexture_atIndex(Some(atlas_texture), 0); }
                            state.pipeline = Some(command.pipeline.clone());
                        }
                        unsafe {
                            enc.setVertexBuffer_offset_atIndex(Some(command.buffer.metal()), 0, 0);
                            if !damage_culled() { enc.drawPrimitives_vertexStart_vertexCount(
                                MTLPrimitiveType::Triangle,
                                0,
                                command.count as _,
                            ); }
                        }
                        self.stats.note_draw_command();
                    }
                    CompiledWidgetRunPipeline::ProportionalText => {
                        let (Some(pipeline), Some(texture)) =
                            (self.prop_pipeline.as_ref(), prop_atlas_texture)
                        else {
                            continue;
                        };
                        if state.pipeline.as_ref() != Some(&command.pipeline) {
                            enc.setRenderPipelineState(pipeline);
                            unsafe { enc.setFragmentTexture_atIndex(Some(texture), 0); }
                            state.pipeline = Some(command.pipeline.clone());
                        }
                        unsafe {
                            enc.setVertexBuffer_offset_atIndex(Some(command.buffer.metal()), 0, 0);
                            if !damage_culled() { enc.drawPrimitives_vertexStart_vertexCount(
                                MTLPrimitiveType::Triangle,
                                0,
                                command.count as _,
                            ); }
                        }
                        self.stats.note_draw_command();
                    }
                    CompiledWidgetRunPipeline::Widget(widget_type) => {
                        let Some(pipeline) = self.ensure_widget_pipeline(widget_type) else {
                            continue;
                        };
                        if state.pipeline.as_ref() != Some(&command.pipeline) {
                            enc.setRenderPipelineState(&pipeline);
                            state.pipeline = Some(command.pipeline.clone());
                        }
                        unsafe {
                            enc.setVertexBuffer_offset_atIndex(Some(command.buffer.metal()), 0, 0);
                            if !damage_culled() { enc.drawPrimitives_vertexStart_vertexCount_instanceCount(
                                MTLPrimitiveType::Triangle,
                                0,
                                6,
                                command.count as _,
                            ); }
                        }
                        self.stats.note_draw_command();
                    }
                }
            }
        }

        fn draw_dynamic_widget_run_phase(
            &mut self,
            enc: &ProtocolObject<dyn MTLRenderCommandEncoder>,
            primitives: &[widget_render::GpuPrimitive],
            phase: WidgetRunCommandPhase,
            atlas_texture: &ProtocolObject<dyn MTLTexture>,
            prop_atlas_texture: Option<&ProtocolObject<dyn MTLTexture>>,
            cell_w: f32,
            cell_h: f32,
            vp_w: f32,
            vp_h: f32,
        ) {
            match phase {
                WidgetRunCommandPhase::BackgroundInstances => {
                    let (bg_runs, _) = partition_widget_instance_runs(primitives);
                    for (widget_type, instances) in bg_runs {
                        let Some(wpipe) = self.ensure_widget_pipeline(&widget_type) else {
                            continue;
                        };
                        draw_widget_instances(
                            enc,
                            &self.device,
                            &mut self.upload_arena,
                            &mut self.stats,
                            &wpipe,
                            instances.as_slice(),
                        );
                    }
                }
                WidgetRunCommandPhase::MainVertices => {
                    let Some(atlas) = self.atlas.as_mut() else {
                        return;
                    };
                    let vertices =
                        build_widget_primitive_quads(primitives, atlas, cell_w, cell_h, vp_w, vp_h);
                    let Some(pipeline) = self.pipeline.as_ref() else {
                        return;
                    };
                    draw_vertices(
                        enc,
                        &self.device,
                        &mut self.upload_arena,
                        &mut self.stats,
                        pipeline,
                        atlas_texture,
                        vertices.as_slice(),
                    );
                }
                WidgetRunCommandPhase::ForegroundInstances => {
                    let (_, fg_runs) = partition_widget_instance_runs(primitives);
                    for (widget_type, instances) in fg_runs {
                        let Some(wpipe) = self.ensure_widget_pipeline(&widget_type) else {
                            continue;
                        };
                        draw_widget_instances(
                            enc,
                            &self.device,
                            &mut self.upload_arena,
                            &mut self.stats,
                            &wpipe,
                            instances.as_slice(),
                        );
                    }
                }
                WidgetRunCommandPhase::CircleVertices => {
                    let vertices = build_circle_quads(primitives, cell_w, cell_h, vp_w, vp_h);
                    let Some(pipeline) = self.pipeline.as_ref() else {
                        return;
                    };
                    draw_vertices(
                        enc,
                        &self.device,
                        &mut self.upload_arena,
                        &mut self.stats,
                        pipeline,
                        atlas_texture,
                        vertices.as_slice(),
                    );
                }
                WidgetRunCommandPhase::ForegroundRectVertices => {
                    let vertices =
                        build_foreground_rect_quads(primitives, cell_w, cell_h, vp_w, vp_h);
                    let Some(pipeline) = self.pipeline.as_ref() else {
                        return;
                    };
                    draw_vertices(
                        enc,
                        &self.device,
                        &mut self.upload_arena,
                        &mut self.stats,
                        pipeline,
                        atlas_texture,
                        vertices.as_slice(),
                    );
                }
                WidgetRunCommandPhase::ProportionalTextVertices => {
                    let (Some(prop_atlas), Some(prop_pipe), Some(prop_texture)) = (
                        self.prop_atlas.as_mut(),
                        self.prop_pipeline.as_ref(),
                        prop_atlas_texture,
                    ) else {
                        return;
                    };
                    let vertices = build_proportional_text_quads_cached(
                        primitives,
                        prop_atlas,
                        &mut self.prop_text_layout_cache,
                        &mut self.stats,
                        cell_w,
                        cell_h,
                        vp_w,
                        vp_h,
                    );
                    draw_vertices(
                        enc,
                        &self.device,
                        &mut self.upload_arena,
                        &mut self.stats,
                        prop_pipe,
                        prop_texture,
                        vertices.as_slice(),
                    );
                }
            }
        }

        fn draw_dynamic_segment_all(
            &mut self,
            enc: &ProtocolObject<dyn MTLRenderCommandEncoder>,
            seg_scissor: ScissorRect,
            seg_prims: &[widget_render::GpuPrimitive],
            atlas_texture: &ProtocolObject<dyn MTLTexture>,
            cell_w: f32,
            cell_h: f32,
            vp_w: f32,
            vp_h: f32,
            image_load_budget: &mut usize,
            render_time_seconds: f32,
        ) -> Duration {
            let mut metal_prep_time = Duration::ZERO;
            let z_layers = z_ordered_primitive_layers(seg_prims);
            for seg_prims in &z_layers {
                let prep_started = self.measure_frame.then(Instant::now);
                let (bg_runs, fg_runs) = partition_widget_instance_runs(seg_prims);
                for (widget_type, instances) in &bg_runs {
                    let Some(wpipe) = self.ensure_widget_pipeline(widget_type) else {
                        continue;
                    };
                    if instances.is_empty() {
                        continue;
                    }
                    draw_widget_instances(
                        enc,
                        &self.device,
                        &mut self.upload_arena,
                        &mut self.stats,
                        &wpipe,
                        instances.as_slice(),
                    );
                }

                if let Some(image_pipeline) = self.image_pipeline.clone() {
                    let images = collect_image_primitives(seg_prims);
                    self.draw_image_primitives(
                        enc,
                        &image_pipeline,
                        &images,
                        Some(seg_scissor),
                        image_load_budget,
                        cell_w,
                        cell_h,
                        vp_w,
                        vp_h,
                        render_time_seconds,
                    );
                }

                let prim_quads = {
                    let Some(atlas) = self.atlas.as_mut() else {
                        return metal_prep_time;
                    };
                    build_widget_primitive_quads(seg_prims, atlas, cell_w, cell_h, vp_w, vp_h)
                };
                metal_prep_time += prep_started.map_or(Duration::ZERO, |started| started.elapsed());
                if let Some(pipeline) = self.pipeline.as_ref() {
                    draw_vertices(
                        enc,
                        &self.device,
                        &mut self.upload_arena,
                        &mut self.stats,
                        pipeline,
                        atlas_texture,
                        &prim_quads,
                    );
                }

                if let Some(cable_pipeline) = self.patch_cable_pipeline.clone() {
                    let cables = collect_patch_cable_primitives(
                        seg_prims,
                        seg_scissor,
                        cell_w,
                        cell_h,
                        vp_w,
                        vp_h,
                    );
                    draw_patch_cable_instances(
                        enc,
                        &self.device,
                        &mut self.upload_arena,
                        &mut self.stats,
                        &cable_pipeline,
                        &cables,
                    );
                    set_damage_scissor(&enc, mtl_scissor(seg_scissor));
                }

                if let Some(waveform_pipeline) = self.waveform_pipeline.clone() {
                    let waveforms = collect_waveform_primitives(seg_prims);
                    self.draw_waveform_primitives(
                        enc,
                        &waveform_pipeline,
                        &waveforms,
                        cell_w,
                        cell_h,
                        vp_w,
                        vp_h,
                    );
                }

                if let Some(wavetable_pipeline) = self.wavetable_pipeline.clone() {
                    let wavetables = collect_wavetable_primitives(seg_prims);
                    self.draw_wavetable_primitives(
                        enc,
                        &wavetable_pipeline,
                        &wavetables,
                        cell_w,
                        cell_h,
                        vp_w,
                        vp_h,
                    );
                }

                if let Some(live_spectrogram_pipeline) = self.live_spectrogram_pipeline.clone() {
                    let spectrograms = collect_live_spectrogram_primitives(seg_prims);
                    self.draw_live_spectrogram_primitives(
                        enc,
                        &live_spectrogram_pipeline,
                        &spectrograms,
                        cell_w,
                        cell_h,
                        vp_w,
                        vp_h,
                    );
                }

                for (widget_type, instances) in &fg_runs {
                    let Some(wpipe) = self.ensure_widget_pipeline(widget_type) else {
                        continue;
                    };
                    if instances.is_empty() {
                        continue;
                    }
                    draw_widget_instances(
                        enc,
                        &self.device,
                        &mut self.upload_arena,
                        &mut self.stats,
                        &wpipe,
                        instances.as_slice(),
                    );
                }

                let circle_quads = build_circle_quads(seg_prims, cell_w, cell_h, vp_w, vp_h);
                if let Some(pipeline) = self.pipeline.as_ref() {
                    draw_vertices(
                        enc,
                        &self.device,
                        &mut self.upload_arena,
                        &mut self.stats,
                        pipeline,
                        atlas_texture,
                        &circle_quads,
                    );
                }

                let foreground_rect_quads =
                    build_foreground_rect_quads(seg_prims, cell_w, cell_h, vp_w, vp_h);
                if let Some(pipeline) = self.pipeline.as_ref() {
                    draw_vertices(
                        enc,
                        &self.device,
                        &mut self.upload_arena,
                        &mut self.stats,
                        pipeline,
                        atlas_texture,
                        &foreground_rect_quads,
                    );
                }

                if let (Some(prop_atlas), Some(prop_pipe)) =
                    (self.prop_atlas.as_mut(), self.prop_pipeline.as_ref())
                {
                    let prop_started = self.measure_frame.then(Instant::now);
                    let prop_verts = build_proportional_text_quads_cached(
                        seg_prims,
                        prop_atlas,
                        &mut self.prop_text_layout_cache,
                        &mut self.stats,
                        cell_w,
                        cell_h,
                        vp_w,
                        vp_h,
                    );
                    metal_prep_time += prop_started.map_or(Duration::ZERO, |started| started.elapsed());
                    let prop_tex = prop_atlas.texture.clone();
                    draw_vertices(
                        enc,
                        &self.device,
                        &mut self.upload_arena,
                        &mut self.stats,
                        prop_pipe,
                        &prop_tex,
                        &prop_verts,
                    );
                }
            }
            metal_prep_time
        }

        fn draw_widget_run_cached_segment(
            &mut self,
            enc: &ProtocolObject<dyn MTLRenderCommandEncoder>,
            seg_scissor: ScissorRect,
            segment_range: Range<usize>,
            retained: &RetainedTilePrimitives,
            _dirty_widget_ids: &[u64],
            atlas_texture: &ProtocolObject<dyn MTLTexture>,
            cell_w: f32,
            cell_h: f32,
            vp_w: f32,
            vp_h: f32,
            image_load_budget: &mut usize,
            render_time_seconds: f32,
        ) -> Duration {
            #[cfg(test)]
            if self.force_dynamic_runs {
                let dynamic = retained.materialize_offset_primitives(
                    segment_range,
                    cell_w,
                    cell_h,
                    vp_w,
                    vp_h,
                );
                return self.draw_dynamic_segment_all(
                    enc,
                    seg_scissor,
                    &dynamic,
                    atlas_texture,
                    cell_w,
                    cell_h,
                    vp_w,
                    vp_h,
                    image_load_budget,
                    render_time_seconds,
                );
            }
            let run_indices = &retained.run_indices;
            let offset_runs = &retained.runs;
            let primitive_z = |global_idx: usize| -> i32 {
                let r = &offset_runs[run_indices[global_idx]];
                widget_render::effective_z_index(&r.source.primitives[global_idx - r.primitive_start])
            };
            let prop_atlas_texture = self.prop_atlas.as_ref().map(|atlas| atlas.texture.clone());
            let prep_started = self.measure_frame.then(Instant::now);
            let mut groups = Vec::new();
            let mut has_unsupported = false;
            let mut cursor = segment_range.start;
            while cursor < segment_range.end {
                let run_index = run_indices[cursor];
                let start = cursor;
                let z = primitive_z(cursor);
                cursor += 1;
                while cursor < segment_range.end
                    && run_indices[cursor] == run_index
                    && primitive_z(cursor) == z
                {
                    cursor += 1;
                }
                let run = &offset_runs[run_index];
                let local_range = start - run.primitive_start..cursor - run.primitive_start;
                let mut last_run = run_index;
                let run_supported = run.supports(local_range.clone());
                if run_supported {
                    // A bounded batch localizes invalidation; z, clip, and translation remain barriers.
                    while cursor < segment_range.end && last_run - run_index < 31 {
                        let next_run = run_indices[cursor];
                        if next_run != last_run + 1 {
                            break;
                        }
                        let next = &offset_runs[next_run];
                        if next.translation != run.translation
                            || next.fill_extra_cols.to_bits() != run.fill_extra_cols.to_bits()
                            || next.layout_width.to_bits() != run.layout_width.to_bits()
                        {
                            break;
                        }
                        let begin = cursor;
                        let mut end = begin;
                        while end < segment_range.end
                            && run_indices[end] == next_run
                            && primitive_z(end) == z
                        {
                            end += 1;
                        }
                        if end == begin
                            || !next.supports(begin - next.primitive_start..end - next.primitive_start)
                        {
                            break;
                        }
                        cursor = end;
                        last_run = next_run;
                    }
                } else {
                    has_unsupported = true;
                }
                let gpu_translation = [
                    run.translation[0] * cell_w * 2.0 / vp_w,
                    -run.translation[1] * cell_h * 2.0 / vp_h,
                ];
                let compiled = if last_run > run_index {
                    self.compiled_widget_batch(
                        offset_runs,
                        run_index..last_run + 1,
                        start..cursor,
                        cell_w,
                        cell_h,
                        vp_w,
                        vp_h,
                    )
                } else {
                    self.compiled_retained_widget_run(run, local_range, cell_w, cell_h, vp_w, vp_h)
                };
                // Non-compiled groups materialize once here, not once per phase.
                let dynamic = if compiled.is_some() {
                    self.stats.note_widget_run_cached_draw();
                    Vec::new()
                } else {
                    has_unsupported = true;
                    retained.materialize_offset_primitives(start..cursor, cell_w, cell_h, vp_w, vp_h)
                };
                groups.push((z, compiled, dynamic, gpu_translation));
            }
            let preparation_time = prep_started.map_or(Duration::ZERO, |started| started.elapsed());

            const PHASES: [WidgetRunCommandPhase; 6] = [
                WidgetRunCommandPhase::BackgroundInstances,
                WidgetRunCommandPhase::MainVertices,
                WidgetRunCommandPhase::ForegroundInstances,
                WidgetRunCommandPhase::CircleVertices,
                WidgetRunCommandPhase::ForegroundRectVertices,
                WidgetRunCommandPhase::ProportionalTextVertices,
            ];

            // Bucket groups by z-layer in one O(G) pass instead of scanning all
            // groups across 6 phases per layer (O(6 × L × G)).
            let mut groups_by_z: std::collections::BTreeMap<i32, Vec<usize>> =
                std::collections::BTreeMap::new();
            for (idx, (z, ..)) in groups.iter().enumerate() {
                groups_by_z.entry(*z).or_default().push(idx);
            }
            // Only materialize special non-compiled primitives (images, cables,
            // waveforms, wavetables, spectrograms) when this segment actually
            // contains unsupported primitives.
            let mut special_by_z: HashMap<i32, Vec<widget_render::GpuPrimitive>> = HashMap::new();
            if has_unsupported {
                let materialized = retained.materialize_offset_primitives_where(
                    segment_range.clone(),
                    cell_w,
                    cell_h,
                    vp_w,
                    vp_h,
                    |primitive| {
                        let mut inner = primitive;
                        while let widget_render::GpuPrimitive::ZLayer { primitive: next, .. } = inner {
                            inner = next;
                        }
                        matches!(
                            inner,
                            widget_render::GpuPrimitive::Image(_)
                                | widget_render::GpuPrimitive::PatchCable(_)
                                | widget_render::GpuPrimitive::Waveform(_)
                                | widget_render::GpuPrimitive::Wavetable(_)
                                | widget_render::GpuPrimitive::LiveSpectrogram(_)
                        )
                    },
                );
                for primitive in materialized {
                    let z = widget_render::effective_z_index(&primitive);
                    special_by_z.entry(z).or_default().push(primitive);
                }
            }
            for (z, group_indices) in groups_by_z {
                // Preserve the existing painter contract: all phases of a lower
                // z layer complete before any phase of the next layer.
                let layer_special: &[widget_render::GpuPrimitive] =
                    special_by_z.get(&z).map(Vec::as_slice).unwrap_or(&[]);
                for (phase_idx, phase) in PHASES.iter().copied().enumerate() {
                    if phase_idx == 1 && !layer_special.is_empty() {
                        if let Some(image_pipeline) = self.image_pipeline.clone() {
                            let images = collect_image_primitives(layer_special);
                            self.draw_image_primitives(
                                enc,
                                &image_pipeline,
                                &images,
                                Some(seg_scissor),
                                image_load_budget,
                                cell_w,
                                cell_h,
                                vp_w,
                                vp_h,
                                render_time_seconds,
                            );
                        }
                    }
                    if phase_idx == 2 && !layer_special.is_empty() {
                        if let Some(cable_pipeline) = self.patch_cable_pipeline.clone() {
                            let cables = collect_patch_cable_primitives(
                                layer_special,
                                seg_scissor,
                                cell_w,
                                cell_h,
                                vp_w,
                                vp_h,
                            );
                            draw_patch_cable_instances(
                                enc,
                                &self.device,
                                &mut self.upload_arena,
                                &mut self.stats,
                                &cable_pipeline,
                                &cables,
                            );
                            set_damage_scissor(&enc, mtl_scissor(seg_scissor));
                        }

                        if let Some(waveform_pipeline) = self.waveform_pipeline.clone() {
                            let waveforms = collect_waveform_primitives(layer_special);
                            self.draw_waveform_primitives(
                                enc,
                                &waveform_pipeline,
                                &waveforms,
                                cell_w,
                                cell_h,
                                vp_w,
                                vp_h,
                            );
                        }

                        if let Some(wavetable_pipeline) = self.wavetable_pipeline.clone() {
                            let wavetables = collect_wavetable_primitives(layer_special);
                            self.draw_wavetable_primitives(
                                enc,
                                &wavetable_pipeline,
                                &wavetables,
                                cell_w,
                                cell_h,
                                vp_w,
                                vp_h,
                            );
                        }

                        if let Some(live_spectrogram_pipeline) =
                            self.live_spectrogram_pipeline.clone()
                        {
                            let spectrograms =
                                collect_live_spectrogram_primitives(layer_special);
                            self.draw_live_spectrogram_primitives(
                                enc,
                                &live_spectrogram_pipeline,
                                &spectrograms,
                                cell_w,
                                cell_h,
                                vp_w,
                                vp_h,
                            );
                        }
                    }

                    let mut encoded_state = EncodedWidgetState::default();
                    for &group_idx in &group_indices {
                        let (_, compiled, dynamic, translation) = &groups[group_idx];
                        if let Some(compiled) = compiled {
                            self.draw_compiled_widget_run_phase(
                                enc,
                                compiled,
                                phase,
                                atlas_texture,
                                prop_atlas_texture.as_deref(),
                                *translation,
                                &mut encoded_state,
                            );
                        } else {
                            if encoded_state.translation != Some([0.0, 0.0]) {
                                set_render_translation(enc, [0.0, 0.0]);
                            }
                            encoded_state = EncodedWidgetState::default();
                            self.draw_dynamic_widget_run_phase(
                                enc,
                                dynamic,
                                phase,
                                atlas_texture,
                                prop_atlas_texture.as_deref(),
                                cell_w,
                                cell_h,
                                vp_w,
                                vp_h,
                            );
                        }
                    }
                }
            }
            set_render_translation(enc, [0.0, 0.0]);

            preparation_time
        }

        pub fn take_last_precise_mouse(&mut self) -> Option<(f32, f32)> {
            self.last_precise_mouse.take()
        }

        pub fn take_pending_magnify(&mut self) -> Option<(f64, (f32, f32))> {
            self.pending_magnify.pop_front()
        }

        pub fn take_pending_scroll(&mut self) -> Option<((f32, f32), (f32, f32))> {
            self.pending_scroll.pop_front()
        }

        /// AppKit applies scroll momentum itself and folds it into the
        /// ordinary delta stream, so this backend never reports a gesture
        /// end for app-side inertia to act on.
        pub fn take_scroll_phase_ended(&mut self) -> bool {
            false
        }

        pub fn set_widget_cursor(&self, cursor: crate::widget_render::WidgetCursor) {
            let Some(window) = &self.window else {
                return;
            };
            let icon = match cursor {
                crate::widget_render::WidgetCursor::Default => CursorIcon::Default,
                crate::widget_render::WidgetCursor::EwResize => CursorIcon::EwResize,
                crate::widget_render::WidgetCursor::NsResize => CursorIcon::NsResize,
                crate::widget_render::WidgetCursor::Grab => CursorIcon::Grab,
                crate::widget_render::WidgetCursor::DragCopy => CursorIcon::Copy,
                crate::widget_render::WidgetCursor::DragNotAllowed => CursorIcon::NotAllowed,
            };
            window.set_cursor_icon(icon);
        }

        /// Start an Ableton-style hidden-cursor drag: remember the press
        /// pixel, hide the pointer and grab it so raw motion keeps arriving
        /// after the pointer would have hit a screen edge. Idempotent.
        pub fn begin_hidden_drag(&mut self) {
            if self.hidden_drag.is_some() {
                return;
            }
            let Some(window) = self.window.as_ref() else {
                return;
            };
            let anchor = self.press_physical.unwrap_or(self.cursor_physical);
            let grabbed = crate::ui::pointer_input::grab_pointer_for_hidden_drag(window);
            self.hidden_drag = Some(HiddenDrag::new(anchor, grabbed));
        }

        /// End a hidden-cursor drag: ungrab, warp the pointer back to the
        /// press pixel and show it again. Idempotent — a stuck invisible
        /// cursor is the worst failure mode, so every teardown path may call
        /// this unconditionally.
        pub fn end_hidden_drag(&mut self) {
            let drag = self.hidden_drag.take();
            if drag.is_none() {
                return;
            }
            let Some(window) = self.window.as_ref() else {
                return;
            };
            crate::ui::pointer_input::release_pointer_after_hidden_drag(window, drag);
            if let Some(drag) = drag {
                self.cursor_physical = drag.anchor;
            }
        }

        pub fn hidden_drag_active(&self) -> bool {
            self.hidden_drag.is_some()
        }

        pub fn cursor_outside_window(&self) -> bool {
            self.cursor_outside_window
        }

        /// Hand off an active in-window drag to the OS as a native file drag
        /// (for dragging samples into Ableton Live, Finder, etc.). Clears
        /// backend pointer-press tracking when accepted because AppKit's drag
        /// session will consume the matching mouse-up event.
        pub fn begin_external_file_drag(&mut self, paths: &[PathBuf]) -> bool {
            let Some(window) = self.window.as_ref() else {
                return false;
            };
            if !crate::ui::platform::begin_file_drag(window, paths) {
                return false;
            }
            self.pressed_mouse_button = None;
            self.press_physical = None;
            self.pending_drag = None;
            true
        }

        /// Whether the native file drag handed off by
        /// [`Self::begin_external_file_drag`] is still queued or in flight.
        /// Whether the last native file drag was taken by some destination.
        pub fn external_file_drag_accepted(&self) -> bool {
            crate::ui::platform::last_file_drag_accepted()
        }

        pub fn external_file_drag_in_progress(&self) -> bool {
            crate::ui::platform::file_drag_in_progress()
        }

        /// The pointer's precise cell position, asked of AppKit directly
        /// (no `CursorMoved` arrives during a native drag), or `None` when
        /// it is outside the window's content view.
        pub fn pointer_cell_position_in_window(&self) -> Option<(f32, f32)> {
            let cell_size = self
                .atlas
                .as_ref()
                .map(|a| (a.cell_w.max(1) as f64, a.cell_h.max(1) as f64))
                .unwrap_or((8.0, 16.0));
            let window = self.window.as_ref()?;
            let size = window.inner_size();
            let (col, row) = self.pointer_cell_position_unclamped(cell_size)?;
            let inside = col >= 0.0
                && row >= 0.0
                && (col as f64) * cell_size.0 < size.width as f64
                && (row as f64) * cell_size.1 < size.height as f64;
            inside.then_some((col, row))
        }

        /// Create a TextMeasurer for the proportional font. Called once after
        /// atlas initialization to hand off to the layout engine.
        pub fn create_text_measurer(&self) -> Option<Box<dyn TextMeasurer>> {
            let measurer = PropTextMeasurer::new(self.prop_text_scale_bits.clone())?;
            Some(Box::new(measurer))
        }

        /// Set the initial UI zoom before `initialize()` so glyph atlases are
        /// built once at the persisted zoom instead of rebuilding immediately
        /// after startup.
        pub fn set_initial_ui_zoom(&mut self, zoom: f32) {
            if zoom.is_finite() && zoom > 0.0 {
                self.ui_zoom = zoom;
            }
        }

        /// Control whether `initialize()` reveals the window immediately.
        /// Apps can keep it hidden until Frame 1 is populated and rendered,
        /// then call `show_window()`.
        pub fn set_initial_window_visible(&mut self, visible: bool) {
            self.initial_window_visible = visible;
        }

        /// Reveal the initialized window and ensure native traffic-light inset
        /// and window chrome metrics are synced immediately.
        pub fn show_window(&mut self) {
            if let Some(window) = &self.window {
                window.set_visible(true);
                crate::ui::platform::inset_traffic_lights(window);
            }
            self.sync_window_chrome();
        }

        /// Apply a global UI zoom factor (1.0 = 100%). Rebuilds glyph atlases,
        /// proportional text metrics, and design-pixel scaling when the
        /// effective scale changes. Returns true if scale-dependent resources
        /// were rebuilt.
        pub fn sync_ui_zoom(&mut self, zoom: f32) -> bool {
            if !zoom.is_finite() || zoom <= 0.0 {
                return false;
            }
            self.ui_zoom = zoom;
            let effective = self.effective_scale();
            self.rebuild_scale_dependent_resources(effective)
                .unwrap_or(false)
        }

        /// The window's drawable size in pixels, or None without a window.
        pub fn window_pixel_size(&self) -> Option<(u32, u32)> {
            self.window.as_ref().map(|window| {
                let size = window.inner_size();
                (size.width, size.height)
            })
        }

        pub fn cell_dimensions(&self) -> (f32, f32) {
            self.atlas
                .as_ref()
                .map(|a| (a.cell_w.max(1) as f32, a.cell_h.max(1) as f32))
                .unwrap_or((8.0, 16.0))
        }

        pub fn sync_text_zoom(&mut self, zoom: f32) -> Option<(f32, f32)> {
            if !zoom.is_finite() || zoom <= 0.0 {
                return self
                    .text_atlas
                    .as_ref()
                    .map(|a| (a.cell_w.max(1) as f32, a.cell_h.max(1) as f32));
            }

            let needs_rebuild =
                self.text_atlas.is_none() || (self.text_atlas_zoom - zoom).abs() > 0.001;
            if needs_rebuild {
                let scale = self.effective_scale();
                let next = self
                    .create_monospace_atlas(self.monospace_font_size_pt * zoom as f64 * scale)
                    .ok()?;
                self.text_atlas = Some(next);
                self.text_atlas_zoom = zoom;
                self.cached_text_key = None;
            }

            self.text_atlas
                .as_ref()
                .map(|a| (a.cell_w.max(1) as f32, a.cell_h.max(1) as f32))
        }

        pub fn render_frame_to_png<P: AsRef<std::path::Path>>(
            &mut self,
            frame: &RenderFrame,
            width_px: u32,
            height_px: u32,
            path: P,
        ) -> Result<(), BackendError> {
            self.render_frame_region_to_png(frame, width_px, height_px, None, true, path)
        }

        /// Render at the original viewport size and read only the requested
        /// pixel region. Cropping never changes widget measurement or layout.
        pub fn render_frame_region_to_png<P: AsRef<std::path::Path>>(
            &mut self,
            frame: &RenderFrame,
            width_px: u32,
            height_px: u32,
            region: Option<crate::ui::capture::PixelRegion>,
            show_status: bool,
            path: P,
        ) -> Result<(), BackendError> {
            self.render_frame_region_png(frame, width_px, height_px, region, show_status)
                .and_then(|png| std::fs::write(path, png).map_err(|_| BackendError::MetalError))
        }

        /// [`Self::render_frame_region_to_png`], returning the PNG bytes.
        pub fn render_frame_region_png(
            &mut self,
            frame: &RenderFrame,
            width_px: u32,
            height_px: u32,
            region: Option<crate::ui::capture::PixelRegion>,
            show_status: bool,
        ) -> Result<Vec<u8>, BackendError> {
            let region = region.unwrap_or(crate::ui::capture::PixelRegion {
                x: 0, y: 0, width: width_px, height: height_px,
            });
            if width_px == 0 || height_px == 0 || region.width == 0 || region.height == 0
                || region.x.checked_add(region.width).is_none_or(|right| right > width_px)
                || region.y.checked_add(region.height).is_none_or(|bottom| bottom > height_px) {
                return Err(BackendError::MetalError);
            }
            let render_time_seconds = self.elapsed_time_seconds();
            crate::widget_render::sdf_widget::set_sdf_time_seconds(render_time_seconds);
            self.compile_pending_sdf_pipelines();
            self.compile_pending_button_surface_override();
            self.begin_mesh_frame();
            self.drain_decoded_images(usize::MAX);

            let desc = MTLTextureDescriptor::new();
            desc.setPixelFormat(MTLPixelFormat::BGRA8Unorm);
            unsafe {
                desc.setWidth(width_px as usize);
                desc.setHeight(height_px as usize);
            }
            desc.setStorageMode(MTLStorageMode::Shared);
            desc.setUsage(MTLTextureUsage::RenderTarget | MTLTextureUsage::ShaderRead);
            let Some(texture) = self.device.newTextureWithDescriptor(&desc) else {
                return Err(BackendError::MetalError);
            };

            self.render_frame_into_texture(frame, &texture, show_status)?;

            let bytes_per_pixel = 4usize;
            let bytes_per_row = region.width as usize * bytes_per_pixel;
            let mut bgra = vec![0u8; bytes_per_row * region.height as usize];
            unsafe {
                texture.getBytes_bytesPerRow_fromRegion_mipmapLevel(
                    NonNull::new(bgra.as_mut_ptr().cast()).ok_or(BackendError::MetalError)?,
                    bytes_per_row,
                    MTLRegion {
                        origin: MTLOrigin { x: region.x as usize, y: region.y as usize, z: 0 },
                        size: MTLSize {
                            width: region.width as usize,
                            height: region.height as usize,
                            depth: 1,
                        },
                    },
                    0,
                );
            }
            let mut rgba = Vec::with_capacity(bgra.len());
            for px in bgra.chunks_exact(4) {
                rgba.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
            }
            let image = image::RgbaImage::from_raw(region.width, region.height, rgba)
                .ok_or(BackendError::MetalError)?;
            let mut png = Vec::new();
            image
                .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
                .map_err(|_| BackendError::MetalError)?;
            Ok(png)
        }

        fn render_frame_into_texture(
            &mut self,
            frame: &RenderFrame,
            texture: &ProtocolObject<dyn MTLTexture>,
            show_status: bool,
        ) -> Result<(), BackendError> {
            let time_seconds = self.elapsed_time_seconds();
            let Some(pipeline) = self.pipeline.clone() else {
                return Ok(());
            };
            let Some((cell_w, cell_h, atlas_texture)) = self.atlas.as_ref().map(|atlas| {
                (
                    atlas.cell_w as f32,
                    atlas.cell_h as f32,
                    atlas.texture.clone(),
                )
            }) else {
                return Ok(());
            };
            let vp_w = texture.width() as f32;
            let vp_h = texture.height() as f32;
            self.upload_arena.begin_frame(&mut self.stats);
            self.prop_text_layout_cache.begin_frame();
            self.begin_compiled_widget_run_frame();
            let max_rows_exact = (vp_h / cell_h - if show_status { 1.0 } else { 0.0 }).max(0.0);
            let max_rows = max_rows_exact.floor() as u16;

            let (primitive_scene, overlay_scene) = frame
                .widget_layout
                .as_ref()
                .map(|layout| {
                    self.widget_scene_for_layout(
                        frame.widget_content_cache_key,
                        frame.widget_layout_cache_key,
                        layout,
                        &frame.dirty_widget_ids,
                        WidgetViewport {
                            cell_w,
                            cell_h,
                            vp_w,
                            vp_h,
                            time_seconds,
                            focused_widget_id: frame.focused_widget_id,
                            focused_branch: false,
                            overlay_viewport_bottom: max_rows_exact,
                            scroll_top: frame.widget_scroll_top + frame.text_scroll_top as f32,
                            scroll_left: frame.widget_layout_scroll_left,
                            inherited_hover: false,
                        },
                        frame.widget_scroll_top + frame.text_scroll_top as f32,
                        max_rows,
                    )
                })
                .unwrap_or_default();

            // Offscreen rendering has no later frame in which an asynchronous
            // decoder can catch up. Decode the scene's images before drawing.
            for primitive in primitive_scene.iter().chain(overlay_scene.iter()) {
                if let widget_render::GpuPrimitive::Image(image) = widget_render::innermost_primitive(primitive)
                    && let widget_render::GpuImageSource::File(ref src) = image.source
                {
                    let (path, modified) = Self::image_path_and_modified(src)
                        .ok_or(BackendError::MetalError)?;
                    if self.image_textures.get(&path).is_none_or(|cached| cached.modified != modified) {
                        let decoded = decode_image_path(&path).ok_or(BackendError::MetalError)?;
                        self.upload_decoded_image(path, modified, decoded)?;
                    }
                }
            }

            let text_atlas_texture = self
                .text_atlas
                .as_ref()
                .map(|atlas| atlas.texture.clone())
                .unwrap_or_else(|| atlas_texture.clone());
            let text_quads = if let Some(text_atlas) = self.text_atlas.as_mut() {
                build_text_quads(frame, text_atlas, cell_w, cell_h, vp_w, vp_h, show_status)
            } else {
                let atlas = self.atlas.as_mut().ok_or(BackendError::MetalError)?;
                build_text_quads(frame, atlas, cell_w, cell_h, vp_w, vp_h, show_status)
            };
            let render_desc = MTLRenderPassDescriptor::new();
            let attach = unsafe { render_desc.colorAttachments().objectAtIndexedSubscript(0) };
            attach.setTexture(Some(texture));
            self.attach_stencil(&render_desc, texture.width(), texture.height());
            attach.setLoadAction(MTLLoadAction::Clear);
            attach.setClearColor(MTLClearColor {
                red: theme::BG().r as f64,
                green: theme::BG().g as f64,
                blue: theme::BG().b as f64,
                alpha: 1.0,
            });
            attach.setStoreAction(MTLStoreAction::Store);

            let cmdbuf = self
                .command_queue
                .commandBuffer()
                .ok_or(BackendError::MetalError)?;
            let buffer_frame = self.geometry_pool.begin_frame(cmdbuf.clone());
            let enc = cmdbuf
                .renderCommandEncoderWithDescriptor(&render_desc)
                .ok_or(BackendError::MetalError)?;
            self.bind_sdf_arrays(&enc);
            set_render_translation(&enc, [0.0, 0.0]);
            let scene_scissor = ScissorRect::full(
                texture.width().min(u32::MAX as usize) as u32,
                texture.height().min(u32::MAX as usize) as u32,
            );
            set_damage_scissor(&enc, mtl_scissor(scene_scissor));

            // Match the live tiled renderer: editor text first, followed by
            // ordered widget segments with nested clip markers honored.
            draw_vertices(
                &enc,
                &self.device,
                &mut self.upload_arena,
                &mut self.stats,
                &pipeline,
                &text_atlas_texture,
                text_quads.as_slice(),
            );
            let mut image_load_budget = usize::MAX;
            let segments =
                split_prim_segment_ranges(&primitive_scene, scene_scissor, cell_w, cell_h);
            for (seg_scissor, seg_range) in &segments {
                set_damage_scissor(&enc, mtl_scissor(*seg_scissor));
                self.draw_dynamic_segment_all(
                    &enc,
                    *seg_scissor,
                    &primitive_scene[seg_range.clone()],
                    &atlas_texture,
                    cell_w,
                    cell_h,
                    vp_w,
                    vp_h,
                    &mut image_load_budget,
                    time_seconds,
                );
            }
            set_damage_scissor(&enc, mtl_scissor(scene_scissor));

            // ── Global patch cables ────────────────────────────────────────
            // The live tiled renderer draws mod-matrix and lane-patchbay
            // cables after the tiles, from every patch-port widget rect in
            // the layout. Captures run the same pass so a wired patchbay
            // renders its cables rather than bare ports. No cursor: there is
            // no drag preview offscreen.
            if let Some(layout) = frame.widget_layout.as_ref() {
                let mut mod_patch_ports = Vec::new();
                collect_mod_patch_ports(
                    layout,
                    -frame.widget_layout_scroll_left,
                    -(frame.widget_scroll_top + frame.text_scroll_top as f32),
                    cell_w,
                    cell_h,
                    scene_scissor,
                    &mut mod_patch_ports,
                );
                if !mod_patch_ports.is_empty()
                    && let Some(cable_pipeline) = self.patch_cable_pipeline.clone()
                {
                    let cables =
                        build_mod_patch_cables(&mod_patch_ports, vp_w, vp_h, (-1.0e6, -1.0e6));
                    draw_patch_cable_instances(
                        &enc,
                        &self.device,
                        &mut self.upload_arena,
                        &mut self.stats,
                        &cable_pipeline,
                        &cables,
                    );
                    set_damage_scissor(&enc, mtl_scissor(scene_scissor));
                }
            }

            // ── Overlay stage (dropdown menus, modal panels, etc.) ─────────
            // Drawn after the main scene with the same ordered, clip-
            // segmented path as the live global overlay pass, so captures
            // include open overlays with their clip rects honored.
            if !overlay_scene.is_empty() {
                let overlay_scissor = full_viewport_scissor(vp_w, vp_h);
                let segments =
                    split_prim_segment_ranges(&overlay_scene, overlay_scissor, cell_w, cell_h);
                for (seg_scissor, seg_range) in &segments {
                    set_damage_scissor(&enc, mtl_scissor(*seg_scissor));
                    self.draw_dynamic_segment_all(
                        &enc,
                        *seg_scissor,
                        &overlay_scene[seg_range.clone()],
                        &atlas_texture,
                        cell_w,
                        cell_h,
                        vp_w,
                        vp_h,
                        &mut image_load_budget,
                        time_seconds,
                    );
                }
                set_damage_scissor(&enc, mtl_scissor(overlay_scissor));
            }

            self.upload_sdf_arrays();
            enc.endEncoding();
            self.surfaces.evict_if_over_budget();
            buffer_frame.submit();
            self.upload_arena.finish_frame(cmdbuf.clone());
            cmdbuf.waitUntilCompleted();
            Ok(())
        }

        pub fn take_pending_image_loads(&mut self) -> bool {
            let pending = self.pending_image_loads;
            self.pending_image_loads = false;
            pending
        }

        pub fn suspend_image_loading_for(&mut self, duration: Duration) {
            self.image_load_suspended_until = Some(Instant::now() + duration);
            self.pending_image_loads = true;
        }

        pub fn set_image_decode_min_interval(&mut self, interval: Duration) {
            self.image_decode_min_interval = interval;
        }

        fn sync_window_theme(&mut self) {
            let Some(window) = self.window.as_ref() else {
                return;
            };

            let bg = theme::BG();
            if self.last_window_bg == Some(bg) {
                return;
            }
            self.last_window_bg = Some(bg);

            crate::ui::platform::sync_window_theme(window, bg);
        }

        /// Publish the native titlebar band (in cells) for the editor's tile
        /// layout. Memoized on window/cell geometry so idle ticks do not force
        /// AppKit `layoutSubtreeIfNeeded()` 40×/sec.
        fn sync_window_chrome(&self) {
            let (Some(window), Some(atlas)) = (self.window.as_ref(), self.atlas.as_ref()) else {
                return;
            };
            let size = window.inner_size();
            let scale = window.scale_factor();
            let stamp = (
                size.width,
                size.height,
                scale.to_bits(),
                atlas.cell_w,
                atlas.cell_h,
                window.fullscreen().is_some(),
            );
            if self.last_chrome_stamp.get() == Some(stamp) {
                return;
            }
            self.last_chrome_stamp.set(Some(stamp));
            crate::ui::platform::inset_traffic_lights(window);
            let (band_pt, leading_pt) = crate::ui::platform::native_titlebar_metrics(window);
            crate::ui::window_chrome::set(crate::ui::window_chrome::WindowChrome {
                titlebar_rows: (band_pt * scale / atlas.cell_h.max(1) as f64) as f32,
                leading_cols: (leading_pt * scale / atlas.cell_w.max(1) as f64) as f32,
                content_rows: size.height as f32 / atlas.cell_h.max(1) as f32,
            });
        }

        /// The peak buffer of `sample_key`'s level, rebuilt when the sample
        /// has grown since it was made (`waveform_buffer_is_stale`).
        /// `bucket_count` is the level's length the primitive was built
        /// against.
        fn ensure_waveform_buffer(
            &mut self,
            sample_key: &str,
            samples_per_bucket: u32,
            bucket_count: u32,
        ) -> Option<&WaveformGpuResource> {
            let key = (sample_key.to_string(), samples_per_bucket);
            let stale = self.waveform_buffers.get(&key).is_some_and(|kept| {
                crate::audio::sample::waveform_buffer_is_stale(sample_key, samples_per_bucket, kept.bucket_count, bucket_count)
            });
            if stale || !self.waveform_buffers.contains_key(&key) {
                let sample = get_registered_sample(sample_key)?;
                let level = sample
                    .levels()
                    .iter()
                    .find(|level| level.samples_per_bucket as u32 == samples_per_bucket)?;
                let flattened = level.flattened_pairs();
                let buffer = unsafe {
                    self.device.newBufferWithBytes_length_options(
                        NonNull::new(flattened.as_ptr() as *mut _)?,
                        std::mem::size_of_val(flattened.as_slice()),
                        MTLResourceOptions(0),
                    )
                }?;
                self.waveform_buffers.insert(
                    key.clone(),
                    WaveformGpuResource {
                        bucket_count: level.buckets.len() as u32,
                        buffer,
                    },
                );
            }
            self.waveform_buffers.get(&key)
        }

        fn image_path_and_modified(src: &str) -> Option<(PathBuf, Option<std::time::SystemTime>)> {
            if src.is_empty() {
                return None;
            }
            let mut path = PathBuf::from(src);
            if !path.is_absolute() {
                path = std::env::current_dir().ok()?.join(path);
            }
            let metadata = fs::metadata(&path).ok()?;
            let modified = metadata.modified().ok();
            Some((path, modified))
        }

        fn ensure_image_texture(
            &mut self,
            src: &str,
            load_budget: &mut usize,
        ) -> Option<&ImageTextureResource> {
            let (path, modified) = Self::image_path_and_modified(src)?;
            let should_reload = self
                .image_textures
                .get(&path)
                .map(|cached| cached.modified != modified)
                .unwrap_or(true);
            if should_reload {
                if self.image_decode_failed.get(&path) == Some(&modified) {
                    return None;
                }
                if self
                    .image_load_suspended_until
                    .is_some_and(|until| Instant::now() < until)
                {
                    self.pending_image_loads = true;
                    return None;
                }
                if self.image_decode_in_flight.contains(&path) {
                    self.pending_image_loads = true;
                    return None;
                }
                if *load_budget == 0 {
                    self.pending_image_loads = true;
                    return None;
                }
                if self
                    .image_last_decode_at
                    .is_some_and(|last| last.elapsed() < self.image_decode_min_interval)
                {
                    self.pending_image_loads = true;
                    return None;
                }
                *load_budget = load_budget.saturating_sub(1);
                self.image_last_decode_at = Some(Instant::now());
                if self.image_decode_in_flight.insert(path.clone()) {
                    if self
                        .image_decode_tx
                        .send(ImageDecodeJob {
                            path: path.clone(),
                            modified,
                        })
                        .is_err()
                    {
                        self.image_decode_in_flight.remove(&path);
                    }
                }
                self.pending_image_loads = true;
            }
            self.image_textures.get(&path)
        }

        /// Upload decoded images until `pixel_budget` is spent; the image that
        /// spends it is still uploaded, so one always gets through.
        fn drain_decoded_images(&mut self, mut pixel_budget: usize) {
            while pixel_budget > 0 {
                let Ok(result) = self.image_decode_rx.try_recv() else {
                    break;
                };
                self.image_decode_in_flight.remove(&result.path);
                let Some(decoded) = result.image else {
                    self.image_decode_failed.insert(result.path, result.modified);
                    continue;
                };

                let pixels = decoded.width as usize * decoded.height as usize;
                self.image_decode_failed.remove(&result.path);
                let _ = self.upload_decoded_image(result.path, result.modified, decoded);
                self.pending_image_loads = true;
                pixel_budget = pixel_budget.saturating_sub(pixels.max(1));
            }
        }

        fn upload_decoded_image(
            &mut self,
            path: PathBuf,
            modified: Option<std::time::SystemTime>,
            decoded: DecodedImageData,
        ) -> Result<(), BackendError> {
            let desc = MTLTextureDescriptor::new();
            unsafe {
                desc.setPixelFormat(MTLPixelFormat::BGRA8Unorm);
                desc.setWidth(decoded.width as usize);
                desc.setHeight(decoded.height as usize);
            }
            let Some(texture) = self.device.newTextureWithDescriptor(&desc) else {
                return Err(BackendError::MetalError);
            };
            unsafe {
                texture.replaceRegion_mipmapLevel_withBytes_bytesPerRow(
                    MTLRegion {
                        origin: MTLOrigin { x: 0, y: 0, z: 0 },
                        size: MTLSize {
                            width: decoded.width as usize,
                            height: decoded.height as usize,
                            depth: 1,
                        },
                    },
                    0,
                    NonNull::new(decoded.bgra.as_ptr() as *mut core::ffi::c_void).unwrap(),
                    decoded.width as usize * 4,
                );
            }
            self.image_textures.insert(
                path,
                ImageTextureResource {
                    texture,
                    width: decoded.width,
                    height: decoded.height,
                    modified,
                },
            );
            Ok(())
        }

        /// Invalidate any already-compiled SDF widget pipelines whose source
        /// changed since the last registry generation. Compilation itself is
        /// strictly lazy on first draw (`ensure_widget_pipeline`) so startup
        /// never blocks compiling hundreds of off-screen `defwidget` shaders.
        fn compile_pending_sdf_pipelines(&mut self) {
            use crate::widget_render::sdf_widget;
            let generation = sdf_widget::sdf_widget_registry_generation();
            if self.sdf_widget_pipeline_registry_generation == generation {
                return;
            }
            if !self.sdf_widget_pipeline_sources.is_empty() {
                let stale: Vec<String> = self
                    .sdf_widget_pipeline_sources
                    .iter()
                    .filter(|(name, compiled_src)| {
                        sdf_widget::sdf_widget_shader_source(name).as_deref()
                            != Some(compiled_src.as_str())
                    })
                    .map(|(name, _)| name.clone())
                    .collect();
                for name in stale {
                    self.sdf_widget_pipeline_sources.remove(&name);
                    self.widget_pipelines.remove(&name);
                }
            }
            self.sdf_widget_pipeline_registry_generation = generation;
        }

        /// Return the Metal pipeline for `widget_type`, lazily compiling a
        /// registered `defwidget` SDF shader on its first draw.
        fn ensure_widget_pipeline(
            &mut self,
            widget_type: &str,
        ) -> Option<Retained<ProtocolObject<dyn MTLRenderPipelineState>>> {
            if let Some(pipeline) = self.widget_pipelines.get(widget_type) {
                return Some(pipeline.clone());
            }
            let shader_src =
                crate::widget_render::sdf_widget::sdf_widget_shader_source(widget_type)?;
            if self
                .sdf_widget_pipeline_sources
                .get(widget_type)
                .is_some_and(|current| current == &shader_src)
            {
                // Previous compile for this exact source already failed.
                return None;
            }
            let full_src = format!(
                "{}{}{}",
                WIDGET_SHADER_PREAMBLE, DEFAULT_WIDGET_VERTEX_SHADER, shader_src
            );
            let src_ns = NSString::from_str(&full_src);
            let wlib = match self
                .device
                .newLibraryWithSource_options_error(&src_ns, None)
            {
                Ok(lib) => lib,
                Err(err) => {
                    eprintln!(
                        "SDF widget '{}': shader compilation failed: {:?}",
                        widget_type, err
                    );
                    self.widget_pipelines.remove(widget_type);
                    self.sdf_widget_pipeline_sources
                        .insert(widget_type.to_string(), shader_src);
                    return None;
                }
            };
            let (Some(wvert), Some(wfrag)) = (
                wlib.newFunctionWithName(&NSString::from_str("widget_vert")),
                wlib.newFunctionWithName(&NSString::from_str("widget_frag")),
            ) else {
                self.sdf_widget_pipeline_sources
                    .insert(widget_type.to_string(), shader_src);
                return None;
            };
            let wdesc = MTLRenderPipelineDescriptor::new();
            wdesc.setStencilAttachmentPixelFormat(MTLPixelFormat::Stencil8);
            wdesc.setVertexFunction(Some(&wvert));
            wdesc.setFragmentFunction(Some(&wfrag));
            let wattach = unsafe { wdesc.colorAttachments().objectAtIndexedSubscript(0) };
            wattach.setPixelFormat(MTLPixelFormat::BGRA8Unorm);
            wattach.setBlendingEnabled(true);
            {
                use objc2_metal::{MTLBlendFactor, MTLBlendOperation};
                wattach.setSourceRGBBlendFactor(MTLBlendFactor::SourceAlpha);
                wattach.setDestinationRGBBlendFactor(MTLBlendFactor::OneMinusSourceAlpha);
                wattach.setRgbBlendOperation(MTLBlendOperation::Add);
                wattach.setSourceAlphaBlendFactor(MTLBlendFactor::One);
                wattach.setDestinationAlphaBlendFactor(MTLBlendFactor::OneMinusSourceAlpha);
                wattach.setAlphaBlendOperation(MTLBlendOperation::Add);
            }
            if let Ok(pipeline_state) = self
                .device
                .newRenderPipelineStateWithDescriptor_error(&wdesc)
            {
                self.sdf_widget_pipeline_sources
                    .insert(widget_type.to_string(), shader_src);
                self.widget_pipelines
                    .insert(widget_type.to_string(), pipeline_state.clone());
                Some(pipeline_state)
            } else {
                self.sdf_widget_pipeline_sources
                    .insert(widget_type.to_string(), shader_src);
                None
            }
        }

        fn compile_widget_pipeline_source(
            &self,
            widget_type: &str,
            vertex_src: Option<&str>,
            fragment_src: &str,
        ) -> Result<Retained<ProtocolObject<dyn MTLRenderPipelineState>>, BackendError> {
            let full_src = format!(
                "{}{}{}",
                WIDGET_SHADER_PREAMBLE,
                vertex_src.unwrap_or(DEFAULT_WIDGET_VERTEX_SHADER),
                fragment_src
            );
            let src_ns = NSString::from_str(&full_src);
            let wlib = self
                .device
                .newLibraryWithSource_options_error(&src_ns, None)
                .map_err(|err| {
                    eprintln!("Metal widget shader compile failed for {widget_type}: {err:?}");
                    BackendError::MetalError
                })?;

            let wvert = wlib
                .newFunctionWithName(&NSString::from_str("widget_vert"))
                .ok_or(BackendError::MetalError)?;
            let wfrag = wlib
                .newFunctionWithName(&NSString::from_str("widget_frag"))
                .ok_or(BackendError::MetalError)?;

            let wdesc = MTLRenderPipelineDescriptor::new();
            wdesc.setStencilAttachmentPixelFormat(MTLPixelFormat::Stencil8);
            wdesc.setVertexFunction(Some(&wvert));
            wdesc.setFragmentFunction(Some(&wfrag));
            let wattach = unsafe { wdesc.colorAttachments().objectAtIndexedSubscript(0) };
            wattach.setPixelFormat(MTLPixelFormat::BGRA8Unorm);
            wattach.setBlendingEnabled(true);
            {
                use objc2_metal::{MTLBlendFactor, MTLBlendOperation};
                wattach.setSourceRGBBlendFactor(MTLBlendFactor::SourceAlpha);
                wattach.setDestinationRGBBlendFactor(MTLBlendFactor::OneMinusSourceAlpha);
                wattach.setRgbBlendOperation(MTLBlendOperation::Add);
                wattach.setSourceAlphaBlendFactor(MTLBlendFactor::One);
                wattach.setDestinationAlphaBlendFactor(MTLBlendFactor::OneMinusSourceAlpha);
                wattach.setAlphaBlendOperation(MTLBlendOperation::Add);
            }

            self.device
                .newRenderPipelineStateWithDescriptor_error(&wdesc)
                .map_err(|err| {
                    eprintln!("Metal widget pipeline creation failed for {widget_type}: {err:?}");
                    BackendError::MetalError
                })
        }

        pub fn poll_editable_shader_overrides(&mut self) -> bool {
            self.compile_pending_sdf_pipelines();
            self.compile_pending_button_surface_override()
        }

        fn compile_pending_button_surface_override(&mut self) -> bool {
            if !crate::ui::editable_shader_overrides_enabled() {
                self.button_surface_override_watch = None;
                return false;
            }
            let watch = self.button_surface_override_watch.get_or_insert_with(|| {
                super::super::shader_watch::ShaderFileWatch::new(
                    PathBuf::from(env!("ESEQ_DEV_MANIFEST_DIR")).join("shaders/button_surface.metal"),
                )
            });
            let Some(fragment_src) = watch.take_changed_source() else { return false; };
            eprintln!(
                "[button-shader-watch] compiling button shader bytes={}",
                fragment_src.len()
            );
            let button_pipeline = match self.compile_widget_pipeline_source(
                "button",
                None,
                &fragment_src,
            ) {
                Ok(pipeline) => pipeline,
                Err(_) => {
                    eprintln!(
                        "[button-shader-watch] reload failed; keeping previous button pipeline"
                    );
                    return false;
                }
            };
            let number_picker_pipeline = match self.compile_widget_pipeline_source(
                "number-picker",
                None,
                &fragment_src,
            ) {
                Ok(pipeline) => pipeline,
                Err(_) => {
                    eprintln!(
                        "[button-shader-watch] reload failed; keeping previous number-picker pipeline"
                    );
                    return false;
                }
            };

            self.widget_pipelines
                .insert("button".to_string(), button_pipeline);
            self.widget_pipelines
                .insert("number-picker".to_string(), number_picker_pipeline);
            self.retained_compiled_runs.clear();
            self.retained_compiled_bytes = 0;
            self.stats.note_widget_run_cache_clear();
            eprintln!(
                "[button-shader-watch] reload ok; swapped button and number-picker pipelines and cleared compiled widget runs"
            );
            true
        }

        fn draw_waveform_primitives(
            &mut self,
            enc: &ProtocolObject<dyn MTLRenderCommandEncoder>,
            pipeline: &ProtocolObject<dyn MTLRenderPipelineState>,
            primitives: &[widget_render::GpuWaveformPrimitive],
            cell_w: f32,
            cell_h: f32,
            vp_w: f32,
            vp_h: f32,
        ) {
            for primitive in primitives {
                let Some((waveform_buffer, bucket_count)) = self
                    .ensure_waveform_buffer(
                        &primitive.sample_key,
                        primitive.samples_per_bucket,
                        primitive.bucket_count,
                    )
                    .map(|resource| (resource.buffer.clone(), resource.bucket_count))
                else {
                    continue;
                };
                let instance = WaveformInstance::from_primitive(
                    &primitive,
                    bucket_count,
                    cell_w,
                    cell_h,
                    vp_w,
                    vp_h,
                );
                let Some(instance_upload) =
                    self.upload_arena
                        .upload_one(&self.device, &instance, &mut self.stats)
                else {
                    continue;
                };
                enc.setRenderPipelineState(pipeline);
                unsafe {
                    enc.setVertexBuffer_offset_atIndex(
                        Some(&instance_upload.buffer),
                        instance_upload.offset,
                        0,
                    );
                    enc.setFragmentBuffer_offset_atIndex(Some(&waveform_buffer), 0, 1);
                    if !damage_culled() { enc.drawPrimitives_vertexStart_vertexCount(MTLPrimitiveType::Triangle, 0, 6); }
                }
                self.stats.note_draw_command();
            }
        }

        fn ensure_wavetable_buffer(
            &mut self,
            bank_key: &str,
            revision: u64,
            data: &std::sync::Arc<Vec<f32>>,
        ) -> Option<Retained<ProtocolObject<dyn MTLBuffer>>> {
            if let Some(resource) = self.wavetable_buffers.get(bank_key) {
                if resource.revision == revision {
                    return Some(resource.buffer.clone());
                }
            }
            let buffer = unsafe {
                self.device.newBufferWithBytes_length_options(
                    NonNull::new(data.as_ptr() as *mut _)?,
                    std::mem::size_of_val(data.as_slice()),
                    MTLResourceOptions(0),
                )
            }?;
            self.wavetable_buffers.insert(
                bank_key.to_string(),
                WavetableGpuResource {
                    revision,
                    buffer: buffer.clone(),
                },
            );
            Some(buffer)
        }

        fn draw_wavetable_primitives(
            &mut self,
            enc: &ProtocolObject<dyn MTLRenderCommandEncoder>,
            pipeline: &ProtocolObject<dyn MTLRenderPipelineState>,
            primitives: &[widget_render::GpuWavetablePrimitive],
            cell_w: f32,
            cell_h: f32,
            vp_w: f32,
            vp_h: f32,
        ) {
            for primitive in primitives {
                let expected = (primitive.set_base + primitive.waves_in_set) as usize
                    * primitive.frame_len as usize;
                if primitive.frame_len < 2
                    || primitive.waves_in_set == 0
                    || primitive.data.len() < expected
                {
                    continue;
                }
                let Some(bank_buffer) =
                    self.ensure_wavetable_buffer(
                        &primitive.bank_key,
                        primitive.data_revision,
                        &primitive.data,
                    )
                else {
                    continue;
                };
                let ndc_min = [
                    (primitive.rect.col * cell_w / vp_w) * 2.0 - 1.0,
                    1.0 - ((primitive.rect.row + primitive.rect.height) * cell_h / vp_h) * 2.0,
                ];
                let ndc_max = [
                    ((primitive.rect.col + primitive.rect.width) * cell_w / vp_w) * 2.0 - 1.0,
                    1.0 - (primitive.rect.row * cell_h / vp_h) * 2.0,
                ];
                let instance = WavetableInstance {
                    ndc_min,
                    ndc_max,
                    widget_px_w: primitive.rect.width * cell_w,
                    widget_px_h: primitive.rect.height * cell_h,
                    frame_len: primitive.frame_len,
                    set_base: primitive.set_base,
                    waves_in_set: primitive.waves_in_set,
                    wave_pos: primitive.wave_pos,
                    warp: primitive.warp,
                    fold: primitive.fold,
                    domain: primitive.domain,
                    selected_color: primitive.selected_color.to_rgba(),
                    inactive_color: primitive.inactive_color.to_rgba(),
                    bg_color: primitive.bg_color.to_rgba(),
                };
                let Some(instance_upload) =
                    self.upload_arena
                        .upload_one(&self.device, &instance, &mut self.stats)
                else {
                    continue;
                };
                enc.setRenderPipelineState(pipeline);
                unsafe {
                    enc.setVertexBuffer_offset_atIndex(
                        Some(&instance_upload.buffer),
                        instance_upload.offset,
                        0,
                    );
                    enc.setFragmentBuffer_offset_atIndex(Some(&bank_buffer), 0, 1);
                    if !damage_culled() { enc.drawPrimitives_vertexStart_vertexCount(MTLPrimitiveType::Triangle, 0, 6); }
                }
                self.stats.note_draw_command();
            }
        }

        fn ensure_live_spectrogram_buffers(
            &mut self,
            data_key: &str,
        ) -> Option<&LiveSpectrogramGpuResource> {
            let frame = live_audio::spectrogram_frame(data_key)?;
            let needs_upload = self
                .live_spectrogram_buffers
                .get(data_key)
                .map(|resource| {
                    resource.revision != frame.revision
                        || resource.bins != frame.bins
                        || resource.time_slices != frame.time_slices
                })
                .unwrap_or(true);
            if needs_upload {
                // Cache and encoded frames own immutable leases. Replacement may
                // recycle only storage no longer read by any submitted frame.
                self.live_spectrogram_buffers.remove(data_key);
                let waterfall_buffer = self.geometry_pool.upload(&self.device, frame.waterfall.as_slice())?;
                let smoothed_buffer = self.geometry_pool.upload(&self.device, frame.smoothed.as_slice())?;
                self.live_spectrogram_buffers.insert(
                    data_key.to_string(),
                    LiveSpectrogramGpuResource {
                        revision: frame.revision,
                        bins: frame.bins,
                        time_slices: frame.time_slices,
                        write_head: frame.write_head,
                        sample_rate: frame.sample_rate,
                        waterfall_buffer,
                        smoothed_buffer,
                    },
                );
            } else if let Some(resource) = self.live_spectrogram_buffers.get_mut(data_key) {
                resource.write_head = frame.write_head;
                resource.sample_rate = frame.sample_rate;
            }
            self.live_spectrogram_buffers.get(data_key)
        }

        fn draw_live_spectrogram_primitives(
            &mut self,
            enc: &ProtocolObject<dyn MTLRenderCommandEncoder>,
            pipeline: &ProtocolObject<dyn MTLRenderPipelineState>,
            primitives: &[widget_render::GpuLiveSpectrogramPrimitive],
            cell_w: f32,
            cell_h: f32,
            vp_w: f32,
            vp_h: f32,
        ) {
            for primitive in primitives {
                let Some((
                    bins,
                    time_slices,
                    write_head,
                    sample_rate,
                    waterfall_buffer,
                    smoothed_buffer,
                )) = self
                    .ensure_live_spectrogram_buffers(&primitive.data_key)
                    .map(|resource| {
                        (
                            resource.bins,
                            resource.time_slices,
                            resource.write_head,
                            resource.sample_rate,
                            resource.waterfall_buffer.clone(),
                            resource.smoothed_buffer.clone(),
                        )
                    })
                else {
                    continue;
                };
                if bins < 2 || time_slices == 0 {
                    continue;
                }

                self.geometry_pool.pin(&waterfall_buffer);
                self.geometry_pool.pin(&smoothed_buffer);
                let ndc_min = [
                    (primitive.rect.col * cell_w / vp_w) * 2.0 - 1.0,
                    1.0 - ((primitive.rect.row + primitive.rect.height) * cell_h / vp_h) * 2.0,
                ];
                let ndc_max = [
                    ((primitive.rect.col + primitive.rect.width) * cell_w / vp_w) * 2.0 - 1.0,
                    1.0 - (primitive.rect.row * cell_h / vp_h) * 2.0,
                ];
                let instance = LiveSpectrogramInstance {
                    ndc_min,
                    ndc_max,
                    widget_px_w: primitive.rect.width * cell_w,
                    widget_px_h: primitive.rect.height * cell_h,
                    bins,
                    time_slices,
                    write_head,
                    mode: primitive.mode,
                    freq_scale: primitive.freq_scale,
                    sample_rate,
                    display_hz: [primitive.min_hz, primitive.max_hz],
                    scroll: [live_audio::spectrogram_scroll_phase(&primitive.data_key), 0.0],
                    min_color: primitive.min_color.to_rgba(),
                    mid_color: primitive.mid_color.to_rgba(),
                    max_color: primitive.max_color.to_rgba(),
                    eq_line_color: primitive.eq_line_color.to_rgba(),
                    eq_fill_color: primitive.eq_fill_color.to_rgba(),
                    background_color: primitive.background_color.to_rgba(),
                };
                let Some(instance_upload) =
                    self.upload_arena
                        .upload_one(&self.device, &instance, &mut self.stats)
                else {
                    continue;
                };

                enc.setRenderPipelineState(pipeline);
                unsafe {
                    enc.setVertexBuffer_offset_atIndex(
                        Some(&instance_upload.buffer),
                        instance_upload.offset,
                        0,
                    );
                    enc.setFragmentBuffer_offset_atIndex(Some(waterfall_buffer.metal()), 0, 1);
                    enc.setFragmentBuffer_offset_atIndex(Some(smoothed_buffer.metal()), 0, 2);
                    if !damage_culled() { enc.drawPrimitives_vertexStart_vertexCount(MTLPrimitiveType::Triangle, 0, 6); }
                }
                self.stats.note_draw_command();
            }
        }

        fn draw_image_primitives(
            &mut self,
            enc: &ProtocolObject<dyn MTLRenderCommandEncoder>,
            pipeline: &ProtocolObject<dyn MTLRenderPipelineState>,
            images: &[widget_render::GpuImagePrimitive],
            scissor: Option<ScissorRect>,
            load_budget: &mut usize,
            cell_w: f32,
            cell_h: f32,
            vp_w: f32,
            vp_h: f32,
            time_seconds: f32,
        ) {
            for image in images {
                if let Some(scissor) = scissor {
                    if !image_intersects_scissor(image, scissor, cell_w, cell_h) {
                        continue;
                    }
                }
                let (texture, image_w, image_h, uv_max) = match &image.source {
                    widget_render::GpuImageSource::MeshTarget(widget_id) => {
                        let Some((tex, w, h)) = self.mesh_target_texture(*widget_id, time_seconds) else {
                            continue;
                        };
                        (tex, w, h, [1.0, 1.0])
                    }
                    widget_render::GpuImageSource::OffscreenSurface(key) => {
                        let Some((tex, cw, ch, tw, th)) = self.surface_target_texture(key) else {
                            continue;
                        };
                        let u_max = if cw < tw {
                            ((cw as f32 - 0.5).max(0.5) / tw as f32).clamp(0.0, 1.0)
                        } else {
                            1.0
                        };
                        let v_max = if ch < th {
                            ((ch as f32 - 0.5).max(0.5) / th as f32).clamp(0.0, 1.0)
                        } else {
                            1.0
                        };
                        (tex, cw, ch, [u_max, v_max])
                    }
                    widget_render::GpuImageSource::File(src) => {
                        let Some(resource) = self.ensure_image_texture(src, load_budget) else {
                            continue;
                        };
                        (resource.texture.clone(), resource.width, resource.height, [1.0, 1.0])
                    }
                };
                let rotation = self.effective_image_rotation(image, time_seconds);
                let verts = image_vertices(
                    image, image_w, image_h, uv_max, cell_w, cell_h, vp_w, vp_h, rotation,
                );
                if verts.is_empty() {
                    continue;
                }
                let Some(upload) =
                    self.upload_arena
                        .upload_slice(&self.device, verts.as_slice(), &mut self.stats)
                else {
                    continue;
                };
                enc.setRenderPipelineState(pipeline);
                unsafe {
                    enc.setVertexBuffer_offset_atIndex(Some(&upload.buffer), upload.offset, 0);
                    enc.setFragmentTexture_atIndex(Some(&texture), 0);
                    if !damage_culled() { enc.drawPrimitives_vertexStart_vertexCount(
                        MTLPrimitiveType::Triangle,
                        0,
                        verts.len() as _,
                    ); }
                }
                self.stats.note_draw_command();
            }
        }

        fn effective_image_rotation(
            &mut self,
            image: &widget_render::GpuImagePrimitive,
            time_seconds: f32,
        ) -> f32 {
            const SEEK_SNAP_THRESHOLD_RADIANS: f32 = 1.0;

            let base_angle = image.rotation;
            let mut angle = base_angle;
            if let Some(state) = self.image_rotation_states.get(&image.widget_id)
                && state.source == image.source
            {
                let dt = (time_seconds - state.time_seconds).max(0.0);
                let predicted = state.angle + state.speed * dt;
                if angular_distance(predicted, base_angle) < SEEK_SNAP_THRESHOLD_RADIANS {
                    angle = predicted;
                }
            }

            self.image_rotation_states.insert(
                image.widget_id,
                ImageRotationState {
                    source: image.source.clone(),
                    angle,
                    speed: image.rotation_speed,
                    time_seconds,
                },
            );
            angle
        }

        /// Render a tiled frame with per-tile scissor clipping.
        pub fn render_tiled(
            &mut self,
            tiled: &TiledRenderFrame,
        ) -> Result<TiledRenderStatus, BackendError> {
            self.render_tiled_target(tiled, None).map(|(status, _, _)| status)
        }

        fn render_tiled_target(
            &mut self,
            tiled: &TiledRenderFrame,
            target: Option<&TiledCaptureTarget>,
        ) -> Result<(TiledRenderStatus, TiledCaptureTiming,
            Option<Retained<ProtocolObject<dyn MTLCommandBuffer>>>), BackendError> {
            match self.render_tiled_pass(tiled, target, false)? {
                // Something other than a retained run changed under a partial
                // frame: it was not shown. Draw the frame again in full.
                TiledPass::Stale => match self.render_tiled_pass(tiled, target, true)? {
                    TiledPass::Done(result) => Ok(result),
                    TiledPass::Stale => Err(BackendError::MetalError),
                },
                TiledPass::Done(result) => Ok(result),
            }
        }

        /// The texture a frame is drawn into when damage tracking is on. It
        /// outlives the frame, so the next one can keep what did not change.
        fn damage_backing(
            &mut self, width: usize, height: usize,
        ) -> Result<Retained<ProtocolObject<dyn MTLTexture>>, BackendError> {
            if let Some(backing) = &self.damage.backing
                && backing.width() == width && backing.height() == height
            {
                return Ok(backing.clone());
            }
            let desc = MTLTextureDescriptor::new();
            desc.setPixelFormat(MTLPixelFormat::BGRA8Unorm);
            unsafe {
                desc.setWidth(width);
                desc.setHeight(height);
            }
            desc.setStorageMode(MTLStorageMode::Private);
            desc.setUsage(MTLTextureUsage::RenderTarget | MTLTextureUsage::ShaderRead);
            let backing = self.device.newTextureWithDescriptor(&desc).ok_or(BackendError::MetalError)?;
            self.damage.backing = Some(backing.clone());
            self.damage.valid = false;
            Ok(backing)
        }

        /// A one-pixel target for a frame that turns out to change nothing.
        fn damage_scratch(&mut self) -> Result<Retained<ProtocolObject<dyn MTLTexture>>, BackendError> {
            if let Some(scratch) = &self.damage.scratch { return Ok(scratch.clone()); }
            let desc = MTLTextureDescriptor::new();
            desc.setPixelFormat(MTLPixelFormat::BGRA8Unorm);
            unsafe {
                desc.setWidth(1);
                desc.setHeight(1);
            }
            desc.setStorageMode(MTLStorageMode::Private);
            desc.setUsage(MTLTextureUsage::RenderTarget);
            let scratch = self.device.newTextureWithDescriptor(&desc).ok_or(BackendError::MetalError)?;
            self.damage.scratch = Some(scratch.clone());
            Ok(scratch)
        }

        /// Every pass that draws with the shared pipelines carries a stencil
        /// attachment: the pipelines declare one for the damage mask.
        fn attach_stencil(&mut self, desc: &MTLRenderPassDescriptor, width: usize, height: usize) {
            if self.damage.stencils.len() > 16 && !self.damage.stencils.contains_key(&(width, height)) {
                self.damage.stencils.clear();
            }
            let texture = match self.damage.stencils.get(&(width, height)) {
                Some(texture) => texture.clone(),
                None => {
                    let texture_desc = MTLTextureDescriptor::new();
                    texture_desc.setPixelFormat(MTLPixelFormat::Stencil8);
                    unsafe {
                        texture_desc.setWidth(width.max(1));
                        texture_desc.setHeight(height.max(1));
                    }
                    texture_desc.setStorageMode(MTLStorageMode::Private);
                    texture_desc.setUsage(MTLTextureUsage::RenderTarget);
                    let Some(texture) = self.device.newTextureWithDescriptor(&texture_desc) else { return; };
                    self.damage.stencils.insert((width, height), texture.clone());
                    texture
                }
            };
            let attach = desc.stencilAttachment();
            attach.setTexture(Some(&texture));
            attach.setLoadAction(MTLLoadAction::Clear);
            attach.setClearStencil(0);
            attach.setStoreAction(MTLStoreAction::DontCare);
        }

        fn damage_mask_states(&mut self) -> Option<(
            Retained<ProtocolObject<dyn MTLDepthStencilState>>,
            Retained<ProtocolObject<dyn MTLDepthStencilState>>,
        )> {
            if self.damage.mask_write.is_none() || self.damage.mask_test.is_none() {
                let state = |compare, pass| {
                    let stencil = MTLStencilDescriptor::new();
                    stencil.setStencilCompareFunction(compare);
                    stencil.setDepthStencilPassOperation(pass);
                    stencil.setReadMask(0xFF);
                    stencil.setWriteMask(0xFF);
                    let desc = MTLDepthStencilDescriptor::new();
                    desc.setDepthCompareFunction(MTLCompareFunction::Always);
                    desc.setDepthWriteEnabled(false);
                    desc.setFrontFaceStencil(Some(&stencil));
                    desc.setBackFaceStencil(Some(&stencil));
                    self.device.newDepthStencilStateWithDescriptor(&desc)
                };
                self.damage.mask_write = state(MTLCompareFunction::Always, MTLStencilOperation::Replace);
                self.damage.mask_test = state(MTLCompareFunction::Equal, MTLStencilOperation::Keep);
            }
            Some((self.damage.mask_write.clone()?, self.damage.mask_test.clone()?))
        }

        /// Everything a frame's pixels depend on besides retained runs and
        /// the geometry uploaded for it: a change redraws in full.
        fn damage_globals(&self, tiled: &TiledRenderFrame, metrics: [f32; 4]) -> u64 {
            let mut hash = 0x0DA3_A6E5_u64;
            let mut mix = |value: u64| {
                hash = (hash ^ value).wrapping_mul(0x9E37_79B9_7F4A_7C15);
                hash ^= hash >> 29;
            };
            for value in metrics { mix(value.to_bits() as u64); }
            mix(theme::generation());
            mix(widget_render::sdf_widget::sdf_widget_registry_generation());
            mix(self.mono_atlas_generation);
            mix(self.prop_atlas_generation);
            mix(self.widget_pipelines.len() as u64);
            mix(self.image_textures.len() as u64);
            mix(widget_render::ui_px_scale().to_bits() as u64);
            let bg = theme::BG();
            for value in [bg.r, bg.g, bg.b] { mix(value.to_bits() as u64); }
            mix(tiled.tiles.len() as u64);
            for tile in &tiled.tiles {
                mix(tile.tile_id as u64);
                for rect in [tile.rect, tile.body_rect] {
                    for value in [rect.col, rect.row, rect.width, rect.height] { mix(value.to_bits() as u64); }
                }
                for value in [tile.header_rows, tile.footer_rows, tile.border_width_px,
                    tile.border_radius_px, tile.frame.widget_scroll_top, tile.frame.widget_scroll_left,
                    tile.frame.widget_layout_scroll_left, tile.frame.text_scroll_top as f32]
                {
                    mix(value.to_bits() as u64);
                }
                mix(tile.is_active as u64 | (tile.show_status as u64) << 1 | (tile.show_border as u64) << 2
                    | (tile.frame.widget_layout.is_some() as u64) << 3);
            }
            hash
        }

        /// The pixel rectangle `[x0, y0, x1, y1]` a retained run draws
        /// within, or `None` when it cannot be bounded.
        fn run_damage_rect(
            &mut self, run: &ChangedRun, cell_w: f32, cell_h: f32, vp_w: f32, vp_h: f32,
        ) -> Option<[f32; 4]> {
            use widget_render::GpuPrimitive;
            // Bounds before the run's translation: NDC for built geometry,
            // layout cells for primitives drawn from their own rect.
            let mut ndc = [f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY];
            let mut cells = ndc;
            let grow = |bounds: &mut [f32; 4], x: f32, y: f32| {
                bounds[0] = bounds[0].min(x); bounds[1] = bounds[1].min(y);
                bounds[2] = bounds[2].max(x); bounds[3] = bounds[3].max(y);
            };
            let primitives: Vec<_> = run.primitives.iter().cloned().map(|primitive|
                extend_right_edge_primitive(primitive, run.layout_width, run.fill_extra_cols, cell_w, vp_w)).collect();
            for primitive in &primitives {
                let rect = match widget_render::innermost_primitive(primitive) {
                    // A changed clip changes what other runs show.
                    GpuPrimitive::PushClipRect(_) | GpuPrimitive::PopClipRect => {
                        if run.clips_changed { return None; }
                        continue;
                    }
                    // A cable has no rect of its own.
                    GpuPrimitive::PatchCable(_) => return None,
                    GpuPrimitive::Waveform(waveform) => waveform.rect,
                    GpuPrimitive::Wavetable(wavetable) => wavetable.rect,
                    GpuPrimitive::LiveSpectrogram(spectrogram) => spectrogram.rect,
                    GpuPrimitive::Image(image) => image.rect,
                    _ => continue,
                };
                grow(&mut cells, rect.col, rect.row);
                grow(&mut cells, rect.col + rect.width, rect.row + rect.height);
            }
            let (background, foreground) = partition_widget_instance_runs(&primitives);
            for (_, instances) in background.iter().chain(foreground.iter()) {
                for instance in instances.iter() {
                    grow(&mut ndc, instance.ndc_min[0], instance.ndc_min[1]);
                    grow(&mut ndc, instance.ndc_max[0], instance.ndc_max[1]);
                }
            }
            let mut vertices = {
                let atlas = self.atlas.as_mut()?;
                build_widget_primitive_quads(&primitives, atlas, cell_w, cell_h, vp_w, vp_h)
            };
            vertices.extend(build_circle_quads(&primitives, cell_w, cell_h, vp_w, vp_h));
            vertices.extend(build_foreground_rect_quads(&primitives, cell_w, cell_h, vp_w, vp_h));
            if self.prop_pipeline.is_some() && let Some(prop_atlas) = self.prop_atlas.as_mut() {
                vertices.extend(build_proportional_text_quads_cached(
                    &primitives, prop_atlas, &mut self.prop_text_layout_cache, &mut self.stats,
                    cell_w, cell_h, vp_w, vp_h));
            }
            for vertex in &vertices { grow(&mut ndc, vertex.position[0], vertex.position[1]); }
            let mut px = [f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY];
            if ndc[0] <= ndc[2] {
                // NDC y points up: its maximum is the top pixel row.
                grow(&mut px, (ndc[0] + 1.0) * 0.5 * vp_w, (1.0 - ndc[3]) * 0.5 * vp_h);
                grow(&mut px, (ndc[2] + 1.0) * 0.5 * vp_w, (1.0 - ndc[1]) * 0.5 * vp_h);
            }
            if cells[0] <= cells[2] {
                grow(&mut px, cells[0] * cell_w, cells[1] * cell_h);
                grow(&mut px, cells[2] * cell_w, cells[3] * cell_h);
            }
            if px[0] > px[2] { return Some([0.0; 4]); }
            let (dx, dy) = (run.translation[0] * cell_w, run.translation[1] * cell_h);
            if !(px.iter().all(|value| value.is_finite()) && dx.is_finite() && dy.is_finite()) {
                return None;
            }
            // Two pixels of margin cover antialiasing and scissor rounding.
            Some([
                (px[0] + dx - 2.0).floor().clamp(0.0, vp_w), (px[1] + dy - 2.0).floor().clamp(0.0, vp_h),
                (px[2] + dx + 2.0).ceil().clamp(0.0, vp_w), (px[3] + dy + 2.0).ceil().clamp(0.0, vp_h),
            ])
        }

        /// The rectangles to redraw when this frame may keep the rest of the
        /// previous one, or `None` for a full redraw. The flag says the
        /// frame itself cannot be partial (scrolling, a transition, too much
        /// changed), whatever the backing holds: a run of such frames skips
        /// the backing texture altogether.
        fn plan_damage(
            &mut self, tiled: &TiledRenderFrame, force_full: bool, runs_reshaped: bool,
            changed: &[ChangedRun], globals: u64, cell_w: f32, cell_h: f32, vp_w: f32, vp_h: f32,
            time_seconds: f32,
        ) -> (Option<Vec<[f32; 4]>>, bool, &'static str) {
            // A shader-time transition repaints no run, only `itime` moves;
            // the frame after it ends still has to land on the settled state.
            let animating = widget_render::sdf_widget::sdf_visual_animations_active(time_seconds);
            let was_animating = std::mem::replace(&mut self.damage.animating, animating);
            let state = &self.damage;
            if !state.enabled { return (None, false, "full: disabled"); }
            let sustained = if state.cooldown > 0 { Some("full: after a stale frame") }
                else if animating || was_animating { Some("full: shader transition") }
                else if state.globals != globals { Some("full: layout, theme or scroll changed") }
                else if !tiled.offscreen_jobs.is_empty() { Some("full: offscreen jobs") }
                // Textures that fill in without any run changing.
                else if !self.image_decode_in_flight.is_empty() { Some("full: image decoding") }
                else if self.mesh_targets_active() { Some("full: mesh targets") }
                else { None };
            if let Some(reason) = sustained { return (None, true, reason); }
            if force_full { return (None, false, "full: redo of a stale frame"); }
            if !state.valid { return (None, false, "full: no previous frame"); }
            if state.frames_since_full >= DAMAGE_REFRESH_FRAMES { return (None, false, "full: periodic refresh"); }
            if runs_reshaped { return (None, false, "full: widget runs added or removed"); }
            let mut rects: Vec<[f32; 4]> = Vec::new();
            let mut area = 0.0;
            for run in changed {
                let Some(rect) = self.run_damage_rect(run, cell_w, cell_h, vp_w, vp_h) else {
                    return (None, true, "full: a changed run has no bounds");
                };
                if rect[2] <= rect[0] || rect[3] <= rect[1] || rects.last() == Some(&rect) {
                    continue;
                }
                area += (rect[2] - rect[0]) * (rect[3] - rect[1]);
                rects.push(rect);
                if rects.len() > DAMAGE_MAX_RECTS { return (None, true, "full: too many rectangles"); }
                if area > DAMAGE_MAX_AREA * vp_w * vp_h { return (None, true, "full: too much area"); }
            }
            (Some(rects), false, "partial")
        }

        /// Refill the damaged rectangles with the window background and mark
        /// them in the stencil buffer; every later draw of the pass passes
        /// only there.
        fn encode_damage_mask(
            &mut self, encoder: &ProtocolObject<dyn MTLRenderCommandEncoder>, rects: &[[f32; 4]],
            pipeline: &ProtocolObject<dyn MTLRenderPipelineState>,
            atlas_texture: &ProtocolObject<dyn MTLTexture>, vp_w: f32, vp_h: f32,
        ) -> bool {
            let Some((write, test)) = self.damage_mask_states() else { return false; };
            let background = theme::BG();
            let background = Color::rgba(background.r, background.g, background.b, 1.0);
            let mut verts = Vec::new();
            for rect in rects {
                push_rect_px(&mut verts, rect[0], rect[1], rect[2] - rect[0], rect[3] - rect[1],
                    background, vp_w, vp_h);
            }
            encoder.setStencilReferenceValue(1);
            if !verts.is_empty() {
                encoder.setScissorRect(MTLScissorRect { x: 0, y: 0, width: vp_w as usize, height: vp_h as usize });
                encoder.setDepthStencilState(Some(&write));
                draw_vertices(encoder, &self.device, &mut self.upload_arena, &mut self.stats,
                    pipeline, atlas_texture, &verts);
            }
            encoder.setDepthStencilState(Some(&test));
            true
        }

        fn render_tiled_pass(
            &mut self,
            tiled: &TiledRenderFrame,
            target: Option<&TiledCaptureTarget>,
            force_full: bool,
        ) -> Result<TiledPass, BackendError> {
            self.measure_frame = self.stats.enabled || target.is_some();
            let presentation_started = self.presentation_observer.as_ref().map(|_| Instant::now());
            // GPU time of the frames that finished since the last one.
            while self.damage.pending.front().is_some_and(|command|
                !matches!(command.status(), MTLCommandBufferStatus::Committed | MTLCommandBufferStatus::Scheduled
                    | MTLCommandBufferStatus::Enqueued | MTLCommandBufferStatus::NotEnqueued))
            {
                let command = self.damage.pending.pop_front().unwrap();
                let micros = ((command.GPUEndTime() - command.GPUStartTime()) * 1e6).max(0.0) as u64;
                *self.damage.outcomes.entry("gpu: microseconds").or_default() += micros;
                *self.damage.outcomes.entry("gpu: frames timed").or_default() += 1;
            }
            let started = self.measure_frame.then(Instant::now);
            let allocations_before = self.stats.widget_run_static_allocations;
            let storage_before = self.geometry_pool.stats();
            let primitives_before = self.stats.widget_primitives;
            let draws_before = self.stats.draw_commands;
            let mut visited_nodes = 0;
            let hits_before = self.stats.widget_run_cache_hits;
            let misses_before = self.stats.widget_run_cache_misses;
            let mut scene_counts = [0usize; 5];
            let mut paint_reasons = crate::widget_render::retained_scene::PaintReasons::default();
            let render_time_seconds = self.elapsed_time_seconds();
            crate::widget_render::sdf_widget::set_sdf_time_seconds(render_time_seconds);
            self.compile_pending_sdf_pipelines();
            self.compile_pending_button_surface_override();
            self.begin_mesh_frame();
            self.surfaces.begin_frame();
            self.sync_window_theme();
            let mut widget_scene_build_time = Duration::ZERO;
            let mut metal_prep_time = Duration::ZERO;
            let mut image_load_budget = crate::widget_render::image::IMAGE_DECODE_REQUESTS_PER_FRAME;
            self.drain_decoded_images(crate::widget_render::image::IMAGE_UPLOAD_PIXELS_PER_FRAME);

            let Some(pipeline) = self.pipeline.clone() else {
                return Ok(TiledPass::Done((TiledRenderStatus::NotPresented, TiledCaptureTiming::default(), None)));
            };
            let Some((cell_w, cell_h, atlas_texture)) = self.atlas.as_ref().map(|atlas| {
                (
                    atlas.cell_w as f32,
                    atlas.cell_h as f32,
                    atlas.texture.clone(),
                )
            }) else {
                return Ok(TiledPass::Done((TiledRenderStatus::NotPresented, TiledCaptureTiming::default(), None)));
            };
            // With damage tracking the frame is drawn into the backing texture
            // and copied out, so the drawable is acquired only once the frame
            // is known to be shown. Without it, straight into the drawable.
            let damage_enabled = self.damage.enabled;
            let mut drawable = if target.is_none() && !damage_enabled { self.layer.nextDrawable() } else { None };
            let (frame_w, frame_h) = if let Some(target) = target {
                (target.texture.width(), target.texture.height())
            } else if let Some(drawable) = &drawable {
                let texture = drawable.texture();
                (texture.width(), texture.height())
            } else if damage_enabled {
                let size = self.layer.drawableSize();
                (size.width.max(0.0) as usize, size.height.max(0.0) as usize)
            } else {
                return Ok(TiledPass::Done((TiledRenderStatus::NotPresented, TiledCaptureTiming::default(), None)));
            };
            if frame_w == 0 || frame_h == 0 {
                return Ok(TiledPass::Done((TiledRenderStatus::NotPresented, TiledCaptureTiming::default(), None)));
            }
            let texture = if damage_enabled {
                self.damage_backing(frame_w, frame_h)?
            } else if let Some(target) = target {
                target.texture.clone()
            } else if let Some(drawable) = &drawable {
                drawable.texture()
            } else {
                return Ok(TiledPass::Done((TiledRenderStatus::NotPresented, TiledCaptureTiming::default(), None)));
            };
            let vp_w = texture.width() as f32;
            let vp_h = texture.height() as f32;
            let ndc_x = |px: f32| px / vp_w * 2.0 - 1.0;
            let ndc_y = |px: f32| 1.0 - px / vp_h * 2.0;
            let to_rgba = |c: Color| [c.r, c.g, c.b, c.a];
            let has_multiple_tiles = tiled.tiles.len() > 1;
            let tile_chrome_pipeline = self.widget_pipelines.get("tile-chrome").cloned();
            let mut mod_patch_ports = Vec::new();
            let mut global_overlay_prims = Vec::new();
            // Inspect highlight geometry deferred past the global overlay
            // pass: a modal-hosted widget's highlight drawn in the tile pass
            // would be buried under the panel (and scissored to the tile).
            let mut deferred_inspect_overlay: Option<(f32, f32, f32, f32, Color, Color)> = None;

            self.retained_widget_scenes.retain(|id, _|
                tiled.tiles.iter().any(|tile| tile.tile_id == *id));
            self.retained_tile_primitives.retain(|id, _|
                tiled.tiles.iter().any(|tile| tile.tile_id == *id));
            self.mod_patch_indices.retain(|id, _|
                tiled.tiles.iter().any(|tile| tile.tile_id == *id));
            // ── Widget scenes ────────────────────────────────────────────────
            // Prepared for every tile before the pass begins: which retained
            // runs changed decides how much of the frame is redrawn.
            let mut tile_overlays: Vec<Vec<widget_render::GpuPrimitive>> =
                tiled.tiles.iter().map(|_| Vec::new()).collect();
            let mut changed_runs: Vec<ChangedRun> = Vec::new();
            let mut runs_reshaped = false;
            for (tile_index, tile) in tiled.tiles.iter().enumerate() {
                let TileFrameGeometry {
                    content_left_px, content_top_px, content_right_px, content_bottom_px,
                    content_col, content_row, content_scissor, ..
                } = tile_frame_geometry(tile, cell_w, cell_h);
                if let Some(ref layout) = tile.frame.widget_layout {
                    let time_seconds = render_time_seconds;
                    let inner_rows_exact = ((content_bottom_px - content_top_px) / cell_h).max(0.0);
                    let text_scroll = tile.frame.text_scroll_top as f32;
                    let widget_scroll = tile.frame.widget_scroll_top;
                    let combined_scroll = text_scroll + widget_scroll;

                    let viewport = WidgetViewport {
                        cell_w,
                        cell_h,
                        vp_w,
                        vp_h,
                        time_seconds,
                        focused_widget_id: tile.frame.focused_widget_id,
                        focused_branch: false,
                        // Global overlays use the full frame rather than this
                        // tile's content clip. Express the frame bottom in the
                        // tile-local coordinates consumed by widget rendering.
                        overlay_viewport_bottom: vp_h / cell_h - content_row,
                        scroll_top: combined_scroll,
                        scroll_left: tile.frame.widget_layout_scroll_left,
                        inherited_hover: false,
                    };
                    // Offset primitives to tile's screen position,
                    // shifted by both text scroll (vertical) and hscroll (horizontal)
                    // so widgets move with the text.
                    let widget_col_off = content_col - tile.frame.widget_layout_scroll_left;
                    let widget_row_off = content_row - combined_scroll;
                    for node in self.mod_patch_indices.entry(tile.tile_id).or_default().nodes(layout) {
                        collect_mod_patch_port(
                            node,
                            widget_col_off,
                            widget_row_off,
                            cell_w,
                            cell_h,
                            content_scissor,
                            &mut mod_patch_ports,
                        );
                    }
                    let content_width_cells =
                        ((content_right_px - content_left_px) / cell_w).max(0.0);
                    let fill_extra_cols = (content_width_cells - layout.rect.width).max(0.0);
                    let scene_started = self.measure_frame.then(Instant::now);
                    let scene = self.retained_widget_scenes.entry(tile.tile_id).or_default().prepare(
                        layout, tile.frame.widget_layout_cache_key,
                        tile.frame.widget_content_cache_key, &tile.frame.dirty_widget_ids,
                        viewport, Rect {
                            col: tile.frame.widget_layout_scroll_left, row: combined_scroll,
                            width: content_width_cells, height: inner_rows_exact,
                        });
                    self.stats.note_widget_retained_run_collection(
                        scene.reused_nodes, scene.rebuilt_nodes, 0, 0);
                    visited_nodes += scene.visited_nodes;
                    scene_counts[0] += scene.rebuilt_nodes;
                    scene_counts[1] += scene.reused_nodes;
                    scene_counts[2] += scene.culled_nodes;
                    scene_counts[3] += scene.reindexed_nodes;
                    scene_counts[4] += scene.bounds_refreshed_nodes;
                    paint_reasons.accumulate(scene.paint_reasons);
                    let mut retained = self.retained_tile_primitives.remove(&tile.tile_id).unwrap_or_default();
                    runs_reshaped |= !retained.update(
                        tile.tile_id,
                        scene.runs,
                        [widget_col_off, widget_row_off],
                        layout.rect.width,
                        fill_extra_cols,
                        &mut changed_runs,
                    );
                    tile_overlays[tile_index] = scene.overlay;
                    self.stats.note_widget_primitives(retained.total_primitives);
                    widget_scene_build_time += scene_started.map_or(Duration::ZERO, |started| started.elapsed());
                    self.retained_tile_primitives.insert(tile.tile_id, retained);
                }
            }

            // ── Damage ───────────────────────────────────────────────────────
            let damage_globals = self.damage_globals(tiled, [cell_w, cell_h, vp_w, vp_h]);
            let (damage_rects, sustained_full, damage_reason) = self.plan_damage(tiled, force_full, runs_reshaped,
                &changed_runs, damage_globals, cell_w, cell_h, vp_w, vp_h, render_time_seconds);
            self.damage.globals = damage_globals;
            drop(changed_runs);
            // Frame after frame of full redraws (a scroll, a transition): draw
            // straight into the drawable and leave the backing texture stale,
            // sparing the copy. The first frame that could be partial again
            // refills the backing.
            self.damage.full_streak = if sustained_full && !force_full { self.damage.full_streak + 1 } else { 0 };
            let mut direct = false;
            let mut texture = texture;
            if damage_enabled && self.damage.full_streak >= 2 {
                if let Some(target) = target {
                    texture = target.texture.clone();
                    direct = true;
                } else if let Some(acquired) = self.layer.nextDrawable() {
                    let acquired_texture = acquired.texture();
                    if acquired_texture.width() == frame_w && acquired_texture.height() == frame_h {
                        texture = acquired_texture;
                        direct = true;
                    }
                    drawable = Some(acquired);
                }
            }
            let mut damage_clip = damage_rects.as_ref()
                .and_then(|rects| damage_clip(rects, frame_w, frame_h));
            // Every corner damaged: nowhere to park an empty scissor.
            let damage_rects = if damage_clip.is_some() { damage_rects } else { None };
            // No run changed. The frame is still encoded, for its signature,
            // but into a one-pixel target: if the signature holds too, the
            // window already shows this frame.
            let unchanged = damage_rects.as_ref().is_some_and(Vec::is_empty);
            let pass_texture = if unchanged { self.damage_scratch()? } else { texture.clone() };
            let (pass_w, pass_h) = (pass_texture.width(), pass_texture.height());
            if unchanged { damage_clip = Some(DamageClip { rects: Vec::new(), dead: [0, 0] }); }

            // ── Render pass setup ────────────────────────────────────────────
            let desc = MTLRenderPassDescriptor::new();
            let attach = unsafe { desc.colorAttachments().objectAtIndexedSubscript(0) };
            attach.setTexture(Some(&pass_texture));
            attach.setLoadAction(if damage_rects.is_some() && !unchanged { MTLLoadAction::Load } else { MTLLoadAction::Clear });
            self.attach_stencil(&desc, pass_w, pass_h);
            attach.setClearColor(MTLClearColor {
                red: theme::BG().r as f64,
                green: theme::BG().g as f64,
                blue: theme::BG().b as f64,
                alpha: 1.0,
            });
            attach.setStoreAction(MTLStoreAction::Store);

            let cmdbuf = self
                .command_queue
                .commandBuffer()
                .ok_or(BackendError::MetalError)?;
            let buffer_frame = self.geometry_pool.begin_frame(cmdbuf.clone());

            // Pre-pass: render any dirty GPU-resident offscreen preview surfaces
            // inside the same command buffer before the main window pass begins.
            if !tiled.offscreen_jobs.is_empty() {
                self.render_offscreen_surface_jobs(
                    &cmdbuf,
                    &tiled.offscreen_jobs,
                    &pipeline,
                    &atlas_texture,
                    cell_w,
                    cell_h,
                    &mut image_load_budget,
                    render_time_seconds,
                );
            }

            let enc = cmdbuf
                .renderCommandEncoderWithDescriptor(&desc)
                .ok_or(BackendError::MetalError)?;
            self.bind_sdf_arrays(&enc);
            set_render_translation(&enc, [0.0, 0.0]);
            self.upload_arena.begin_frame(&mut self.stats);
            self.prop_text_layout_cache.begin_frame();
            self.begin_compiled_widget_run_frame();

            frame_signature_begin();
            let mut partial = false;
            let _damage_clip_guard = DamageClipGuard;
            if let Some(rects) = &damage_rects {
                frame_signature_record(false);
                partial = self.encode_damage_mask(&enc, rects, &pipeline, &atlas_texture, vp_w, vp_h);
                frame_signature_record(true);
                if partial { DAMAGE_CLIP.with(|clip| *clip.borrow_mut() = damage_clip.take()); }
            }

            if target.is_none() {
                self.titlebar_drag = TitlebarDragTarget::from_frame(tiled);
            }

            // ── Per-tile rendering with scissor rect ─────────────────────────
            for (tile_index, tile) in tiled.tiles.iter().enumerate() {
                // The tile's chrome (background, corners, border) frames its body:
                // a tab strip floats above the tile, on the window background.
                let TileFrameGeometry {
                    frame_left_px, frame_top_px, frame_width_px, frame_height_px, tile_top_px, tile_height_px, border_inset_px, content_left_px, content_top_px, content_right_px, content_col, content_row, tile_scissor, content_scissor, ..
                } = tile_frame_geometry(tile, cell_w, cell_h);

                let tile_bg = tile
                    .background_color_name
                    .as_deref()
                    .and_then(theme::named_color)
                    .or(tile.background_color)
                    .unwrap_or(theme::BG());
                set_damage_scissor(&enc, mtl_scissor(tile_scissor));
                if tile_bg.a > 0.0 {
                    if let (Some(tile_chrome_pipeline), Some(instance)) = (
                        tile_chrome_pipeline.as_ref(),
                        tile_chrome_instance_px(
                            frame_left_px,
                            frame_top_px,
                            frame_width_px,
                            frame_height_px,
                            widget_render::ui_design_px(tile.border_radius_px),
                            0.0,
                            tile_bg,
                            Color::rgba(0.0, 0.0, 0.0, 0.0),
                            vp_w,
                            vp_h,
                        ),
                    ) {
                        draw_widget_instances(
                            &enc,
                            &self.device,
                            &mut self.upload_arena,
                            &mut self.stats,
                            tile_chrome_pipeline,
                            std::slice::from_ref(&instance),
                        );
                    } else {
                        let mut tile_bg_verts = Vec::new();
                        push_rounded_rect_fill_px(
                            &mut tile_bg_verts,
                            frame_left_px,
                            frame_top_px,
                            frame_width_px,
                            frame_height_px,
                            widget_render::ui_design_px(tile.border_radius_px),
                            tile_bg,
                            vp_w,
                            vp_h,
                        );
                        draw_vertices(
                            &enc,
                            &self.device,
                            &mut self.upload_arena,
                            &mut self.stats,
                            &pipeline,
                            &atlas_texture,
                            &tile_bg_verts,
                        );
                    }
                }

                set_damage_scissor(&enc, mtl_scissor(content_scissor));

                // ── Text content (shifted by horizontal scroll) ──────────────
                let hscroll = tile.frame.widget_scroll_left;
                let offset = TextOffset {
                    origin_col: content_col,
                    origin_row: content_row,
                    scroll_left: hscroll,
                };
                let text_atlas_texture = self
                    .text_atlas
                    .as_ref()
                    .map(|atlas| atlas.texture.clone())
                    .unwrap_or_else(|| atlas_texture.clone());
                let text_verts = {
                    if let Some(text_atlas) = self.text_atlas.as_mut() {
                        build_text_quads_offset(
                            &tile.frame,
                            text_atlas,
                            cell_w,
                            cell_h,
                            vp_w,
                            vp_h,
                            offset,
                            tile_bg,
                            false,
                        )
                    } else {
                        let atlas = self.atlas.as_mut().ok_or(BackendError::MetalError)?;
                        build_text_quads_offset(
                            &tile.frame,
                            atlas,
                            cell_w,
                            cell_h,
                            vp_w,
                            vp_h,
                            offset,
                            tile_bg,
                            false,
                        )
                    }
                };
                draw_vertices(
                    &enc,
                    &self.device,
                    &mut self.upload_arena,
                    &mut self.stats,
                    &pipeline,
                    &text_atlas_texture,
                    &text_verts,
                );

                // ── Widget primitives (clipped to content area, above status) ─
                // Collect with LOCAL coords (no offset) so scroll/clip logic works,
                // then offset the resulting primitives to screen position.
                if tile.frame.widget_layout.is_some() {
                    let retained = self.retained_tile_primitives.remove(&tile.tile_id).unwrap_or_default();
                    let overlay_prims = std::mem::take(&mut tile_overlays[tile_index]);
                    // Split primitives into segments at clip rect boundaries.
                    // Each segment gets its own scissor rect for proper scroll clipping.
                    let segments = retained.split_segment_ranges(content_scissor, cell_w, cell_h);
                    self.stats.note_widget_segments(segments.len());

                    // Retained runs answer for themselves through the run diff.
                    frame_signature_record(false);
                    for (seg_scissor, seg_range) in &segments {
                        set_damage_scissor(&enc, mtl_scissor(*seg_scissor));
                        metal_prep_time += self.draw_widget_run_cached_segment(
                            &enc,
                            *seg_scissor,
                            seg_range.clone(),
                            &retained,
                            &tile.frame.dirty_widget_ids,
                            &atlas_texture,
                            cell_w,
                            cell_h,
                            vp_w,
                            vp_h,
                            &mut image_load_budget,
                            render_time_seconds,
                        );
                    }
                    frame_signature_record(true);
                    // Restore tile scissor after segments
                    set_damage_scissor(&enc, mtl_scissor(content_scissor));

                    // ── Overlay collection (dropdown menus, etc.) ───────────
                    // Defer drawing until after global passes such as patch
                    // cables so overlays remain the topmost widget layer.
                    if !overlay_prims.is_empty() {
                        // Overlay primitives are already in post-scroll tile-local
                        // coordinates; only the tile origin offset still needs to
                        // be applied before drawing.
                        let overlay_col_off = content_col;
                        let overlay_row_off = content_row;
                        let offset_overlay: Vec<_> = overlay_prims
                            .into_iter()
                            .map(|p| {
                                offset_primitive(
                                    p,
                                    overlay_col_off,
                                    overlay_row_off,
                                    cell_w,
                                    cell_h,
                                    vp_w,
                                    vp_h,
                                )
                            })
                            .collect();
                        global_overlay_prims.extend(offset_overlay);
                    }
                    self.retained_tile_primitives.insert(tile.tile_id, retained);
                }

                if let Some(overlay) = tile.inspect_overlay {
                    set_damage_scissor(&enc, mtl_scissor(content_scissor));
                    let text_scroll = tile.frame.text_scroll_top as f32;
                    let overlay_x = (content_col + overlay.rect.col
                        - tile.frame.widget_layout_scroll_left)
                        * cell_w;
                    let overlay_y = (content_row + overlay.rect.row
                        - text_scroll
                        - tile.frame.widget_scroll_top)
                        * cell_h;
                    let overlay_w = overlay.rect.width * cell_w;
                    let overlay_h = overlay.rect.height * cell_h;
                    if overlay_w > 0.0 && overlay_h > 0.0 {
                        let modal_overlay_active = crate::widget_render::topmost_overlay()
                            .is_some_and(|entry| {
                                entry.kind == crate::widget_render::OverlayKind::Modal
                            });
                        if modal_overlay_active {
                            // Inspect hit-testing is modal-rooted while a
                            // modal is open, so the highlight belongs above
                            // the panel, unscissored by the tile.
                            deferred_inspect_overlay = Some((
                                overlay_x,
                                overlay_y,
                                overlay_w,
                                overlay_h,
                                overlay.fill,
                                overlay.border,
                            ));
                        } else {
                            let mut inspect_verts = Vec::new();
                            push_rect_px(
                                &mut inspect_verts,
                                overlay_x,
                                overlay_y,
                                overlay_w,
                                overlay_h,
                                overlay.fill,
                                vp_w,
                                vp_h,
                            );
                            push_rounded_rect_border_px(
                                &mut inspect_verts,
                                overlay_x,
                                overlay_y,
                                overlay_w,
                                overlay_h,
                                1.5,
                                3.0,
                                overlay.border,
                                vp_w,
                                vp_h,
                            );
                            draw_vertices(
                                &enc,
                                &self.device,
                                &mut self.upload_arena,
                                &mut self.stats,
                                &pipeline,
                                &atlas_texture,
                                &inspect_verts,
                            );
                        }
                    }
                }

                // ── Per-tile status bar (drawn ON TOP of widgets with full-tile scissor)
                if tile.show_status {
                    let status_left_px = content_left_px;
                    let status_right_px = content_right_px;
                    let status_top_px = (tile_top_px + tile_height_px - border_inset_px - cell_h)
                        .max(content_top_px);
                    let status_bottom_px =
                        (tile_top_px + tile_height_px - border_inset_px).max(status_top_px);
                    set_damage_scissor(&enc, MTLScissorRect {
                        x: status_left_px.floor().max(0.0) as usize,
                        y: status_top_px.floor().max(0.0) as usize,
                        width: (status_right_px.ceil() - status_left_px.floor()).max(0.0) as usize,
                        height: (status_bottom_px.ceil() - status_top_px.floor()).max(0.0) as usize,
                    });
                    let mut status_verts = Vec::new();
                    let status_col = status_left_px / cell_w;
                    let status_row = status_top_px / cell_h;
                    let status_width_px = (status_right_px - status_left_px).max(0.0);
                    let status_bg = to_rgba(theme::STATUS_BG());
                    let sx0 = ndc_x(status_left_px);
                    let sx1 = ndc_x(status_right_px);
                    let sy0 = ndc_y(status_top_px);
                    let sy1 = ndc_y(status_bottom_px);
                    let sb = |px, py| Vertex {
                        position: [px, py],
                        uv: [0.0, 0.0],
                        fg: status_bg,
                        bg: status_bg,
                    };
                    status_verts.extend_from_slice(&[
                        sb(sx0, sy0),
                        sb(sx0, sy1),
                        sb(sx1, sy0),
                        sb(sx1, sy0),
                        sb(sx0, sy1),
                        sb(sx1, sy1),
                    ]);
                    for (i, cell) in tile.frame.status_cells.iter().enumerate() {
                        let ch_col = status_col + i as f32;
                        if (ch_col + 1.0) * cell_w > status_right_px {
                            continue;
                        }
                        let fg = to_rgba(cell.style.fg);
                        let bg = to_rgba(cell.style.bg.unwrap_or(theme::STATUS_BG()));
                        let ch = cell.ch;
                        if ch == ' ' {
                            continue;
                        }
                        {
                            let atlas = self.atlas.as_mut().ok_or(BackendError::MetalError)?;
                            rasterize_char(
                                atlas,
                                ch,
                                (ch_col, status_row),
                                &CharCtx {
                                    cell_w,
                                    cell_h,
                                    vp_w,
                                    vp_h,
                                    fg,
                                    bg,
                                },
                                &mut status_verts,
                            );
                        }
                    }
                    // Draw the edge lines AFTER cell backgrounds so they render on top
                    push_horizontal_rule(
                        &mut status_verts,
                        status_left_px,
                        status_top_px,
                        status_width_px,
                        1.0,
                        theme::STATUS_EDGE(),
                        vp_w,
                        vp_h,
                    );
                    push_horizontal_rule(
                        &mut status_verts,
                        status_left_px,
                        status_bottom_px - 1.0,
                        status_width_px,
                        1.0,
                        theme::STATUS_EDGE(),
                        vp_w,
                        vp_h,
                    );
                    draw_vertices(
                        &enc,
                        &self.device,
                        &mut self.upload_arena,
                        &mut self.stats,
                        &pipeline,
                        &atlas_texture,
                        &status_verts,
                    );
                }

                // ── Rounded corner caps (content scissor is rectangular) ─────
                if let (Some(tile_chrome_pipeline), Some(instance)) = (
                    tile_chrome_pipeline.as_ref(),
                    crate::ui::gpu_scene::tile_corner_cap_instance_px(
                        frame_left_px,
                        frame_top_px,
                        frame_width_px,
                        frame_height_px,
                        widget_render::ui_design_px(tile.border_radius_px),
                        border_inset_px,
                        theme::BG(),
                        tile_bg,
                        vp_w,
                        vp_h,
                    ),
                ) {
                    set_damage_scissor(&enc, mtl_scissor(tile_scissor));
                    draw_widget_instances(
                        &enc,
                        &self.device,
                        &mut self.upload_arena,
                        &mut self.stats,
                        tile_chrome_pipeline,
                        std::slice::from_ref(&instance),
                    );
                }

                // ── Thin pixel borders (drawn AFTER content, on top) ─────────
                if has_multiple_tiles && tile.show_border {
                    set_damage_scissor(&enc, mtl_scissor(tile_scissor));
                    let border_color = if tile.is_active {
                        theme::BORDER_ACTIVE()
                    } else {
                        theme::BORDER_INACTIVE()
                    };
                    if let (Some(tile_chrome_pipeline), Some(mut instance)) = (
                        tile_chrome_pipeline.as_ref(),
                        tile_chrome_instance_px(
                            frame_left_px,
                            frame_top_px,
                            frame_width_px,
                            frame_height_px,
                            widget_render::ui_design_px(tile.border_radius_px),
                            widget_render::ui_design_px(tile.border_width_px),
                            Color::rgba(0.0, 0.0, 0.0, 0.0),
                            border_color,
                            vp_w,
                            vp_h,
                        ),
                    ) {
                        crate::ui::gpu_scene::set_tile_border_rim(&mut instance, tile.is_active);
                        draw_widget_instances(
                            &enc,
                            &self.device,
                            &mut self.upload_arena,
                            &mut self.stats,
                            tile_chrome_pipeline,
                            std::slice::from_ref(&instance),
                        );
                    } else {
                        let mut bverts = Vec::new();
                        push_rounded_rect_border_px(
                            &mut bverts,
                            frame_left_px,
                            frame_top_px,
                            frame_width_px,
                            frame_height_px,
                            widget_render::ui_design_px(tile.border_width_px),
                            widget_render::ui_design_px(tile.border_radius_px),
                            border_color,
                            vp_w,
                            vp_h,
                        );
                        draw_vertices(
                            &enc,
                            &self.device,
                            &mut self.upload_arena,
                            &mut self.stats,
                            &pipeline,
                            &atlas_texture,
                            &bverts,
                        );
                    }
                }

                // ── A docked band rounds to its host's corners ───────────────
                // The band draws after its host, over the host's corner caps
                // and border: repaint both, clipped to the band.
                if let (Some(host), Some(tile_chrome_pipeline)) =
                    (tile.host_chrome.as_ref(), tile_chrome_pipeline.as_ref())
                {
                    let host_left_px = host.body_rect.col * cell_w;
                    let host_top_px = host.body_rect.row * cell_h;
                    let host_width_px = host.body_rect.width * cell_w;
                    let host_height_px = host.body_rect.height * cell_h;
                    let host_radius_px = widget_render::ui_design_px(host.border_radius_px);
                    let host_inset_px = if host.show_border {
                        widget_render::ui_design_px(host.border_width_px)
                            .max(0.0)
                            .min(host_width_px * 0.5)
                            .min(host_height_px * 0.5)
                    } else {
                        0.0
                    };
                    let host_bg = host
                        .background_color_name
                        .as_deref()
                        .and_then(theme::named_color)
                        .or(host.background_color)
                        .unwrap_or(theme::BG());
                    set_damage_scissor(&enc, mtl_scissor(tile_scissor));
                    if let Some(cap) = crate::ui::gpu_scene::tile_corner_cap_instance_px(
                        host_left_px,
                        host_top_px,
                        host_width_px,
                        host_height_px,
                        host_radius_px,
                        host_inset_px,
                        theme::BG(),
                        host_bg,
                        vp_w,
                        vp_h,
                    ) {
                        draw_widget_instances(
                            &enc,
                            &self.device,
                            &mut self.upload_arena,
                            &mut self.stats,
                            tile_chrome_pipeline,
                            std::slice::from_ref(&cap),
                        );
                        if has_multiple_tiles && host.show_border {
                            let border_color = if host.is_active {
                                theme::BORDER_ACTIVE()
                            } else {
                                theme::BORDER_INACTIVE()
                            };
                            if let Some(mut border) = tile_chrome_instance_px(
                                host_left_px,
                                host_top_px,
                                host_width_px,
                                host_height_px,
                                host_radius_px,
                                widget_render::ui_design_px(host.border_width_px),
                                Color::rgba(0.0, 0.0, 0.0, 0.0),
                                border_color,
                                vp_w,
                                vp_h,
                            ) {
                                crate::ui::gpu_scene::set_tile_border_rim(
                                    &mut border,
                                    host.is_active,
                                );
                                draw_widget_instances(
                                    &enc,
                                    &self.device,
                                    &mut self.upload_arena,
                                    &mut self.stats,
                                    tile_chrome_pipeline,
                                    std::slice::from_ref(&border),
                                );
                            }
                        }
                    }
                }
            }

            let mut tab_overlays = Vec::new();
            let mut tab_instances = Vec::new();
            let mut tab_icon_glyphs = Vec::new();
            let mut tab_text_prims = Vec::new();
            set_damage_scissor(&enc, MTLScissorRect {
                x: 0,
                y: 0,
                width: vp_w.max(0.0).ceil() as usize,
                height: vp_h.max(0.0).ceil() as usize,
            });
            // A dragged tile's tab rides along as a lone strip without its track.
            let ghost_strip = tiled.tile_drag_ghost.as_ref().map(|g| (usize::MAX - 1, std::slice::from_ref(g), false));
            for (strip_tile_id, strip_tabs, strip_trough) in tiled
                .tiles
                .iter()
                .map(|tile| (tile.tile_id as usize, tile.tabs.as_slice(), true))
                .chain(ghost_strip)
            {
                if strip_tabs.is_empty() {
                    continue;
                }
                let Some(first_tab) = strip_tabs.first() else {
                    continue;
                };
                let Some(last_tab) = strip_tabs.last() else {
                    continue;
                };
                let group_left = first_tab.rect.col;
                let group_top = first_tab.rect.row;
                let group_right = last_tab.rect.col + last_tab.rect.width;
                let group_width = (group_right - group_left).max(0.0);
                let group_height = first_tab.rect.height;
                let group_height_px = group_height * cell_h;
                let group_inset_y = 0.0;
                let group_visual_top = group_top + group_inset_y / cell_h.max(1.0);
                let group_visual_height_px = (group_height_px - group_inset_y * 2.0).max(1.0);
                let group_visual_height = group_visual_height_px / cell_h.max(1.0);
                let group_bg = theme::BUFFER_TAB_BAR_BG();
                let selected_tab_bg = theme::BUFFER_TAB_SELECTED_BG();
                if strip_trough {
                push_tile_tab_instance_cells(
                    &mut tab_instances,
                    group_left,
                    group_visual_top,
                    group_width,
                    group_visual_height,
                    group_bg,
                    Color::rgba(0.0, 0.0, 0.0, 0.0),
                    crate::ui::gpu_scene::TILE_TAB_TROUGH_LIGHT,
                    crate::ui::gpu_scene::TILE_TAB_TROUGH_SHADOW,
                    0.0,
                    0.95,
                    cell_w,
                    cell_h,
                    vp_w,
                    vp_h,
                );
                }
                crate::ui::gpu_scene::push_tile_tab_overlays(
                    &mut tab_overlays,
                    strip_tabs,
                    WidgetViewport::window(cell_w, cell_h, vp_w, vp_h, self.time_seconds()),
                );
                for tab in strip_tabs {
                    if tab.selected {
                        // The gap between the selected pill and the track around it.
                        let selected_inset_px = crate::ui::gpu_scene::tile_tab_selected_inset_px(cell_h);
                        let selected_x = tab.rect.col + selected_inset_px / cell_w.max(1.0);
                        let selected_y = group_visual_top + selected_inset_px / cell_h.max(1.0);
                        let selected_w =
                            (tab.rect.width - selected_inset_px * 2.0 / cell_w.max(1.0)).max(0.1);
                        let selected_h = (group_visual_height
                            - selected_inset_px * 2.0 / cell_h.max(1.0))
                        .max(0.1);
                        push_tile_tab_instance_cells(
                            &mut tab_instances,
                            selected_x,
                            selected_y,
                            selected_w,
                            selected_h,
                            selected_tab_bg,
                            theme::BUFFER_TAB_SELECTED_BORDER(),
                            theme::BUFFER_TAB_SELECTED_HIGHLIGHT(),
                            theme::BUFFER_TAB_SELECTED_SHADOW(),
                            1.0,
                            0.95,
                            cell_w,
                            cell_h,
                            vp_w,
                            vp_h,
                        );
                    }
                    if let Some(glyph) = crate::ui::gpu_scene::push_tile_tab_icon(
                            &mut tab_instances,
                            tab.icon.as_deref(),
                            tab.icon_fill,
                            None,
                            tab.icon_slot,
                            strip_tile_id,
                            tab.index,
                            WidgetViewport::window(cell_w, cell_h, vp_w, vp_h, self.time_seconds()),
                        )
&& let Some(widget) = tab.icon.as_deref()
{
tab_icon_glyphs.push((widget, glyph));
                    }
                    let fg = crate::ui::gpu_scene::tile_tab_label_fg(tab);
                    let label_prim = widget_render::GpuPrimitive::ProportionalText(
                        widget_render::GpuProportionalTextPrimitive {
                            row: tab.label_rect.row + (tab.label_rect.height - 1.0) * 0.5,
                            col: tab.label_rect.col,
                            align_width: tab.label_rect.width.max(0.0),
                            h_align: 0.0,
                            text: tab.label.clone(),
                            font_size: 12.0,
                            scale: 1.0,
                            fg,
                            bg: if tab.selected {
                                selected_tab_bg
                            } else {
                                group_bg
                            },
                            face: TextFace::Regular,
                            // A label too long for its tab fades out at the edge.
                            fade_width: tab.label_rect.width.max(0.0),
                        },
                    );
                    tab_text_prims.push(label_prim);
                    if tab.close_visible
                        && let Some(close_rect) = tab.close_rect
                    {
                        tab_text_prims.push(widget_render::GpuPrimitive::ProportionalText(
                            widget_render::GpuProportionalTextPrimitive {
                                row: close_rect.row + (close_rect.height - 1.0) * 0.5 - 0.08,
                                col: close_rect.col,
                                align_width: close_rect.width.max(0.0),
                                h_align: 0.5,
                                text: "×".to_string(),
                                font_size: 16.0,
                                scale: 1.0,
                                fg,
                                bg: if tab.selected {
                                    selected_tab_bg
                                } else {
                                    group_bg
                                },
                                face: TextFace::Regular,
                                fade_width: 0.0,
                            },
                        ));
                    }
                }
            }
            // The drop preview of a tile dragged by its header.
            if let (Some(preview), Some(tab_pipeline)) =
                (tiled.tile_drop_preview, self.widget_pipelines.get("tile-tab"))
            {
                let mut preview_instances = Vec::new();
                crate::ui::gpu_scene::push_tile_drop_preview(
                    &mut preview_instances,
                    preview,
                    WidgetViewport::window(cell_w, cell_h, vp_w, vp_h, self.time_seconds()),
                );
                draw_widget_instances(
                    &enc,
                    &self.device,
                    &mut self.upload_arena,
                    &mut self.stats,
                    tab_pipeline,
                    preview_instances.as_slice(),
                );
            }
            if let Some(tab_pipeline) = self
                .widget_pipelines
                .get("tile-tab")
                .or_else(|| self.widget_pipelines.get("box"))
            {
                draw_widget_instances(
                    &enc,
                    &self.device,
                    &mut self.upload_arena,
                    &mut self.stats,
                    tab_pipeline,
                    tab_instances.as_slice(),
                );
            }
            for (widget, glyph) in &tab_icon_glyphs {
                if let Some(pipeline) = self.ensure_widget_pipeline(*widget) {
                    draw_widget_instances(
                        &enc,
                        &self.device,
                        &mut self.upload_arena,
                        &mut self.stats,
                        &pipeline,
                        std::slice::from_ref(glyph),
                    );
                }
            }
            if let (Some(prop_atlas), Some(prop_pipe)) =
                (self.prop_atlas.as_mut(), self.prop_pipeline.as_ref())
            {
                let prop_verts = build_proportional_text_quads_cached(
                    &tab_text_prims,
                    prop_atlas,
                    &mut self.prop_text_layout_cache,
                    &mut self.stats,
                    cell_w,
                    cell_h,
                    vp_w,
                    vp_h,
                );
                let prop_tex = prop_atlas.texture.clone();
                draw_vertices(
                    &enc,
                    &self.device,
                    &mut self.upload_arena,
                    &mut self.stats,
                    prop_pipe,
                    &prop_tex,
                    &prop_verts,
                );
            }
            // Separators go over the tab text.
            if let Some(tab_pipeline) = self.widget_pipelines.get("tile-tab")
                && !tab_overlays.is_empty()
            {
                draw_widget_instances(
                    &enc,
                    &self.device,
                    &mut self.upload_arena,
                    &mut self.stats,
                    tab_pipeline,
                    tab_overlays.as_slice(),
                );
            }

            // ── Global patch cables (no tile scissor) ───────────────────────
            // These are collected from visible mod-port widget rects and drawn
            // after tiles so cables can cross channel strips and tile bounds.
            if !mod_patch_ports.is_empty() {
                set_damage_scissor(&enc, MTLScissorRect {
                    x: 0,
                    y: 0,
                    width: vp_w as usize,
                    height: vp_h as usize,
                });
                if let Some(cable_pipeline) = self.patch_cable_pipeline.clone() {
                    let cursor_px = (self.cursor_pos.0 * cell_w, self.cursor_pos.1 * cell_h);
                    let cables = build_mod_patch_cables(&mod_patch_ports, vp_w, vp_h, cursor_px);
                    draw_patch_cable_instances(
                        &enc,
                        &self.device,
                        &mut self.upload_arena,
                        &mut self.stats,
                        &cable_pipeline,
                        &cables,
                    );
                    let highlight =
                        build_mod_patch_drag_highlight(&mod_patch_ports, cursor_px, vp_w, vp_h);
                    if let Some((highlight_verts, highlight_clip)) = highlight
                        && !highlight_verts.is_empty()
                    {
                        set_damage_scissor(&enc, mtl_scissor(highlight_clip));
                        draw_vertices(
                            &enc,
                            &self.device,
                            &mut self.upload_arena,
                            &mut self.stats,
                            &pipeline,
                            &atlas_texture,
                            &highlight_verts,
                        );
                    }
                }
            }

            // The command palette rides the same pass, after every tile's
            // overlays, so it sits on top of open dropdowns and modals too.
            if let Some(palette) = &tiled.palette {
                global_overlay_prims.extend(widget_render::command_palette::primitives(
                    palette,
                    WidgetViewport::window(cell_w, cell_h, vp_w, vp_h, render_time_seconds),
                ));
            } else {
                // Closed: nothing on screen for pointer input to hit.
                widget_render::command_palette::clear_hit_map();
            }

            // ── Global overlay pass (dropdown menus, etc.) ──────────────────
            // Drawn after tiles and patch cables so open dropdowns always sit
            // above interactive wiring and tile chrome.
            if !global_overlay_prims.is_empty() {
                // Draw overlay content with the same ordered, clip-segmented
                // path as tile scenes so PushClipRect/PopClipRect emitted by
                // overlay subtrees (modal panels, scroll regions inside them)
                // are honored. Each segment's scissor derives from the full
                // viewport, which is what lets overlays escape tile bounds.
                let overlay_scissor = full_viewport_scissor(vp_w, vp_h);
                let segments = split_prim_segment_ranges(
                    &global_overlay_prims,
                    overlay_scissor,
                    cell_w,
                    cell_h,
                );
                for (seg_scissor, seg_range) in &segments {
                    set_damage_scissor(&enc, mtl_scissor(*seg_scissor));
                    self.draw_dynamic_segment_all(
                        &enc,
                        *seg_scissor,
                        &global_overlay_prims[seg_range.clone()],
                        &atlas_texture,
                        cell_w,
                        cell_h,
                        vp_w,
                        vp_h,
                        &mut image_load_budget,
                        render_time_seconds,
                    );
                }
                set_damage_scissor(&enc, mtl_scissor(overlay_scissor));
            }

            // ── Deferred inspect highlight (modal-hosted hover) ─────────────
            // Drawn after the overlay pass so it sits on top of the modal
            // panel, with a full-viewport scissor so the panel's overhang
            // beyond its tile is highlighted too.
            if let Some((overlay_x, overlay_y, overlay_w, overlay_h, fill, border)) =
                deferred_inspect_overlay
            {
                set_damage_scissor(&enc, MTLScissorRect {
                    x: 0,
                    y: 0,
                    width: vp_w as usize,
                    height: vp_h as usize,
                });
                let mut inspect_verts = Vec::new();
                push_rect_px(
                    &mut inspect_verts,
                    overlay_x,
                    overlay_y,
                    overlay_w,
                    overlay_h,
                    fill,
                    vp_w,
                    vp_h,
                );
                push_rounded_rect_border_px(
                    &mut inspect_verts,
                    overlay_x,
                    overlay_y,
                    overlay_w,
                    overlay_h,
                    1.5,
                    3.0,
                    border,
                    vp_w,
                    vp_h,
                );
                draw_vertices(
                    &enc,
                    &self.device,
                    &mut self.upload_arena,
                    &mut self.stats,
                    &pipeline,
                    &atlas_texture,
                    &inspect_verts,
                );
            }

            // ── Completion popup (no scissor — drawn on top of everything) ───
            if let Some(comp) = &tiled.completion {
                // Reset scissor to full viewport
                {
                    set_damage_scissor(&enc, MTLScissorRect {
                        x: 0,
                        y: 0,
                        width: vp_w as usize,
                        height: vp_h as usize,
                    });
                }
                if let Some(tile) = tiled.tiles.iter().find(|t| t.is_active) {
                    let col_off = tile.body_rect.col.round() as usize;
                    let row_off = tile.body_rect.row.round() as usize;
                    let sel_bg = theme::COMP_SELECTED_BG();
                    // The popup lives on its own, smaller cell grid: buffer text
                    // is already drawn at `text_cell_*_scale`, so chrome sized to
                    // the raw terminal cell towers over the code it completes.
                    let pop_cell_w = (cell_w
                        * comp.text_cell_width_scale.max(0.001)
                        * AUTOCOMPLETE_TEXT_CELL_SCALE)
                        .max(1.0);
                    let pop_cell_h = (cell_h
                        * comp.text_cell_height_scale.max(0.001)
                        * AUTOCOMPLETE_TEXT_CELL_SCALE)
                        .max(1.0);
                    // Anchor in pixels first — the cursor's text row is a
                    // fractional number of layout cells, and truncating it to a
                    // whole cell was what let the panel ride up over the cursor.
                    let anchor_x_px = (col_off as f32
                        + comp.anchor.1 as f32 * comp.text_cell_width_scale)
                        * cell_w;
                    let anchor_top_px = (row_off as f32
                        + comp.anchor.0 as f32 * comp.text_cell_height_scale)
                        * cell_h;
                    let anchor_bottom_px =
                        anchor_top_px + cell_h * comp.text_cell_height_scale.max(0.001);
                    let popup_col = (anchor_x_px / pop_cell_w).floor().max(0.0) as usize;
                    let anchor_row = (anchor_top_px / pop_cell_h).floor().max(0.0) as usize;
                    let popup_row = ((anchor_bottom_px + AUTOCOMPLETE_ANCHOR_GAP_PX) / pop_cell_h)
                        .ceil()
                        .max(0.0) as usize;
                    let total_cols = (vp_w / pop_cell_w).floor().max(1.0) as usize;
                    let total_rows = (vp_h / pop_cell_h).floor().max(1.0) as usize;
                    let label_w = comp
                        .entries
                        .iter()
                        .map(|e| e.label.len())
                        .max()
                        .unwrap_or(0)
                        .max(12)
                        .min(34);
                    let panel_columns = completion_panel_columns(
                        popup_col,
                        total_cols,
                        label_w,
                        comp.doc.is_some(),
                    );
                    let popup_col = panel_columns.popup_col;
                    let pane_w = panel_columns.pane_width;
                    let show_doc = panel_columns.show_doc;
                    let doc_gap = usize::from(show_doc);
                    let doc_col = popup_col + pane_w + doc_gap;
                    let doc_pad_x = 3usize;
                    let doc_pad_top = 1usize;
                    let doc_text_w = pane_w.saturating_sub(doc_pad_x * 2);
                    let doc_body = comp
                        .doc
                        .as_ref()
                        .map(|(_, body)| wrap_completion_doc_lines(body, doc_text_w));
                    let doc_content_h = if show_doc {
                        doc_pad_top + 3 + doc_body.as_ref().map(|body| body.len()).unwrap_or(0)
                    } else {
                        0
                    };
                    let row_step = 1usize;
                    let list_pad_top = 1usize;
                    let list_visible_h = list_pad_top + comp.entries.len() * row_step;
                    let desired_h = list_visible_h.max(8).max(doc_content_h).min(16);
                    let rows_below = total_rows.saturating_sub(popup_row + 1);
                    let panel_h = desired_h.min(rows_below.max(1));
                    let panel_row = if panel_h < desired_h && anchor_row > desired_h {
                        anchor_row.saturating_sub(desired_h)
                    } else {
                        popup_row
                    };
                    let mut popup_verts = Vec::new();
                    let panel_bg = theme::COMP_UNSELECTED_BG();
                    let panel_border = theme::COMP_BORDER();
                    let muted_fg = to_rgba(theme::COMP_CATEGORY_FG());
                    let doc_bg = theme::COMP_DOC_BG();
                    let doc_border = theme::COMP_DOC_BORDER();
                    let mut rounded = Vec::new();
                    push_rounded_instance_cells(
                        &mut rounded,
                        popup_col as f32,
                        panel_row as f32,
                        pane_w as f32,
                        panel_h as f32,
                        panel_bg,
                        AUTOCOMPLETE_PANEL_CORNER_RADIUS_PX,
                        pop_cell_w,
                        pop_cell_h,
                        vp_w,
                        vp_h,
                    );
                    if show_doc {
                        push_rounded_instance_cells(
                            &mut rounded,
                            doc_col as f32,
                            panel_row as f32,
                            pane_w as f32,
                            panel_h as f32,
                            doc_bg,
                            AUTOCOMPLETE_PANEL_CORNER_RADIUS_PX,
                            pop_cell_w,
                            pop_cell_h,
                            vp_w,
                            vp_h,
                        );
                    }
                    if let Some(wpipe) = self.widget_pipelines.get("dropdown") {
                        draw_widget_instances(
                            &enc,
                            &self.device,
                            &mut self.upload_arena,
                            &mut self.stats,
                            wpipe,
                            rounded.as_slice(),
                        );
                    }
                    push_rounded_rect_border_px(
                        &mut popup_verts,
                        popup_col as f32 * pop_cell_w,
                        panel_row as f32 * pop_cell_h,
                        pane_w as f32 * pop_cell_w,
                        panel_h as f32 * pop_cell_h,
                        AUTOCOMPLETE_PANEL_BORDER_WIDTH_PX,
                        AUTOCOMPLETE_PANEL_CORNER_RADIUS_PX,
                        panel_border,
                        vp_w,
                        vp_h,
                    );
                    if show_doc {
                        push_rounded_rect_border_px(
                            &mut popup_verts,
                            doc_col as f32 * pop_cell_w,
                            panel_row as f32 * pop_cell_h,
                            pane_w as f32 * pop_cell_w,
                            panel_h as f32 * pop_cell_h,
                            AUTOCOMPLETE_PANEL_BORDER_WIDTH_PX,
                            AUTOCOMPLETE_PANEL_CORNER_RADIUS_PX,
                            doc_border,
                            vp_w,
                            vp_h,
                        );
                    }
                    for (i, entry) in comp.entries.iter().enumerate() {
                        let row = panel_row + list_pad_top + i * row_step;
                        if row >= panel_row + panel_h {
                            break;
                        }
                        let mut selected = Vec::new();
                        push_rounded_instance_cells(
                            &mut selected,
                            popup_col as f32 + 1.0,
                            row as f32 - 0.15,
                            pane_w.saturating_sub(2) as f32,
                            1.18,
                            sel_bg,
                            AUTOCOMPLETE_ROW_CORNER_RADIUS_PX,
                            pop_cell_w,
                            pop_cell_h,
                            vp_w,
                            vp_h,
                        );
                        if entry.selected
                            && let Some(wpipe) = self.widget_pipelines.get("dropdown")
                        {
                            draw_widget_instances(
                                &enc,
                                &self.device,
                                &mut self.upload_arena,
                                &mut self.stats,
                                wpipe,
                                selected.as_slice(),
                            );
                        }
                        let atlas = self.atlas.as_mut().ok_or(BackendError::MetalError)?;
                        let entry_fg = if entry.selected {
                            to_rgba(theme::COMP_SELECTED_FG())
                        } else {
                            to_rgba(theme::COMP_FG())
                        };
                        let entry_bg = if entry.selected {
                            to_rgba(sel_bg)
                        } else {
                            to_rgba(panel_bg)
                        };
                        push_text_cells(
                            &mut popup_verts,
                            atlas,
                            &entry.label,
                            popup_col + 3,
                            row,
                            pane_w.saturating_sub(6),
                            entry_fg,
                            entry_bg,
                            pop_cell_w,
                            pop_cell_h,
                            vp_w,
                            vp_h,
                        );
                        if let Some(category) = &entry.category {
                            let category_width = category.chars().count();
                            let content_width = pane_w.saturating_sub(6);
                            if entry.label.chars().count() + category_width + 2 <= content_width {
                                push_text_cells(
                                    &mut popup_verts,
                                    atlas,
                                    category,
                                    popup_col + pane_w - 3 - category_width,
                                    row,
                                    category_width,
                                    to_rgba(theme::COMP_CATEGORY_FG()),
                                    entry_bg,
                                    pop_cell_w,
                                    pop_cell_h,
                                    vp_w,
                                    vp_h,
                                );
                            }
                        }
                    }
                    if show_doc {
                        if let Some((title, _)) = &comp.doc {
                            let title_fg = to_rgba(theme::COMP_DOC_TITLE_FG());
                            let doc_fg = to_rgba(theme::COMP_DOC_FG());
                            let doc_bg_rgba = to_rgba(doc_bg);
                            let atlas = self.atlas.as_mut().ok_or(BackendError::MetalError)?;
                            push_text_cells(
                                &mut popup_verts,
                                atlas,
                                title,
                                doc_col + doc_pad_x,
                                panel_row + doc_pad_top,
                                doc_text_w,
                                title_fg,
                                doc_bg_rgba,
                                pop_cell_w,
                                pop_cell_h,
                                vp_w,
                                vp_h,
                            );
                            push_rect_px(
                                &mut popup_verts,
                                (doc_col + doc_pad_x) as f32 * pop_cell_w,
                                (panel_row + doc_pad_top + 2) as f32 * pop_cell_h - 2.0,
                                doc_text_w as f32 * pop_cell_w,
                                1.0,
                                doc_border,
                                vp_w,
                                vp_h,
                            );
                            if let Some(lines) = &doc_body {
                                for (li, line) in lines.iter().enumerate() {
                                    let row = panel_row + doc_pad_top + 3 + li;
                                    if row >= panel_row + panel_h {
                                        break;
                                    }
                                    push_text_cells(
                                        &mut popup_verts,
                                        atlas,
                                        line,
                                        doc_col + doc_pad_x,
                                        row,
                                        doc_text_w,
                                        doc_fg,
                                        doc_bg_rgba,
                                        pop_cell_w,
                                        pop_cell_h,
                                        vp_w,
                                        vp_h,
                                    );
                                }
                            }
                            if doc_content_h == 0 {
                                push_text_cells(
                                    &mut popup_verts,
                                    atlas,
                                    "No documentation.",
                                    doc_col + doc_pad_x,
                                    panel_row + doc_pad_top + 3,
                                    doc_text_w,
                                    muted_fg,
                                    doc_bg_rgba,
                                    pop_cell_w,
                                    pop_cell_h,
                                    vp_w,
                                    vp_h,
                                );
                            }
                        }
                    }
                    draw_vertices(
                        &enc,
                        &self.device,
                        &mut self.upload_arena,
                        &mut self.stats,
                        &pipeline,
                        &atlas_texture,
                        &popup_verts,
                    );
                }
            }

            // ── Toast (bottom-right, above everything) ──────────────────────
            if let Some(toast) = &tiled.toast {
                let total_cols = (vp_w / cell_w).floor().max(1.0) as usize;
                let total_rows = (vp_h / cell_h).floor().max(1.0) as usize;
                if let Some(place) = toast_placement(toast, total_cols, total_rows) {
                    set_damage_scissor(&enc, MTLScissorRect {
                        x: 0,
                        y: 0,
                        width: vp_w as usize,
                        height: vp_h as usize,
                    });
                    let (bg, border, accent) = toast_colors(toast.kind);
                    let mut rounded = Vec::new();
                    for shape in toast_shadow_shapes(&place, cell_w, cell_h, 1.0) {
                        push_rounded_instance_cells(
                            &mut rounded,
                            shape.x / cell_w,
                            shape.y / cell_h,
                            shape.w / cell_w,
                            shape.h / cell_h,
                            shape.color,
                            shape.radius_px,
                            cell_w,
                            cell_h,
                            vp_w,
                            vp_h,
                        );
                    }
                    push_rounded_instance_cells(
                        &mut rounded,
                        place.panel_col,
                        place.panel_row,
                        place.panel_cols,
                        place.panel_rows,
                        bg,
                        TOAST_CORNER_RADIUS_PX,
                        cell_w,
                        cell_h,
                        vp_w,
                        vp_h,
                    );
                    for shape in toast_loading_shapes(
                        toast,
                        &place,
                        cell_w,
                        cell_h,
                        bg,
                        theme::TOAST_FG(),
                        accent,
                    ) {
                        push_rounded_instance_cells(
                            &mut rounded,
                            shape.x / cell_w,
                            shape.y / cell_h,
                            shape.w / cell_w,
                            shape.h / cell_h,
                            shape.color,
                            shape.radius_px,
                            cell_w,
                            cell_h,
                            vp_w,
                            vp_h,
                        );
                    }
                    if let Some(wpipe) = self.widget_pipelines.get("dropdown") {
                        draw_widget_instances(
                            &enc,
                            &self.device,
                            &mut self.upload_arena,
                            &mut self.stats,
                            wpipe,
                            rounded.as_slice(),
                        );
                    }
                    let mut toast_verts = Vec::new();
                    push_rounded_rect_border_px(
                        &mut toast_verts,
                        place.panel_col * cell_w,
                        place.panel_row * cell_h,
                        place.panel_cols * cell_w,
                        place.panel_rows * cell_h,
                        TOAST_BORDER_WIDTH_PX,
                        TOAST_CORNER_RADIUS_PX,
                        border,
                        vp_w,
                        vp_h,
                    );
                    let atlas = self.atlas.as_mut().ok_or(BackendError::MetalError)?;
                    let mut icon = [0u8; 4];
                    push_text_cells(
                        &mut toast_verts,
                        atlas,
                        toast.icon().encode_utf8(&mut icon),
                        place.icon_col,
                        place.text_row,
                        1,
                        to_rgba(accent),
                        to_rgba(bg),
                        cell_w,
                        cell_h,
                        vp_w,
                        vp_h,
                    );
                    push_text_cells(
                        &mut toast_verts,
                        atlas,
                        &toast.message,
                        place.text_col,
                        place.text_row,
                        place.text_max_cols,
                        to_rgba(theme::TOAST_FG()),
                        to_rgba(bg),
                        cell_w,
                        cell_h,
                        vp_w,
                        vp_h,
                    );
                    if let (Some(label), Some(col)) = (&toast.action_label, place.action_col) {
                        push_text_cells(
                            &mut toast_verts,
                            atlas,
                            label,
                            col,
                            place.text_row,
                            place.action_cols,
                            to_rgba(accent),
                            to_rgba(bg),
                            cell_w,
                            cell_h,
                            vp_w,
                            vp_h,
                        );
                    }
                    if let Some(col) = place.close_col {
                        push_text_cells(
                            &mut toast_verts,
                            atlas,
                            TOAST_CLOSE_GLYPH,
                            col,
                            place.text_row,
                            1,
                            to_rgba(theme::TOAST_FG()),
                            to_rgba(bg),
                            cell_w,
                            cell_h,
                            vp_w,
                            vp_h,
                        );
                    }
                    draw_vertices(
                        &enc,
                        &self.device,
                        &mut self.upload_arena,
                        &mut self.stats,
                        &pipeline,
                        &atlas_texture,
                        &toast_verts,
                    );
                }
            }

            self.upload_sdf_arrays();
            enc.endEncoding();
            drop(_damage_clip_guard);
            self.surfaces.evict_if_over_budget();
            let signature = frame_signature_end();
            // A partial frame kept everything outside its rectangles, which
            // holds only if nothing but retained runs changed.
            let stale = partial && (damage_rects.is_none() || signature != self.damage.signature);
            // A mask that could not be encoded left the pass half-loaded.
            let stale = stale || (damage_rects.is_some() && !partial);
            // Shader arrays are written in place: with no run redrawn, new
            // array data has no rectangle to land in.
            let arrays = widget_render::sdf_arrays::generation();
            let stale = stale || (partial && unchanged && arrays != self.damage.arrays);
            self.damage.arrays = arrays;
            self.damage.signature = signature;
            self.damage.valid = damage_enabled && !stale && !direct;
            let outcome = if stale { "stale: something outside the widget runs changed" }
                else if partial && unchanged { "unchanged (not drawn)" }
                else if partial { "partial" }
                else if damage_rects.is_some() { "full: every corner damaged" }
                else { damage_reason };
            *self.damage.outcomes.entry(outcome).or_default() += 1;
            if partial && !unchanged {
                *self.damage.outcomes.entry("partial: rectangles").or_default() += damage_rects.as_ref().map_or(0, Vec::len) as u64;
                let pixels: f32 = damage_rects.iter().flatten().map(|rect| (rect[2] - rect[0]) * (rect[3] - rect[1])).sum();
                *self.damage.outcomes.entry("partial: kilopixels").or_default() += (pixels / 1000.0) as u64;
            }
            if stale {
                self.damage.redrawn_frames += 1;
                self.damage.cooldown = DAMAGE_COOLDOWN_FRAMES;
                buffer_frame.submit();
                self.upload_arena.finish_frame(cmdbuf.clone());
                return Ok(TiledPass::Stale);
            }
            if partial {
                self.damage.partial_frames += 1;
                self.damage.frames_since_full += 1;
            } else {
                self.damage.full_frames += 1;
                self.damage.frames_since_full = 0;
                self.damage.cooldown = self.damage.cooldown.saturating_sub(1);
            }
            // Nothing changed: the window already shows this frame.
            let present = !(unchanged && target.is_none());
            if damage_enabled && present && !direct {
                if target.is_none() && drawable.is_none() { drawable = self.layer.nextDrawable(); }
                let shown = match (target, &drawable) {
                    (Some(target), _) => Some(target.texture.clone()),
                    (None, Some(drawable)) => Some(drawable.texture()),
                    (None, None) => None,
                };
                let Some(shown) = shown else {
                    // No drawable: the backing still holds this frame.
                    buffer_frame.submit();
                    self.upload_arena.finish_frame(cmdbuf.clone());
                    return Ok(TiledPass::Done((TiledRenderStatus::NotPresented, TiledCaptureTiming::default(), None)));
                };
                let blit = cmdbuf.blitCommandEncoder().ok_or(BackendError::MetalError)?;
                unsafe {
                    blit.copyFromTexture_sourceSlice_sourceLevel_sourceOrigin_sourceSize_toTexture_destinationSlice_destinationLevel_destinationOrigin(
                        &texture, 0, 0, MTLOrigin { x: 0, y: 0, z: 0 },
                        MTLSize { width: frame_w.min(shown.width()), height: frame_h.min(shown.height()), depth: 1 },
                        &shown, 0, 0, MTLOrigin { x: 0, y: 0, z: 0 },
                    );
                }
                blit.endEncoding();
            }
            if let Some(drawable) = &drawable {
                if let (Some(observer), Some(started)) = (&self.presentation_observer, presentation_started) {
                    observer.observe_metal_drawable(objc2::runtime::ProtocolObject::from_ref(&**drawable), started);
                }
                cmdbuf.presentDrawable(objc2::runtime::ProtocolObject::from_ref(&**drawable));
            }
            buffer_frame.submit();
            if target.is_none() && self.damage.pending.len() < 8 {
                self.damage.pending.push_back(cmdbuf.clone());
            }
            self.upload_arena.finish_frame(cmdbuf.clone());
            let storage_after = self.geometry_pool.stats();
            let storage_wait = storage_after.backpressure_wait_time - storage_before.backpressure_wait_time;
            let timing = TiledCaptureTiming {
                cpu_ms: started.map_or(Duration::ZERO, |started| started.elapsed()).saturating_sub(storage_wait).as_secs_f64() * 1000.0,
                scene_ms: widget_scene_build_time.as_secs_f64() * 1000.0,
                gpu_ms: 0.0,
                static_allocations: self.stats.widget_run_static_allocations - allocations_before,
                gpu_buffer_allocations: storage_after.allocations - storage_before.allocations,
                storage_reuses: storage_after.reuses - storage_before.reuses,
                geometry_upload_bytes: storage_after.uploaded_bytes - storage_before.uploaded_bytes,
                storage_spare_bytes: self.geometry_pool.spare_bytes(),
                storage_in_flight_frames: self.geometry_pool.in_flight_frames(),
                storage_wait_ms: storage_wait.as_secs_f64() * 1000.0,
                primitives: self.stats.widget_primitives - primitives_before,
                draw_commands: self.stats.draw_commands - draws_before,
                visited_nodes,
                rebuilt_nodes: scene_counts[0],
                reused_nodes: scene_counts[1],
                culled_nodes: scene_counts[2],
                reindexed_nodes: scene_counts[3],
                bounds_refreshed_nodes: scene_counts[4],
                paint_reasons,
                cache_hits: self.stats.widget_run_cache_hits - hits_before,
                cache_misses: self.stats.widget_run_cache_misses - misses_before,
                partial,
                damage_rects: damage_rects.as_ref().map_or(0, Vec::len),
            };
            self.stats
                .note_frame(0, 0, 0, widget_scene_build_time, metal_prep_time);
            Ok(TiledPass::Done((TiledRenderStatus::Presented, timing, Some(cmdbuf))))
        }
    }

    impl MetalBackend {
        /// Let AppKit own the loop for the application's lifetime. Native
        /// internal wakes do not run a host tick unless its deadline is due.
        /// Input translation is shared with the legacy polling entry point.
        pub fn run_host_loop(
            &mut self,
            mut host: impl FnMut(&mut Self, crate::ui::host_loop::HostLoopAction)
                -> Result<crate::ui::host_loop::HostLoopControl, Box<dyn std::error::Error>>,
        ) -> Result<(), Box<dyn std::error::Error>> {
            use crate::ui::host_loop::{HostLoopAction, HostLoopControl, HostSchedule};
            let mut event_loop = self.event_loop.take().ok_or("native event loop is not initialized")?;
            let mut schedule = HostSchedule::new(Instant::now());
            let mut dropped_paths = Vec::new();
            let mut dropped_position = None;
            let mut host_error = None;
            let mut exiting = false;
            let result = event_loop.run_on_demand(|event, target| {
                if exiting { return; }
                match event {
                    WEvent::UserEvent(()) => schedule.request_tick(),
                    event @ (WEvent::WindowEvent { .. } | WEvent::DeviceEvent { .. }) => {
                        if matches!(&event, WEvent::WindowEvent { .. }) || self.hidden_drag.is_some() {
                            schedule.request_tick();
                        }
                        self.handle_native_event(event, &mut dropped_paths, &mut dropped_position, &mut |backend| {
                            match host(backend, HostLoopAction::LiveResize) {
                                Ok(HostLoopControl::WaitUntil(deadline)) => schedule.set_deadline(deadline),
                                Ok(HostLoopControl::Exit) => exiting = true,
                                Err(error) => { host_error = Some(error); exiting = true; }
                            }
                        });
                    }
                    WEvent::AboutToWait => {
                        if !dropped_paths.is_empty() {
                            self.pending_file_drops.push_back((std::mem::take(&mut dropped_paths), dropped_position.take()));
                        }
                        if schedule.take_tick(Instant::now(), self.has_queued_host_input()) {
                            match host(self, HostLoopAction::Tick) {
                                Ok(HostLoopControl::WaitUntil(deadline)) => schedule.set_deadline(deadline),
                                Ok(HostLoopControl::Exit) => exiting = true,
                                Err(error) => { host_error = Some(error); exiting = true; }
                            }
                        }
                        target.set_control_flow(schedule.control_flow(self.has_queued_host_input()));
                    }
                    _ => {}
                }
                if exiting { target.exit(); }
            });
            self.event_loop = Some(event_loop);
            result?;
            if let Some(error) = host_error { return Err(error); }
            Ok(())
        }

        fn has_queued_host_input(&self) -> bool {
            self.close_requested || !self.pending_file_drops.is_empty() || !self.pending.is_empty()
                || self.pending_drag.is_some() || self.pending_move.is_some()
                || !self.pending_scroll.is_empty() || !self.pending_magnify.is_empty()
        }

        /// Drain already-translated input without entering or restarting AppKit.
        pub fn next_queued_backend_event(&mut self) -> Option<BackendEvent> {
            if std::mem::take(&mut self.close_requested) { return Some(BackendEvent::Quit); }
            if let Some((paths, position)) = self.pending_file_drops.pop_front() {
                return Some(BackendEvent::FileDrop(paths, position));
            }
            self.take_queued_terminal_event().map(BackendEvent::Terminal)
        }

        /// A thread-safe wake handle. Create it before entering the host loop;
        /// posting a user event requests a host tick without waiting for its
        /// next deadline. It also interrupts the legacy polling entry point.
        pub fn event_loop_waker(&self) -> Option<crate::ui::backend::EventLoopWaker> {
            self.event_loop.as_ref().map(|event_loop| {
                crate::ui::backend::EventLoopWaker::new(event_loop.create_proxy())
            })
        }

        /// Turn damage-limited redraw off or back on; `ESEQ_UI_DAMAGE=0`
        /// keeps it off.
        pub fn set_partial_redraw(&mut self, enabled: bool) {
            self.damage.enabled = enabled && std::env::var("ESEQ_UI_DAMAGE").as_deref() != Ok("0");
            self.damage.valid = false;
        }

        /// Cumulative frame counts by how each was drawn (partial, unchanged,
        /// or in full and why), for the live UI benchmark.
        pub fn redraw_outcomes(&self) -> Vec<(String, u64)> {
            self.damage.outcomes.iter().map(|(name, count)| (name.to_string(), *count)).collect()
        }

        pub fn set_presentation_observer(&mut self, observer: Option<crate::ui::presentation_timing::PresentationObserver>) {
            self.presentation_observer = observer;
        }

        pub fn presentation_window_state(&self) -> Option<crate::ui::presentation_timing::WindowPresentationState> {
            self.window.as_ref().map(|window| {
                let size = window.inner_size();
                crate::ui::presentation_timing::WindowPresentationState {
                    physical_size: [size.width, size.height], focused: window.has_focus(),
                    visible: window.is_visible(), occluded: self.window_occluded,
                }
            })
        }

        /// Like `poll_backend_event`, but invokes `redraw` to render a frame
        /// whenever the window is resized while the pump is blocked. During a
        /// macOS live resize AppKit runs a modal tracking loop inside
        /// `pump_events`, so the caller's outer render loop cannot run until
        /// the drag ends; without this callback the compositor stretches the
        /// last presented frame to the new layer bounds.
        pub fn poll_backend_event_with_redraw(
            &mut self,
            timeout: Duration,
            redraw: &mut dyn FnMut(&mut Self),
        ) -> Option<BackendEvent> {
            if std::mem::take(&mut self.close_requested) {
                self.backend_poll_profile.note_immediate();
                return Some(BackendEvent::Quit);
            }
            if let Some((paths, position)) = self.pending_file_drops.pop_front() {
                self.backend_poll_profile.note_immediate();
                return Some(BackendEvent::FileDrop(paths, position));
            }
            let terminal_event = self.poll_event_with_redraw(timeout, redraw);
            if std::mem::take(&mut self.close_requested) {
                Some(BackendEvent::Quit)
            } else {
                terminal_event.map(BackendEvent::Terminal)
            }
        }

        /// Current pointer position in precise cell coordinates, queried from
        /// AppKit rather than from tracked CursorMoved events. Needed at OS
        /// file-drop time, when no CursorMoved has fired since the drag began.
        fn pointer_cell_position(&self, cell_size: (f64, f64)) -> Option<(f32, f32)> {
            let (col, row) = self.pointer_cell_position_unclamped(cell_size)?;
            Some((col.max(0.0), row.max(0.0)))
        }

        fn pointer_cell_position_unclamped(&self, cell_size: (f64, f64)) -> Option<(f32, f32)> {
            let window = self.window.as_ref()?;
            let handle = window.window_handle().ok()?;
            let RawWindowHandle::AppKit(appkit) = handle.as_raw() else {
                return None;
            };
            let scale = window.scale_factor();
            unsafe {
                let ns_view = &*(appkit.ns_view.as_ptr() as *mut NSView);
                let ns_window = ns_view.window()?;
                let point = ns_window.mouseLocationOutsideOfEventStream();
                // winit's NSView is flipped, so converting into it yields
                // top-left-origin logical points, matching CursorMoved once
                // scaled to physical pixels.
                let local = ns_view.convertPoint_fromView(point, None);
                let x = local.x * scale;
                let y = local.y * scale;
                Some(((x / cell_size.0) as f32, (y / cell_size.1) as f32))
            }
        }

        fn take_queued_terminal_event(&mut self) -> Option<Event> {
            if let Some(ev) = self.pending.pop_front() {
                if matches!(ev, Event::Mouse(_)) {
                    self.last_precise_mouse = Some(self.cursor_pos);
                }
                return Some(ev);
            }
            if let Some(ev) = self.pending_drag.take() {
                self.last_precise_mouse = Some(self.cursor_pos);
                return Some(ev);
            }
            if let Some(ev) = self.pending_move.take() {
                self.last_precise_mouse = Some(self.cursor_pos);
                return Some(ev);
            }
            None
        }

        fn handle_native_event(
            &mut self,
            event: WEvent<()>,
            dropped_paths: &mut Vec<std::path::PathBuf>,
            dropped_position: &mut Option<(f32, f32)>,
            redraw: &mut dyn FnMut(&mut Self),
        ) {
            let cell_size = self
                .atlas
                .as_ref()
                .map(|a| (a.cell_w.max(1) as f64, a.cell_h.max(1) as f64))
                .unwrap_or((8.0, 16.0));
            let pointer_scale = self.window.as_ref().map(|w| w.scale_factor()).unwrap_or(1.0);
            // Raw motion is the only pointer stream that survives a
            // cursor grab: while locked, macOS stops sending CursorMoved.
            if let WEvent::DeviceEvent {
                event: DeviceEvent::MouseMotion { delta },
                ..
            } = event
            {
                if let Some(drag) = self.hidden_drag.as_mut() {
                    // winit reports raw deltas in logical points; the virtual
                    // pointer lives in physical pixels like CursorMoved.
                    let delta = (delta.0 * pointer_scale, delta.1 * pointer_scale);
                    let (vx, vy) = drag.accumulate(delta);
                    let exact_col = (vx / cell_size.0) as f32;
                    let exact_row = (vy / cell_size.1) as f32;
                    self.cursor_pos = (exact_col, exact_row);
                    self.cursor_cell = (
                        exact_col.max(0.0).floor() as u16,
                        exact_row.max(0.0).floor() as u16,
                    );
                    if let Some(button) = self.pressed_mouse_button {
                        self.pending_drag = Some(Event::Mouse(MouseEvent {
                            kind: MouseEventKind::Drag(button),
                            column: self.cursor_cell.0,
                            row: self.cursor_cell.1,
                            modifiers: self.modifiers,
                        }));
                    }
                }
                return;
            }
            let WEvent::WindowEvent { event, .. } = event else {
                return;
            };
            match event {
                WindowEvent::CloseRequested => {
                    self.close_requested = true;
                }
                WindowEvent::Occluded(occluded) => self.window_occluded = Some(occluded),
                WindowEvent::Focused(false) => {
                    // Never leave the pointer hidden and grabbed behind an
                    // unfocused window: end the drag and synthesize the
                    // release so the editor tears the gesture down too.
                    if self.hidden_drag.is_some() {
                        self.end_hidden_drag();
                        if let Some(button) = self.pressed_mouse_button.take() {
                            self.pending.push_back(Event::Mouse(MouseEvent {
                                kind: MouseEventKind::Up(button),
                                column: self.cursor_cell.0,
                                row: self.cursor_cell.1,
                                modifiers: self.modifiers,
                            }));
                        }
                    }
                }
                WindowEvent::Resized(new_size) => {
                    self.layer.setDrawableSize(CGSize {
                        width: new_size.width as f64,
                        height: new_size.height as f64,
                    });
                    // Ask macOS to send RedrawRequested during the modal drag loop.
                    if let Some(w) = self.window.as_ref() {
                        w.request_redraw();
                    }
                    self.pending.push_back(Event::Resize(
                        new_size.width as u16,
                        new_size.height as u16,
                    ));
                    // Draw synchronously inside AppKit's modal tracking loop,
                    // before its compositor stretches the last presented frame
                    // to the new layer bounds. Both loop entry points use this.
                    redraw(self);
                }
                WindowEvent::RedrawRequested => {
                    self.pending.push_back(Event::Resize(0, 0));
                }
                WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                    if scale_factor.is_finite() && scale_factor > 0.0 {
                        self.window_scale_factor = scale_factor;
                        self.layer.setContentsScale(scale_factor);
                        let effective = self.effective_scale();
                        let _ = self.rebuild_scale_dependent_resources(effective);
                        if let Some(w) = self.window.as_ref() {
                            let size = w.inner_size();
                            self.layer.setDrawableSize(CGSize {
                                width: size.width as f64,
                                height: size.height as f64,
                            });
                            w.request_redraw();
                            self.pending.push_back(Event::Resize(
                                size.width as u16,
                                size.height as u16,
                            ));
                        }
                    }
                }
                WindowEvent::DroppedFile(path) => {
                    // macOS sends no CursorMoved during an external drag,
                    // so the tracked cursor position is stale here; ask
                    // AppKit where the pointer actually is.
                    *dropped_position = self.pointer_cell_position(cell_size);
                    dropped_paths.push(path);
                }
                WindowEvent::ModifiersChanged(mods) => {
                    let new = winit_mods_to_crossterm(mods.state());
                    self.pending.extend(crate::ui::backend::modifier_change_events(self.modifiers, new));
                    self.modifiers = new;
                }
                WindowEvent::KeyboardInput { event: kev, .. } => {
                    match kev.state {
                        ElementState::Pressed => {
                            crate::ui::platform::trace_key_delivery(&kev.physical_key);
                            if let Some(ev) =
                                translate_key(&kev.logical_key, &kev.physical_key, self.modifiers)
                            {
                                self.pending.push_back(ev);
                            }
                        }
                        ElementState::Released => {
                            // Emit Release events for note-off handling in sequencer
                            if let Some(ev) = translate_key_with_state(
                                &kev.logical_key,
                                &kev.physical_key,
                                self.modifiers,
                                kev.state,
                            ) {
                                self.pending.push_back(ev);
                            }
                        }
                    }
                }
                WindowEvent::CursorEntered { .. } => {
                    self.cursor_outside_window = false;
                }
                WindowEvent::CursorLeft { .. } => {
                    self.cursor_outside_window = true;
                    if let Some(button) = self.pressed_mouse_button {
                        self.pending_drag.get_or_insert(Event::Mouse(MouseEvent {
                            kind: MouseEventKind::Drag(button),
                            column: self.cursor_cell.0,
                            row: self.cursor_cell.1,
                            modifiers: self.modifiers,
                        }));
                    }
                }
                WindowEvent::CursorMoved { position, .. } => {
                    // While the pointer is locked the OS keeps sending
                    // CursorMoved with a frozen position (macOS does this for
                    // every drag event); letting it through would overwrite
                    // the virtual pointer with the anchor on every step.
                    if self.hidden_drag.is_some() {
                        return;
                    }
                    self.cursor_outside_window = self.window.as_ref().is_some_and(|w| {
                        let size = w.inner_size();
                        position.x < 0.0
                            || position.y < 0.0
                            || position.x >= size.width as f64
                            || position.y >= size.height as f64
                    });
                    let exact_col = (position.x / cell_size.0).max(0.0) as f32;
                    let exact_row = (position.y / cell_size.1).max(0.0) as f32;
                    let col = exact_col.floor() as u16;
                    let row = exact_row.floor() as u16;
                    self.cursor_pos = (exact_col, exact_row);
                    self.cursor_cell = (col, row);
                    self.cursor_physical = position;
                    if let Some(button) = self.pressed_mouse_button {
                        self.pending_drag = Some(Event::Mouse(MouseEvent {
                            kind: MouseEventKind::Drag(button),
                            column: col,
                            row,
                            modifiers: self.modifiers,
                        }));
                    } else {
                        // Coalesce Moved events — only keep the latest for hover detection
                        self.pending_move = Some(Event::Mouse(MouseEvent {
                            kind: MouseEventKind::Moved,
                            column: col,
                            row,
                            modifiers: self.modifiers,
                        }));
                    }
                }
                WindowEvent::MouseInput { state, button, .. } => {
                    let Some(button) = translate_mouse_button(button) else {
                        return;
                    };
                    match state {
                        ElementState::Pressed
                            if button == MouseButton::Left
                                && self.hidden_drag.is_none()
                                && self.titlebar_drag.as_ref().is_some_and(|target| {
                                    target.drags_window(self.cursor_pos.0, self.cursor_pos.1)
                                }) =>
                        {
                            // An empty spot of the titlebar band: the window
                            // server moves the window; the editor never sees it.
                            let now = Instant::now();
                            let (col, row) = self.cursor_pos;
                            let double = self.last_titlebar_press.take().is_some_and(
                                |(at, (last_col, last_row))| {
                                    now.duration_since(at)
                                        <= crate::ui::platform::double_click_interval()
                                        && (col - last_col).abs() < 1.0
                                        && (row - last_row).abs() < 1.0
                                },
                            );
                            if !double {
                                self.last_titlebar_press = Some((now, (col, row)));
                            }
                            if let Some(window) = self.window.as_ref() {
                                crate::ui::platform::titlebar_mouse_down(
                                    window,
                                    if double { 2 } else { 1 },
                                );
                            }
                            self.swallow_release = Some(button);
                        }
                        ElementState::Released if self.swallow_release == Some(button) => {
                            self.swallow_release = None;
                        }
                        ElementState::Pressed => {
                            self.cursor_outside_window = false;
                            self.pressed_mouse_button = Some(button);
                            self.press_physical = Some(self.cursor_physical);
                            let press = Event::Mouse(MouseEvent {
                                kind: MouseEventKind::Down(button),
                                column: self.cursor_cell.0,
                                row: self.cursor_cell.1,
                                modifiers: self.modifiers,
                            });
                            enqueue_mouse_press(&mut self.pending, &mut self.pending_move, press);
                        }
                        ElementState::Released => {
                            let release = Event::Mouse(MouseEvent {
                                kind: MouseEventKind::Up(button),
                                column: self.cursor_cell.0,
                                row: self.cursor_cell.1,
                                modifiers: self.modifiers,
                            });
                            enqueue_mouse_release(&mut self.pending, &mut self.pending_drag, release);
                            if self.pressed_mouse_button.as_ref() == Some(&button) {
                                self.pressed_mouse_button = None;
                            }
                            self.cursor_outside_window = false;
                        }
                    }
                }
                WindowEvent::MouseWheel { delta, phase, .. } => {
                    if matches!(phase, TouchPhase::Ended | TouchPhase::Cancelled) {
                        return;
                    }
                    if let Some(until) = self.suppress_scroll_until {
                        if Instant::now() < until {
                            return;
                        }
                        self.suppress_scroll_until = None;
                    }
                    let delta = crate::ui::pointer_input::scroll_delta_pixels(
                        delta,
                        cell_size.1 as f32,
                    );
                    if let Some(magnify_delta) =
                        crate::ui::pointer_input::ctrl_scroll_magnify_delta(self.modifiers, delta)
                    {
                        self.pending_magnify.push_back((magnify_delta, self.cursor_pos));
                    } else {
                        self.pending_scroll.push_back((delta, self.cursor_pos));
                    }
                }
                WindowEvent::TouchpadMagnify { delta, phase, .. } => {
                    if matches!(phase, TouchPhase::Ended | TouchPhase::Cancelled) {
                        return;
                    }
                    self.pending_scroll.clear();
                    self.suppress_scroll_until = Some(Instant::now() + Duration::from_millis(120));
                    self.pending_magnify.push_back((delta, self.cursor_pos));
                }
                _ => {}
            }
        }

        pub fn poll_event_with_redraw(
            &mut self,
            timeout: Duration,
            redraw: &mut dyn FnMut(&mut Self),
        ) -> Option<Event> {
            if let Some(event) = self.take_queued_terminal_event() {
                self.backend_poll_profile.note_immediate();
                return Some(event);
            }
            // Take the event loop out of `self` so the pump closure can borrow
            // `self` as a whole (it must call `redraw(self)` mid-pump).
            let Some(mut event_loop) = self.event_loop.take() else {
                return None;
            };
            let wake_at = Instant::now() + timeout;
            let mut dropped_paths = Vec::new();
            let mut dropped_position: Option<(f32, f32)> = None;
            let pump_started = Instant::now();
            event_loop.pump_events(Some(timeout), |event, elwt| {
                elwt.set_control_flow(if timeout.is_zero() {
                    ControlFlow::Poll
                } else {
                    ControlFlow::WaitUntil(wake_at)
                });
                self.handle_native_event(event, &mut dropped_paths, &mut dropped_position, redraw);
            });
            self.event_loop = Some(event_loop);
            let pump_elapsed = pump_started.elapsed();
            if !dropped_paths.is_empty() {
                self.pending_file_drops
                    .push_back((dropped_paths, dropped_position));
            }
            let result = if let Some(ev) = self.pending.pop_front() {
                if matches!(ev, Event::Mouse(_)) {
                    self.last_precise_mouse = Some(self.cursor_pos);
                }
                Some(ev)
            } else if let Some(ev) = self.pending_drag.take() {
                self.last_precise_mouse = Some(self.cursor_pos);
                Some(ev)
            } else {
                None
            };
            self.backend_poll_profile
                .note_pump(timeout, pump_elapsed, result.is_some());
            result
        }
    }

    impl Backend for MetalBackend {
        fn initialize(&mut self) -> Result<(), BackendError> {
            // ── Window ───────────────────────────────────────────────────────
            let event_loop = EventLoop::new().map_err(|_| BackendError::MetalError)?;
            let window = winit::window::WindowBuilder::new()
                .with_title("eseq")
                .with_inner_size(self.initial_window_size)
                .with_visible(self.initial_window_visible)
                // Draw under a transparent titlebar (Codex-style): the band
                // belongs to the content view, and `set-titlebar` puts UI in it.
                .with_titlebar_transparent(true)
                .with_title_hidden(true)
                .with_fullsize_content_view(true)
                .build(&event_loop)
                .map_err(|_| BackendError::MetalError)?;

            let phys = window.inner_size();
            if let Ok(handle) = window.window_handle()
                && let RawWindowHandle::AppKit(appkit) = handle.as_raw()
            {
                unsafe {
                    let ns_view = appkit.ns_view.as_ptr() as *mut NSView;
                    let ns_view = &*ns_view;
                    ns_view.setWantsLayer(true);
                    ns_view.setLayer(Some(&self.layer));
                }
            }
            // Set drawableSize to physical pixels so the Metal texture is full-res
            // on HiDPI/Retina displays (layer bounds default to logical pixels).
            self.layer.setDrawableSize(CGSize {
                width: phys.width as f64,
                height: phys.height as f64,
            });
            crate::ui::platform::install_traffic_light_inset(&window);
            crate::ui::platform::disable_native_window_drag(&window);
            self.event_loop = Some(event_loop);
            self.window = Some(window);
            self.sync_window_theme();

            // ── Glyph atlas ──────────────────────────────────────────────────
            let scale = self
                .window
                .as_ref()
                .map(|w| w.scale_factor())
                .unwrap_or(self.embed_scale);
            self.initialize_graphics(scale)
        }

        fn teardown(&mut self) -> Result<(), BackendError> {
            self.window = None;
            self.event_loop = None;
            Ok(())
        }

        fn viewport_size(&self) -> (usize, usize) {
            let Some(window) = &self.window else {
                return (80, 24);
            };
            self.sync_window_chrome();
            let size = window.inner_size();
            let (cell_w, cell_h) = self
                .atlas
                .as_ref()
                .map(|a| (a.cell_w.max(1), a.cell_h.max(1)))
                .unwrap_or((8, 16));
            let cols = (size.width as usize / cell_w).max(1);
            let rows = (size.height as usize / cell_h).max(1);
            (cols, rows)
        }

        fn poll_backend_event(&mut self, timeout: Duration) -> Option<BackendEvent> {
            self.poll_backend_event_with_redraw(timeout, &mut |_| {})
        }

        fn poll_event(&mut self, timeout: Duration) -> Option<Event> {
            self.poll_event_with_redraw(timeout, &mut |_| {})
        }

        fn render(&mut self, frame: &RenderFrame) -> Result<(), BackendError> {
            self.measure_frame = self.stats.enabled;
            crate::widget_render::sdf_widget::set_sdf_time_seconds(self.elapsed_time_seconds());
            self.sync_window_theme();
            let time_seconds = self.elapsed_time_seconds();
            let mut widget_scene_build_time = Duration::ZERO;
            let mut metal_prep_time = Duration::ZERO;
            let mut image_load_budget = crate::widget_render::image::IMAGE_DECODE_REQUESTS_PER_FRAME;
            self.drain_decoded_images(crate::widget_render::image::IMAGE_UPLOAD_PIXELS_PER_FRAME);

            self.compile_pending_sdf_pipelines();
            self.compile_pending_button_surface_override();
            self.begin_mesh_frame();

            let Some(pipeline) = self.pipeline.clone() else {
                return Ok(());
            };
            let Some((cell_w, cell_h)) = self
                .atlas
                .as_ref()
                .map(|atlas| (atlas.cell_w as f32, atlas.cell_h as f32))
            else {
                return Ok(());
            };

            // ── Draw ─────────────────────────────────────────────────────────
            // Get the drawable first so we know the exact texture dimensions.
            let Some(drawable) = self.layer.nextDrawable() else {
                return Ok(());
            };
            let texture = drawable.texture();
            let vp_w = texture.width() as f32;
            let vp_h = texture.height() as f32;
            self.upload_arena.begin_frame(&mut self.stats);
            self.prop_text_layout_cache.begin_frame();
            self.begin_compiled_widget_run_frame();
            // ── Build/cached text vertex data ───────────────────────────────
            let mut text_upload_bytes = 0;
            let max_rows_exact = (vp_h / cell_h - 1.0).max(0.0);
            let max_rows = max_rows_exact.floor() as u16;
            let primitive_scene = frame
                .widget_layout
                .as_ref()
                .map(|layout| {
                    let started = Instant::now();
                    let (scene, _overlay) = self.widget_scene_for_layout(
                        frame.widget_content_cache_key,
                        frame.widget_layout_cache_key,
                        layout,
                        &frame.dirty_widget_ids,
                        WidgetViewport {
                            cell_w,
                            cell_h,
                            vp_w,
                            vp_h,
                            time_seconds,
                            focused_widget_id: frame.focused_widget_id,
                            focused_branch: false,
                            overlay_viewport_bottom: max_rows_exact,
                            scroll_top: frame.widget_scroll_top + frame.text_scroll_top as f32,
                            scroll_left: frame.widget_layout_scroll_left,
                            inherited_hover: false,
                        },
                        frame.widget_scroll_top + frame.text_scroll_top as f32,
                        max_rows,
                    );
                    widget_scene_build_time += started.elapsed();
                    scene
                })
                .unwrap_or_default();

            let Some(atlas) = &mut self.atlas else {
                return Ok(());
            };
            let atlas_texture = atlas.texture.clone();
            let text_atlas_texture = self
                .text_atlas
                .as_ref()
                .map(|atlas| atlas.texture.clone())
                .unwrap_or_else(|| atlas_texture.clone());
            if self.cached_text_key != Some(frame.text_cache_key) {
                self.cached_text_quads = if let Some(text_atlas) = self.text_atlas.as_mut() {
                    build_text_quads(frame, text_atlas, cell_w, cell_h, vp_w, vp_h, true)
                } else {
                    build_text_quads(frame, atlas, cell_w, cell_h, vp_w, vp_h, true)
                };
                self.cached_text_key = Some(frame.text_cache_key);
                self.cached_text_vertex_count = self.cached_text_quads.len();
                self.cached_text_buffer = if self.cached_text_quads.is_empty() {
                    None
                } else {
                    let byte_len = std::mem::size_of_val(self.cached_text_quads.as_slice());
                    text_upload_bytes = byte_len;
                    unsafe {
                        self.device.newBufferWithBytes_length_options(
                            NonNull::new(self.cached_text_quads.as_ptr() as *mut _).unwrap(),
                            byte_len,
                            MTLResourceOptions(0),
                        )
                    }
                };
            }
            let prep_started = self.measure_frame.then(Instant::now);
            let primitive_quads =
                build_widget_primitive_quads(&primitive_scene, atlas, cell_w, cell_h, vp_w, vp_h);
            let (primitive_bg_runs, primitive_instance_runs) =
                partition_widget_instance_runs(&primitive_scene);
            metal_prep_time += prep_started.map_or(Duration::ZERO, |started| started.elapsed());
            let _ = atlas;

            // ── Vertex buffer ────────────────────────────────────────────────
            let text_vbuf = self.cached_text_buffer.clone();
            let desc = MTLRenderPassDescriptor::new();
            let attach = unsafe { desc.colorAttachments().objectAtIndexedSubscript(0) };
            attach.setTexture(Some(&texture));
            attach.setLoadAction(MTLLoadAction::Clear);
            self.attach_stencil(&desc, texture.width(), texture.height());
            attach.setClearColor(MTLClearColor {
                red: theme::BG().r as f64,
                green: theme::BG().g as f64,
                blue: theme::BG().b as f64,
                alpha: 1.0,
            });
            attach.setStoreAction(MTLStoreAction::Store);

            let buf = self
                .command_queue
                .commandBuffer()
                .ok_or(BackendError::MetalError)?;
            let buffer_frame = self.geometry_pool.begin_frame(buf.clone());
            let enc = buf
                .renderCommandEncoderWithDescriptor(&desc)
                .ok_or(BackendError::MetalError)?;
            self.bind_sdf_arrays(&enc);

            // Background SDF widgets (behind text)
            for (widget_type, instances) in &primitive_bg_runs {
                let Some(wpipe) = self.ensure_widget_pipeline(widget_type) else {
                    continue;
                };
                if instances.is_empty() {
                    continue;
                }
                draw_widget_instances(
                    &enc,
                    &self.device,
                    &mut self.upload_arena,
                    &mut self.stats,
                    &wpipe,
                    instances.as_slice(),
                );
            }

            if let Some(image_pipeline) = self.image_pipeline.clone() {
                let images = collect_image_primitives(&primitive_scene);
                self.draw_image_primitives(
                    &enc,
                    &image_pipeline,
                    &images,
                    None,
                    &mut image_load_budget,
                    cell_w,
                    cell_h,
                    vp_w,
                    vp_h,
                    time_seconds,
                );
            }

            if let Some(vbuf) = &text_vbuf {
                enc.setRenderPipelineState(&pipeline);
                set_render_translation(&enc, [0.0, 0.0]);
                unsafe {
                    enc.setVertexBuffer_offset_atIndex(Some(vbuf), 0, 0);
                    enc.setFragmentTexture_atIndex(Some(&text_atlas_texture), 0);
                    if !damage_culled() { enc.drawPrimitives_vertexStart_vertexCount(
                        MTLPrimitiveType::Triangle,
                        0,
                        self.cached_text_vertex_count as _,
                    ); }
                }
            }

            draw_vertices(
                &enc,
                &self.device,
                &mut self.upload_arena,
                &mut self.stats,
                &pipeline,
                &atlas_texture,
                primitive_quads.as_slice(),
            );

            if let Some(cable_pipeline) = self.patch_cable_pipeline.clone() {
                let clip = ScissorRect::full(
                    texture.width().min(u32::MAX as usize) as u32,
                    texture.height().min(u32::MAX as usize) as u32,
                );
                let cables = collect_patch_cable_primitives(
                    &primitive_scene,
                    clip,
                    cell_w,
                    cell_h,
                    vp_w,
                    vp_h,
                );
                draw_patch_cable_instances(
                    &enc,
                    &self.device,
                    &mut self.upload_arena,
                    &mut self.stats,
                    &cable_pipeline,
                    &cables,
                );
                set_damage_scissor(&enc, mtl_scissor(clip));
            }

            if let Some(waveform_pipeline) = self.waveform_pipeline.clone() {
                let waveform_primitives = collect_waveform_primitives(&primitive_scene);
                self.draw_waveform_primitives(
                    &enc,
                    &waveform_pipeline,
                    &waveform_primitives,
                    cell_w,
                    cell_h,
                    vp_w,
                    vp_h,
                );
            }

            if let Some(wavetable_pipeline) = self.wavetable_pipeline.clone() {
                let wavetable_primitives = collect_wavetable_primitives(&primitive_scene);
                self.draw_wavetable_primitives(
                    &enc,
                    &wavetable_pipeline,
                    &wavetable_primitives,
                    cell_w,
                    cell_h,
                    vp_w,
                    vp_h,
                );
            }

            if let Some(live_spectrogram_pipeline) = self.live_spectrogram_pipeline.clone() {
                let spectrogram_primitives = collect_live_spectrogram_primitives(&primitive_scene);
                self.draw_live_spectrogram_primitives(
                    &enc,
                    &live_spectrogram_pipeline,
                    &spectrogram_primitives,
                    cell_w,
                    cell_h,
                    vp_w,
                    vp_h,
                );
            }

            let mut widget_upload_bytes = 0;
            for (widget_type, instances) in &primitive_instance_runs {
                let Some(wpipe) = self.ensure_widget_pipeline(widget_type) else {
                    continue;
                };
                if instances.is_empty() {
                    continue;
                }
                let byte_len = std::mem::size_of_val(instances.as_slice());
                widget_upload_bytes += byte_len;
                draw_widget_instances(
                    &enc,
                    &self.device,
                    &mut self.upload_arena,
                    &mut self.stats,
                    &wpipe,
                    instances.as_slice(),
                );
            }

            let circle_quads = build_circle_quads(&primitive_scene, cell_w, cell_h, vp_w, vp_h);
            draw_vertices(
                &enc,
                &self.device,
                &mut self.upload_arena,
                &mut self.stats,
                &pipeline,
                &atlas_texture,
                circle_quads.as_slice(),
            );

            let foreground_rect_quads =
                build_foreground_rect_quads(&primitive_scene, cell_w, cell_h, vp_w, vp_h);
            draw_vertices(
                &enc,
                &self.device,
                &mut self.upload_arena,
                &mut self.stats,
                &pipeline,
                &atlas_texture,
                foreground_rect_quads.as_slice(),
            );

            // Proportional text: separate atlas + linear-filtering pipeline.
            if let (Some(prop_atlas), Some(prop_pipe)) =
                (self.prop_atlas.as_mut(), self.prop_pipeline.as_ref())
            {
                let prop_started = self.measure_frame.then(Instant::now);
                let prop_verts = build_proportional_text_quads_cached(
                    &primitive_scene,
                    prop_atlas,
                    &mut self.prop_text_layout_cache,
                    &mut self.stats,
                    cell_w,
                    cell_h,
                    vp_w,
                    vp_h,
                );
                metal_prep_time += prop_started.map_or(Duration::ZERO, |started| started.elapsed());
                draw_vertices(
                    &enc,
                    &self.device,
                    &mut self.upload_arena,
                    &mut self.stats,
                    prop_pipe,
                    &prop_atlas.texture,
                    prop_verts.as_slice(),
                );
            }

            let text_bytes = text_upload_bytes;
            let label_bytes = primitive_quads.len() * std::mem::size_of::<Vertex>();
            let widget_bytes = widget_upload_bytes;

            self.upload_sdf_arrays();
            enc.endEncoding();
            self.surfaces.evict_if_over_budget();
            buf.presentDrawable(objc2::runtime::ProtocolObject::from_ref(&*drawable));
            buffer_frame.submit();
            self.upload_arena.finish_frame(buf.clone());
            crate::widget_render::sdf_widget::note_sdf_frame_presented(time_seconds);
            if crate::widget_render::sdf_widget::sdf_visual_animations_active(time_seconds)
                && let Some(window) = self.window.as_ref()
            {
                window.request_redraw();
            }
            self.stats.note_frame(
                text_bytes,
                label_bytes,
                widget_bytes,
                widget_scene_build_time,
                metal_prep_time,
            );
            Ok(())
        }
    }

    struct RenderStats {
        enabled: bool,
        window_start: Instant,
        frames: u64,
        text_bytes: usize,
        label_bytes: usize,
        widget_bytes: usize,
        widget_scene_build: Duration,
        metal_prep: Duration,
        widget_scene_cache_hits: u64,
        widget_scene_cache_misses: u64,
        widget_scene_cache_dirty_bypasses: u64,
        widget_scene_cache_overlay_bypasses: u64,
        widget_scene_cache_clears: u64,
        widget_scene_dirty_widget_ids: u64,
        widget_scene_miss_cold: u64,
        widget_scene_miss_content: u64,
        widget_scene_miss_layout: u64,
        widget_scene_miss_widget_state: u64,
        widget_scene_miss_theme: u64,
        widget_scene_miss_focus: u64,
        widget_scene_miss_scroll: u64,
        widget_scene_miss_viewport: u64,
        prop_text_runs: u64,
        prop_text_glyphs: u64,
        prop_text_quads: u64,
        prop_text_cache_hits: u64,
        prop_text_cache_misses: u64,
        widget_primitives: u64,
        widget_segments: u64,
        draw_commands: u64,
        upload_bytes: usize,
        upload_buffer_allocations: u64,
        upload_buffer_allocated_bytes: usize,
        upload_frame_grows: u64,
        widget_run_cache_hits: u64,
        widget_run_cache_misses: u64,
        widget_run_cache_dirty_bypasses: u64,
        widget_run_cache_unsupported_bypasses: u64,
        widget_run_cache_complex_bypasses: u64,
        widget_run_cache_clears: u64,
        widget_run_cached_draws: u64,
        widget_run_dynamic_draws: u64,
        widget_run_static_allocations: u64,
        widget_run_static_allocated_bytes: usize,
        widget_run_storage_reuses: u64,
        widget_run_upload_bytes: usize,
        retained_run_collection_misses: u64,
        retained_run_reuses: u64,
        retained_run_rebuilds: u64,
        retained_run_missing_previous: u64,
        retained_run_invalid_previous: u64,
    }

    impl RenderStats {
        fn new() -> Self {
            Self {
                enabled: std::env::var_os("ESEQLISP_PROFILE_UI").is_some(),
                window_start: Instant::now(),
                frames: 0,
                text_bytes: 0,
                label_bytes: 0,
                widget_bytes: 0,
                widget_scene_build: Duration::ZERO,
                metal_prep: Duration::ZERO,
                widget_scene_cache_hits: 0,
                widget_scene_cache_misses: 0,
                widget_scene_cache_dirty_bypasses: 0,
                widget_scene_cache_overlay_bypasses: 0,
                widget_scene_cache_clears: 0,
                widget_scene_dirty_widget_ids: 0,
                widget_scene_miss_cold: 0,
                widget_scene_miss_content: 0,
                widget_scene_miss_layout: 0,
                widget_scene_miss_widget_state: 0,
                widget_scene_miss_theme: 0,
                widget_scene_miss_focus: 0,
                widget_scene_miss_scroll: 0,
                widget_scene_miss_viewport: 0,
                prop_text_runs: 0,
                prop_text_glyphs: 0,
                prop_text_quads: 0,
                prop_text_cache_hits: 0,
                prop_text_cache_misses: 0,
                widget_primitives: 0,
                widget_segments: 0,
                draw_commands: 0,
                upload_bytes: 0,
                upload_buffer_allocations: 0,
                upload_buffer_allocated_bytes: 0,
                upload_frame_grows: 0,
                widget_run_cache_hits: 0,
                widget_run_cache_misses: 0,
                widget_run_cache_dirty_bypasses: 0,
                widget_run_cache_unsupported_bypasses: 0,
                widget_run_cache_complex_bypasses: 0,
                widget_run_cache_clears: 0,
                widget_run_cached_draws: 0,
                widget_run_dynamic_draws: 0,
                widget_run_static_allocations: 0,
                widget_run_static_allocated_bytes: 0,
                widget_run_storage_reuses: 0,
                widget_run_upload_bytes: 0,
                retained_run_collection_misses: 0,
                retained_run_reuses: 0,
                retained_run_rebuilds: 0,
                retained_run_missing_previous: 0,
                retained_run_invalid_previous: 0,
            }
        }

        fn note_widget_scene_cache_hit(&mut self) {
            self.widget_scene_cache_hits += 1;
        }

        fn note_widget_scene_cache_miss(
            &mut self,
            previous: Option<WidgetSceneCacheKey>,
            current: WidgetSceneCacheKey,
        ) {
            self.widget_scene_cache_misses += 1;
            let Some(previous) = previous else {
                self.widget_scene_miss_cold += 1;
                return;
            };

            if previous.owner_frame_key != current.owner_frame_key {
                self.widget_scene_miss_content += 1;
            } else if previous.layout_cache_key != current.layout_cache_key
                || previous.layout_identity != current.layout_identity
            {
                self.widget_scene_miss_layout += 1;
            } else if previous.widget_state_generation != current.widget_state_generation {
                self.widget_scene_miss_widget_state += 1;
            } else if previous.theme_generation != current.theme_generation {
                self.widget_scene_miss_theme += 1;
            } else if previous.focused_widget_id != current.focused_widget_id {
                self.widget_scene_miss_focus += 1;
            } else if previous.scroll_top_bits != current.scroll_top_bits {
                self.widget_scene_miss_scroll += 1;
            } else if previous.max_rows != current.max_rows
                || previous.cell_w_bits != current.cell_w_bits
                || previous.cell_h_bits != current.cell_h_bits
                || previous.vp_w_bits != current.vp_w_bits
                || previous.vp_h_bits != current.vp_h_bits
                || previous.overlay_viewport_bottom_bits != current.overlay_viewport_bottom_bits
            {
                self.widget_scene_miss_viewport += 1;
            }
        }

        fn note_widget_scene_dirty_bypass(&mut self, dirty_widget_id_count: usize) {
            self.widget_scene_cache_dirty_bypasses += 1;
            self.widget_scene_dirty_widget_ids += dirty_widget_id_count as u64;
        }

        fn note_widget_scene_overlay_bypass(&mut self) {
            self.widget_scene_cache_overlay_bypasses += 1;
        }

        fn note_widget_scene_cache_clear(&mut self) {
            self.widget_scene_cache_clears += 1;
        }

        fn note_prop_text_cache_hit(&mut self) {
            self.prop_text_cache_hits += 1;
        }

        fn note_prop_text_cache_miss(&mut self) {
            self.prop_text_cache_misses += 1;
        }

        fn note_prop_text_run(&mut self, glyphs: usize, quads: usize) {
            self.prop_text_runs += 1;
            self.prop_text_glyphs += glyphs as u64;
            self.prop_text_quads += quads as u64;
        }

        fn note_widget_primitives(&mut self, count: usize) {
            self.widget_primitives += count as u64;
        }

        fn note_widget_segments(&mut self, count: usize) {
            self.widget_segments += count as u64;
        }

        fn note_draw_command(&mut self) {
            self.draw_commands += 1;
        }

        fn note_upload_bytes(&mut self, bytes: usize) {
            self.upload_bytes += bytes;
        }

        fn note_upload_buffer_allocation(&mut self, bytes: usize) {
            self.upload_buffer_allocations += 1;
            self.upload_buffer_allocated_bytes += bytes;
        }

        fn note_upload_frame_grow(&mut self) {
            self.upload_frame_grows += 1;
        }

        fn note_widget_run_cache_hit(&mut self) {
            self.widget_run_cache_hits += 1;
        }

        fn note_widget_run_cache_miss(&mut self) {
            self.widget_run_cache_misses += 1;
        }

        fn note_widget_run_cache_bypass_dirty(&mut self) {
            self.widget_run_cache_dirty_bypasses += 1;
        }

        fn note_widget_run_cache_bypass_unsupported(&mut self) {
            self.widget_run_cache_unsupported_bypasses += 1;
        }

        fn note_widget_run_cache_bypass_complex(&mut self) {
            self.widget_run_cache_complex_bypasses += 1;
        }

        fn note_widget_run_cache_clear(&mut self) {
            self.widget_run_cache_clears += 1;
        }

        fn note_widget_run_cached_draw(&mut self) {
            self.widget_run_cached_draws += 1;
        }

        fn note_widget_run_dynamic_draw(&mut self) {
            self.widget_run_dynamic_draws += 1;
        }

        fn note_widget_run_static_allocation(&mut self, bytes: usize) {
            self.widget_run_static_allocations += 1;
            self.widget_run_static_allocated_bytes += bytes;
        }

        fn note_widget_retained_run_collection(
            &mut self,
            reused_runs: usize,
            rebuilt_runs: usize,
            missing_previous_runs: usize,
            invalid_previous_runs: usize,
        ) {
            self.retained_run_reuses += reused_runs as u64;
            self.retained_run_rebuilds += rebuilt_runs as u64;
            self.retained_run_missing_previous += missing_previous_runs as u64;
            self.retained_run_invalid_previous += invalid_previous_runs as u64;
        }

        fn note_widget_retained_run_collection_miss(&mut self) {
            self.retained_run_collection_misses += 1;
        }

        fn note_frame(
            &mut self,
            text_bytes: usize,
            label_bytes: usize,
            widget_bytes: usize,
            widget_scene_build: Duration,
            metal_prep: Duration,
        ) {
            self.frames += 1;
            self.text_bytes += text_bytes;
            self.label_bytes += label_bytes;
            self.widget_bytes += widget_bytes;
            self.widget_scene_build += widget_scene_build;
            self.metal_prep += metal_prep;

            let elapsed = self.window_start.elapsed();
            if elapsed.as_secs_f64() < 1.0 {
                return;
            }

            let secs = elapsed.as_secs_f64();
            let fps = self.frames as f64 / secs;
            let total_mb =
                (self.text_bytes + self.label_bytes + self.widget_bytes) as f64 / (1024.0 * 1024.0);
            let mbps = total_mb / secs;
            if self.enabled {
                let scene_cache_attempts =
                    self.widget_scene_cache_hits + self.widget_scene_cache_misses;
                let scene_cache_hit_pct = if scene_cache_attempts == 0 {
                    0.0
                } else {
                    self.widget_scene_cache_hits as f64 * 100.0 / scene_cache_attempts as f64
                };
                eprintln!(
                    "[ui-profile][metal] fps={fps:.1} scene_avg={:.2}ms prep_avg={:.2}ms upload={mbps:.2}MB/s text={:.2}MB/s labels={:.2}MB/s widgets={:.2}MB/s arena_upload={:.2}MB/s arena_allocs:{} arena_alloc_mb:{:.2} arena_frame_grows:{} draws:{} prims:{} segments:{} run_cache=hit:{}/miss:{} cached:{} dynamic:{} bypass_dirty:{} bypass_unsupported:{} bypass_complex:{} clear:{} static_allocs:{} static_alloc_mb:{:.2} storage_reuses:{} storage_upload_mb:{:.2} retained_runs=reuse:{} rebuild:{} miss:{} missing_prev:{} invalid_prev:{} prop_runs:{} prop_glyphs:{} prop_quads:{} prop_cache=hit:{}/miss:{} scene_cache=hit:{}/miss:{}({scene_cache_hit_pct:.1}%) dirty:{} dirty_ids:{} overlay:{} clear:{} miss_reason=cold:{} content:{} layout:{} widget_state:{} theme:{} focus:{} scroll:{} viewport:{}",
                    self.widget_scene_build.as_secs_f64() * 1000.0 / self.frames as f64,
                    self.metal_prep.as_secs_f64() * 1000.0 / self.frames as f64,
                    self.text_bytes as f64 / (1024.0 * 1024.0) / secs,
                    self.label_bytes as f64 / (1024.0 * 1024.0) / secs,
                    self.widget_bytes as f64 / (1024.0 * 1024.0) / secs,
                    self.upload_bytes as f64 / (1024.0 * 1024.0) / secs,
                    self.upload_buffer_allocations,
                    self.upload_buffer_allocated_bytes as f64 / (1024.0 * 1024.0),
                    self.upload_frame_grows,
                    self.draw_commands,
                    self.widget_primitives,
                    self.widget_segments,
                    self.widget_run_cache_hits,
                    self.widget_run_cache_misses,
                    self.widget_run_cached_draws,
                    self.widget_run_dynamic_draws,
                    self.widget_run_cache_dirty_bypasses,
                    self.widget_run_cache_unsupported_bypasses,
                    self.widget_run_cache_complex_bypasses,
                    self.widget_run_cache_clears,
                    self.widget_run_static_allocations,
                    self.widget_run_static_allocated_bytes as f64 / (1024.0 * 1024.0),
                    self.widget_run_storage_reuses,
                    self.widget_run_upload_bytes as f64 / (1024.0 * 1024.0),
                    self.retained_run_reuses,
                    self.retained_run_rebuilds,
                    self.retained_run_collection_misses,
                    self.retained_run_missing_previous,
                    self.retained_run_invalid_previous,
                    self.prop_text_runs,
                    self.prop_text_glyphs,
                    self.prop_text_quads,
                    self.prop_text_cache_hits,
                    self.prop_text_cache_misses,
                    self.widget_scene_cache_hits,
                    self.widget_scene_cache_misses,
                    self.widget_scene_cache_dirty_bypasses,
                    self.widget_scene_dirty_widget_ids,
                    self.widget_scene_cache_overlay_bypasses,
                    self.widget_scene_cache_clears,
                    self.widget_scene_miss_cold,
                    self.widget_scene_miss_content,
                    self.widget_scene_miss_layout,
                    self.widget_scene_miss_widget_state,
                    self.widget_scene_miss_theme,
                    self.widget_scene_miss_focus,
                    self.widget_scene_miss_scroll,
                    self.widget_scene_miss_viewport,
                );
            }

            self.window_start = Instant::now();
            self.frames = 0;
            self.text_bytes = 0;
            self.label_bytes = 0;
            self.widget_bytes = 0;
            self.widget_scene_build = Duration::ZERO;
            self.metal_prep = Duration::ZERO;
            self.widget_scene_cache_hits = 0;
            self.widget_scene_cache_misses = 0;
            self.widget_scene_cache_dirty_bypasses = 0;
            self.widget_scene_cache_overlay_bypasses = 0;
            self.widget_scene_cache_clears = 0;
            self.widget_scene_dirty_widget_ids = 0;
            self.widget_scene_miss_cold = 0;
            self.widget_scene_miss_content = 0;
            self.widget_scene_miss_layout = 0;
            self.widget_scene_miss_widget_state = 0;
            self.widget_scene_miss_theme = 0;
            self.widget_scene_miss_focus = 0;
            self.widget_scene_miss_scroll = 0;
            self.widget_scene_miss_viewport = 0;
            self.prop_text_runs = 0;
            self.prop_text_glyphs = 0;
            self.prop_text_quads = 0;
            self.prop_text_cache_hits = 0;
            self.prop_text_cache_misses = 0;
            self.widget_primitives = 0;
            self.widget_segments = 0;
            self.draw_commands = 0;
            self.upload_bytes = 0;
            self.upload_buffer_allocations = 0;
            self.upload_buffer_allocated_bytes = 0;
            self.upload_frame_grows = 0;
            self.widget_run_cache_hits = 0;
            self.widget_run_cache_misses = 0;
            self.widget_run_cache_dirty_bypasses = 0;
            self.widget_run_cache_unsupported_bypasses = 0;
            self.widget_run_cache_complex_bypasses = 0;
            self.widget_run_cache_clears = 0;
            self.widget_run_cached_draws = 0;
            self.widget_run_dynamic_draws = 0;
            self.widget_run_static_allocations = 0;
            self.widget_run_static_allocated_bytes = 0;
            self.widget_run_storage_reuses = 0;
            self.widget_run_upload_bytes = 0;
            self.retained_run_collection_misses = 0;
            self.retained_run_reuses = 0;
            self.retained_run_rebuilds = 0;
            self.retained_run_missing_previous = 0;
            self.retained_run_invalid_previous = 0;
        }
    }

    fn rasterize_char(
        atlas: &mut GlyphAtlas,
        ch: char,
        (col, row): (f32, f32),
        ctx: &CharCtx,
        out: &mut Vec<Vertex>,
    ) {
        let Some(entry) = atlas.get_or_rasterize(ch) else {
            return;
        };
        let [u0, v0] = entry.uv_min;
        let [u1, v1] = entry.uv_max;

        let ndc_x = |px: f32| px / ctx.vp_w * 2.0 - 1.0;
        let ndc_y = |px: f32| 1.0 - px / ctx.vp_h * 2.0;
        let x0 = ndc_x(col * ctx.cell_w);
        let x1 = ndc_x((col + 1.0) * ctx.cell_w);
        let y0 = ndc_y(row * ctx.cell_h);
        let y1 = ndc_y((row + 1.0) * ctx.cell_h);

        let gv = |px, py, u, v| Vertex {
            position: [px, py],
            uv: [u, v],
            fg: ctx.fg,
            bg: ctx.bg,
        };
        out.extend_from_slice(&[
            gv(x0, y0, u0, v0),
            gv(x0, y1, u0, v1),
            gv(x1, y0, u1, v0),
            gv(x1, y0, u1, v0),
            gv(x0, y1, u0, v1),
            gv(x1, y1, u1, v1),
        ]);
    }

    fn rasterize_char_px(
        atlas: &mut GlyphAtlas,
        ch: char,
        x0_px: f32,
        y0_px: f32,
        cell_w: f32,
        cell_h: f32,
        ctx: &CharCtx,
        out: &mut Vec<Vertex>,
    ) {
        let Some(entry) = atlas.get_or_rasterize(ch) else {
            return;
        };
        let [u0, v0] = entry.uv_min;
        let [u1, v1] = entry.uv_max;

        let ndc_x = |px: f32| px / ctx.vp_w * 2.0 - 1.0;
        let ndc_y = |px: f32| 1.0 - px / ctx.vp_h * 2.0;
        let x0 = ndc_x(x0_px);
        let x1 = ndc_x(x0_px + cell_w);
        let y0 = ndc_y(y0_px);
        let y1 = ndc_y(y0_px + cell_h);

        let gv = |px, py, u, v| Vertex {
            position: [px, py],
            uv: [u, v],
            fg: ctx.fg,
            bg: ctx.bg,
        };
        out.extend_from_slice(&[
            gv(x0, y0, u0, v0),
            gv(x0, y1, u0, v1),
            gv(x1, y0, u1, v0),
            gv(x1, y0, u1, v0),
            gv(x0, y1, u0, v1),
            gv(x1, y1, u1, v1),
        ]);
    }

    /// Build vertices for proportional text primitives.
    /// Each glyph is rendered as a separate quad with alpha blending.
    fn build_proportional_text_quads_cached(
        primitives: &[widget_render::GpuPrimitive],
        prop_atlas: &mut ProportionalGlyphAtlas,
        layout_cache: &mut ProportionalTextLayoutCache,
        stats: &mut RenderStats,
        mono_cell_w: f32,
        mono_cell_h: f32,
        vp_w: f32,
        vp_h: f32,
    ) -> Vec<Vertex> {
        let mut verts = Vec::new();
        let ndc_x = |px: f32| px / vp_w * 2.0 - 1.0;
        let ndc_y = |px: f32| 1.0 - px / vp_h * 2.0;

        for prim in primitives {
            let widget_render::GpuPrimitive::ProportionalText(run) =
                widget_render::innermost_primitive(prim)
            else {
                continue;
            };

            let scale = run.scale.max(0.001);
            let fg = run.fg.to_rgba();
            let vertex_key =
                ProportionalTextVertexKey::new(run, mono_cell_w, mono_cell_h, vp_w, vp_h);
            if let Some(cached) = layout_cache.vertex_runs.get_mut(&vertex_key) {
                cached.last_used_frame = layout_cache.frame_index;
                verts.extend(cached.vertices.iter().cloned());
                stats.note_prop_text_cache_hit();
                stats.note_prop_text_run(cached.glyph_count, cached.quad_count);
                continue;
            }
            stats.note_prop_text_cache_miss();

            let Some(layout) = layout_cache.layout_for_run(run, prop_atlas) else {
                continue;
            };
            let run_start = verts.len();

            let text_width_px = layout.text_width_px * scale;
            let fade = crate::ui::gpu_scene::TextFade::for_run(run, text_width_px, mono_cell_w);
            let align_extra_px = if fade.is_none() && run.align_width > 0.0 {
                (run.align_width * mono_cell_w - text_width_px).max(0.0)
                    * run.h_align.clamp(0.0, 1.0)
            } else {
                0.0
            };
            let base_x_px = run.col * mono_cell_w + align_extra_px;
            let base_y_px = run.row * mono_cell_h;

            // Vertical centering: place the baseline so the cap band is
            // centered within one mono cell height (widgets center text
            // assuming 1.0 cell units), then back out to the top of the glyph
            // raster, whose own baseline sits `descent` above its bottom edge.
            let baseline_px = crate::ui::glyph_atlas::centered_text_baseline_px(
                mono_cell_h,
                layout.cap_height_px,
                scale,
            );
            let y_offset = baseline_px - (layout.line_height_px - layout.descent_px) * scale;
            let mut run_quads = 0;

            for glyph in &layout.glyphs {
                if glyph.raster_w == 0 || glyph.raster_h == 0 {
                    continue;
                }

                let [u0, v0] = glyph.uv_min;
                let [u1, v1] = glyph.uv_max;

                // The atlas records the actual outline overhang and padding relative
                // to the pen, so italic and otherwise overhanging glyphs are not clipped.
                let gx0 = crate::ui::glyph_atlas::snap_glyph_origin_px(
                    base_x_px + (glyph.pen_x + glyph.offset_x) * scale,
                );
                let gy0 = crate::ui::glyph_atlas::snap_glyph_origin_px(base_y_px + y_offset);
                let gx1 = gx0 + glyph.raster_w as f32 * scale;
                let gy1 = gy0 + glyph.raster_h as f32 * scale;
                let (gx1, u1, fade0, fade1) = match fade {
                    Some(fade) => match fade.clip_quad(gx0, gx1, u0, u1) {
                        Some(cut) => cut,
                        // Glyphs come in pen order: the rest are past the cut too.
                        None => break,
                    },
                    None => (gx1, u1, 0.0, 0.0),
                };

                let x0 = ndc_x(gx0);
                let x1 = ndc_x(gx1);
                let y0 = ndc_y(gy0);
                let y1 = ndc_y(gy1);

                let gv = |px, py, u, v, fade: f32| Vertex {
                    position: [px, py],
                    uv: [u, v],
                    fg,
                    bg: [0.0, 0.0, 0.0, fade],
                };
                verts.extend_from_slice(&[
                    gv(x0, y0, u0, v0, fade0),
                    gv(x0, y1, u0, v1, fade0),
                    gv(x1, y0, u1, v0, fade1),
                    gv(x1, y0, u1, v0, fade1),
                    gv(x0, y1, u0, v1, fade0),
                    gv(x1, y1, u1, v1, fade1),
                ]);
                run_quads += 1;
            }
            let glyph_count = layout.glyphs.len();
            stats.note_prop_text_run(glyph_count, run_quads);
            layout_cache.vertex_runs.insert(
                vertex_key,
                CachedProportionalTextVertices {
                    vertices: verts[run_start..].to_vec(),
                    glyph_count,
                    quad_count: run_quads,
                    last_used_frame: layout_cache.frame_index,
                },
            );
        }
        verts
    }

    // ── Quad builder ──────────────────────────────────────────────────────────

    /// Convert a `RenderFrame` into a flat list of triangle vertices.
    ///
    /// Each cell becomes 6 vertices (2 triangles).
    /// Coordinate system:
    ///   - Screen pixel (0, 0) = top-left of window.
    ///   - Metal NDC: X ∈ [-1, +1] left→right, Y ∈ [-1, +1] bottom→top.
    ///   - Conversion: ndc_x = (px_x / vp_w) * 2 - 1
    ///                 ndc_y = 1 - (px_y / vp_h) * 2
    fn build_text_quads(
        frame: &RenderFrame,
        text_atlas: &mut GlyphAtlas,
        layout_cell_w: f32,
        layout_cell_h: f32,
        vp_w: f32,
        vp_h: f32,
        show_status: bool,
    ) -> Vec<Vertex> {
        build_text_quads_offset(
            frame,
            text_atlas,
            layout_cell_w,
            layout_cell_h,
            vp_w,
            vp_h,
            TextOffset::default(),
            theme::BG(),
            show_status,
        )
    }

    fn build_text_quads_offset(
        frame: &RenderFrame,
        text_atlas: &mut GlyphAtlas,
        layout_cell_w: f32,
        layout_cell_h: f32,
        vp_w: f32,
        vp_h: f32,
        offset: TextOffset,
        default_bg: Color,
        show_status: bool,
    ) -> Vec<Vertex> {
        let text_cell_w = (layout_cell_w * frame.text_cell_width_scale).max(1.0);
        let text_cell_h = (layout_cell_h * frame.text_cell_height_scale).max(1.0);
        let origin_x = offset.origin_col * layout_cell_w;
        let origin_y = offset.origin_row * layout_cell_h;
        let scroll_left = offset.scroll_left;
        let mut verts = Vec::with_capacity(frame.lines.len() * 80 * 6);

        let ndc_x = |px: f32| px / vp_w * 2.0 - 1.0;
        let ndc_y = |px: f32| 1.0 - px / vp_h * 2.0;
        let to_rgba = |c: Color| [c.r, c.g, c.b, c.a];

        for (row, line) in frame.lines.iter().enumerate() {
            for (col, cell) in line.iter().enumerate() {
                // The line-number gutter is pinned; scrolled text slides
                // under it and is not drawn there.
                let gutter = frame.text_gutter_cols as f32;
                let text_col = if col < frame.text_gutter_cols {
                    col as f32
                } else {
                    col as f32 - scroll_left
                };
                if col >= frame.text_gutter_cols && text_col < gutter {
                    continue;
                }
                let text_row = row as f32;
                let is_cursor = frame.cursor == Some((row, col));

                let x0_px = origin_x + text_col * text_cell_w;
                let x1_px = x0_px + text_cell_w;
                let y0_px = origin_y + text_row * text_cell_h;
                let y1_px = y0_px + text_cell_h;
                let x0 = ndc_x(x0_px);
                let x1 = ndc_x(x1_px);
                let y0 = ndc_y(y0_px);
                let y1 = ndc_y(y1_px);

                // Use a dedicated cursor fill so it stays legible over selection and syntax colors.
                let (fg, bg) = if is_cursor {
                    let cursor_bg = theme::CURSOR();
                    let cursor_fg = if cursor_bg.luma() >= 0.55 {
                        theme::BG()
                    } else {
                        theme::FG()
                    };
                    (to_rgba(cursor_fg), to_rgba(cursor_bg))
                } else {
                    (
                        to_rgba(cell.style.fg),
                        to_rgba(cell.style.bg.unwrap_or(default_bg)),
                    )
                };

                // Background quad — solid color, zero coverage glyph UV.
                let bg_v = |px, py| Vertex {
                    position: [px, py],
                    uv: [0.0, 0.0],
                    fg: bg,
                    bg,
                };
                verts.extend_from_slice(&[
                    bg_v(x0, y0),
                    bg_v(x0, y1),
                    bg_v(x1, y0),
                    bg_v(x1, y0),
                    bg_v(x0, y1),
                    bg_v(x1, y1),
                ]);

                // Glyph quad — skip spaces (cursor on space is handled by bg inversion above).
                if cell.ch == ' ' {
                    continue;
                }

                rasterize_char_px(
                    text_atlas,
                    cell.ch,
                    x0_px,
                    y0_px,
                    text_cell_w,
                    text_cell_h,
                    &CharCtx {
                        cell_w: text_cell_w,
                        cell_h: text_cell_h,
                        vp_w,
                        vp_h,
                        fg,
                        bg,
                    },
                    &mut verts,
                );
            }
        }

        // ── Status bar (placed at bottom of tile region) ─────────────────────
        let total_rows = (vp_h / layout_cell_h).floor() as usize;
        let status_row = if offset.origin_col == 0.0 && offset.origin_row == 0.0 {
            total_rows.saturating_sub(usize::from(show_status))
        } else {
            // Skip status bar for offset tiles — handled by tiled renderer
            return verts;
        };
        let status_bg = to_rgba(theme::STATUS_BG());
        let cell_w = layout_cell_w;
        let cell_h = layout_cell_h;
        let atlas = text_atlas;

        // ── Completion popup ─────────────────────────────────────────────────
        if let Some(comp) = &frame.completion {
            let label_w = comp
                .entries
                .iter()
                .map(|entry| {
                    entry.label.chars().count()
                        + entry
                            .category
                            .as_ref()
                            .map(|category| category.chars().count() + 2)
                            .unwrap_or(0)
                })
                .max()
                .unwrap_or(0)
                .max(12);
            let popup_col = comp.anchor.1;
            let popup_row = comp.anchor.0 + 1; // one row below the cursor

            let sel_bg = to_rgba(theme::COMP_SELECTED_BG());
            let unsel_bg = to_rgba(theme::COMP_UNSELECTED_BG());

            let x0 = ndc_x(popup_col as f32 * cell_w);
            let x1 = ndc_x((popup_col + label_w) as f32 * cell_w);
            for (i, entry) in comp.entries.iter().enumerate() {
                let row = popup_row + i;
                if row >= status_row {
                    break;
                }
                let y0 = ndc_y(row as f32 * cell_h); // top (larger NDC Y)
                let y1 = ndc_y((row + 1) as f32 * cell_h); // bottom
                let bg = if entry.selected { sel_bg } else { unsel_bg };
                let pop_fg = if entry.selected {
                    to_rgba(theme::COMP_SELECTED_FG())
                } else {
                    to_rgba(theme::COMP_FG())
                };
                let gv = |px, py, u, v| Vertex {
                    position: [px, py],
                    uv: [u, v],
                    fg: pop_fg,
                    bg,
                };

                verts.extend_from_slice(&[
                    gv(x0, y0, 0.0, 0.0),
                    gv(x0, y1, 0.0, 0.0),
                    gv(x1, y0, 0.0, 0.0),
                    gv(x1, y0, 0.0, 0.0),
                    gv(x0, y1, 0.0, 0.0),
                    gv(x1, y1, 0.0, 0.0),
                ]);

                for (j, ch) in entry.label.chars().enumerate() {
                    let ch_row = row;
                    let ch_col = popup_col + j;

                    rasterize_char(
                        atlas,
                        ch,
                        (ch_col as f32, ch_row as f32),
                        &CharCtx {
                            cell_w,
                            cell_h,
                            vp_w,
                            vp_h,
                            fg: pop_fg,
                            bg,
                        },
                        &mut verts,
                    );
                }

                // Category, right-aligned in the same row (skipped when the
                // label already fills the panel).
                let category_fg = to_rgba(theme::COMP_CATEGORY_FG());
                if let Some(category) = entry.category.as_ref().filter(|category| {
                    entry.label.chars().count() + category.chars().count() + 2 <= label_w
                }) {
                    let category_col = popup_col + label_w - category.chars().count();
                    for (j, ch) in category.chars().enumerate() {
                        rasterize_char(
                            atlas,
                            ch,
                            ((category_col + j) as f32, row as f32),
                            &CharCtx {
                                cell_w,
                                cell_h,
                                vp_w,
                                vp_h,
                                fg: category_fg,
                                bg,
                            },
                            &mut verts,
                        );
                    }
                }
            }

            // ── Doc panel (right of the list) ────────────────────────────────
            if let Some((title, body)) = &comp.doc {
                let doc_col = popup_col + label_w + 1;
                let doc_w: usize = 44;
                let doc_h = comp.entries.len().max(4);
                let doc_bg = to_rgba(theme::COMP_DOC_BG());
                let doc_fg = to_rgba(theme::COMP_DOC_FG());
                let title_fg = to_rgba(theme::COMP_DOC_TITLE_FG());

                // Background for the whole panel.
                let dx0 = ndc_x(doc_col as f32 * cell_w);
                let dx1 = ndc_x((doc_col + doc_w) as f32 * cell_w);
                let dy0 = ndc_y(popup_row as f32 * cell_h);
                let dy1 = ndc_y((popup_row + doc_h) as f32 * cell_h);
                let db = |px, py| Vertex {
                    position: [px, py],
                    uv: [0.0, 0.0],
                    fg: doc_bg,
                    bg: doc_bg,
                };
                verts.extend_from_slice(&[
                    db(dx0, dy0),
                    db(dx0, dy1),
                    db(dx1, dy0),
                    db(dx1, dy0),
                    db(dx0, dy1),
                    db(dx1, dy1),
                ]);

                // Title on row 0.
                let title_row = popup_row;
                if title_row < status_row {
                    for (j, ch) in title.chars().take(doc_w).enumerate() {
                        if ch == ' ' {
                            continue;
                        }
                        rasterize_char(
                            atlas,
                            ch,
                            ((doc_col + j) as f32, title_row as f32),
                            &CharCtx {
                                cell_w,
                                cell_h,
                                vp_w,
                                vp_h,
                                fg: title_fg,
                                bg: doc_bg,
                            },
                            &mut verts,
                        );
                    }
                }

                // Body lines starting at row 2 (row 1 is the blank separator).
                for (li, line) in body.iter().enumerate() {
                    let doc_row = popup_row + 2 + li;
                    if doc_row >= popup_row + doc_h || doc_row >= status_row {
                        break;
                    }
                    for (j, ch) in line.chars().take(doc_w).enumerate() {
                        if ch == ' ' {
                            continue;
                        }
                        rasterize_char(
                            atlas,
                            ch,
                            ((doc_col + j) as f32, doc_row as f32),
                            &CharCtx {
                                cell_w,
                                cell_h,
                                vp_w,
                                vp_h,
                                fg: doc_fg,
                                bg: doc_bg,
                            },
                            &mut verts,
                        );
                    }
                }
            }
        }

        // Tiled drawing owns its mode lines; offscreen callers can hide them.
        if !show_status { return verts; }

        // Fill the whole status row with background first.
        let total_cols = (vp_w / cell_w).floor() as usize;
        let sx0 = ndc_x(0.0);
        let sx1 = ndc_x(total_cols as f32 * cell_w);
        let sy0 = ndc_y(status_row as f32 * cell_h);
        let sy1 = ndc_y((status_row + 1) as f32 * cell_h);
        let sb = |px, py| Vertex {
            position: [px, py],
            uv: [0.0, 0.0],
            fg: status_bg,
            bg: status_bg,
        };
        verts.extend_from_slice(&[
            sb(sx0, sy0),
            sb(sx0, sy1),
            sb(sx1, sy0),
            sb(sx1, sy0),
            sb(sx0, sy1),
            sb(sx1, sy1),
        ]);
        push_horizontal_rule(
            &mut verts,
            0.0,
            status_row as f32 * cell_h,
            total_cols as f32 * cell_w,
            1.0,
            theme::STATUS_EDGE(),
            vp_w,
            vp_h,
        );

        // Render each styled character in the status row.
        for (col, cell) in frame.status_cells.iter().enumerate() {
            if col >= total_cols {
                break;
            }
            let ch = cell.ch;
            if ch == ' ' {
                continue;
            }
            let fg = to_rgba(cell.style.fg);
            let bg = to_rgba(cell.style.bg.unwrap_or(theme::STATUS_BG()));

            rasterize_char(
                atlas,
                ch,
                (col as f32, status_row as f32),
                &CharCtx {
                    cell_w,
                    cell_h,
                    vp_w,
                    vp_h,
                    fg,
                    bg,
                },
                &mut verts,
            );
        }

        verts
    }

    fn build_widget_primitive_quads(
        primitives: &[widget_render::GpuPrimitive],
        atlas: &mut GlyphAtlas,
        cell_w: f32,
        cell_h: f32,
        vp_w: f32,
        vp_h: f32,
    ) -> Vec<Vertex> {
        let mut verts = Vec::new();
        for primitive in primitives {
            match widget_render::innermost_primitive(primitive) {
                widget_render::GpuPrimitive::Rect(rect) => {
                    push_solid_rect_vertices(
                        rect.rect, rect.color, cell_w, cell_h, vp_w, vp_h, &mut verts,
                    );
                }
                widget_render::GpuPrimitive::ForegroundRect(_)
                | widget_render::GpuPrimitive::ForegroundMesh(_) => {}
                widget_render::GpuPrimitive::Quad(quad) => {
                    push_solid_quad_vertices(*quad, cell_w, cell_h, vp_w, vp_h, &mut verts);
                }
                widget_render::GpuPrimitive::Triangle(triangle) => {
                    push_solid_triangle_vertices(*triangle, cell_w, cell_h, vp_w, vp_h, &mut verts);
                }
                widget_render::GpuPrimitive::GlyphRun(run) => {
                    for (idx, ch) in run.text.chars().enumerate() {
                        if ch == ' ' {
                            continue;
                        }
                        rasterize_char(
                            atlas,
                            ch,
                            ((run.col + idx as i32) as f32, run.row),
                            &CharCtx {
                                cell_w,
                                cell_h,
                                vp_w,
                                vp_h,
                                fg: run.fg.to_rgba(),
                                bg: run.bg.to_rgba(),
                            },
                            &mut verts,
                        );
                    }
                }
                // Proportional text is rendered in a separate pass with its own atlas.
                widget_render::GpuPrimitive::ProportionalText(_) => {}
                widget_render::GpuPrimitive::PatchCable(_) => {}
                widget_render::GpuPrimitive::Circle(_) => {}
                widget_render::GpuPrimitive::Waveform(_) => {}
                widget_render::GpuPrimitive::Wavetable(_) => {}
                widget_render::GpuPrimitive::LiveSpectrogram(_) => {}
                widget_render::GpuPrimitive::Image(_) => {}
                widget_render::GpuPrimitive::WidgetInstance { .. } => {}
                widget_render::GpuPrimitive::PushClipRect(_)
                | widget_render::GpuPrimitive::PopClipRect
                | widget_render::GpuPrimitive::ZLayer { .. } => {}
            }
        }
        verts
    }

    fn build_foreground_rect_quads(
        primitives: &[widget_render::GpuPrimitive],
        cell_w: f32,
        cell_h: f32,
        vp_w: f32,
        vp_h: f32,
    ) -> Vec<Vertex> {
        let mut verts = Vec::new();
        for primitive in primitives {
            match widget_render::innermost_primitive(primitive) {
                widget_render::GpuPrimitive::ForegroundRect(rect) => {
                    push_solid_rect_vertices(
                        rect.rect, rect.color, cell_w, cell_h, vp_w, vp_h, &mut verts,
                    );
                }
                widget_render::GpuPrimitive::ForegroundMesh(mesh) => {
                    push_shaded_mesh_vertices(mesh, cell_w, cell_h, vp_w, vp_h, &mut verts);
                }
                _ => {}
            }
        }
        verts
    }

    fn build_circle_quads(
        primitives: &[widget_render::GpuPrimitive],
        cell_w: f32,
        cell_h: f32,
        vp_w: f32,
        vp_h: f32,
    ) -> Vec<Vertex> {
        let mut verts = Vec::new();
        for primitive in primitives {
            let widget_render::GpuPrimitive::Circle(circle) =
                widget_render::innermost_primitive(primitive)
            else {
                continue;
            };
            push_circle_fill_px(
                &mut verts,
                circle.center[0] * cell_w,
                circle.center[1] * cell_h,
                circle.radius_px,
                circle.color,
                circle.visible_half,
                vp_w,
                vp_h,
            );
        }
        verts
    }

    fn collect_image_primitives(
        primitives: &[widget_render::GpuPrimitive],
    ) -> Vec<widget_render::GpuImagePrimitive> {
        primitives
            .iter()
            .filter_map(
                |primitive| match widget_render::innermost_primitive(primitive) {
                    widget_render::GpuPrimitive::Image(image) => Some(image.clone()),
                    _ => None,
                },
            )
            .collect()
    }

    fn collect_waveform_primitives(
        primitives: &[widget_render::GpuPrimitive],
    ) -> Vec<widget_render::GpuWaveformPrimitive> {
        primitives
            .iter()
            .filter_map(
                |primitive| match widget_render::innermost_primitive(primitive) {
                    widget_render::GpuPrimitive::Waveform(waveform) => Some(waveform.clone()),
                    _ => None,
                },
            )
            .collect()
    }

    fn collect_wavetable_primitives(
        primitives: &[widget_render::GpuPrimitive],
    ) -> Vec<widget_render::GpuWavetablePrimitive> {
        primitives
            .iter()
            .filter_map(
                |primitive| match widget_render::innermost_primitive(primitive) {
                    widget_render::GpuPrimitive::Wavetable(wavetable) => Some(wavetable.clone()),
                    _ => None,
                },
            )
            .collect()
    }

    fn collect_live_spectrogram_primitives(
        primitives: &[widget_render::GpuPrimitive],
    ) -> Vec<widget_render::GpuLiveSpectrogramPrimitive> {
        primitives
            .iter()
            .filter_map(
                |primitive| match widget_render::innermost_primitive(primitive) {
                    widget_render::GpuPrimitive::LiveSpectrogram(spectrogram) => {
                        Some(spectrogram.clone())
                    }
                    _ => None,
                },
            )
            .collect()
    }

    fn collect_patch_cable_primitives(
        primitives: &[widget_render::GpuPrimitive],
        base_clip: ScissorRect,
        cell_w: f32,
        cell_h: f32,
        vp_w: f32,
        vp_h: f32,
    ) -> Vec<PatchCableDrawInstance> {
        // Some render paths draw a whole scene in one pass instead of first
        // splitting it into clip segments. Preserve the clip stack here too,
        // otherwise patcher cables escape their widget and paint over sibling
        // panes in captures and single-frame rendering.
        let mut clips = ClipStack::new(base_clip);
        let mut cables = Vec::new();
        for primitive in primitives {
            match primitive {
                widget_render::GpuPrimitive::PushClipRect(rect) => {
                    clips.push_cells(*rect, cell_w, cell_h);
                }
                widget_render::GpuPrimitive::PopClipRect => clips.pop(),
                _ => {
                    if let widget_render::GpuPrimitive::PatchCable(cable) =
                        widget_render::innermost_primitive(primitive)
                        && let Some(instance) = patch_cable_draw_instance_from_primitive(
                            cable,
                            clips.current(),
                            cell_w,
                            cell_h,
                            vp_w,
                            vp_h,
                        )
                    {
                        cables.push(instance);
                    }
                }
            }
        }
        cables
    }

    fn patch_cable_draw_instance_from_primitive(
        cable: &widget_render::GpuPatchCablePrimitive,
        clip: ScissorRect,
        cell_w: f32,
        cell_h: f32,
        vp_w: f32,
        vp_h: f32,
    ) -> Option<PatchCableDrawInstance> {
        let start = (cable.start[0] * cell_w, cable.start[1] * cell_h);
        let c1 = (cable.control1[0] * cell_w, cable.control1[1] * cell_h);
        let c2 = (cable.control2[0] * cell_w, cable.control2[1] * cell_h);
        let end = (cable.end[0] * cell_w, cable.end[1] * cell_h);
        let segment_y_px = cable.segment_row * cell_h;
        let corner_radius_px = cable.corner_radius_cells * cell_w.min(cell_h);
        let padding = cable.radius_px
            + widget_render::ui_design_px(widget_render::PATCH_CABLE_DRAW_PADDING_PX);
        let (min_x, max_x, min_y, max_y) = if cable.is_segmented {
            let needs_five = end.1 < segment_y_px;
            if needs_five {
                let clearance = corner_radius_px * 2.0;
                let turnaround_y = end.1 - clearance;
                let turnaround_x = end.0 - clearance;
                (
                    start.0.min(end.0).min(turnaround_x) - padding,
                    start.0.max(end.0).max(turnaround_x) + padding,
                    start.1.min(end.1).min(segment_y_px).min(turnaround_y) - padding,
                    start.1.max(end.1).max(segment_y_px).max(turnaround_y) + padding,
                )
            } else {
                (
                    start.0.min(end.0) - padding,
                    start.0.max(end.0) + padding,
                    start.1.min(end.1).min(segment_y_px) - padding,
                    start.1.max(end.1).max(segment_y_px) + padding,
                )
            }
        } else {
            (
                start.0.min(end.0).min(c1.0).min(c2.0) - padding,
                start.0.max(end.0).max(c1.0).max(c2.0) + padding,
                start.1.min(end.1).min(c1.1).min(c2.1) - padding,
                start.1.max(end.1).max(c1.1).max(c2.1) + padding,
            )
        };
        if min_x >= vp_w || max_x <= 0.0 || min_y >= vp_h || max_y <= 0.0 {
            return None;
        }
        let ndc_x = |px: f32| px / vp_w * 2.0 - 1.0;
        let ndc_y = |px: f32| 1.0 - px / vp_h * 2.0;
        Some(PatchCableDrawInstance {
            instance: PatchCableInstance {
                ndc_min: [ndc_x(min_x), ndc_y(min_y)],
                ndc_max: [ndc_x(max_x), ndc_y(max_y)],
                bounds_min: [min_x, min_y],
                bounds_max: [max_x, max_y],
                start: [start.0, start.1],
                control1: [c1.0, c1.1],
                control2: [c2.0, c2.1],
                end: [end.0, end.1],
                color: cable.color.to_rgba(),
                radius_px: cable.radius_px,
                is_segmented: if cable.is_segmented { 1.0 } else { 0.0 },
                segment_y_px,
                corner_radius_px,
                style: PATCH_CABLE_STYLE_PATCHER,
                plug_radius_px: 0.0,
                plug_levels: [0.0, 0.0],
                end_plug_color: [0.0; 4],
                dash_px: [cable.dash_px[0], cable.dash_px[1], 0.0, 0.0],
                alt_color: cable.alt_color.to_rgba(),
            },
            clip,
        })
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum ModPatchPortDirection {
        In,
        Out,
    }

    #[derive(Clone, Debug)]
    struct ModPatchPort {
        direction: ModPatchPortDirection,
        track: usize,
        source: usize,
        dest_kind: String,
        dest: usize,
        input: usize,
        active: bool,
        pending: bool,
        center_px: (f32, f32),
        /// Live signal level at this port (0..1), from the widget's bound
        /// `level` state; lights the plug hole of every cable ending here.
        level: f32,
        /// Half the port widget's smaller side, in framebuffer pixels: cables
        /// stop at the port ring instead of covering it.
        radius_px: f32,
        clip: ScissorRect,
        connected_sources: Vec<usize>,
        selected_sources: Vec<usize>,
        /// `:cable-hang`: how far the cables at this port sag (1 = stock).
        hang: f32,
        /// `:cable-opacity`: the unselected cables' alpha at this in port (1 = stock).
        opacity: f32,
    }

    fn collect_mod_patch_ports(
        node: &LayoutNode,
        col_off: f32,
        row_off: f32,
        cell_w: f32,
        cell_h: f32,
        visible_scissor: ScissorRect,
        out: &mut Vec<ModPatchPort>,
    ) {
        collect_mod_patch_port(node, col_off, row_off, cell_w, cell_h, visible_scissor, out);
        for child in &node.children {
            collect_mod_patch_ports(child, col_off, row_off, cell_w, cell_h, visible_scissor, out);
        }
    }

    fn collect_mod_patch_port(
        node: &LayoutNode,
        col_off: f32,
        row_off: f32,
        cell_w: f32,
        cell_h: f32,
        visible_scissor: ScissorRect,
        out: &mut Vec<ModPatchPort>,
    ) {
        if layout_node_bool_prop(node, "patch-port") {
            if let Some(direction) = mod_patch_port_direction(node) {
                let track = layout_node_usize_prop(node, "track");
                let dest_kind =
                    layout_node_string_prop(node, "dest-kind").unwrap_or_else(|| "track".into());
                let dest = layout_node_usize_prop(node, "dest").or(track);
                let Some(track_or_dest) = track.or(dest) else {
                    return;
                };
                let center_col = col_off + node.rect.col + node.rect.width * 0.5;
                let center_row = row_off + node.rect.row + node.rect.height * 0.5;
                let center_px = (center_col * cell_w, center_row * cell_h);
                let radius_px = mod_patch_port_radius_px(node, cell_w, cell_h);
                let level = layout_node_level_prop(node, "level");
                if center_px.0.is_finite() && center_px.1.is_finite() {
                    out.push(ModPatchPort {
                        direction,
                        track: track.unwrap_or(track_or_dest),
                        source: layout_node_usize_prop(node, "source")
                            .unwrap_or(track.unwrap_or(track_or_dest)),
                        dest_kind,
                        dest: dest.unwrap_or(track_or_dest),
                        input: layout_node_usize_prop(node, "input").unwrap_or(0),
                        active: layout_node_bool_prop(node, "active"),
                        pending: crate::widget_render::patch_port_pending(
                            &node.props,
                            track.unwrap_or(track_or_dest),
                        ),
                        center_px,
                        level,
                        radius_px,
                        clip: visible_scissor,
                        connected_sources: layout_node_usize_list_prop(node, "connected-sources"),
                        selected_sources: layout_node_usize_list_prop(node, "selected-sources"),
                        hang: crate::ui::gpu_geometry::cable_hang_prop(node),
                        opacity: crate::ui::gpu_geometry::cable_opacity_prop(node),
                    });
                }
            }
        }
    }

    /// A numeric prop that may be a literal or a reactive float binding, as the
    /// SDF widget resolves its own state props.
    fn layout_node_level_prop(node: &LayoutNode, key: &str) -> f32 {
        let value = match node
            .props
            .get(key)
            .or_else(|| node.props.get(&format!("shader-state-{key}")))
        {
            Some(Value::Number(value)) => *value,
            Some(Value::ReactiveRef { slot, .. }) => crate::reactive::read_float_slot(slot),
            _ => 0.0,
        };
        if value.is_finite() { value.clamp(0.0, 1.0) as f32 } else { 0.0 }
    }

    fn mod_patch_port_radius_px(node: &LayoutNode, cell_w: f32, cell_h: f32) -> f32 {
        let radius = (node.rect.width * cell_w).min(node.rect.height * cell_h) * 0.5;
        if radius.is_finite() {
            radius.max(0.0)
        } else {
            0.0
        }
    }

    fn mod_patch_port_direction(node: &LayoutNode) -> Option<ModPatchPortDirection> {
        match node.props.get("direction") {
            Some(Value::Keyword(value)) | Some(Value::String(value)) if value == "in" => {
                Some(ModPatchPortDirection::In)
            }
            Some(Value::Keyword(value)) | Some(Value::String(value)) if value == "out" => {
                Some(ModPatchPortDirection::Out)
            }
            _ => None,
        }
    }

    fn layout_node_usize_prop(node: &LayoutNode, key: &str) -> Option<usize> {
        match node.props.get(key) {
            Some(Value::Number(value)) if value.is_finite() && *value >= 0.0 => {
                Some(*value as usize)
            }
            _ => None,
        }
    }

    fn layout_node_string_prop(node: &LayoutNode, key: &str) -> Option<String> {
        match node.props.get(key) {
            Some(Value::String(value)) | Some(Value::Keyword(value)) => Some(value.clone()),
            _ => None,
        }
    }

    fn layout_node_bool_prop(node: &LayoutNode, key: &str) -> bool {
        matches!(node.props.get(key), Some(Value::Bool(true)))
    }

    fn layout_node_usize_list_prop(node: &LayoutNode, key: &str) -> Vec<usize> {
        let Some(Value::List(values)) = node.props.get(key) else {
            return Vec::new();
        };
        values
            .iter()
            .filter_map(|value| match &*value.borrow() {
                Value::Number(n) if n.is_finite() && *n >= 0.0 => Some(*n as usize),
                _ => None,
            })
            .collect()
    }

    fn build_mod_patch_cables(
        ports: &[ModPatchPort],
        vp_w: f32,
        vp_h: f32,
        cursor_px: (f32, f32),
    ) -> Vec<PatchCableDrawInstance> {
        let mut outputs = HashMap::new();
        for port in ports {
            if port.direction == ModPatchPortDirection::Out && port.active {
                outputs.insert(
                    port.source,
                    (port.center_px, port.clip, port.radius_px, port.level),
                );
            }
        }

        // App-wide cables (mixer mod routes, lane patchbay) use the solid style:
        // one flat themed colour with a dark rim, capped by a plug disc over each
        // port. The dedicated patch editor keeps its own look.
        let mut cables = Vec::new();
        let base_color = crate::theme::MOD_CABLE();
        let selected_color = crate::theme::MOD_CABLE_SELECTED();
        let preview_color = crate::theme::MOD_CABLE_PREVIEW();
    // An occupied input keeps the input colour under its plug, so it never
    // reads as one of the strip's outputs.
    let input_plug_color = crate::theme::MOD_PORT_INPUT();
        let lane_color = crate::theme::MOD_CABLE_LANE_TINT();
        let radius_px = widget_render::ui_design_px(SOLID_CABLE_RADIUS_DESIGN_PX);
    // Selected cables draw last, over every other cable.
    let mut selected_cables = Vec::new();
        for port in ports {
            if port.direction != ModPatchPortDirection::In {
                continue;
            }
            for source in &port.connected_sources {
                let Some((start, source_clip, source_radius, source_level)) =
                    outputs.get(source).copied()
                else {
                    continue;
                };
                let cable_clip = shared_endpoint_clip(source_clip, port.clip, vp_w, vp_h);
                let lane_tint = (port.input as f32 * 0.08).min(0.24);
                let is_selected = port
                    .selected_sources
                    .iter()
                    .any(|selected| selected == source);
                let color = if is_selected {
                    selected_color
                } else {
                    Color {
                        r: (base_color.r + lane_tint * lane_color.r).min(1.0),
                        g: (base_color.g + lane_tint * lane_color.g).min(1.0),
                        b: (base_color.b + lane_tint * lane_color.b).min(1.0),
                        // `:cable-opacity`: a dense view can let what is under
                        // its cables show through; the selected cable stays opaque.
                        a: base_color.a * port.opacity,
                    }
                };
                let path = SolidCablePath::hung(start, port.center_px, SOLID_CABLE_TENSION, port.hang);
                let plug_radius_px = source_radius.max(port.radius_px);
                let plug_levels = [source_level, port.level];
                push_solid_mod_patch_cable(
                    path,
                    radius_px,
                    plug_radius_px,
                    plug_levels,
                    color,
                    Some(input_plug_color),
                    cable_clip,
                    if is_selected { &mut selected_cables } else { &mut cables },
                    vp_w,
                    vp_h,
                );
            }
        }
        cables.append(&mut selected_cables);
        if let Some(source_port) = ports.iter().find(|port| {
            port.direction == ModPatchPortDirection::Out && port.active && port.pending
        }) {
            let path =
                SolidCablePath::hung(source_port.center_px, cursor_px, SOLID_CABLE_TENSION, source_port.hang);
            push_solid_mod_patch_cable(
                path,
                radius_px,
                source_port.radius_px,
                [source_port.level, 0.0],
                preview_color,
                None,
                source_port.clip,
                &mut cables,
                vp_w,
                vp_h,
            );
        }
        cables
    }

    fn full_viewport_scissor(vp_w: f32, vp_h: f32) -> ScissorRect {
        ScissorRect::full(
            vp_w.ceil().clamp(0.0, u32::MAX as f32) as u32,
            vp_h.ceil().clamp(0.0, u32::MAX as f32) as u32,
        )
    }

    fn mtl_scissor(rect: ScissorRect) -> MTLScissorRect {
        MTLScissorRect {
            x: rect.x as usize,
            y: rect.y as usize,
            width: rect.width as usize,
            height: rect.height as usize,
        }
    }

    fn shared_endpoint_clip(
        source_clip: ScissorRect,
        dest_clip: ScissorRect,
        vp_w: f32,
        vp_h: f32,
    ) -> ScissorRect {
        if source_clip == dest_clip {
            source_clip
        } else {
            full_viewport_scissor(vp_w, vp_h)
        }
    }

    fn nearest_mod_input_port<'a>(
        ports: &'a [ModPatchPort],
        source_track: usize,
        cursor_px: (f32, f32),
    ) -> Option<&'a ModPatchPort> {
        ports
            .iter()
            .filter(|port| {
                port.direction == ModPatchPortDirection::In
                    && port.active
                    && !(port.dest_kind == "track" && port.dest == source_track)
            })
            .min_by(|a, b| {
                let da = squared_distance_px(a.center_px, cursor_px);
                let db = squared_distance_px(b.center_px, cursor_px);
                da.partial_cmp(&db).unwrap_or(std::cmp::Ordering::Equal)
            })
    }

    fn squared_distance_px(a: (f32, f32), b: (f32, f32)) -> f32 {
        let dx = a.0 - b.0;
        let dy = a.1 - b.1;
        dx * dx + dy * dy
    }

    fn build_mod_patch_drag_highlight(
        ports: &[ModPatchPort],
        cursor_px: (f32, f32),
        vp_w: f32,
        vp_h: f32,
    ) -> Option<(Vec<Vertex>, ScissorRect)> {
        let Some(source_port) = ports.iter().find(|port| {
            port.direction == ModPatchPortDirection::Out && port.active && port.pending
        }) else {
            return None;
        };
        let Some(input_port) = nearest_mod_input_port(ports, source_port.track, cursor_px) else {
            return None;
        };
        let mut verts = Vec::new();
        let size = 13.5;
        let x = input_port.center_px.0 - size * 0.5;
        let y = input_port.center_px.1 - size * 0.5;
        push_rounded_rect_fill_px(
            &mut verts,
            x,
            y,
            size,
            size,
            size * 0.5,
            Color::rgba(0.30, 0.76, 1.0, 0.14),
            vp_w,
            vp_h,
        );
        push_rounded_rect_border_px(
            &mut verts,
            x,
            y,
            size,
            size,
            2.0,
            size * 0.5,
            Color::rgba(0.72, 0.95, 1.0, 0.92),
            vp_w,
            vp_h,
        );
        Some((verts, input_port.clip))
    }

    fn push_solid_mod_patch_cable(
        path: SolidCablePath,
        radius_px: f32,
        plug_radius_px: f32,
        plug_levels: [f32; 2],
        color: Color,
        end_plug_color: Option<Color>,
        clip: ScissorRect,
        cables: &mut Vec<PatchCableDrawInstance>,
        vp_w: f32,
        vp_h: f32,
    ) {
        if let Some(instance) = solid_cable_instance(
            path,
            radius_px,
            plug_radius_px,
            plug_levels,
            color.to_rgba(),
            end_plug_color.map_or([0.0; 4], Color::to_rgba),
            vp_w,
            vp_h,
        ) {
            cables.push(PatchCableDrawInstance { instance, clip });
        }
    }

    fn image_vertices(
        image: &widget_render::GpuImagePrimitive,
        image_w: u32,
        image_h: u32,
        uv_max: [f32; 2],
        cell_w: f32,
        cell_h: f32,
        vp_w: f32,
        vp_h: f32,
        rotation: f32,
    ) -> Vec<ImageVertex> {
        if image.rect.width <= 0.0 || image.rect.height <= 0.0 || image_w == 0 || image_h == 0 {
            return Vec::new();
        }
        let ndc_x = |px: f32| px / vp_w * 2.0 - 1.0;
        let ndc_y = |px: f32| 1.0 - px / vp_h * 2.0;
        let x0 = ndc_x(image.rect.col * cell_w);
        let x1 = ndc_x((image.rect.col + image.rect.width) * cell_w);
        let y0 = ndc_y(image.rect.row * cell_h);
        let y1 = ndc_y((image.rect.row + image.rect.height) * cell_h);

        let dst_aspect = (image.rect.width * cell_w) / (image.rect.height * cell_h).max(0.001);
        let src_aspect = image_w as f32 / (image_h as f32).max(1.0);
        let (mut u0, mut v0, mut u1, mut v1) = (0.0, 0.0, 1.0, 1.0);
        match image.fit {
            widget_render::ImageFit::Cover => {
                if src_aspect > dst_aspect {
                    let visible = dst_aspect / src_aspect;
                    u0 = (1.0 - visible) * 0.5;
                    u1 = 1.0 - u0;
                } else {
                    let visible = src_aspect / dst_aspect;
                    v0 = (1.0 - visible) * 0.5;
                    v1 = 1.0 - v0;
                }
            }
            widget_render::ImageFit::Contain | widget_render::ImageFit::Stretch => {}
        }
        u0 *= uv_max[0];
        u1 *= uv_max[0];
        v0 *= uv_max[1];
        v1 *= uv_max[1];

        if matches!(image.fit, widget_render::ImageFit::Contain) {
            let mut dx0 = x0;
            let mut dx1 = x1;
            let mut dy0 = y0;
            let mut dy1 = y1;
            if src_aspect > dst_aspect {
                let target_h = (image.rect.width * cell_w / src_aspect) / vp_h * 2.0;
                let mid = (y0 + y1) * 0.5;
                dy0 = mid + target_h * 0.5;
                dy1 = mid - target_h * 0.5;
            } else {
                let target_w = (image.rect.height * cell_h * src_aspect) / vp_w * 2.0;
                let mid = (x0 + x1) * 0.5;
                dx0 = mid - target_w * 0.5;
                dx1 = mid + target_w * 0.5;
            }
            return image_vertex_quad(
                dx0,
                dx1,
                dy0,
                dy1,
                u0,
                u1,
                v0,
                v1,
                image.opacity,
                image.radius_px,
                rotation,
                image.clip_circle,
                image.rect.width * cell_w,
                image.rect.height * cell_h,
            );
        }

        image_vertex_quad(
            x0,
            x1,
            y0,
            y1,
            u0,
            u1,
            v0,
            v1,
            image.opacity,
            image.radius_px,
            rotation,
            image.clip_circle,
            image.rect.width * cell_w,
            image.rect.height * cell_h,
        )
    }

    fn image_intersects_scissor(
        image: &widget_render::GpuImagePrimitive,
        scissor: ScissorRect,
        cell_w: f32,
        cell_h: f32,
    ) -> bool {
        let x0 = (image.rect.col * cell_w).floor() as isize;
        let y0 = (image.rect.row * cell_h).floor() as isize;
        let x1 = ((image.rect.col + image.rect.width) * cell_w).ceil() as isize;
        let y1 = ((image.rect.row + image.rect.height) * cell_h).ceil() as isize;
        let sx0 = scissor.x as isize;
        let sy0 = scissor.y as isize;
        let sx1 = scissor.x.saturating_add(scissor.width) as isize;
        let sy1 = scissor.y.saturating_add(scissor.height) as isize;
        x1 > sx0 && x0 < sx1 && y1 > sy0 && y0 < sy1
    }

    fn angular_distance(a: f32, b: f32) -> f32 {
        let tau = std::f32::consts::TAU;
        let mut d = (a - b).rem_euclid(tau);
        if d > std::f32::consts::PI {
            d = tau - d;
        }
        d.abs()
    }

    fn image_vertex_quad(
        x0: f32,
        x1: f32,
        y0: f32,
        y1: f32,
        u0: f32,
        u1: f32,
        v0: f32,
        v1: f32,
        opacity: f32,
        radius: f32,
        rotation: f32,
        clip_circle: bool,
        width_px: f32,
        height_px: f32,
    ) -> Vec<ImageVertex> {
        let half_size = [width_px.max(0.0) * 0.5, height_px.max(0.0) * 0.5];
        let clip_circle = if clip_circle { 1.0 } else { 0.0 };
        let v = |position, uv, local_pos| ImageVertex {
            position,
            uv,
            opacity,
            local_pos,
            half_size,
            radius,
            rotation,
            clip_circle,
        };
        vec![
            v([x0, y0], [u0, v0], [-half_size[0], -half_size[1]]),
            v([x0, y1], [u0, v1], [-half_size[0], half_size[1]]),
            v([x1, y0], [u1, v0], [half_size[0], -half_size[1]]),
            v([x1, y0], [u1, v0], [half_size[0], -half_size[1]]),
            v([x0, y1], [u0, v1], [-half_size[0], half_size[1]]),
            v([x1, y1], [u1, v1], [half_size[0], half_size[1]]),
        ]
    }

    fn push_horizontal_rule(
        verts: &mut Vec<Vertex>,
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        color: Color,
        vp_w: f32,
        vp_h: f32,
    ) {
        let ndc_x = |px: f32| px / vp_w * 2.0 - 1.0;
        let ndc_y = |px: f32| 1.0 - px / vp_h * 2.0;
        let rgba = color.to_rgba();
        let x0 = ndc_x(x);
        let x1 = ndc_x(x + width);
        let y0 = ndc_y(y);
        let y1 = ndc_y(y + height);
        let v = |px, py| Vertex {
            position: [px, py],
            uv: [0.0, 0.0],
            fg: rgba,
            bg: rgba,
        };
        verts.extend_from_slice(&[
            v(x0, y0),
            v(x0, y1),
            v(x1, y0),
            v(x1, y0),
            v(x0, y1),
            v(x1, y1),
        ]);
    }

    fn push_solid_triangle_vertices(
        triangle: widget_render::GpuTrianglePrimitive,
        cell_w: f32,
        cell_h: f32,
        vp_w: f32,
        vp_h: f32,
        verts: &mut Vec<Vertex>,
    ) {
        let ndc_x = |px: f32| px / vp_w * 2.0 - 1.0;
        let ndc_y = |px: f32| 1.0 - px / vp_h * 2.0;
        let rgba = triangle.color.to_rgba();
        let v = |point: [f32; 2]| Vertex {
            position: [ndc_x(point[0] * cell_w), ndc_y(point[1] * cell_h)],
            uv: [0.0, 0.0],
            fg: rgba,
            bg: rgba,
        };
        verts.extend_from_slice(&[
            v(triangle.points[0]),
            v(triangle.points[1]),
            v(triangle.points[2]),
        ]);
    }

    /// Gouraud-shaded triangle list: each vertex carries its own color, which
    /// the fragment shader interpolates (alpha included). Widgets use this to
    /// feather a stroke edge to fully transparent, which is what anti-aliases a
    /// curve. Dual-maintained with `gpu_scene::push_shaded_mesh_vertices`.
    fn push_shaded_mesh_vertices(
        mesh: &widget_render::GpuShadedMeshPrimitive,
        cell_w: f32,
        cell_h: f32,
        vp_w: f32,
        vp_h: f32,
        verts: &mut Vec<Vertex>,
    ) {
        let ndc_x = |px: f32| px / vp_w * 2.0 - 1.0;
        let ndc_y = |px: f32| 1.0 - px / vp_h * 2.0;
        for vertex in &mesh.vertices {
            let rgba = vertex.color.to_rgba();
            verts.push(Vertex {
                position: [
                    ndc_x(vertex.point[0] * cell_w),
                    ndc_y(vertex.point[1] * cell_h),
                ],
                uv: [0.0, 0.0],
                fg: rgba,
                bg: rgba,
            });
        }
    }

    fn push_rect_px(
        verts: &mut Vec<Vertex>,
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        color: Color,
        vp_w: f32,
        vp_h: f32,
    ) {
        push_rect_px_rgba(verts, x, y, width, height, color.to_rgba(), vp_w, vp_h);
    }

    fn rounded_rect_points_px(
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        radius: f32,
        segments_per_corner: usize,
    ) -> Vec<(f32, f32)> {
        if width <= 0.0 || height <= 0.0 {
            return Vec::new();
        }
        let radius = radius.clamp(0.0, width.min(height) * 0.5);
        if radius <= 0.0 {
            return vec![
                (x, y),
                (x + width, y),
                (x + width, y + height),
                (x, y + height),
            ];
        }

        let segments = segments_per_corner.max(2);
        let corners = [
            (x + width - radius, y + radius, -90.0f32, 0.0f32),
            (x + width - radius, y + height - radius, 0.0f32, 90.0f32),
            (x + radius, y + height - radius, 90.0f32, 180.0f32),
            (x + radius, y + radius, 180.0f32, 270.0f32),
        ];
        let mut points = Vec::with_capacity(corners.len() * (segments + 1));
        for (cx, cy, start_deg, end_deg) in corners {
            for i in 0..=segments {
                let t = i as f32 / segments as f32;
                let angle = (start_deg + (end_deg - start_deg) * t).to_radians();
                points.push((cx + angle.cos() * radius, cy + angle.sin() * radius));
            }
        }
        points
    }

    fn push_rounded_rect_fill_px(
        verts: &mut Vec<Vertex>,
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        radius: f32,
        color: Color,
        vp_w: f32,
        vp_h: f32,
    ) {
        if width <= 0.0 || height <= 0.0 {
            return;
        }
        let points = rounded_rect_points_px(x, y, width, height, radius, 8);
        if points.len() < 3 {
            return;
        }

        let ndc_x = |px: f32| px / vp_w * 2.0 - 1.0;
        let ndc_y = |px: f32| 1.0 - px / vp_h * 2.0;
        let rgba = color.to_rgba();
        let center = (x + width * 0.5, y + height * 0.5);
        let v = |point: (f32, f32)| Vertex {
            position: [ndc_x(point.0), ndc_y(point.1)],
            uv: [0.0, 0.0],
            fg: rgba,
            bg: rgba,
        };

        for i in 0..points.len() {
            let j = (i + 1) % points.len();
            verts.extend_from_slice(&[v(center), v(points[i]), v(points[j])]);
        }
    }

    fn push_circle_fill_px(
        verts: &mut Vec<Vertex>,
        cx: f32,
        cy: f32,
        radius: f32,
        color: Color,
        visible_half: widget_render::GpuCircleVisibleHalf,
        vp_w: f32,
        vp_h: f32,
    ) {
        if radius <= 0.0 {
            return;
        }
        let segments = match visible_half {
            widget_render::GpuCircleVisibleHalf::Full => 32usize,
            widget_render::GpuCircleVisibleHalf::Top
            | widget_render::GpuCircleVisibleHalf::Bottom => 16usize,
        };
        let ndc_x = |px: f32| px / vp_w * 2.0 - 1.0;
        let ndc_y = |px: f32| 1.0 - px / vp_h * 2.0;
        let rgba = color.to_rgba();
        let v = |px: f32, py: f32| Vertex {
            position: [ndc_x(px), ndc_y(py)],
            uv: [0.0, 0.0],
            fg: rgba,
            bg: rgba,
        };
        for i in 0..segments {
            let (start_angle, sweep) = match visible_half {
                widget_render::GpuCircleVisibleHalf::Full => (0.0, std::f32::consts::TAU),
                widget_render::GpuCircleVisibleHalf::Top => {
                    (std::f32::consts::PI, std::f32::consts::PI)
                }
                widget_render::GpuCircleVisibleHalf::Bottom => (0.0, std::f32::consts::PI),
            };
            let a0 = start_angle + (i as f32 / segments as f32) * sweep;
            let a1 = start_angle + ((i + 1) as f32 / segments as f32) * sweep;
            verts.extend_from_slice(&[
                v(cx, cy),
                v(cx + a0.cos() * radius, cy + a0.sin() * radius),
                v(cx + a1.cos() * radius, cy + a1.sin() * radius),
            ]);
        }
    }

    fn push_rounded_rect_border_px(
        verts: &mut Vec<Vertex>,
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        border_width: f32,
        radius: f32,
        color: Color,
        vp_w: f32,
        vp_h: f32,
    ) {
        if width <= 0.0 || height <= 0.0 || border_width <= 0.0 {
            return;
        }
        let inset = border_width.min(width * 0.5).min(height * 0.5);
        let radius = radius.clamp(0.0, width.min(height) * 0.5);
        let outer = rounded_rect_points_px(x, y, width, height, radius, 8);
        let inner = rounded_rect_points_px(
            x + inset,
            y + inset,
            (width - inset * 2.0).max(0.0),
            (height - inset * 2.0).max(0.0),
            (radius - inset).max(0.0),
            8,
        );
        if outer.len() < 3 || outer.len() != inner.len() {
            return;
        }

        let ndc_x = |px: f32| px / vp_w * 2.0 - 1.0;
        let ndc_y = |px: f32| 1.0 - px / vp_h * 2.0;
        let rgba = color.to_rgba();
        let v = |point: (f32, f32)| Vertex {
            position: [ndc_x(point.0), ndc_y(point.1)],
            uv: [0.0, 0.0],
            fg: rgba,
            bg: rgba,
        };

        for i in 0..outer.len() {
            let j = (i + 1) % outer.len();
            verts.extend_from_slice(&[
                v(outer[i]),
                v(inner[i]),
                v(outer[j]),
                v(outer[j]),
                v(inner[i]),
                v(inner[j]),
            ]);
        }
    }

    fn push_rect_px_rgba(
        verts: &mut Vec<Vertex>,
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        rgba: [f32; 4],
        vp_w: f32,
        vp_h: f32,
    ) {
        if width <= 0.0 || height <= 0.0 {
            return;
        }
        let ndc_x = |px: f32| px / vp_w * 2.0 - 1.0;
        let ndc_y = |px: f32| 1.0 - px / vp_h * 2.0;
        let x0 = ndc_x(x);
        let x1 = ndc_x(x + width);
        let y0 = ndc_y(y);
        let y1 = ndc_y(y + height);
        let v = |px, py| Vertex {
            position: [px, py],
            uv: [0.0, 0.0],
            fg: rgba,
            bg: rgba,
        };
        verts.extend_from_slice(&[
            v(x0, y0),
            v(x0, y1),
            v(x1, y0),
            v(x1, y0),
            v(x0, y1),
            v(x1, y1),
        ]);
    }

    fn push_text_cells(
        verts: &mut Vec<Vertex>,
        atlas: &mut GlyphAtlas,
        text: &str,
        col: usize,
        row: usize,
        max_cols: usize,
        fg: [f32; 4],
        bg: [f32; 4],
        cell_w: f32,
        cell_h: f32,
        vp_w: f32,
        vp_h: f32,
    ) {
        for (j, ch) in text.chars().take(max_cols).enumerate() {
            if ch == ' ' {
                continue;
            }
            rasterize_char(
                atlas,
                ch,
                ((col + j) as f32, row as f32),
                &CharCtx {
                    cell_w,
                    cell_h,
                    vp_w,
                    vp_h,
                    fg,
                    bg,
                },
                verts,
            );
        }
    }

    fn push_rounded_instance_cells(
        instances: &mut Vec<WidgetInstance>,
        col: f32,
        row: f32,
        width: f32,
        height: f32,
        color: Color,
        radius_px: f32,
        cell_w: f32,
        cell_h: f32,
        vp_w: f32,
        vp_h: f32,
    ) {
        push_rounded_instance_cells_rgba(
            instances,
            col,
            row,
            width,
            height,
            color.to_rgba(),
            cell_w,
            cell_h,
            vp_w,
            vp_h,
        );
        if let Some(instance) = instances.last_mut() {
            instance.corner_radius = normalized_overlay_radius(height, cell_h, radius_px);
        }
    }

    fn push_rounded_instance_cells_with_normalized_radius(
        instances: &mut Vec<WidgetInstance>,
        col: f32,
        row: f32,
        width: f32,
        height: f32,
        color: Color,
        normalized_radius: f32,
        cell_w: f32,
        cell_h: f32,
        vp_w: f32,
        vp_h: f32,
    ) {
        push_rounded_instance_cells_rgba(
            instances,
            col,
            row,
            width,
            height,
            color.to_rgba(),
            cell_w,
            cell_h,
            vp_w,
            vp_h,
        );
        if let Some(instance) = instances.last_mut() {
            instance.corner_radius = normalized_radius.clamp(0.001, 1.0);
        }
    }

    fn push_tile_tab_instance_cells(
        instances: &mut Vec<WidgetInstance>,
        col: f32,
        row: f32,
        width: f32,
        height: f32,
        fill: Color,
        border: Color,
        highlight: Color,
        shadow: Color,
        selected: f32,
        normalized_radius: f32,
        cell_w: f32,
        cell_h: f32,
        vp_w: f32,
        vp_h: f32,
    ) {
        push_rounded_instance_cells_rgba(
            instances,
            col,
            row,
            width,
            height,
            fill.to_rgba(),
            cell_w,
            cell_h,
            vp_w,
            vp_h,
        );
        if let Some(instance) = instances.last_mut() {
            instance.value_t = selected;
            instance.color_b = border.to_rgba();
            instance.color_c = highlight.to_rgba();
            instance.color_d = shadow.to_rgba();
            instance.corner_radius = normalized_radius.clamp(0.001, 1.0);
        }
    }

    fn push_rounded_instance_cells_rgba(
        instances: &mut Vec<WidgetInstance>,
        col: f32,
        row: f32,
        width: f32,
        height: f32,
        rgba: [f32; 4],
        cell_w: f32,
        cell_h: f32,
        vp_w: f32,
        vp_h: f32,
    ) {
        if width <= 0.0 || height <= 0.0 {
            return;
        }
        let ndc_x = |px: f32| px / vp_w * 2.0 - 1.0;
        let ndc_y = |px: f32| 1.0 - px / vp_h * 2.0;
        let x0 = ndc_x(col * cell_w);
        let x1 = ndc_x((col + width) * cell_w);
        let y0 = ndc_y(row * cell_h);
        let y1 = ndc_y((row + height) * cell_h);
        instances.push(WidgetInstance {
            ndc_min: [x0.min(x1), y1.min(y0)],
            ndc_max: [x0.max(x1), y1.max(y0)],
            value_t: 0.0,
            orientation: 0.0,
            itime: 0.0,
            uniform_a: [0.0; 4],
            uniform_b: [0.0; 4],
            uniform_c: [0.0; 4],
            uniform_d: [0.0; 4],
            color_a: rgba,
            color_b: rgba,
            color_c: rgba,
            color_d: rgba,
            corner_radius: normalized_overlay_radius(
                height,
                cell_h,
                widget_render::ui_design_px(7.0),
            ),
            pixel_aspect: if height > 0.0 {
                (width * cell_w) / (height * cell_h)
            } else {
                1.0
            },
        });
    }

    fn normalized_overlay_radius(height_cells: f32, cell_h: f32, radius_px: f32) -> f32 {
        if radius_px <= 0.0 || height_cells <= 0.0 || cell_h <= 0.0 {
            return 0.0;
        }
        ((radius_px * 2.0) / (height_cells * cell_h)).clamp(0.001, 0.5)
    }

    fn tile_chrome_instance_px(
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        radius_px: f32,
        border_width_px: f32,
        fill: Color,
        border: Color,
        vp_w: f32,
        vp_h: f32,
    ) -> Option<WidgetInstance> {
        if width <= 0.0 || height <= 0.0 || vp_w <= 0.0 || vp_h <= 0.0 {
            return None;
        }

        let radius_px = radius_px.clamp(0.0, width.min(height) * 0.5);
        let normalized_radius = if radius_px > 0.0 {
            ((radius_px * 2.0) / height).clamp(0.001, 1.0)
        } else {
            0.0
        };
        let ndc_x = |px: f32| px / vp_w * 2.0 - 1.0;
        let ndc_y = |px: f32| 1.0 - px / vp_h * 2.0;
        let x0 = ndc_x(x);
        let x1 = ndc_x(x + width);
        let y0 = ndc_y(y);
        let y1 = ndc_y(y + height);

        Some(WidgetInstance {
            ndc_min: [x0.min(x1), y1.min(y0)],
            ndc_max: [x0.max(x1), y1.max(y0)],
            value_t: 0.0,
            orientation: 0.0,
            itime: 0.0,
            uniform_a: [border_width_px.max(0.0), 0.0, 0.0, 0.0],
            uniform_b: [width, height, 0.0, 0.0],
            uniform_c: [0.0; 4],
            uniform_d: [0.0; 4],
            color_a: fill.to_rgba(),
            color_b: border.to_rgba(),
            color_c: [0.0; 4],
            color_d: [0.0; 4],
            corner_radius: normalized_radius,
            pixel_aspect: (width / height).max(0.0001),
        })
    }

    fn set_render_translation(enc: &ProtocolObject<dyn MTLRenderCommandEncoder>, translation: [f32; 2]) {
        let frame = [translation[0], translation[1],
            widget_render::sdf_widget::current_sdf_time_seconds(), 0.0];
        unsafe {
            enc.setVertexBytes_length_atIndex(
                NonNull::from(&frame).cast(), std::mem::size_of_val(&frame), 1);
        }
    }

    fn draw_widget_instances(
        enc: &ProtocolObject<dyn MTLRenderCommandEncoder>,
        device: &ProtocolObject<dyn MTLDevice>,
        upload_arena: &mut GpuUploadArena,
        stats: &mut RenderStats,
        pipeline: &ProtocolObject<dyn MTLRenderPipelineState>,
        instances: &[WidgetInstance],
    ) {
        if instances.is_empty() {
            return;
        }
        let Some(upload) = upload_arena.upload_slice(device, instances, stats) else {
            return;
        };
        set_render_translation(enc, [0.0, 0.0]);
        enc.setRenderPipelineState(pipeline);
        unsafe {
            enc.setVertexBuffer_offset_atIndex(Some(&upload.buffer), upload.offset, 0);
            if !damage_culled() { enc.drawPrimitives_vertexStart_vertexCount_instanceCount(
                MTLPrimitiveType::Triangle,
                0,
                6,
                instances.len() as _,
            ); }
        }
        stats.note_draw_command();
    }

    fn draw_vertices(
        enc: &ProtocolObject<dyn MTLRenderCommandEncoder>,
        device: &ProtocolObject<dyn MTLDevice>,
        upload_arena: &mut GpuUploadArena,
        stats: &mut RenderStats,
        pipeline: &ProtocolObject<dyn MTLRenderPipelineState>,
        texture: &ProtocolObject<dyn MTLTexture>,
        verts: &[Vertex],
    ) {
        if verts.is_empty() {
            return;
        }
        let Some(upload) = upload_arena.upload_slice(device, verts, stats) else {
            return;
        };
        set_render_translation(enc, [0.0, 0.0]);
        enc.setRenderPipelineState(pipeline);
        unsafe {
            enc.setVertexBuffer_offset_atIndex(Some(&upload.buffer), upload.offset, 0);
            enc.setFragmentTexture_atIndex(Some(texture), 0);
            if !damage_culled() { enc.drawPrimitives_vertexStart_vertexCount(
                MTLPrimitiveType::Triangle,
                0,
                verts.len() as _,
            ); }
        }
        stats.note_draw_command();
    }

    fn draw_patch_cable_instances(
        enc: &ProtocolObject<dyn MTLRenderCommandEncoder>,
        device: &ProtocolObject<dyn MTLDevice>,
        upload_arena: &mut GpuUploadArena,
        stats: &mut RenderStats,
        pipeline: &ProtocolObject<dyn MTLRenderPipelineState>,
        instances: &[PatchCableDrawInstance],
    ) {
        if instances.is_empty() {
            return;
        }
        enc.setRenderPipelineState(pipeline);

        let mut run_start = 0;
        while run_start < instances.len() {
            let clip = instances[run_start].clip;
            let mut run_end = run_start + 1;
            while run_end < instances.len() && instances[run_end].clip == clip {
                run_end += 1;
            }

            let run: Vec<PatchCableInstance> = instances[run_start..run_end]
                .iter()
                .map(|draw| draw.instance)
                .collect();
            let Some(upload) = upload_arena.upload_slice(device, run.as_slice(), stats) else {
                run_start = run_end;
                continue;
            };
            set_damage_scissor(&enc, mtl_scissor(clip));
            unsafe {
                enc.setVertexBuffer_offset_atIndex(Some(&upload.buffer), upload.offset, 0);
                if !damage_culled() { enc.drawPrimitives_vertexStart_vertexCount_instanceCount(
                    MTLPrimitiveType::Triangle,
                    0,
                    6,
                    run.len() as _,
                ); }
            }
            stats.note_draw_command();
            run_start = run_end;
        }
    }

    fn wrap_completion_doc_lines(lines: &[String], width: usize) -> Vec<String> {
        let width = width.max(8);
        let mut out = Vec::new();
        for line in lines {
            let mut current = String::new();
            for word in line.split_whitespace() {
                let current_len = current.chars().count();
                let word_len = word.chars().count();
                if current_len == 0 {
                    current.push_str(word);
                } else if current_len + 1 + word_len <= width {
                    current.push(' ');
                    current.push_str(word);
                } else {
                    out.push(current);
                    current = word.to_string();
                }
            }
            if !current.is_empty() {
                out.push(current);
            } else if line.trim().is_empty() {
                out.push(String::new());
            }
        }
        out
    }

    /// Split a flat list of primitives into ranges separated by clip markers.
    /// The backend-neutral clip stack owns cell-to-pixel rounding and nested
    /// intersections; Metal conversion happens only when a range is encoded.
    fn split_prim_segment_ranges(
        primitives: &[widget_render::GpuPrimitive],
        base_scissor: ScissorRect,
        cell_w: f32,
        cell_h: f32,
    ) -> Vec<(ScissorRect, Range<usize>)> {
        if !primitives.iter().any(|primitive| {
            matches!(
                primitive,
                widget_render::GpuPrimitive::PushClipRect(_)
                    | widget_render::GpuPrimitive::PopClipRect
            )
        }) {
            return vec![(base_scissor, 0..primitives.len())];
        }

        let mut segments = Vec::new();
        let mut clips = ClipStack::new(base_scissor);
        let mut seg_start = 0;

        for (i, prim) in primitives.iter().enumerate() {
            match prim {
                widget_render::GpuPrimitive::PushClipRect(rect) => {
                    if i > seg_start {
                        segments.push((clips.current(), seg_start..i));
                    }
                    clips.push_cells(*rect, cell_w, cell_h);
                    seg_start = i + 1;
                }
                widget_render::GpuPrimitive::PopClipRect => {
                    if i > seg_start {
                        segments.push((clips.current(), seg_start..i));
                    }
                    clips.pop();
                    seg_start = i + 1;
                }
                _ => {}
            }
        }
        if seg_start < primitives.len() {
            segments.push((clips.current(), seg_start..primitives.len()));
        }
        segments
    }

    fn z_ordered_primitive_layers(
        primitives: &[widget_render::GpuPrimitive],
    ) -> Vec<Vec<widget_render::GpuPrimitive>> {
        let has_layers = primitives
            .iter()
            .any(|primitive| matches!(primitive, widget_render::GpuPrimitive::ZLayer { .. }));
        if !has_layers {
            return vec![primitives.to_vec()];
        }
        let mut buckets: BTreeMap<i32, Vec<widget_render::GpuPrimitive>> = BTreeMap::new();
        for primitive in primitives {
            match primitive {
                widget_render::GpuPrimitive::ZLayer { z_index, primitive } => {
                    buckets
                        .entry(*z_index)
                        .or_default()
                        .push((**primitive).clone());
                }
                primitive => {
                    buckets.entry(0).or_default().push(primitive.clone());
                }
            }
        }
        buckets.into_values().collect()
    }

    /// Partition widget instances into background and foreground runs in a single pass.
    fn partition_widget_instance_runs(
        primitives: &[widget_render::GpuPrimitive],
    ) -> (
        Vec<(String, Vec<WidgetInstance>)>,
        Vec<(String, Vec<WidgetInstance>)>,
    ) {
        let mut bg_runs: Vec<(String, Vec<WidgetInstance>)> = Vec::new();
        let mut fg_runs: Vec<(String, Vec<WidgetInstance>)> = Vec::new();
        for primitive in primitives {
            if let widget_render::GpuPrimitive::WidgetInstance {
                widget_type,
                instance,
                is_background,
            } = widget_render::innermost_primitive(primitive)
            {
                let runs = if *is_background {
                    &mut bg_runs
                } else {
                    &mut fg_runs
                };
                if let Some((run_type, instances)) = runs.last_mut()
                    && run_type == widget_type
                {
                    instances.push(*instance);
                } else {
                    runs.push((widget_type.clone(), vec![*instance]));
                }
            }
        }
        (bg_runs, fg_runs)
    }

    fn extend_right_edge_primitive(
        prim: widget_render::GpuPrimitive,
        layout_width: f32,
        extra_cols: f32,
        cell_w: f32,
        vp_w: f32,
    ) -> widget_render::GpuPrimitive {
        if extra_cols <= 0.001 || layout_width <= 0.0 {
            return prim;
        }
        let reaches_right = |right: f32| (right - layout_width).abs() <= 0.01;
        match prim {
            widget_render::GpuPrimitive::ZLayer { z_index, primitive } => {
                widget_render::GpuPrimitive::ZLayer {
                    z_index,
                    primitive: Box::new(extend_right_edge_primitive(
                        *primitive,
                        layout_width,
                        extra_cols,
                        cell_w,
                        vp_w,
                    )),
                }
            }
            widget_render::GpuPrimitive::Rect(mut r) => {
                if reaches_right(r.rect.col + r.rect.width) {
                    r.rect.width += extra_cols;
                }
                widget_render::GpuPrimitive::Rect(r)
            }
            widget_render::GpuPrimitive::ForegroundRect(mut r) => {
                if reaches_right(r.rect.col + r.rect.width) {
                    r.rect.width += extra_cols;
                }
                widget_render::GpuPrimitive::ForegroundRect(r)
            }
            widget_render::GpuPrimitive::Quad(mut q) => {
                if reaches_right(q.x + q.width) {
                    q.width += extra_cols;
                }
                widget_render::GpuPrimitive::Quad(q)
            }
            widget_render::GpuPrimitive::Triangle(mut t) => {
                for point in &mut t.points {
                    if reaches_right(point[0]) {
                        point[0] += extra_cols;
                    }
                }
                widget_render::GpuPrimitive::Triangle(t)
            }
            widget_render::GpuPrimitive::ForegroundMesh(mut m) => {
                for vertex in &mut m.vertices {
                    if reaches_right(vertex.point[0]) {
                        vertex.point[0] += extra_cols;
                    }
                }
                widget_render::GpuPrimitive::ForegroundMesh(m)
            }
            widget_render::GpuPrimitive::ProportionalText(mut p) => {
                if p.align_width > 0.0 && reaches_right(p.col + p.align_width) {
                    p.align_width += extra_cols;
                }
                widget_render::GpuPrimitive::ProportionalText(p)
            }
            widget_render::GpuPrimitive::PatchCable(mut c) => {
                if reaches_right(c.end[0]) {
                    c.end[0] += extra_cols;
                    c.control2[0] += extra_cols;
                }
                widget_render::GpuPrimitive::PatchCable(c)
            }
            widget_render::GpuPrimitive::Circle(mut c) => {
                if reaches_right(c.center[0]) {
                    c.center[0] += extra_cols;
                }
                widget_render::GpuPrimitive::Circle(c)
            }
            widget_render::GpuPrimitive::Waveform(mut w) => {
                if reaches_right(w.rect.col + w.rect.width) {
                    w.rect.width += extra_cols;
                }
                widget_render::GpuPrimitive::Waveform(w)
            }
            widget_render::GpuPrimitive::Wavetable(mut w) => {
                if reaches_right(w.rect.col + w.rect.width) {
                    w.rect.width += extra_cols;
                }
                widget_render::GpuPrimitive::Wavetable(w)
            }
            widget_render::GpuPrimitive::LiveSpectrogram(mut s) => {
                if reaches_right(s.rect.col + s.rect.width) {
                    s.rect.width += extra_cols;
                }
                widget_render::GpuPrimitive::LiveSpectrogram(s)
            }
            widget_render::GpuPrimitive::Image(mut i) => {
                if reaches_right(i.rect.col + i.rect.width) {
                    i.rect.width += extra_cols;
                }
                widget_render::GpuPrimitive::Image(i)
            }
            widget_render::GpuPrimitive::WidgetInstance {
                widget_type,
                mut instance,
                is_background,
            } => {
                let local_right_ndc = -1.0 + (layout_width * cell_w / vp_w) * 2.0;
                if is_background && (instance.ndc_max[0] - local_right_ndc).abs() <= 0.002 {
                    let old_width = instance.ndc_max[0] - instance.ndc_min[0];
                    instance.ndc_max[0] += (extra_cols * cell_w / vp_w) * 2.0;
                    let new_width = instance.ndc_max[0] - instance.ndc_min[0];
                    if old_width > 0.0 {
                        instance.pixel_aspect *= new_width / old_width;
                    }
                }
                widget_render::GpuPrimitive::WidgetInstance {
                    widget_type,
                    instance,
                    is_background,
                }
            }
            widget_render::GpuPrimitive::PushClipRect(mut r) => {
                if reaches_right(r.col + r.width) {
                    r.width += extra_cols;
                }
                widget_render::GpuPrimitive::PushClipRect(r)
            }
            other => other,
        }
    }

    /// Offset a GpuPrimitive by (col_off, row_off) cells.
    /// For Rect/Quad/GlyphRun: shift cell coordinates.
    /// For WidgetInstance: shift NDC bounds using the pixel conversion.
    /// Offset a GpuPrimitive by (col_off, row_off) cells (signed for scroll).
    fn offset_primitive(
        prim: widget_render::GpuPrimitive,
        col_off: f32,
        row_off: f32,
        cell_w: f32,
        cell_h: f32,
        vp_w: f32,
        vp_h: f32,
    ) -> widget_render::GpuPrimitive {
        match prim {
            widget_render::GpuPrimitive::ZLayer { z_index, primitive } => {
                widget_render::GpuPrimitive::ZLayer {
                    z_index,
                    primitive: Box::new(offset_primitive(
                        *primitive, col_off, row_off, cell_w, cell_h, vp_w, vp_h,
                    )),
                }
            }
            widget_render::GpuPrimitive::Rect(mut r) => {
                r.rect.col += col_off;
                r.rect.row += row_off;
                widget_render::GpuPrimitive::Rect(r)
            }
            widget_render::GpuPrimitive::ForegroundRect(mut r) => {
                r.rect.col += col_off;
                r.rect.row += row_off;
                widget_render::GpuPrimitive::ForegroundRect(r)
            }
            widget_render::GpuPrimitive::ForegroundMesh(mut m) => {
                for vertex in &mut m.vertices {
                    vertex.point[0] += col_off;
                    vertex.point[1] += row_off;
                }
                widget_render::GpuPrimitive::ForegroundMesh(m)
            }
            widget_render::GpuPrimitive::Quad(mut q) => {
                q.x += col_off;
                q.y += row_off;
                widget_render::GpuPrimitive::Quad(q)
            }
            widget_render::GpuPrimitive::Triangle(mut t) => {
                for point in &mut t.points {
                    point[0] += col_off;
                    point[1] += row_off;
                }
                widget_render::GpuPrimitive::Triangle(t)
            }
            widget_render::GpuPrimitive::GlyphRun(mut g) => {
                g.col += col_off.round() as i32;
                g.row += row_off;
                widget_render::GpuPrimitive::GlyphRun(g)
            }
            widget_render::GpuPrimitive::ProportionalText(mut p) => {
                p.col += col_off;
                p.row += row_off;
                widget_render::GpuPrimitive::ProportionalText(p)
            }
            widget_render::GpuPrimitive::PatchCable(mut c) => {
                c.start[0] += col_off;
                c.start[1] += row_off;
                c.control1[0] += col_off;
                c.control1[1] += row_off;
                c.control2[0] += col_off;
                c.control2[1] += row_off;
                c.end[0] += col_off;
                c.end[1] += row_off;
                c.segment_row += row_off;
                widget_render::GpuPrimitive::PatchCable(c)
            }
            widget_render::GpuPrimitive::Circle(mut c) => {
                c.center[0] += col_off;
                c.center[1] += row_off;
                widget_render::GpuPrimitive::Circle(c)
            }
            widget_render::GpuPrimitive::Waveform(mut w) => {
                w.rect.col += col_off;
                w.rect.row += row_off;
                widget_render::GpuPrimitive::Waveform(w)
            }
            widget_render::GpuPrimitive::Wavetable(mut w) => {
                w.rect.col += col_off;
                w.rect.row += row_off;
                widget_render::GpuPrimitive::Wavetable(w)
            }
            widget_render::GpuPrimitive::LiveSpectrogram(mut s) => {
                s.rect.col += col_off;
                s.rect.row += row_off;
                widget_render::GpuPrimitive::LiveSpectrogram(s)
            }
            widget_render::GpuPrimitive::Image(mut i) => {
                i.rect.col += col_off;
                i.rect.row += row_off;
                widget_render::GpuPrimitive::Image(i)
            }
            widget_render::GpuPrimitive::WidgetInstance {
                widget_type,
                mut instance,
                is_background,
            } => {
                let ndc_dx = (col_off * cell_w / vp_w) * 2.0;
                let ndc_dy = -(row_off * cell_h / vp_h) * 2.0;
                instance.ndc_min[0] += ndc_dx;
                instance.ndc_max[0] += ndc_dx;
                instance.ndc_min[1] += ndc_dy;
                instance.ndc_max[1] += ndc_dy;
                widget_render::GpuPrimitive::WidgetInstance {
                    widget_type,
                    instance,
                    is_background,
                }
            }
            widget_render::GpuPrimitive::PushClipRect(mut r) => {
                r.col += col_off;
                r.row += row_off;
                widget_render::GpuPrimitive::PushClipRect(r)
            }
            widget_render::GpuPrimitive::PopClipRect => {
                widget_render::GpuPrimitive::PopClipRect
            }
        }
    }

    // ── Helpers ───────────────────────────────────────────────────────────────

    fn winit_mods_to_crossterm(mods: winit::keyboard::ModifiersState) -> KeyModifiers {
        let mut out = KeyModifiers::NONE;
        if mods.shift_key() {
            out |= KeyModifiers::SHIFT;
        }
        if mods.control_key() {
            out |= KeyModifiers::CONTROL;
        }
        if mods.alt_key() {
            out |= KeyModifiers::ALT;
        }
        if mods.super_key() {
            out |= KeyModifiers::SUPER;
        }
        out
    }

    fn translate_key(key: &Key, physical_key: &PhysicalKey, mods: KeyModifiers) -> Option<Event> {
        let code = if mods
            .intersects(KeyModifiers::ALT | KeyModifiers::CONTROL | KeyModifiers::SUPER)
        {
            translate_physical_shortcut_key(physical_key).or_else(|| translate_logical_key(key))?
        } else {
            translate_logical_key(key)?
        };
        Some(Event::Key(KeyEvent::new(code, mods)))
    }

    fn translate_key_with_state(
        key: &Key,
        physical_key: &PhysicalKey,
        mods: KeyModifiers,
        state: ElementState,
    ) -> Option<Event> {
        let code = if mods
            .intersects(KeyModifiers::ALT | KeyModifiers::CONTROL | KeyModifiers::SUPER)
        {
            translate_physical_shortcut_key(physical_key).or_else(|| translate_logical_key(key))?
        } else {
            translate_logical_key(key)?
        };
        let kind = match state {
            ElementState::Pressed => KeyEventKind::Press,
            ElementState::Released => KeyEventKind::Release,
        };
        Some(Event::Key(KeyEvent {
            code,
            modifiers: mods,
            kind,
            state: crossterm::event::KeyEventState::NONE,
        }))
    }

    fn translate_logical_key(key: &Key) -> Option<KeyCode> {
        let code = match key {
            Key::Named(named) => match named {
                NamedKey::Enter => KeyCode::Enter,
                NamedKey::Escape => KeyCode::Esc,
                NamedKey::Backspace => KeyCode::Backspace,
                NamedKey::Delete => KeyCode::Delete,
                NamedKey::Tab => KeyCode::Tab,
                NamedKey::Space => KeyCode::Char(' '),
                NamedKey::ArrowUp => KeyCode::Up,
                NamedKey::ArrowDown => KeyCode::Down,
                NamedKey::ArrowLeft => KeyCode::Left,
                NamedKey::ArrowRight => KeyCode::Right,
                NamedKey::Home => KeyCode::Home,
                NamedKey::End => KeyCode::End,
                NamedKey::PageUp => KeyCode::PageUp,
                NamedKey::PageDown => KeyCode::PageDown,
                _ => return None,
            },
            Key::Character(s) => KeyCode::Char(s.chars().next()?),
            _ => return None,
        };
        Some(code)
    }

    fn translate_physical_shortcut_key(key: &PhysicalKey) -> Option<KeyCode> {
        let PhysicalKey::Code(code) = key else {
            return None;
        };
        let code = match code {
            WinitKeyCode::KeyA => KeyCode::Char('a'),
            WinitKeyCode::KeyB => KeyCode::Char('b'),
            WinitKeyCode::KeyC => KeyCode::Char('c'),
            WinitKeyCode::KeyD => KeyCode::Char('d'),
            WinitKeyCode::KeyE => KeyCode::Char('e'),
            WinitKeyCode::KeyF => KeyCode::Char('f'),
            WinitKeyCode::KeyG => KeyCode::Char('g'),
            WinitKeyCode::KeyH => KeyCode::Char('h'),
            WinitKeyCode::KeyI => KeyCode::Char('i'),
            WinitKeyCode::KeyJ => KeyCode::Char('j'),
            WinitKeyCode::KeyK => KeyCode::Char('k'),
            WinitKeyCode::KeyL => KeyCode::Char('l'),
            WinitKeyCode::KeyM => KeyCode::Char('m'),
            WinitKeyCode::KeyN => KeyCode::Char('n'),
            WinitKeyCode::KeyO => KeyCode::Char('o'),
            WinitKeyCode::KeyP => KeyCode::Char('p'),
            WinitKeyCode::KeyQ => KeyCode::Char('q'),
            WinitKeyCode::KeyR => KeyCode::Char('r'),
            WinitKeyCode::KeyS => KeyCode::Char('s'),
            WinitKeyCode::KeyT => KeyCode::Char('t'),
            WinitKeyCode::KeyU => KeyCode::Char('u'),
            WinitKeyCode::KeyV => KeyCode::Char('v'),
            WinitKeyCode::KeyW => KeyCode::Char('w'),
            WinitKeyCode::KeyX => KeyCode::Char('x'),
            WinitKeyCode::KeyY => KeyCode::Char('y'),
            WinitKeyCode::KeyZ => KeyCode::Char('z'),
            WinitKeyCode::ArrowUp => KeyCode::Up,
            WinitKeyCode::ArrowDown => KeyCode::Down,
            WinitKeyCode::ArrowLeft => KeyCode::Left,
            WinitKeyCode::ArrowRight => KeyCode::Right,
            WinitKeyCode::Space => KeyCode::Char(' '),
            WinitKeyCode::Tab => KeyCode::Tab,
            WinitKeyCode::Backspace => KeyCode::Backspace,
            WinitKeyCode::Delete => KeyCode::Delete,
            WinitKeyCode::Enter => KeyCode::Enter,
            WinitKeyCode::Home => KeyCode::Home,
            WinitKeyCode::End => KeyCode::End,
            WinitKeyCode::PageUp => KeyCode::PageUp,
            WinitKeyCode::PageDown => KeyCode::PageDown,
            _ => return None,
        };
        Some(code)
    }

    fn translate_mouse_button(button: WMouseButton) -> Option<MouseButton> {
        match button {
            WMouseButton::Left => Some(MouseButton::Left),
            WMouseButton::Right => Some(MouseButton::Right),
            WMouseButton::Middle => Some(MouseButton::Middle),
            _ => None,
        }
    }

    fn enqueue_mouse_press(
        pending: &mut VecDeque<Event>,
        pending_move: &mut Option<Event>,
        press: Event,
    ) {
        // A coalesced move is otherwise delivered after everything queued,
        // and macOS reports one just ahead of every press. Left behind the
        // press it reaches the pressed widget as "pointer moved, no button
        // held" in the middle of the gesture the press began.
        if let Some(moved) = pending_move.take() {
            pending.push_back(moved);
        }
        pending.push_back(press);
    }

    fn enqueue_mouse_release(
        pending: &mut VecDeque<Event>,
        pending_drag: &mut Option<Event>,
        release: Event,
    ) {
        // Cursor movement is coalesced while a button is held. If release
        // arrives in the same winit pump, preserve the last movement before
        // release so consumers observe the complete pointer gesture.
        if let Some(drag) = pending_drag.take() {
            pending.push_back(drag);
        }
        pending.push_back(release);
    }

    mod mesh_pass;
    mod sdf_arrays_pass;
    mod surface_pass;

    #[cfg(feature = "capture-harness")]
    mod native_host_probe;
    #[cfg(feature = "capture-harness")]
    pub use native_host_probe::run as run_native_host_probe;

    #[cfg(test)]
    mod live_spectrogram_damage_tests {
        use super::*;

        fn publish(key: &str, revision: u64) {
            live_audio::publish_spectrogram_frame(key, live_audio::SpectrogramFrame {
                revision, bins: 2, time_slices: 1, write_head: 0, sample_rate: 48_000.0,
                waterfall: Arc::new(vec![0.0; 2]), smoothed: Arc::new(vec![0.0; 2]),
            });
        }

        /// New audio data repaints no run, so the run that draws the
        /// spectrum has to be reported as damaged on its own: otherwise the
        /// EQ's spectrum stands still until the periodic full redraw.
        #[test]
        fn new_spectrogram_data_damages_the_run_that_draws_it() {
            let key = "test:live-spectrogram-damage";
            let color = Color::rgba(0.0, 0.0, 0.0, 1.0);
            // As in a patcher node or the EQ editor: the spectrogram shares
            // its run with other primitives.
            let primitives = std::rc::Rc::new(vec![
                widget_render::GpuPrimitive::Rect(widget_render::GpuRectPrimitive {
                    rect: Rect { col: 0.0, row: 0.0, width: 40.0, height: 12.0 }, color,
                }),
                widget_render::GpuPrimitive::ZLayer {
                    z_index: 1,
                    primitive: Box::new(widget_render::GpuPrimitive::LiveSpectrogram(
                        widget_render::GpuLiveSpectrogramPrimitive {
                            rect: Rect { col: 1.0, row: 2.0, width: 30.0, height: 8.0 },
                            data_key: key.to_string(), mode: 1, freq_scale: 0, min_hz: 20.0, max_hz: 20_000.0,
                            min_color: color, mid_color: color, max_color: color,
                            eq_line_color: color, eq_fill_color: color, background_color: color,
                        },
                    )),
                },
            ]);
            let runs = || vec![widget_render::retained_scene::PreparedRun {
                widget_id: 7, ordinal: 0, revision: 1,
                primitives: std::rc::Rc::clone(&primitives), translation: [0.0, 0.0],
            }];
            let mut retained = RetainedTilePrimitives::default();
            let update = |retained: &mut RetainedTilePrimitives| {
                let mut changed = Vec::new();
                retained.update(0, runs(), [0.0, 0.0], 40.0, 0.0, &mut changed);
                // Only the spectrogram is damaged, not the rest of its run.
                assert!(changed.iter().all(|run| run.primitives.len() == 1));
                changed.len()
            };

            publish(key, 1);
            update(&mut retained);
            assert_eq!(update(&mut retained), 0, "unchanged data must not damage the run");

            publish(key, 2);
            assert_eq!(update(&mut retained), 1, "a new frame must damage the run");
            assert_eq!(update(&mut retained), 0, "the new frame is drawn once");

            live_audio::set_spectrogram_scroll_phase(key, 0.5);
            assert_eq!(update(&mut retained), 1, "a scrolled waterfall must damage the run");
        }
    }

    #[cfg(test)]
    mod input_queue_tests {
        use super::*;

        fn mouse_event(kind: MouseEventKind, column: u16, row: u16) -> Event {
            Event::Mouse(MouseEvent {
                kind,
                column,
                row,
                modifiers: KeyModifiers::NONE,
            })
        }

        #[test]
        fn native_queue_drain_preserves_priority_and_coalesced_pointer_order() {
            let mut backend = MetalBackend::new_capture(100, 100).ok().expect("Metal backend");
            backend.close_requested = true;
            backend.pending_file_drops.push_back((vec![PathBuf::from("test.wav")], Some((3.0, 4.0))));
            let down = mouse_event(MouseEventKind::Down(MouseButton::Left), 3, 4);
            let drag = mouse_event(MouseEventKind::Drag(MouseButton::Left), 5, 4);
            let moved = mouse_event(MouseEventKind::Moved, 6, 4);
            backend.pending.push_back(down.clone());
            backend.pending_drag = Some(drag.clone());
            backend.pending_move = Some(moved.clone());
            assert!(backend.has_queued_host_input());
            assert_eq!(backend.next_queued_backend_event(), Some(BackendEvent::Quit));
            assert_eq!(backend.next_queued_backend_event(), Some(BackendEvent::FileDrop(vec![PathBuf::from("test.wav")], Some((3.0, 4.0)))));
            for event in [down, drag, moved] {
                assert_eq!(backend.next_queued_backend_event(), Some(BackendEvent::Terminal(event)));
            }
            assert!(!backend.has_queued_host_input());
            assert_eq!(backend.next_queued_backend_event(), None);
        }

        #[test]
        fn press_queues_the_coalesced_move_before_mouse_down() {
            let mut pending = VecDeque::new();
            let moved = mouse_event(MouseEventKind::Moved, 17, 4);
            let press = mouse_event(MouseEventKind::Down(MouseButton::Left), 17, 4);
            let mut pending_move = Some(moved.clone());

            enqueue_mouse_press(&mut pending, &mut pending_move, press.clone());

            assert!(pending_move.is_none());
            assert_eq!(pending, VecDeque::from([moved, press]));
        }

        #[test]
        fn release_queues_final_coalesced_drag_before_mouse_up() {
            let mut pending = VecDeque::new();
            let mut pending_drag =
                Some(mouse_event(MouseEventKind::Drag(MouseButton::Left), 17, 4));
            let release = mouse_event(MouseEventKind::Up(MouseButton::Left), 17, 4);

            enqueue_mouse_release(&mut pending, &mut pending_drag, release);

            assert!(pending_drag.is_none());
            assert!(matches!(
                pending.pop_front(),
                Some(Event::Mouse(MouseEvent {
                    kind: MouseEventKind::Drag(MouseButton::Left),
                    column: 17,
                    row: 4,
                    ..
                }))
            ));
            assert!(matches!(
                pending.pop_front(),
                Some(Event::Mouse(MouseEvent {
                    kind: MouseEventKind::Up(MouseButton::Left),
                    column: 17,
                    row: 4,
                    ..
                }))
            ));
            assert!(pending.is_empty());
        }
    }

    #[cfg(test)]
    mod render_dispatch_tests {
        use super::*;
        use crate::layout::LayoutNode;
        use crate::live_audio::{SpectrogramFrame, clear_spectrogram_frames};
        use crate::vm::Value;
        use crate::widget_render::{GpuPrimitive, WidgetViewport};
        use std::sync::Arc;

        fn prop_string(value: &str) -> Value {
            Value::String(value.to_string())
        }

        fn prop_number(value: f64) -> Value {
            Value::Number(value)
        }

        fn prop_keyword(value: &str) -> Value {
            Value::Keyword(value.to_string())
        }

        fn layout_node(widget_type: &str, props: HashMap<String, Value>) -> LayoutNode {
            LayoutNode {
                widget_id: 1,
                stable_widget_id: None,
                subtree_root_id: None,
                parent_subtree_root_id: None,
                stable_key: None,
                widget_type: widget_type.to_string(),
                rect: Rect {
                    col: 0.0,
                    row: 0.0,
                    width: 10.0,
                    height: 4.0,
                },
                props,
                children: Vec::new(),
                focusable: false,
                animation: Default::default(),
            }
        }

        fn unwrap_backend<T>(result: Result<T, BackendError>, context: &str) -> T {
            match result {
                Ok(value) => value,
                Err(_) => panic!("{context}"),
            }
        }

        fn unwrap_option<T>(option: Option<T>, context: &str) -> T {
            match option {
                Some(value) => value,
                None => panic!("{context}"),
            }
        }

        fn publish_synthetic_spectrogram_frame(data_key: &str) {
            let bins = 64usize;
            let time_slices = 32usize;
            let mut waterfall = vec![0.0f32; bins * time_slices];
            for time in 0..time_slices {
                for bin in 0..bins {
                    let ridge =
                        ((bin as f32 - (time as f32 * 1.7 + 8.0)).abs() / 8.0).clamp(0.0, 1.0);
                    let floor = bin as f32 / bins as f32 * 0.22;
                    waterfall[time * bins + bin] = (1.0 - ridge).max(floor);
                }
            }
            let smoothed = (0..bins)
                .map(|bin| {
                    let x = bin as f32 / (bins - 1) as f32;
                    (0.16 + (x * std::f32::consts::PI * 3.0).sin().abs() * 0.74).clamp(0.0, 1.0)
                })
                .collect::<Vec<_>>();
            crate::live_audio::publish_spectrogram_frame(
                data_key,
                SpectrogramFrame {
                    revision: 1,
                    bins: bins as u32,
                    time_slices: time_slices as u32,
                    write_head: 9,
                    sample_rate: 48_000.0,
                    waterfall: Arc::new(waterfall),
                    smoothed: Arc::new(smoothed),
                },
            );
        }

        fn publish_high_frequency_spectrogram_frame(data_key: &str) {
            let bins = 1024usize;
            let time_slices = 32usize;
            let ridge_bin = 512usize;
            let mut waterfall = vec![0.0f32; bins * time_slices];
            for time in 0..time_slices {
                waterfall[time * bins + ridge_bin] = 0.45;
            }
            let mut smoothed = vec![0.0f32; bins];
            smoothed[ridge_bin] = 0.45;
            crate::live_audio::publish_spectrogram_frame(
                data_key,
                SpectrogramFrame {
                    revision: 1,
                    bins: bins as u32,
                    time_slices: time_slices as u32,
                    write_head: 0,
                    sample_rate: 48_000.0,
                    waterfall: Arc::new(waterfall),
                    smoothed: Arc::new(smoothed),
                },
            );
        }

        fn publish_low_level_eq_spectrogram_frame(data_key: &str) {
            let bins = 256usize;
            let time_slices = 32usize;
            let waterfall = vec![0.0f32; bins * time_slices];
            let smoothed = vec![0.024f32; bins];
            crate::live_audio::publish_spectrogram_frame(
                data_key,
                SpectrogramFrame {
                    revision: 1,
                    bins: bins as u32,
                    time_slices: time_slices as u32,
                    write_head: 0,
                    sample_rate: 48_000.0,
                    waterfall: Arc::new(waterfall),
                    smoothed: Arc::new(smoothed),
                },
            );
        }

        fn compile_live_spectrogram_pipeline(
            backend: &MetalBackend,
        ) -> Retained<ProtocolObject<dyn MTLRenderPipelineState>> {
            let lib = match backend.device.newLibraryWithSource_options_error(
                &NSString::from_str(LIVE_SPECTROGRAM_SHADER_SRC),
                None,
            ) {
                Ok(lib) => lib,
                Err(_) => panic!("compile live spectrogram shader"),
            };
            let vert = unwrap_option(
                lib.newFunctionWithName(&NSString::from_str("live_spectrogram_vert")),
                "live spectrogram vertex function",
            );
            let frag = unwrap_option(
                lib.newFunctionWithName(&NSString::from_str("live_spectrogram_frag")),
                "live spectrogram fragment function",
            );
            let desc = MTLRenderPipelineDescriptor::new();
            desc.setVertexFunction(Some(&vert));
            desc.setFragmentFunction(Some(&frag));
            let attach = unsafe { desc.colorAttachments().objectAtIndexedSubscript(0) };
            attach.setPixelFormat(MTLPixelFormat::BGRA8Unorm);
            attach.setBlendingEnabled(true);
            attach.setSourceRGBBlendFactor(MTLBlendFactor::SourceAlpha);
            attach.setDestinationRGBBlendFactor(MTLBlendFactor::OneMinusSourceAlpha);
            attach.setSourceAlphaBlendFactor(MTLBlendFactor::One);
            attach.setDestinationAlphaBlendFactor(MTLBlendFactor::OneMinusSourceAlpha);
            match backend
                .device
                .newRenderPipelineStateWithDescriptor_error(&desc)
            {
                Ok(pipeline) => pipeline,
                Err(_) => panic!("create live spectrogram pipeline"),
            }
        }

        fn render_live_spectrogram_pixels_with_frame(
            mode: u32,
            publish_frame: fn(&str),
        ) -> Vec<u8> {
            let width = 360usize;
            let height = 220usize;
            let mut backend = unwrap_backend(
                MetalBackend::new_capture(width as u32, height as u32),
                "capture backend",
            );
            let pipeline = compile_live_spectrogram_pipeline(&backend);
            let props = if mode == 1 {
                HashMap::from([("mode".to_string(), Value::Keyword("eq".to_string()))])
            } else {
                HashMap::new()
            };
            let request = widget_render::spectrogram::request_from_props(&props);
            publish_frame(&request.data_key);

            let desc = MTLTextureDescriptor::new();
            desc.setPixelFormat(MTLPixelFormat::BGRA8Unorm);
            unsafe {
                desc.setWidth(width);
                desc.setHeight(height);
            }
            desc.setStorageMode(MTLStorageMode::Shared);
            desc.setUsage(MTLTextureUsage::RenderTarget | MTLTextureUsage::ShaderRead);
            let texture = unwrap_option(
                backend.device.newTextureWithDescriptor(&desc),
                "offscreen live spectrogram texture",
            );

            let render_desc = MTLRenderPassDescriptor::new();
            let attach = unsafe { render_desc.colorAttachments().objectAtIndexedSubscript(0) };
            attach.setTexture(Some(&texture));
            attach.setLoadAction(MTLLoadAction::Clear);
            attach.setClearColor(MTLClearColor {
                red: theme::BG().r as f64,
                green: theme::BG().g as f64,
                blue: theme::BG().b as f64,
                alpha: 1.0,
            });
            attach.setStoreAction(MTLStoreAction::Store);

            let command_buffer =
                unwrap_option(backend.command_queue.commandBuffer(), "command buffer");
            let buffer_frame = backend.geometry_pool.begin_frame(command_buffer.clone());
            let encoder = unwrap_option(
                command_buffer.renderCommandEncoderWithDescriptor(&render_desc),
                "render command encoder",
            );
            encoder.setScissorRect(MTLScissorRect {
                x: 0,
                y: 0,
                width,
                height,
            });
            backend.upload_arena.begin_frame(&mut backend.stats);
            let primitive = widget_render::GpuLiveSpectrogramPrimitive {
                rect: Rect {
                    col: 1.0,
                    row: 1.0,
                    width: 34.0,
                    height: 9.0,
                },
                data_key: request.data_key,
                mode,
                freq_scale: 0,
                min_hz: 80.0,
                max_hz: 16_000.0,
                min_color: Color::rgba(0.04, 0.04, 0.10, 1.0),
                mid_color: Color::rgba(0.12, 0.68, 0.86, 1.0),
                max_color: Color::rgba(1.00, 0.74, 0.30, 1.0),
                eq_line_color: Color::rgba(0.78, 0.98, 1.0, 1.0),
                eq_fill_color: Color::rgba(0.18, 0.78, 0.86, 0.26),
                background_color: theme::BG(),
            };
            backend.draw_live_spectrogram_primitives(
                &encoder,
                &pipeline,
                &[primitive],
                8.0,
                16.0,
                width as f32,
                height as f32,
            );
            encoder.endEncoding();
            buffer_frame.submit();
            backend.upload_arena.finish_frame(command_buffer.clone());
            command_buffer.waitUntilCompleted();

            let bytes_per_row = width * 4;
            let mut bgra = vec![0u8; bytes_per_row * height];
            unsafe {
                texture.getBytes_bytesPerRow_fromRegion_mipmapLevel(
                    NonNull::new(bgra.as_mut_ptr().cast()).unwrap(),
                    bytes_per_row,
                    MTLRegion {
                        origin: MTLOrigin { x: 0, y: 0, z: 0 },
                        size: MTLSize {
                            width,
                            height,
                            depth: 1,
                        },
                    },
                    0,
                );
            }
            bgra
        }

        fn render_live_spectrogram_pixels(mode: u32) -> Vec<u8> {
            render_live_spectrogram_pixels_with_frame(mode, publish_synthetic_spectrogram_frame)
        }

        fn assert_pixels_have_non_background_values(bgra: &[u8]) {
            let background = &bgra[0..4];
            let changed = bgra
                .chunks_exact(4)
                .filter(|pixel| {
                    pixel[0].abs_diff(background[0]) as u32
                        + pixel[1].abs_diff(background[1]) as u32
                        + pixel[2].abs_diff(background[2]) as u32
                        > 18
                })
                .count();
            assert!(
                changed > 500,
                "expected rendered spectrogram to change pixels, changed={changed}"
            );
        }

        fn changed_pixels_in_rect(
            bgra: &[u8],
            width: usize,
            x0: usize,
            y0: usize,
            x1: usize,
            y1: usize,
        ) -> usize {
            let background = &bgra[0..4];
            let mut changed = 0usize;
            for y in y0..y1 {
                for x in x0..x1 {
                    let offset = (y * width + x) * 4;
                    let pixel = &bgra[offset..offset + 4];
                    let delta = pixel[0].abs_diff(background[0]) as u32
                        + pixel[1].abs_diff(background[1]) as u32
                        + pixel[2].abs_diff(background[2]) as u32;
                    if delta > 18 {
                        changed += 1;
                    }
                }
            }
            changed
        }

        fn rect_contains(outer: Rect, inner: Rect) -> bool {
            inner.col >= outer.col
                && inner.row >= outer.row
                && inner.col + inner.width <= outer.col + outer.width
                && inner.row + inner.height <= outer.row + outer.height
        }

        fn widget_instance_rect(instance: &WidgetInstance, viewport: WidgetViewport) -> Rect {
            let ndc_x_to_col = |x: f32| ((x + 1.0) * 0.5 * viewport.vp_w) / viewport.cell_w;
            let ndc_y_to_row = |y: f32| ((1.0 - y) * 0.5 * viewport.vp_h) / viewport.cell_h;
            let left = ndc_x_to_col(instance.ndc_min[0]);
            let right = ndc_x_to_col(instance.ndc_max[0]);
            let top = ndc_y_to_row(instance.ndc_min[1]);
            let bottom = ndc_y_to_row(instance.ndc_max[1]);
            Rect {
                col: left.min(right),
                row: top.min(bottom),
                width: (right - left).abs(),
                height: (bottom - top).abs(),
            }
        }

        #[test]
        fn metal_button_background_is_not_followed_by_covering_box_rect() {
            let viewport = WidgetViewport {
                cell_w: 10.0,
                cell_h: 10.0,
                vp_w: 400.0,
                vp_h: 240.0,
                time_seconds: 0.0,
                focused_widget_id: None,
                focused_branch: false,
                overlay_viewport_bottom: 24.0,
                scroll_top: 0.0,
                scroll_left: 0.0,
                inherited_hover: false,
            };

            let button = LayoutNode {
                widget_id: 2,
                stable_widget_id: None,
                subtree_root_id: None,
                parent_subtree_root_id: None,
                stable_key: None,
                widget_type: "button".to_string(),
                rect: Rect {
                    col: 2.0,
                    row: 6.0,
                    width: 3.0,
                    height: 1.0,
                },
                props: HashMap::from([
                    ("text".to_string(), prop_string("A")),
                    ("width".to_string(), prop_number(3.0)),
                    ("height".to_string(), prop_number(1.0)),
                    ("padding".to_string(), prop_number(0.0)),
                    ("font-size".to_string(), prop_number(10.0)),
                    ("background-color".to_string(), prop_keyword("orange")),
                    ("color".to_string(), prop_keyword("black")),
                ]),
                children: Vec::new(),
                focusable: true,
                animation: Default::default(),
            };

            let strip = LayoutNode {
                widget_id: 1,
                stable_widget_id: None,
                subtree_root_id: None,
                parent_subtree_root_id: None,
                stable_key: None,
                widget_type: "box".to_string(),
                rect: Rect {
                    col: 0.0,
                    row: 0.0,
                    width: 8.0,
                    height: 12.0,
                },
                props: HashMap::from([(
                    "background-color".to_string(),
                    Value::List(vec![
                        std::rc::Rc::new(std::cell::RefCell::new(Value::Number(0.13))),
                        std::rc::Rc::new(std::cell::RefCell::new(Value::Number(0.13))),
                        std::rc::Rc::new(std::cell::RefCell::new(Value::Number(0.14))),
                        std::rc::Rc::new(std::cell::RefCell::new(Value::Number(1.0))),
                    ]),
                )]),
                children: vec![button],
                focusable: false,
                animation: Default::default(),
            };

            let (primitives, _) =
                widget_render::collect_gpu_primitives(&strip, viewport, 0.0, 24);
            let button_bg_rect = primitives
                .iter()
                .find_map(|primitive| match primitive {
                    GpuPrimitive::WidgetInstance {
                        widget_type,
                        instance,
                        is_background: true,
                    } if widget_type == "button" => Some(widget_instance_rect(instance, viewport)),
                    _ => None,
                })
                .expect("button should emit a background instance");

            let covering_rect_dispatched_after_button_background =
                primitives.iter().find(|primitive| match primitive {
                    GpuPrimitive::Rect(rect) => rect_contains(rect.rect, button_bg_rect),
                    _ => false,
                });

            assert!(
                covering_rect_dispatched_after_button_background.is_none(),
                "the backend dispatches widget backgrounds before Rect primitives; this covering Rect paints over the button chrome"
            );
        }

        #[test]
        fn retained_scroll_matches_dynamic_pixels_and_reuses_gpu_buffers() {
            use crate::ui::backend::{StatusIndicator, TileFrame};
            use std::sync::Arc;
            let (width, height) = (960, 640);
            let mut backend = unwrap_backend(MetalBackend::new_capture(width, height), "backend");
            unwrap_backend(backend.initialize_graphics(1.0), "graphics");
            let (cell_w, cell_h) = backend.cell_dimensions();
            let mut label = layout_node("label", HashMap::from([
                ("text".into(), Value::String("Retained scroll geometry".into())),
            ]));
            label.widget_id = 90101;
            label.rect = Rect { col: 2.0, row: 1.0, width: 28.0, height: 2.0 };
            let mut knob = layout_node("knob", HashMap::from([
                ("value".into(), Value::Number(0.3)),
            ]));
            knob.widget_id = 90102;
            knob.rect = Rect { col: 5.0, row: 4.0, width: 6.0, height: 4.0 };
            let mut envelope = layout_node("adsr-editor", HashMap::new());
            envelope.widget_id = 90103;
            envelope.rect = Rect { col: 15.0, row: 4.0, width: 20.0, height: 6.0 };
            widget_render::sdf_widget::register_sdf_widget(widget_render::sdf_widget::SdfWidgetDef {
                name: "retained-style-test".into(),
                shader_source: "fragment float4 widget_frag(WidgetVaryings in [[stage_in]]) { return float4(0.8, 0.3, 0.1, 1.0); }".into(),
                sdf_expr: crate::parser::Expression::Number(0.0), state_uniforms: vec![],
                state: Default::default(), region_count: 1, width: 8.0, height: 3.0,
                paint_margin: 0.0, animates: false, arrays: Vec::new(),
            });
            let value = |v| std::rc::Rc::new(std::cell::RefCell::new(v));
            let mut styled = layout_node("retained-style-test", HashMap::from([
                ("style".into(), Value::Map(HashMap::from([
                    ("hover".into(), value(Value::Map(HashMap::from([
                        ("scale".into(), value(Value::Number(1.5))),
                        ("transition".into(), value(Value::Map(HashMap::from([
                            ("scale".into(), value(Value::Number(10.0))),
                        ])))),
                    ])))),
                ]))),
            ]));
            styled.widget_id = 90104;
            styled.rect = Rect { col: 10.0, row: 11.0, width: 8.0, height: 3.0 };
            let mut root = layout_node("scroll", HashMap::from([
                ("_content_height".into(), Value::Number(50.0)),
            ]));
            root.widget_id = 90100;
            root.rect = Rect { col: 0.0, row: 0.0, width: 40.0, height: 16.0 };
            root.children = vec![label, knob, envelope, styled];
            let area = Rect { col: 3.0, row: 2.0,
                width: width as f32 / cell_w - 6.0, height: height as f32 / cell_h - 4.0 };
            let mut tiled = TiledRenderFrame { completion: None, toast: None, titlebar_tile: None, overlay_tile: None, palette: None, tile_drop_preview: None, tile_drag_ghost: None, offscreen_jobs: vec![], tiles: vec![TileFrame {
                tile_id: 1, rect: area, body_rect: area, footer_rows: 0.0, header_rows: 0.0, tabs: vec![], is_active: true,
                show_status: false, show_border: false, border_width_px: 0.0,
                border_radius_px: 0.0, background_color: None, background_color_name: None,
                inspect_overlay: None, host_chrome: None,
                frame: RenderFrame {
                    lines: vec![], cursor: None, buffer_name: "test".into(), dirty: false,
                    status_cells: vec![], status_indicator: StatusIndicator { toggle_cols: None },
                    completion: None, text_cache_key: 1, widget_layout_cache_key: 1,
                    widget_content_cache_key: 1, dirty_widget_ids: vec![],
                    widget_layout: Some(Arc::new(root)), focused_widget_id: None,
                    widget_scroll_top: 0.0, widget_scroll_left: 0.0, widget_layout_scroll_left: 0.0,
                    text_scroll_top: 0, text_cell_width_scale: 1.0, text_cell_height_scale: 1.0, text_gutter_cols: 0,
                },
            }] };
            let target = unwrap_backend(backend.create_tiled_capture_target(width, height), "target");
            let first = unwrap_backend(backend.render_tiled_capture(&tiled, &target), "cold frame");
            assert!(first.static_allocations > 0);
            let first_pixels = target.rgba();
            assert_pixels_have_non_background_values(&first_pixels);
            for offset in [0.0, 0.375, 3.0, 7.5, 0.0] {
                tiled.tiles[0].frame.widget_layout_scroll_left = offset;
                let warm = unwrap_backend(backend.render_tiled_capture(&tiled, &target), "retained frame");
                assert_eq!(warm.static_allocations, 0, "scroll {offset} allocated geometry");
                assert_eq!(warm.cache_misses, 0, "scroll {offset} missed compiled batch cache");
                assert_eq!(warm.geometry_upload_bytes, 0, "scroll {offset} re-uploaded geometry");
                let retained = target.rgba();
                if offset != 0.0 { assert_ne!(retained, first_pixels); }
                backend.force_dynamic_runs = true;
                unwrap_backend(backend.render_tiled_capture(&tiled, &target), "reference frame");
                let dynamic = target.rgba();
                backend.force_dynamic_runs = false;
                // Translation moves the floating point addition from CPU to
                // GPU, so antialiased edge pixels can differ by a few levels.
                let error: u64 = retained.iter().zip(&dynamic)
                    .map(|(&a, &b)| a.abs_diff(b) as u64).sum();
                assert!(error as f64 / (retained.len() as f64) < 0.1,
                    "retained/reference mismatch at {offset}: mean channel error {}",
                    error as f64 / retained.len() as f64);
            }
            let old = target.rgba();
            let layout = Arc::make_mut(tiled.tiles[0].frame.widget_layout.as_mut().unwrap());
            layout.children[1].props.insert("value".into(), Value::Number(0.8));
            tiled.tiles[0].frame.widget_content_cache_key += 1;
            tiled.tiles[0].frame.dirty_widget_ids = vec![90102];
            let changed = unwrap_backend(backend.render_tiled_capture(&tiled, &target), "changed control");
            assert_eq!(changed.static_allocations, 0, "changed values reuse completed geometry storage");
            assert!(changed.cache_misses > 0, "changed values must refresh geometry");
            assert_ne!(target.rgba(), old);
            tiled.tiles[0].frame.dirty_widget_ids.clear();
            assert_eq!(unwrap_backend(backend.render_tiled_capture(&tiled, &target), "warm control").static_allocations, 0);
            backend.mono_atlas_generation += 1;
            let atlas_changed = unwrap_backend(backend.render_tiled_capture(&tiled, &target), "atlas invalidation");
            assert!(atlas_changed.cache_misses > 0, "atlas revisions must refresh UV data");
            assert_eq!(atlas_changed.static_allocations, 0);
            widget_render::sdf_widget::set_sdf_hit_state(90104,
                widget_render::sdf_widget::SdfHitState { hit_region: 0, hit_pressed: false });
            unwrap_backend(backend.render_tiled_capture(&tiled, &target), "start hover transition");
            let before_hover = target.rgba();
            backend.start_time -= Duration::from_secs(10);
            let animated = unwrap_backend(backend.render_tiled_capture(&tiled, &target), "advance hover transition");
            assert_eq!(animated.static_allocations, 0, "hover time must not rebuild geometry");
            assert_ne!(target.rgba(), before_hover, "hover scale must advance on retained geometry");
        }

        fn changing_controls_frame(backend: &MetalBackend, width: u32, height: u32) -> TiledRenderFrame {
            use crate::ui::backend::{StatusIndicator, TileFrame};
            let (cell_w, cell_h) = backend.cell_dimensions();
            let area = Rect { col: 0.0, row: 0.0,
                width: width as f32 / cell_w, height: height as f32 / cell_h };
            let mut root = layout_node("vstack", HashMap::new());
            root.widget_id = 98000;
            root.rect = area;
            for index in 0..96 {
                let col = (index % 12) as f32 * 7.0;
                let row = (index / 12) as f32 * 5.0;
                let mut knob = layout_node("knob", HashMap::from([
                    ("value".into(), Value::Number(0.0)),
                ]));
                knob.widget_id = 98001 + index * 2;
                knob.rect = Rect { col, row, width: 6.0, height: 3.0 };
                let mut label = layout_node("label", HashMap::from([
                    ("text".into(), Value::String("0.000".into())),
                ]));
                label.widget_id = knob.widget_id + 1;
                label.rect = Rect { col, row: row + 3.0, width: 6.0, height: 1.0 };
                root.children.extend([knob, label]);
            }
            TiledRenderFrame { completion: None, toast: None, titlebar_tile: None, overlay_tile: None, palette: None, tile_drop_preview: None, tile_drag_ghost: None, offscreen_jobs: vec![], tiles: vec![TileFrame {
                tile_id: 1, rect: area, body_rect: area, footer_rows: 0.0, header_rows: 0.0, tabs: vec![], is_active: true,
                show_status: false, show_border: false, border_width_px: 0.0,
                border_radius_px: 0.0, background_color: None, background_color_name: None,
                inspect_overlay: None, host_chrome: None,
                frame: RenderFrame {
                    lines: vec![], cursor: None, buffer_name: "changing-controls".into(), dirty: false,
                    status_cells: vec![], status_indicator: StatusIndicator { toggle_cols: None },
                    completion: None, text_cache_key: 1, widget_layout_cache_key: 1,
                    widget_content_cache_key: 1, dirty_widget_ids: vec![],
                    widget_layout: Some(std::sync::Arc::new(root)), focused_widget_id: None,
                    widget_scroll_top: 0.0, widget_scroll_left: 0.0, widget_layout_scroll_left: 0.0,
                    text_scroll_top: 0, text_cell_width_scale: 1.0, text_cell_height_scale: 1.0, text_gutter_cols: 0,
                },
            }] }
        }

        /// Compile shapes arrive outside any widget event (a preview worker
        /// completes); publishing them must repaint the patcher's cables even
        /// though the frame's layout and content keys have not moved: the
        /// publish bumps the shared widget-state generation, which keys both
        /// the per-widget primitive cache and the retained tile scene.
        #[test]
        fn publishing_compile_shapes_repaints_patcher_cables_from_retained_scenes() {
            use crate::ui::backend::{StatusIndicator, TileFrame};
            use crate::widget_render::patcher::{
                BindingShape, BindingShapeKind, PatcherPreviewRequest,
                clear_compile_shapes_for_path, set_compile_shapes_for_path,
            };
            let dir = std::env::temp_dir()
                .join(format!("eseq-tensor-cable-repaint-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join("dsp.lisp");
            std::fs::write(
                &path,
                "(def lanes (iota 8))\n(def osc (phasor lanes))\n(def mixed (sum osc))\n(out mixed 1 @name audio)\n",
            )
            .unwrap();
            let (width, height) = (640, 640);
            let mut backend = unwrap_backend(MetalBackend::new_capture(width, height), "backend");
            unwrap_backend(backend.initialize_graphics(1.0), "graphics");
            let (cell_w, cell_h) = backend.cell_dimensions();
            let area = Rect { col: 0.0, row: 0.0,
                width: width as f32 / cell_w, height: height as f32 / cell_h };
            let mut patcher = layout_node("patcher", HashMap::from([
                ("path".into(), Value::String(path.to_string_lossy().into())),
                ("intent".into(), Value::Keyword("instrument".into())),
            ]));
            patcher.widget_id = 98500;
            patcher.rect = area;
            let tiled = TiledRenderFrame { completion: None, toast: None, titlebar_tile: None, overlay_tile: None, palette: None, tile_drop_preview: None, tile_drag_ghost: None, offscreen_jobs: vec![], tiles: vec![TileFrame {
                tile_id: 1, rect: area, body_rect: area, footer_rows: 0.0, header_rows: 0.0, tabs: vec![], is_active: true,
                show_status: false, show_border: false, border_width_px: 0.0,
                border_radius_px: 0.0, background_color: None, background_color_name: None,
                inspect_overlay: None, host_chrome: None,
                frame: RenderFrame {
                    lines: vec![], cursor: None, buffer_name: "tensor-cables".into(), dirty: false,
                    status_cells: vec![], status_indicator: StatusIndicator { toggle_cols: None },
                    completion: None, text_cache_key: 1, widget_layout_cache_key: 1,
                    widget_content_cache_key: 1, dirty_widget_ids: vec![],
                    widget_layout: Some(std::sync::Arc::new(patcher.clone())), focused_widget_id: None,
                    widget_scroll_top: 0.0, widget_scroll_left: 0.0, widget_layout_scroll_left: 0.0,
                    text_scroll_top: 0, text_cell_width_scale: 1.0, text_cell_height_scale: 1.0, text_gutter_cols: 0,
                },
            }] };
            let target = unwrap_backend(backend.create_tiled_capture_target(width, height), "target");
            unwrap_backend(backend.render_tiled_capture(&tiled, &target), "plain cables");
            unwrap_backend(backend.render_tiled_capture(&tiled, &target), "warm plain cables");
            let plain = target.rgba();

            let prepared = PatcherPreviewRequest::capture(&patcher).unwrap().prepare().unwrap();
            let tensor = BindingShape { kind: BindingShapeKind::SignalTensor, shape: vec![8], elements: None };
            set_compile_shapes_for_path(
                &path,
                &prepared.bindings,
                HashMap::from([("lanes".to_string(), tensor.clone()), ("osc".to_string(), tensor)]),
                None,
            );
            unwrap_backend(backend.render_tiled_capture(&tiled, &target), "after publish");
            let tensor_pixels = target.rgba();
            let changed = |a: &[u8], b: &[u8]| {
                a.chunks_exact(4).zip(b.chunks_exact(4)).filter(|(a, b)| a != b).count()
            };
            assert!(
                changed(&tensor_pixels, &plain) > 300,
                "publishing shapes must repaint the cables (thicker, two-colour): {} pixels changed",
                changed(&tensor_pixels, &plain)
            );
            clear_compile_shapes_for_path(&path);
            unwrap_backend(backend.render_tiled_capture(&tiled, &target), "after clear");
            assert_eq!(changed(&target.rgba(), &plain), 0, "clearing shapes repaints plain cables");
            let _ = std::fs::remove_dir_all(&dir);
        }

        fn change_control_values(tiled: &mut TiledRenderFrame, index: usize) {
            let frame = &mut tiled.tiles[0].frame;
            frame.widget_content_cache_key += 1;
            frame.dirty_widget_ids.clear();
            let root = std::sync::Arc::make_mut(frame.widget_layout.as_mut().unwrap());
            for (control, pair) in root.children.chunks_mut(2).enumerate() {
                let value = ((index * 7 + control * 13) % 1000) as f64 / 999.0;
                pair[0].props.insert("value".into(), Value::Number(value));
                pair[1].props.insert("text".into(), Value::String(format!("{value:.3}")));
                frame.dirty_widget_ids.extend([pair[0].widget_id, pair[1].widget_id]);
            }
        }

        #[test]
        #[ignore = "release renderer measurement; run alone on a quiet machine"]
        fn retained_sparse_subtree_update_perf() {
            let (width, height) = (1600, 1200);
            let mut backend = unwrap_backend(MetalBackend::new_capture(width, height), "backend");
            unwrap_backend(backend.initialize_graphics(1.0), "graphics");
            let target = unwrap_backend(backend.create_tiled_capture_target(width, height), "target");
            let mut tiled = changing_controls_frame(&backend, width, height);
            let mut samples = Vec::new();
            for index in 0..360 {
                change_one_control_in_dirty_subtree(&mut tiled, index);
                let sample = unwrap_backend(backend.render_tiled_capture(&tiled, &target), "subtree update");
                if index >= 120 { samples.push(sample); }
            }
            let mut times: Vec<_> = samples.iter().map(|sample| sample.cpu_ms).collect();
            times.sort_by(f64::total_cmp);
            let report = serde_json::json!({
                "scope": "production tiled renderer, one changing knob/label among 96 pairs in a dirty parent; no audio/input/presentation",
                "width": width, "height": height, "warmup_frames": 120,
                "cpu_p50_ms": times[times.len() / 2],
                "cpu_p95_ms": times[times.len() * 95 / 100],
                "samples": samples,
            });
            if let Some(path) = std::env::var_os("ESEQ_RETAINED_BENCH_OUT") {
                std::fs::write(path, serde_json::to_vec_pretty(&report).unwrap()).unwrap();
            }
            eprintln!("retained sparse subtree updates: p50={:.3}ms p95={:.3}ms",
                times[times.len() / 2], times[times.len() * 95 / 100]);
            assert_pixels_have_non_background_values(&target.rgba());
        }

        fn change_one_control_in_dirty_subtree(tiled: &mut TiledRenderFrame, index: usize) {
            let frame = &mut tiled.tiles[0].frame;
            // Subtree reevaluation can produce a new layout allocation while
            // leaving almost all descendants' paint inputs unchanged.
            let mut root = (**frame.widget_layout.as_ref().unwrap()).clone();
            let control = index % 96;
            let value = ((index * 7 + 13) % 1000) as f64 / 999.0;
            root.children[control * 2].props.insert("value".into(), Value::Number(value));
            root.children[control * 2 + 1].props.insert("text".into(), Value::String(format!("{value:.3}")));
            frame.dirty_widget_ids = vec![root.widget_id];
            frame.widget_layout = Some(Arc::new(root));
            frame.widget_content_cache_key += 1;
        }

        #[test]
        #[ignore = "release renderer measurement; run alone on a quiet machine"]
        fn retained_value_update_perf() {
            let (width, height) = (1600, 1200);
            let mut backend = unwrap_backend(MetalBackend::new_capture(width, height), "backend");
            unwrap_backend(backend.initialize_graphics(1.0), "graphics");
            let target = unwrap_backend(backend.create_tiled_capture_target(width, height), "target");
            let mut tiled = changing_controls_frame(&backend, width, height);
            let mut samples = Vec::new();
            for index in 0..360 {
                change_control_values(&mut tiled, index);
                let sample = unwrap_backend(backend.render_tiled_capture(&tiled, &target), "value update");
                if index >= 120 { samples.push(sample); }
            }
            let mut times: Vec<_> = samples.iter().map(|sample| sample.cpu_ms).collect();
            times.sort_by(f64::total_cmp);
            let report = serde_json::json!({
                "scope": "production tiled renderer, 96 changing knobs and text labels; no audio/input/presentation",
                "width": width, "height": height, "warmup_frames": 120,
                "cpu_p50_ms": times[times.len() / 2],
                "cpu_p95_ms": times[times.len() * 95 / 100],
                "static_allocations": samples.iter().map(|sample| sample.static_allocations).sum::<u64>(),
                "samples": samples,
            });
            if let Some(path) = std::env::var_os("ESEQ_RETAINED_BENCH_OUT") {
                std::fs::write(path, serde_json::to_vec_pretty(&report).unwrap()).unwrap();
            }
            eprintln!("retained value updates: p50={:.3}ms p95={:.3}ms allocations={}",
                times[times.len() / 2], times[times.len() * 95 / 100], report["static_allocations"]);
            assert_pixels_have_non_background_values(&target.rgba());
        }

        #[test]
        fn sparse_dirty_subtree_reuses_paint_and_matches_fresh_scene_pixels() {
            let (width, height) = (1600, 1200);
            let mut backend = unwrap_backend(MetalBackend::new_capture(width, height), "backend");
            unwrap_backend(backend.initialize_graphics(1.0), "graphics");
            let target = unwrap_backend(backend.create_tiled_capture_target(width, height), "target");
            let mut reference = unwrap_backend(MetalBackend::new_capture(width, height), "reference backend");
            unwrap_backend(reference.initialize_graphics(1.0), "reference graphics");
            reference.force_dynamic_runs = true;
            let reference_target = unwrap_backend(reference.create_tiled_capture_target(width, height), "reference target");
            let mut tiled = changing_controls_frame(&backend, width, height);
            for child in &mut Arc::make_mut(tiled.tiles[0].frame.widget_layout.as_mut().unwrap()).children {
                child.props.insert("on-change".into(), Value::Closure(1, vec![]));
            }
            let mut prior_pixels = Vec::new();
            for index in 0..32 {
                change_one_control_in_dirty_subtree(&mut tiled, index);
                let sample = unwrap_backend(backend.render_tiled_capture(&tiled, &target), "sparse update");
                if index > 0 {
                    assert_eq!(sample.rebuilt_nodes, 3, "only parent and changed knob/label paint");
                    assert_eq!(sample.reused_nodes, 190);
                    assert!(sample.cache_misses > 0 && sample.cache_misses < sample.cache_hits,
                        "sparse edits rebuild affected batches and reuse unrelated batches");
                    assert!(sample.draw_commands < 96, "retained controls must batch submission");
                }
                if matches!(index, 0 | 1 | 16 | 31) {
                    let pixels = target.rgba();
                    assert_ne!(pixels, prior_pixels, "the sparse update must visibly change");
                    // Repaint every node in an independent scene, then draw
                    // without the compiled-run cache. Reusing our own retained
                    // primitives here would conceal a missed invalidation.
                    reference.retained_widget_scenes.clear();
                    unwrap_backend(reference.render_tiled_capture(&tiled, &reference_target), "fresh reference");
                    let dynamic = reference_target.rgba();
                    let error: u64 = pixels.iter().zip(&dynamic).map(|(&a, &b)| a.abs_diff(b) as u64).sum();
                    assert!(error as f64 / (pixels.len() as f64) < 0.1,
                        "retained/fresh scene mismatch on sparse update {index}");
                    // A whole-frame average can hide one stale control among
                    // 96 pairs. Check the changed pair locally, and prove this
                    // threshold would reject its previous visible state.
                    let root = tiled.tiles[0].frame.widget_layout.as_ref().unwrap();
                    let knob = &root.children[(index % 96) * 2];
                    let label = &root.children[(index % 96) * 2 + 1];
                    let (cell_w, cell_h) = backend.cell_dimensions();
                    let left = (knob.rect.col * cell_w).floor() as usize;
                    let right = ((knob.rect.col + knob.rect.width) * cell_w).ceil() as usize;
                    let top = (knob.rect.row * cell_h).floor() as usize;
                    let bottom = ((label.rect.row + label.rect.height) * cell_h).ceil() as usize;
                    let local_error = |actual: &[u8]| {
                        let mut error = 0u64;
                        for row in top..bottom {
                            let start = (row * width as usize + left) * 4;
                            let end = (row * width as usize + right) * 4;
                            error += actual[start..end].iter().zip(&dynamic[start..end])
                                .map(|(&a, &b)| a.abs_diff(b) as u64).sum::<u64>();
                        }
                        error as f64 / ((right - left) * (bottom - top) * 4) as f64
                    };
                    assert!(local_error(&pixels) < 0.1, "changed pair differs from fresh paint at {index}");
                    if !prior_pixels.is_empty() {
                        assert!(local_error(&prior_pixels) > 0.1, "pixel check must reject stale paint at {index}");
                    }
                    prior_pixels = pixels;
                }
            }
        }

        #[test]
        fn changing_values_reuse_storage_and_match_dynamic_pixels() {
            let (width, height) = (1600, 1200);
            let mut backend = unwrap_backend(MetalBackend::new_capture(width, height), "backend");
            unwrap_backend(backend.initialize_graphics(1.0), "graphics");
            let target = unwrap_backend(backend.create_tiled_capture_target(width, height), "target");
            let mut tiled = changing_controls_frame(&backend, width, height);
            let mut prior_pixels = Vec::new();
            for index in 0..48 {
                change_control_values(&mut tiled, index);
                let sample = unwrap_backend(backend.render_tiled_capture(&tiled, &target), "changing controls");
                assert!(sample.cache_misses > 0);
                if index >= 16 {
                    assert_eq!(sample.static_allocations, 0, "warm value update {index} allocated storage");
                }
                if matches!(index, 0 | 1 | 16 | 47) {
                    let pixels = target.rgba();
                    assert_ne!(pixels, prior_pixels, "values must visibly change");
                    backend.force_dynamic_runs = true;
                    unwrap_backend(backend.render_tiled_capture(&tiled, &target), "dynamic reference");
                    backend.force_dynamic_runs = false;
                    let dynamic = target.rgba();
                    let error: u64 = pixels.iter().zip(&dynamic).map(|(&a, &b)| a.abs_diff(b) as u64).sum();
                    assert!(error as f64 / (pixels.len() as f64) < 0.1,
                        "reused storage/reference mismatch on value update {index}");
                    prior_pixels = pixels;
                }
            }
        }

        fn queued_value_update_pixel_errors(discard_pins: bool, damage: bool) -> Vec<f64> {
            use objc2_metal::{MTLEvent, MTLSharedEvent};
            struct Unblock(Retained<ProtocolObject<dyn MTLSharedEvent>>);
            impl Drop for Unblock {
                fn drop(&mut self) { self.0.setSignaledValue(u64::MAX); }
            }
            let (width, height) = (1600, 1200);
            let mut backend = unwrap_backend(MetalBackend::new_capture(width, height), "backend");
            backend.damage.enabled = damage;
            unwrap_backend(backend.initialize_graphics(1.0), "graphics");
            let mut tiled = changing_controls_frame(&backend, width, height);
            let reference = unwrap_backend(backend.create_tiled_capture_target(width, height), "reference");
            change_control_values(&mut tiled, 73);
            unwrap_backend(backend.render_tiled_capture(&tiled, &reference), "prime cached draws");
            let gate = Unblock(backend.device.newSharedEvent().expect("shared event"));
            let blocker = backend.command_queue.commandBuffer().unwrap();
            let event: &ProtocolObject<dyn MTLEvent> = ProtocolObject::from_ref(&*gate.0);
            blocker.encodeWaitForEvent_value(event, 1);
            blocker.commit();
            let mut queued = Vec::new();
            for index in 1..=3 {
                change_control_values(&mut tiled, index * 73);
                if index == 1 {
                    // A cache-hit frame must pin just as reliably as a rebuilt one.
                    tiled.tiles[0].frame.widget_content_cache_key -= 1;
                    tiled.tiles[0].frame.dirty_widget_ids.clear();
                }
                let target = unwrap_backend(backend.create_tiled_capture_target(width, height), "queued target");
                let (_, timing, command) = unwrap_backend(backend.render_tiled_target(&tiled, Some(&target)), "queued frame");
                let command = command.expect("submitted frame");
                assert_ne!(command.status(), MTLCommandBufferStatus::Completed);
                if index == 1 { assert_eq!(timing.cache_misses, 0); }
                queued.push((index, target, command));
                if discard_pins { backend.geometry_pool.discard_in_flight_leases_for_test(); }
                backend.retained_compiled_runs.clear();
                backend.retained_compiled_bytes = 0;
            }
            assert_eq!(backend.geometry_pool.in_flight_frames(), 3);
            gate.0.setSignaledValue(1);
            queued.last().unwrap().2.waitUntilCompleted();
            let mut errors = Vec::new();
            for (index, target, command) in queued {
                assert_eq!(command.status(), MTLCommandBufferStatus::Completed);
                let pixels = target.rgba();
                change_control_values(&mut tiled, index * 73);
                backend.force_dynamic_runs = true;
                unwrap_backend(backend.render_tiled_capture(&tiled, &reference), "dynamic reference");
                backend.force_dynamic_runs = false;
                let dynamic = reference.rgba();
                let error: u64 = pixels.iter().zip(&dynamic).map(|(&a, &b)| a.abs_diff(b) as u64).sum();
                errors.push(error as f64 / pixels.len() as f64);
            }
            errors
        }

        #[test]
        fn queued_value_updates_keep_each_frames_pixels_after_cache_eviction() {
            // Full redraws, then partial ones: a queued partial frame copies
            // the shared backing texture out when its own draws complete.
            for damage in [false, true] {
                let errors = queued_value_update_pixel_errors(false, damage);
                assert!(errors.iter().all(|&error| error < 0.1),
                    "queued frames were overwritten before their GPU draws (damage {damage}): {errors:?}");
            }
        }

        #[test]
        fn queued_pixel_regression_detects_missing_gpu_frame_ownership() {
            let errors = queued_value_update_pixel_errors(true, false);
            assert!(errors[0] > 0.1 && errors[1] > 0.1,
                "regression must detect premature recycling: {errors:?}");
            assert!(errors[2] < 0.1, "last frame still has the newest data: {errors:?}");
            // With damage tracking the first queued frame changes no run, so
            // it draws nothing a recycled buffer could corrupt; the second
            // redraws its changed controls from buffers the third overwrote.
            let errors = queued_value_update_pixel_errors(true, true);
            assert!(errors[1] > 0.1, "regression must detect premature recycling under damage: {errors:?}");
            assert!(errors[2] < 0.1, "last frame still has the newest data: {errors:?}");
        }

        #[test]
        fn spectrogram_updates_reuse_storage_without_overwriting_owned_revisions() {
            let mut backend = unwrap_backend(MetalBackend::new_capture(360, 220), "backend");
            let publish = |revision, bins| live_audio::publish_spectrogram_frame("buffer-reuse", SpectrogramFrame {
                revision, bins, time_slices: 4, write_head: revision as u32 % 4, sample_rate: 48_000.0,
                waterfall: Arc::new(vec![revision as f32; bins as usize * 4]),
                smoothed: Arc::new(vec![revision as f32; bins as usize]),
            });
            publish(1, 128);
            let original = backend.ensure_live_spectrogram_buffers("buffer-reuse").unwrap().waterfall_buffer.clone();
            for revision in 2..40 {
                let command = backend.command_queue.commandBuffer().unwrap();
                let frame = backend.geometry_pool.begin_frame(command.clone());
                publish(revision, 128);
                let resource = backend.ensure_live_spectrogram_buffers("buffer-reuse").unwrap();
                assert_eq!(resource.write_head, revision as u32 % 4);
                let waterfall = resource.waterfall_buffer.clone();
                let smoothed = resource.smoothed_buffer.clone();
                backend.geometry_pool.pin(&waterfall);
                backend.geometry_pool.pin(&smoothed);
                unsafe {
                    assert_eq!(*waterfall.metal().contents().as_ptr().cast::<f32>(), revision as f32);
                    assert_eq!(*original.metal().contents().as_ptr().cast::<f32>(), 1.0);
                }
                frame.submit();
                command.waitUntilCompleted();
            }
            assert!(backend.geometry_pool.stats().allocations <= 5, "updates must reach a bounded storage plateau");
            publish(40, 1024);
            let grown = backend.ensure_live_spectrogram_buffers("buffer-reuse").unwrap();
            assert_eq!(grown.bins, 1024);
            assert!(grown.waterfall_buffer.capacity() >= 1024 * 4 * 4);
            live_audio::clear_spectrogram_frames();
        }

        #[test]
        fn retained_shader_time_advances_without_geometry_uploads() {
            let mut backend = unwrap_backend(MetalBackend::new_capture(640, 480), "backend");
            unwrap_backend(backend.initialize_graphics(1.0), "graphics");
            widget_render::sdf_widget::register_sdf_widget(widget_render::sdf_widget::SdfWidgetDef {
                name: "retained-clock-test".into(),
                shader_source: "fragment float4 widget_frag(WidgetVaryings in [[stage_in]]) { return float4(fract(in.itime * 0.1), 0.3, 0.1, 1.0); }".into(),
                sdf_expr: crate::parser::Expression::Number(0.0), state_uniforms: vec![],
                state: Default::default(), region_count: 1, width: 8.0, height: 3.0,
                paint_margin: 0.0, animates: true, arrays: Vec::new(),
            });
            let mut tiled = changing_controls_frame(&backend, 640, 480);
            let layout = Arc::make_mut(tiled.tiles[0].frame.widget_layout.as_mut().unwrap());
            layout.children.truncate(1);
            layout.children[0].widget_type = "retained-clock-test".into();
            let target = unwrap_backend(backend.create_tiled_capture_target(640, 480), "target");
            for _ in 0..3 { unwrap_backend(backend.render_tiled_capture(&tiled, &target), "warm"); }
            let before = target.rgba();
            backend.start_time -= Duration::from_secs(5);
            let after = unwrap_backend(backend.render_tiled_capture(&tiled, &target), "advance time");
            assert_eq!(after.cache_misses, 0);
            assert_eq!(after.geometry_upload_bytes, 0);
            assert_ne!(before, target.rgba(), "cached shaders must receive the current frame time");
        }

        #[test]
        fn indexed_patch_ports_follow_layout_replacement_and_live_values() {
            let level = Arc::new(std::sync::atomic::AtomicU64::new(0.5_f64.to_bits()));
            let mut root = layout_node("hstack", HashMap::new());
            let mut port = layout_node("button", HashMap::from([
                ("patch-port".into(), Value::Bool(true)), ("direction".into(), prop_keyword("out")),
                ("track".into(), prop_number(0.0)), ("active".into(), Value::Bool(true)),
                ("level".into(), Value::ReactiveRef {
                    namespace: "TEST".into(), field: "level".into(), index: None,
                    kind: crate::vm::BindingKind::Float, slot: Arc::clone(&level),
                }),
            ]));
            port.widget_id = 771;
            root.children = vec![layout_node("label", HashMap::new()), port];
            let mut root = Arc::new(root);
            let mut index = crate::ui::patch_port_index::PatchPortIndex::default();
            let scissor = full_viewport_scissor(640.0, 480.0);
            let collect = |index: &mut crate::ui::patch_port_index::PatchPortIndex, root: &Arc<LayoutNode>| {
                let mut indexed = Vec::new();
                for node in index.nodes(root) {
                    collect_mod_patch_port(node, 0.0, 0.0, 10.0, 20.0, scissor, &mut indexed);
                }
                indexed
            };
            let ports = collect(&mut index, &root);
            assert_eq!(ports.len(), 1);
            assert_eq!(ports[0].level, 0.5);
            level.store(0.8_f64.to_bits(), std::sync::atomic::Ordering::Relaxed);
            assert_eq!(collect(&mut index, &root)[0].level, 0.8, "indexed nodes read current reactive levels");
            let layout = Arc::make_mut(&mut root);
            layout.children[1].rect.col += 3.0;
            let ports = collect(&mut index, &root);
            let mut fresh = Vec::new();
            collect_mod_patch_ports(&root, 0.0, 0.0, 10.0, 20.0, scissor, &mut fresh);
            assert_eq!(ports[0].center_px, fresh[0].center_px);
            assert_eq!(ports[0].level, 0.8);
            Arc::make_mut(&mut root).children.clear();
            assert!(collect(&mut index, &root).is_empty());
        }

        #[test]
        fn live_spectrogram_waterfall_capture_is_nonblank() {
            clear_spectrogram_frames();
            let pixels = render_live_spectrogram_pixels(0);
            assert_pixels_have_non_background_values(&pixels);
            clear_spectrogram_frames();
        }

        #[test]
        fn live_spectrogram_eq_capture_is_nonblank() {
            clear_spectrogram_frames();
            let pixels = render_live_spectrogram_pixels(1);
            assert_pixels_have_non_background_values(&pixels);
            clear_spectrogram_frames();
        }

        #[test]
        fn live_spectrogram_eq_renders_low_level_energy() {
            clear_spectrogram_frames();
            let pixels = render_live_spectrogram_pixels_with_frame(
                1,
                publish_low_level_eq_spectrogram_frame,
            );
            let changed = changed_pixels_in_rect(&pixels, 360, 20, 145, 270, 160);
            assert!(
                changed > 150,
                "expected low-level EQ spectrum to remain visible, changed={changed}"
            );
            clear_spectrogram_frames();
        }

        #[test]
        fn live_spectrogram_waterfall_renders_narrow_high_frequency_energy() {
            clear_spectrogram_frames();
            let pixels = render_live_spectrogram_pixels_with_frame(
                0,
                publish_high_frequency_spectrogram_frame,
            );
            let changed = changed_pixels_in_rect(&pixels, 360, 20, 20, 270, 52);
            assert!(
                changed > 150,
                "expected narrow high-frequency ridge to render in the top band, changed={changed}"
            );
            clear_spectrogram_frames();
        }

        #[test]
        fn sync_ui_zoom_scales_cells_proportional_metrics_text_atlas_and_design_px() {
            let mut backend = unwrap_backend(MetalBackend::new_capture(640, 480), "metal backend");
            unwrap_backend(backend.initialize_offscreen(2.0), "offscreen init");

            let measurer = backend.create_text_measurer().expect("prop text measurer");
            let base_cell = backend.cell_dimensions();
            let base_text_cell = backend.sync_text_zoom(0.85).expect("base text zoom");
            let base_prop_w = measurer.measure_text_px("Sequencer", 12.0);
            let base_prop_h = measurer.line_height_px(12.0);
            let base_px_scale = widget_render::ui_px_scale();
            assert!((base_px_scale - 1.0).abs() < 1e-4);

            assert!(backend.sync_ui_zoom(1.5));
            let zoomed_cell = backend.cell_dimensions();
            let zoomed_text_cell = backend.sync_text_zoom(0.85).expect("zoomed text zoom");
            let zoomed_prop_w = measurer.measure_text_px("Sequencer", 12.0);
            let zoomed_prop_h = measurer.line_height_px(12.0);
            let zoomed_px_scale = widget_render::ui_px_scale();

            assert!(
                zoomed_cell.0 > base_cell.0 * 1.35 && zoomed_cell.1 > base_cell.1 * 1.35,
                "expected cell dimensions to grow ~1.5x: base={base_cell:?} zoomed={zoomed_cell:?}"
            );
            assert!(
                zoomed_text_cell.0 > base_text_cell.0 * 1.35
                    && zoomed_text_cell.1 > base_text_cell.1 * 1.35,
                "expected text cells to grow ~1.5x: base={base_text_cell:?} zoomed={zoomed_text_cell:?}"
            );
            assert!(
                zoomed_prop_w > base_prop_w * 1.35 && zoomed_prop_h > base_prop_h * 1.35,
                "expected proportional metrics to track zoom dynamically: base=({base_prop_w},{base_prop_h}) zoomed=({zoomed_prop_w},{zoomed_prop_h})"
            );
            assert!((zoomed_px_scale - 1.5).abs() < 1e-4);

            // Resetting restores the original scale and does not rebuild when already at 1.0.
            assert!(backend.sync_ui_zoom(1.0));
            assert!(!backend.sync_ui_zoom(1.0));
            assert!((widget_render::ui_px_scale() - 1.0).abs() < 1e-4);
        }

        #[test]
        fn textbox_and_text_input_hit_detection_tracks_runtime_ui_zoom_changes() {
            use crate::editor::{Editor, EditorConfig};
            use crate::runtime::Runtime;
            use crate::ui::frame::build_tiled_render_frame_borderless;

            let width_px = 1280u32;
            let height_px = 720u32;
            let mut backend = unwrap_backend(
                MetalBackend::new_capture(width_px, height_px),
                "metal backend",
            );
            unwrap_backend(backend.initialize_offscreen(2.0), "offscreen init");

            let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
            // Start at a non-default "saved" zoom level (1.5x), mirroring restored ui.json.
            editor.set_ui_zoom(1.5).expect("saved zoom");
            assert!(backend.sync_ui_zoom(editor.ui_zoom()));
            let (cell_w, cell_h) = backend.cell_dimensions();
            let measurer = backend.create_text_measurer().expect("prop text measurer");
            editor.set_text_measurer(measurer, cell_w, cell_h);

            let textbox_text = "illicit mammoth rhythm pattern with plenty of narrow and wide letters to wrap cleanly";
            let input_text = "illicit mammoth";
            editor
                .runtime_mut()
                .eval_str(&format!(
                    r#"(effect
                        (v-stack :width :fill :gap 1.0 :padding 1.0
                            (textbox :key "agent-input" :value "{textbox_text}" :width 24 :min-lines 3 :max-lines 6 :font-size 12)
                            (text-input :key "rename-input" :value "{input_text}" :width 24 :height 1.5 :font-size 12)))"#
                ))
                .expect("eval ui");
            editor.refresh_runtime_side_effects();

            fn find_by_key<'a>(
                node: &'a crate::layout::LayoutNode,
                key: &str,
            ) -> Option<&'a crate::layout::LayoutNode> {
                if node.stable_key.as_deref() == Some(key) {
                    return Some(node);
                }
                node.children.iter().find_map(|child| find_by_key(child, key))
            }

            let target = unwrap_backend(
                backend.create_tiled_capture_target(width_px, height_px),
                "capture target",
            );

            // Check click hit detection at the initial saved zoom (1.5x), then after
            // zooming out (1.0x) and zooming in (1.8x).
            for zoom in [1.5f32, 1.0, 1.8, 1.0] {
                editor.set_ui_zoom(zoom).expect("set zoom");
                backend.sync_ui_zoom(editor.ui_zoom());
                let (cell_w, cell_h) = backend.cell_dimensions();
                editor.set_layout_cell_dimensions(cell_w, cell_h);
                let cols = (width_px as f32 / cell_w).floor().max(1.0) as usize;
                let rows = (height_px as f32 / cell_h).floor().max(1.0) as usize;
                editor.update_tile_rects(cols as u16, rows as u16);

                let tiled = build_tiled_render_frame_borderless(&mut editor, cols, rows);
                unwrap_backend(
                    backend.render_tiled_target(&tiled, Some(&target)),
                    "render tiled frame",
                );

                let layout = editor.widget_layout().expect("widget layout").clone();
                let tb = find_by_key(&layout, "agent-input").expect("textbox node").clone();
                let ti = find_by_key(&layout, "rename-input").expect("text-input node").clone();
                let font_size = 12.0f32;
                let size_tenths = (font_size * 10.0).round() as u16;

                // Measure rendered glyph X positions directly from the backend's live prop_atlas
                // so the test asserts true screen-pixel alignment between rendered glyphs and clicks.
                let wrapped = widget_render::text_input::wrap_text_to_measured_lines(
                    textbox_text,
                    (tb.rect.width - 1.0).max(1.0),
                    font_size,
                    cell_w,
                );
                assert!(
                    wrapped.len() >= 2,
                    "expected multi-line wrap at zoom {zoom}: {wrapped:?}"
                );

                // Click a character on line 0 and a character on line 1 of the textbox.
                for (line_idx, line) in wrapped.iter().take(2).enumerate() {
                    let offset = (line.end - line.start) / 2;
                    let expected_char = line.start + offset;
                    let prefix: String = line.text.chars().take(offset).collect();
                    let advance_px: f32 = {
                        let prop_atlas = backend.prop_atlas.as_mut().expect("prop atlas");
                        prefix
                            .chars()
                            .filter_map(|ch| {
                                prop_atlas
                                    .get_or_rasterize_face(ch, size_tenths, TextFace::Regular)
                                    .map(|entry| entry.advance)
                            })
                            .sum()
                    };
                    let click_col = tb.rect.col + 0.5 + advance_px / cell_w + 0.02;
                    let click_row = tb.rect.row + 0.15 + (line_idx as f32 + 0.5) * 1.15;
                    let event = MouseEvent {
                        kind: MouseEventKind::Down(MouseButton::Left),
                        column: click_col.floor() as u16,
                        row: click_row.floor() as u16,
                        modifiers: KeyModifiers::NONE,
                    };
                    editor.handle_tiled_mouse_precise(event, click_col, click_row, 0);
                    let up = MouseEvent {
                        kind: MouseEventKind::Up(MouseButton::Left),
                        ..event
                    };
                    editor.handle_tiled_mouse_precise(up, click_col, click_row, 0);

                    let caret = widget_render::text_input::cursor_x_from_char_cache(
                        &line.text,
                        font_size,
                        offset,
                        cell_w,
                    );
                    let actual_idx = widget_render::text_input::closest_char_index_for_x(
                        &line.text,
                        font_size,
                        advance_px / cell_w + 0.02,
                        cell_w,
                    );
                    assert_eq!(actual_idx, offset, "zoom {zoom} line {line_idx}");
                    assert!(
                        (caret - advance_px / cell_w).abs() < 0.05,
                        "caret cells ({caret}) must match rendered glyph advance ({}) at zoom {zoom}",
                        advance_px / cell_w
                    );

                    // Verify the widget's actual stored cursor_pos matches the clicked character.
                    // Focus renders a cursor rect at the caret position; confirm it sits over
                    // the clicked glyph rather than a stale-zoom offset.
                    let viewport = WidgetViewport {
                        cell_w,
                        cell_h,
                        vp_w: width_px as f32,
                        vp_h: height_px as f32,
                        time_seconds: 0.0,
                        focused_widget_id: Some(tb.widget_id),
                        focused_branch: true,
                        overlay_viewport_bottom: rows as f32,
                        scroll_top: 0.0,
                        scroll_left: 0.0,
                        inherited_hover: false,
                    };
                    let prims = widget_render::widget_primitives_for_node(&tb, viewport);
                    let caret_rect = prims
                        .iter()
                        .find_map(|p| match p {
                            widget_render::GpuPrimitive::Rect(r) if (r.rect.width - 0.08).abs() < 1e-3 => {
                                Some(r.rect)
                            }
                            _ => None,
                        })
                        .expect("textbox caret rect");
                    let expected_caret_col = tb.rect.col + 0.5 + advance_px / cell_w;
                    let expected_caret_row = tb.rect.row + 0.15 + line_idx as f32 * 1.15 + 0.05;
                    assert!(
                        (caret_rect.col - expected_caret_col).abs() < 0.1
                            && (caret_rect.row - expected_caret_row).abs() < 0.1,
                        "zoom {zoom} line {line_idx} char {expected_char}: caret={caret_rect:?} expected=({expected_caret_col}, {expected_caret_row})"
                    );
                }

                // Also click in the single-line text-input and verify caret alignment.
                let target_offset = 10usize;
                let prefix: String = input_text.chars().take(target_offset).collect();
                let advance_px: f32 = {
                    let prop_atlas = backend.prop_atlas.as_mut().expect("prop atlas");
                    prefix
                        .chars()
                        .filter_map(|ch| {
                            prop_atlas
                                .get_or_rasterize_face(ch, size_tenths, TextFace::Regular)
                                .map(|entry| entry.advance)
                        })
                        .sum()
                };
                let click_col = ti.rect.col + 0.5 + advance_px / cell_w + 0.02;
                let click_row = ti.rect.row + ti.rect.height * 0.5;
                let event = MouseEvent {
                    kind: MouseEventKind::Down(MouseButton::Left),
                    column: click_col.floor() as u16,
                    row: click_row.floor() as u16,
                    modifiers: KeyModifiers::NONE,
                };
                editor.handle_tiled_mouse_precise(event, click_col, click_row, 0);
                editor.handle_tiled_mouse_precise(
                    MouseEvent {
                        kind: MouseEventKind::Up(MouseButton::Left),
                        ..event
                    },
                    click_col,
                    click_row,
                    0,
                );
                let viewport = WidgetViewport {
                    cell_w,
                    cell_h,
                    vp_w: width_px as f32,
                    vp_h: height_px as f32,
                    time_seconds: 0.0,
                    focused_widget_id: Some(ti.widget_id),
                    focused_branch: true,
                    overlay_viewport_bottom: rows as f32,
                    scroll_top: 0.0,
                    scroll_left: 0.0,
                    inherited_hover: false,
                };
                let prims = widget_render::widget_primitives_for_node(&ti, viewport);
                let caret_rect = prims
                    .iter()
                    .find_map(|p| match p {
                        widget_render::GpuPrimitive::Rect(r) if (r.rect.width - 0.08).abs() < 1e-3 => {
                            Some(r.rect)
                        }
                        _ => None,
                    })
                    .expect("text-input caret rect");
                let expected_caret_col = ti.rect.col + 0.5 + advance_px / cell_w;
                assert!(
                    (caret_rect.col - expected_caret_col).abs() < 0.1,
                    "zoom {zoom} text-input: caret={caret_rect:?} expected_col={expected_caret_col}"
                );
            }
        }

        #[test]
        fn overlay_tile_does_not_block_titlebar_window_drag() {
            use crate::editor::{Editor, EditorConfig};
            use crate::runtime::Runtime;
            use crate::ui::window_chrome::{self, WindowChrome};

            window_chrome::set(WindowChrome {
                titlebar_rows: 2.0,
                leading_cols: 8.0,
                content_rows: 20.0,
            });
            let mut editor = Editor::new(Runtime::new(), EditorConfig::default());
            editor.set_layout_viewport(100, 22);
            editor.update_tile_rects(100, 22);
            editor
                .runtime_mut()
                .eval_str(
                    r#"
                    (effect-buffer "*titlebar*"
                      (h-stack :width :fill :height :fill
                        (button "Play" :width 8 :height 1.5 :on-click (lambda (e) nil))
                        (box :width 0 :flex 1)))
                    (effect-buffer "*main*" (box :width :fill :height :fill))
                    (effect-buffer "*modals*" (v-stack :width 0 :height 0 :bg :transparent))
                    (set-layout (list :buf "*main*" :hide-status true))
                    (set-titlebar "*titlebar*" :height 2.0)
                    (set-overlay-buffer "*modals*")
                    "#,
                )
                .unwrap();
            editor.refresh_runtime_side_effects();
            editor.update_tile_rects(100, 22);

            let frame = crate::ui::frame::build_tiled_render_frame_borderless(&mut editor, 100, 22);
            assert!(frame.titlebar_tile.is_some());
            assert!(frame.overlay_tile.is_some());

            let target = TitlebarDragTarget::from_frame(&frame).expect("titlebar drag target");
            assert!(
                target.drags_window(60.0, 1.0),
                "empty titlebar space must still drag the window when *modals* overlay is mounted"
            );
            assert!(
                !target.drags_window(10.0, 1.0),
                "interactive titlebar button must not start a window drag"
            );
            assert!(
                !target.drags_window(60.0, 5.0),
                "press below the titlebar band must not drag the window"
            );
            window_chrome::set(WindowChrome::default());
        }
    }
}

#[cfg(target_os = "macos")]
pub use inner::{MetalBackend, TiledCaptureTarget, TiledCaptureTiming, TiledRenderStatus};

/// The MSL sources the Metal backend compiles, re-exported so
/// [`crate::metal_shader_capture`] renders the reference captures from exactly
/// the shader text this backend runs — not a copy that can drift from it.
#[cfg(target_os = "macos")]
pub use inner::{
    DEFAULT_WIDGET_VERTEX_SHADER, IMAGE_SHADER_SRC, LIVE_SPECTROGRAM_SHADER_SRC,
    PATCH_CABLE_SHADER_SRC, PROP_FRAG_SRC, SHADER_SRC, WAVEFORM_SHADER_SRC, WAVETABLE_SHADER_SRC,
    WIDGET_SHADER_PREAMBLE,
};

#[cfg(all(target_os = "macos", feature = "capture-harness"))]
pub use inner::run_native_host_probe;
