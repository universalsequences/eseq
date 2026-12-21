//! Portable application backend: winit window + input pump + wgpu renderer.
//!
//! This is the non-macOS counterpart of `ui/metal_backend.rs`'s `MetalBackend`.
//! It exposes the same inherent API the sequencer's event loop consumes, so the
//! app shell selects a backend with one cfg'd type alias. The frame flow is a
//! direct port of `MetalBackend::render_tiled`, minus the retained-scene and
//! compiled-widget-run caches (always the dynamic path; perf work is tracked
//! by eseq-linux.12).
//!
//! Rendering happens in two phases so wgpu lifetimes stay simple: a mutable
//! *plan* phase builds every vertex/instance buffer and resource bind group,
//! then an immutable *encode* phase replays the ordered draw list into one
//! render pass with per-draw scissors.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use wgpu::util::DeviceExt;
use winit::{
    dpi::{LogicalSize, PhysicalPosition},
    event::{
        DeviceEvent, ElementState, Event as WEvent, MouseButton as WMouseButton, TouchPhase,
        WindowEvent,
    },
    event_loop::{ControlFlow, EventLoop},
    keyboard::{Key, KeyCode as WinitKeyCode, NamedKey, PhysicalKey},
    platform::pump_events::EventLoopExtPumpEvents,
    window::{CursorIcon, Window},
};

use crate::audio::sample::get_registered_sample;
use crate::backend::{
    AUTOCOMPLETE_ANCHOR_GAP_PX, AUTOCOMPLETE_PANEL_BORDER_WIDTH_PX,
    AUTOCOMPLETE_PANEL_CORNER_RADIUS_PX, AUTOCOMPLETE_ROW_CORNER_RADIUS_PX,
    AUTOCOMPLETE_TEXT_CELL_SCALE, Backend, BackendError, BackendEvent, Color, RenderFrame,
    TOAST_BORDER_WIDTH_PX, TOAST_CORNER_RADIUS_PX, TiledRenderFrame, completion_panel_columns,
    toast_colors, toast_loading_shapes, toast_placement, toast_shadow_shapes, TOAST_CLOSE_GLYPH,
};
use crate::layout::TextMeasurer;
use crate::live_audio;
use crate::theme;
use crate::ui::glyph_atlas::{FaceFonts, GlyphAtlas, ProportionalGlyphAtlas, TextFace};
use crate::ui::gpu_adapter;
use crate::ui::gpu_scene::{self, PatchCableDrawInstance, PropTextLayoutCache, TextOffset};
use crate::ui::gpu_geometry::{
    LiveSpectrogramInstance, ScissorRect, Vertex, WaveformInstance, WavetableInstance,
};
use crate::ui::platform;
use crate::ui::pointer_input::HiddenDrag;
use crate::ui::wgpu_pipelines as pipelines;
use crate::ui::wgpu_frame_stats::{FrameSample, WgpuFrameStats};
use crate::ui::wgpu_backend;
use crate::ui::wgsl_shaders;
use crate::widget_render::{self, WidgetInstance, WidgetViewport};

use super::DEFAULT_MONOSPACE_FONT_SIZE_PT;

const MONOSPACE_FONT_NAME: &str = "JetBrainsMono-Regular";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TiledRenderStatus {
    Presented,
    NotPresented,
}

/// Lightweight TextMeasurer that delegates to `SizedFontCache` for font
/// metrics without needing a GPU atlas. Used by the layout engine.
///
/// The scale factor is shared with the backend through an atomic because the
/// measurer is created once at startup and handed off to the layout engine,
/// while Wayland only reports the window's real (possibly fractional) scale
/// after the surface maps to an output; the font cache rebuilds lazily on the
/// first measurement after a change.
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

// ── Atlas wrappers ───────────────────────────────────────────────────────────

/// A CPU glyph atlas plus its R8 wgpu texture and cached bind groups. The
/// texture re-uploads in full whenever the CPU bitmap revision changes (the
/// bitmap is 1 MiB; changes stop once the glyph set stabilizes).
struct WgpuGlyphAtlas {
    atlas: GlyphAtlas,
    texture: wgpu::Texture,
    bind_group: wgpu::BindGroup,
    uploaded_revision: u64,
}

impl WgpuGlyphAtlas {
    fn new(
        device: &wgpu::Device,
        layout: &wgpu::BindGroupLayout,
        sampler: &wgpu::Sampler,
        font_name: &str,
        font_size: f64,
    ) -> Option<Self> {
        let atlas = GlyphAtlas::new(font_name, font_size)?;
        let (texture, bind_group) = atlas_texture_and_group(
            device,
            layout,
            sampler,
            atlas.bitmap.width() as u32,
            atlas.bitmap.height() as u32,
        );
        Some(Self {
            atlas,
            texture,
            bind_group,
            uploaded_revision: 0,
        })
    }

    fn sync_texture(&mut self, queue: &wgpu::Queue) {
        let revision = self.atlas.bitmap.revision();
        if revision == self.uploaded_revision {
            return;
        }
        upload_r8_bitmap(
            queue,
            &self.texture,
            self.atlas.bitmap.pixels(),
            self.atlas.bitmap.width() as u32,
            self.atlas.bitmap.height() as u32,
        );
        self.uploaded_revision = revision;
    }
}

impl std::ops::Deref for WgpuGlyphAtlas {
    type Target = GlyphAtlas;
    fn deref(&self) -> &Self::Target {
        &self.atlas
    }
}

impl std::ops::DerefMut for WgpuGlyphAtlas {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.atlas
    }
}

struct WgpuPropGlyphAtlas {
    atlas: ProportionalGlyphAtlas,
    texture: wgpu::Texture,
    bind_group: wgpu::BindGroup,
    uploaded_revision: u64,
}

impl WgpuPropGlyphAtlas {
    fn new(
        device: &wgpu::Device,
        layout: &wgpu::BindGroupLayout,
        sampler: &wgpu::Sampler,
        scale: f64,
    ) -> Option<Self> {
        let atlas = ProportionalGlyphAtlas::new(scale)?;
        let (texture, bind_group) = atlas_texture_and_group(
            device,
            layout,
            sampler,
            atlas.bitmap.width() as u32,
            atlas.bitmap.height() as u32,
        );
        Some(Self {
            atlas,
            texture,
            bind_group,
            uploaded_revision: 0,
        })
    }

    fn sync_texture(&mut self, queue: &wgpu::Queue) {
        let revision = self.atlas.bitmap.revision();
        if revision == self.uploaded_revision {
            return;
        }
        upload_r8_bitmap(
            queue,
            &self.texture,
            self.atlas.bitmap.pixels(),
            self.atlas.bitmap.width() as u32,
            self.atlas.bitmap.height() as u32,
        );
        self.uploaded_revision = revision;
    }
}

fn atlas_texture_and_group(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    sampler: &wgpu::Sampler,
    width: u32,
    height: u32,
) -> (wgpu::Texture, wgpu::BindGroup) {
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("eseqlisp glyph atlas"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::R8Unorm,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let view = texture.create_view(&Default::default());
    let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("eseqlisp glyph atlas bind group"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&view),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::Sampler(sampler),
            },
        ],
    });
    (texture, bind_group)
}

fn upload_r8_bitmap(
    queue: &wgpu::Queue,
    texture: &wgpu::Texture,
    pixels: &[u8],
    width: u32,
    height: u32,
) {
    queue.write_texture(
        texture.as_image_copy(),
        pixels,
        wgpu::ImageDataLayout {
            offset: 0,
            bytes_per_row: Some(width),
            rows_per_image: Some(height),
        },
        wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
    );
}

// ── GPU resources ────────────────────────────────────────────────────────────

struct WaveformGpuResource {
    bucket_count: u32,
    bind_group: wgpu::BindGroup,
}

struct WavetableGpuResource {
    revision: u64,
    bind_group: wgpu::BindGroup,
}

struct LiveSpectrogramGpuResource {
    revision: u64,
    bins: u32,
    time_slices: u32,
    write_head: u32,
    sample_rate: f32,
    waterfall: wgpu::Buffer,
    smoothed: wgpu::Buffer,
    bind_group: wgpu::BindGroup,
}

struct ImageTextureResource {
    bind_group: wgpu::BindGroup,
    width: u32,
    height: u32,
    modified: Option<std::time::SystemTime>,
}

struct ImageDecodeJob {
    path: PathBuf,
    modified: Option<std::time::SystemTime>,
    max_dimension: u32,
}

struct DecodedImageData {
    width: u32,
    height: u32,
    rgba: Vec<u8>,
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

struct WgpuSurfaceTextureResource {
    _texture: wgpu::Texture,
    view: wgpu::TextureView,
    bind_group: wgpu::BindGroup,
    target_px: [u32; 2],
    content_px: [u32; 2],
    stamp: crate::ui::offscreen_surface::SurfaceStamp,
    bytes: usize,
    last_used_frame: u64,
}

fn decode_image_job(job: ImageDecodeJob) -> ImageDecodeResult {
    let path = job.path;
    let modified = job.modified;
    let image = decode_image_path(&path, job.max_dimension);
    ImageDecodeResult {
        path,
        modified,
        image,
    }
}

fn decode_image_path(path: &PathBuf, max_dimension: u32) -> Option<DecodedImageData> {
    let rgba = crate::widget_render::image::decode_image_file(path, max_dimension)?;
    let (width, height) = rgba.dimensions();
    if width == 0 || height == 0 {
        return None;
    }
    Some(DecodedImageData {
        width,
        height,
        rgba: rgba.into_raw(),
    })
}

// ── Draw plan ────────────────────────────────────────────────────────────────

/// Which pipeline (and its fixed bind group) a planned draw uses. Resolved at
/// encode time against the caches the plan phase populated.
enum PipelineRef {
    /// Monospace text pipeline; `zoomed` selects the text atlas over the
    /// widget-grid atlas.
    Text { zoomed: bool },
    Prop,
    Cable,
    Widget(String),
    Image(PathBuf),
    OffscreenSurface(crate::ui::offscreen_surface::SurfaceKey),
    Waveform((String, u32)),
    Wavetable(String),
    SpectrogramWaterfall(String),
    SpectrogramEq(String),
}

enum DrawKind {
    /// `draw(0..count, 0..1)` — vertex-stepped geometry.
    Vertices(u32),
    /// `draw(0..6, 0..count)` — instance-stepped quads.
    Instanced(u32),
}

struct DrawCmd {
    scissor: ScissorRect,
    pipeline: PipelineRef,
    /// Vertex/instance bytes. Packed into the shared frame geometry buffer at
    /// encode time; `range` is this command's slice of it.
    geometry: Vec<u8>,
    range: std::ops::Range<u64>,
    kind: DrawKind,
}

struct GpuState {
    surface: wgpu::Surface<'static>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    config: wgpu::SurfaceConfiguration,
    text_pipeline: wgpu::RenderPipeline,
    prop_pipeline: wgpu::RenderPipeline,
    image_pipeline: wgpu::RenderPipeline,
    cable_pipeline: wgpu::RenderPipeline,
    waveform_pipeline: wgpu::RenderPipeline,
    wavetable_pipeline: wgpu::RenderPipeline,
    spectrogram_pipelines: pipelines::LiveSpectrogramPipelines,
    widget_pipelines: HashMap<String, wgpu::RenderPipeline>,
    /// Widget pipelines whose fragment stage reads array states.
    array_widgets: HashSet<String>,
    /// The shared array-state buffer (widget_render/sdf_arrays.rs), its
    /// capacity in floats, its bind group and the store generation it holds.
    sdf_arrays: Option<(wgpu::Buffer, usize, wgpu::BindGroup)>,
    sdf_arrays_uploaded: u64,
    atlas_layout: wgpu::BindGroupLayout,
    storage1_layout: wgpu::BindGroupLayout,
    storage2_layout: wgpu::BindGroupLayout,
    nearest_sampler: wgpu::Sampler,
    linear_sampler: wgpu::Sampler,
}

impl GpuState {
    fn compile_widget_pipeline(
        &mut self,
        label: &str,
        vertex_source: Option<&str>,
        fragment_source: &str,
    ) -> Option<wgpu::RenderPipeline> {
        self.device.push_error_scope(wgpu::ErrorFilter::Validation);
        let pipeline = pipelines::widget_pipeline(
            &self.device,
            label,
            vertex_source,
            fragment_source,
            &self.storage1_layout,
            self.config.format,
        );
        match pollster::block_on(self.device.pop_error_scope()) {
            None => {
                // Only a pipeline that replaces the old one changes what
                // the widget's draws bind.
                if pipelines::widget_reads_arrays(fragment_source) {
                    self.array_widgets.insert(label.to_string());
                } else {
                    self.array_widgets.remove(label);
                }
                Some(pipeline)
            }
            Some(error) => {
                eprintln!("wgpu widget shader compile failed for {label}: {error}");
                None
            }
        }
    }

    /// Bring the shared array-state buffer up to date with the store, once
    /// the frame's primitives are built and before its pass draws them.
    fn sync_sdf_arrays(&mut self) {
        use crate::widget_render::sdf_arrays;
        let generation = sdf_arrays::generation();
        if self.sdf_arrays.is_some() && self.sdf_arrays_uploaded == generation {
            return;
        }
        sdf_arrays::with_changes(self.sdf_arrays_uploaded, |data, mut changed| {
            if self.sdf_arrays.as_ref().is_none_or(|(_, capacity, _)| *capacity < data.len()) {
                changed = 0..data.len();
                let capacity = (data.len() * 2).next_power_of_two();
                let buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("eseqlisp widget array states"),
                    size: (capacity * std::mem::size_of::<f32>()) as u64,
                    usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
                let bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("eseqlisp widget array states bind group"),
                    layout: &self.storage1_layout,
                    entries: &[wgpu::BindGroupEntry {
                        binding: 0,
                        resource: buffer.as_entire_binding(),
                    }],
                });
                self.sdf_arrays = Some((buffer, capacity, bind_group));
            }
            if let Some((buffer, _, _)) = &self.sdf_arrays {
                let offset = (changed.start * std::mem::size_of::<f32>()) as u64;
                self.queue.write_buffer(buffer, offset, bytemuck::cast_slice(&data[changed]));
            }
        });
        self.sdf_arrays_uploaded = generation;
    }
}

// ── Backend ──────────────────────────────────────────────────────────────────

pub struct WgpuAppBackend {
    // Winit
    event_loop: Option<EventLoop<()>>,
    window: Option<Arc<Window>>,
    window_occluded: Option<bool>,
    pending: VecDeque<Event>,
    pending_drag: Option<Event>,
    pending_move: Option<Event>,
    pending_magnify: VecDeque<(f64, (f32, f32))>,
    pending_scroll: VecDeque<((f32, f32), (f32, f32))>,
    /// Set when the compositor reports the end of a finger-scroll gesture
    /// (Wayland `axis_stop`); winit surfaces it as `TouchPhase::Ended`.
    /// Consumers use it to start inertial scrolling — Linux compositors leave
    /// momentum to applications. Mouse wheels never report an end phase.
    scroll_phase_ended: bool,
    pending_file_drops: VecDeque<(Vec<PathBuf>, Option<(f32, f32)>)>,
    pending_resize: bool,
    /// Scale factor delivered by `WindowEvent::ScaleFactorChanged`, applied
    /// after the winit pump returns (atlas rebuilds need `&mut self`).
    pending_scale_factor: Option<f64>,
    /// Last observed OS window backing scale factor.
    window_scale_factor: f64,
    /// User-controlled global UI zoom multiplier (1.0 = 100%).
    ui_zoom: f32,
    /// Effective scale (`window_scale_factor * ui_zoom`) the current glyph
    /// atlases were built at.
    atlas_scale_factor: f64,
    /// Live effective scale (f64 bits) shared with `PropTextMeasurer`.
    prop_text_scale_bits: Arc<AtomicU64>,
    close_requested: bool,
    suppress_scroll_until: Option<Instant>,
    modifiers: KeyModifiers,
    pressed_mouse_button: Option<MouseButton>,
    cursor_cell: (u16, u16),
    cursor_pos: (f32, f32),
    /// Last known pointer position in physical pixels. Tracked separately from
    /// `cursor_pos` (cells) because the hidden-drag warp-back needs the exact
    /// press pixel.
    cursor_physical: PhysicalPosition<f64>,
    cursor_outside_window: bool,
    /// Physical-pixel position captured at the most recent button press.
    press_physical: Option<PhysicalPosition<f64>>,
    hidden_drag: Option<HiddenDrag>,
    last_precise_mouse: Option<(f32, f32)>,
    // GPU
    gpu: Option<GpuState>,
    // Atlases
    atlas: Option<WgpuGlyphAtlas>,
    text_atlas: Option<WgpuGlyphAtlas>,
    text_atlas_zoom: f32,
    prop_atlas: Option<WgpuPropGlyphAtlas>,
    prop_text_layout_cache: PropTextLayoutCache,
    mod_patch_indices: HashMap<u32, crate::ui::patch_port_index::PatchPortIndex>,
    retained_widget_scenes: HashMap<u32, widget_render::retained_scene::RetainedScene>,
    // Resources
    /// One vertex buffer shared by every draw command, rewritten each frame
    /// and grown geometrically. Replaces a fresh buffer per command per frame.
    frame_geometry: Option<wgpu::Buffer>,
    frame_geometry_bytes: Vec<u8>,
    waveform_buffers: HashMap<(String, u32), WaveformGpuResource>,
    wavetable_buffers: HashMap<String, WavetableGpuResource>,
    live_spectrogram_buffers: HashMap<String, LiveSpectrogramGpuResource>,
    image_textures: HashMap<PathBuf, ImageTextureResource>,
    surface_textures: HashMap<crate::ui::offscreen_surface::SurfaceKey, WgpuSurfaceTextureResource>,
    surface_frame_counter: u64,
    surface_total_bytes: usize,
    image_decode_tx: mpsc::Sender<ImageDecodeJob>,
    image_decode_rx: mpsc::Receiver<ImageDecodeResult>,
    image_decode_in_flight: HashSet<PathBuf>,
    /// Files that did not decode, by the modification time that failed, so a
    /// broken image is not asked for again every frame.
    image_decode_failed: HashMap<PathBuf, Option<std::time::SystemTime>>,
    /// An image on screen is still loading, or one just arrived: the host
    /// should draw another frame.
    pending_image_loads: bool,
    image_rotation_states: HashMap<u64, ImageRotationState>,
    // SDF widget pipelines from user content
    sdf_widget_pipeline_sources: HashMap<String, String>,
    sdf_widget_pipeline_registry_generation: u64,
    last_window_bg: Option<Color>,
    /// Per-frame profiling aggregate; see `ui/wgpu_frame_stats.rs`. Also holds
    /// the "was the adapter already reported" latch, because both are
    /// once-per-process startup/diagnostic state.
    frame_stats: WgpuFrameStats,
    reported_adapter: bool,
    start_time: Instant,
    initial_window_size: LogicalSize<f64>,
    initial_window_visible: bool,
    monospace_font_size_pt: f64,
}

impl WgpuAppBackend {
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
        if !monospace_font_size_pt.is_finite() || monospace_font_size_pt <= 0.0 {
            return Err(BackendError::MetalError);
        }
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
        Ok(Self {
            event_loop: None,
            window: None,
            window_occluded: None,
            pending: VecDeque::new(),
            pending_drag: None,
            pending_move: None,
            pending_magnify: VecDeque::new(),
            pending_scroll: VecDeque::new(),
            scroll_phase_ended: false,
            pending_file_drops: VecDeque::new(),
            pending_resize: false,
            pending_scale_factor: None,
            window_scale_factor: 1.0,
            ui_zoom: crate::editor::DEFAULT_UI_ZOOM,
            atlas_scale_factor: 1.0,
            prop_text_scale_bits: Arc::new(AtomicU64::new(1.0f64.to_bits())),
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
            gpu: None,
            atlas: None,
            text_atlas: None,
            text_atlas_zoom: 0.0,
            prop_atlas: None,
            prop_text_layout_cache: PropTextLayoutCache::new(),
            mod_patch_indices: HashMap::new(),
            retained_widget_scenes: HashMap::new(),
            frame_geometry: None,
            frame_geometry_bytes: Vec::new(),
            waveform_buffers: HashMap::new(),
            wavetable_buffers: HashMap::new(),
            live_spectrogram_buffers: HashMap::new(),
            image_textures: HashMap::new(),
            surface_textures: HashMap::new(),
            surface_frame_counter: 0,
            surface_total_bytes: 0,
            image_decode_tx,
            image_decode_rx,
            image_decode_in_flight: HashSet::new(),
            image_decode_failed: HashMap::new(),
            pending_image_loads: false,
            image_rotation_states: HashMap::new(),
            sdf_widget_pipeline_sources: HashMap::new(),
            sdf_widget_pipeline_registry_generation: 0,
            last_window_bg: None,
            frame_stats: WgpuFrameStats::new(),
            reported_adapter: false,
            start_time: Instant::now(),
            initial_window_size: LogicalSize::new(width as f64, height as f64),
            initial_window_visible: true,
            monospace_font_size_pt,
        })
    }

    /// Release wgpu/EGL objects while winit's native display connection is
    /// still alive. On Wayland the event loop owns that connection; dropping
    /// it first leaves Mesa's EGL destructors marshaling through a dead
    /// `wl_display` and can segfault during otherwise normal shutdown.
    ///
    /// GPU resources outside `GpuState` can retain the wgpu global, so release
    /// those children before the device/surface. This method is intentionally
    /// idempotent because both explicit backend teardown and `Drop` call it.
    fn release_platform_resources(&mut self) {
        self.image_textures.clear();
        self.live_spectrogram_buffers.clear();
        self.wavetable_buffers.clear();
        self.waveform_buffers.clear();
        drop(self.frame_geometry.take());
        drop(self.prop_atlas.take());
        drop(self.text_atlas.take());
        drop(self.atlas.take());
        drop(self.gpu.take());
        drop(self.window.take());
        drop(self.event_loop.take());
    }

    fn elapsed_time_seconds(&self) -> f32 {
        self.start_time.elapsed().as_secs_f32()
    }

    pub fn time_seconds(&self) -> f32 {
        self.elapsed_time_seconds()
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

    /// True once per finger-scroll gesture, after the fingers lift. Drain
    /// `take_pending_scroll` first: the end marker follows the last delta.
    pub fn take_scroll_phase_ended(&mut self) -> bool {
        std::mem::take(&mut self.scroll_phase_ended)
    }

    pub fn set_widget_cursor(&self, cursor: widget_render::WidgetCursor) {
        let Some(window) = &self.window else {
            return;
        };
        let icon = match cursor {
            widget_render::WidgetCursor::Default => CursorIcon::Default,
            widget_render::WidgetCursor::EwResize => CursorIcon::EwResize,
            widget_render::WidgetCursor::NsResize => CursorIcon::NsResize,
            widget_render::WidgetCursor::Grab => CursorIcon::Grab,
            widget_render::WidgetCursor::DragCopy => CursorIcon::Copy,
            widget_render::WidgetCursor::DragNotAllowed => CursorIcon::NotAllowed,
        };
        window.set_cursor_icon(icon);
    }

    /// Start an Ableton-style hidden-cursor drag: remember the press pixel,
    /// hide the pointer and grab it so raw motion keeps arriving after the
    /// pointer would have hit a screen edge. Idempotent.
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

    /// End a hidden-cursor drag: ungrab, warp the pointer back to the press
    /// pixel and show it again. Idempotent — a stuck invisible cursor is the
    /// worst failure mode, so every teardown path may call this
    /// unconditionally.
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

    /// Whether the last native file drag was taken by some destination.
    pub fn external_file_drag_accepted(&self) -> bool {
        crate::ui::platform::last_file_drag_accepted()
    }

    pub fn external_file_drag_in_progress(&self) -> bool {
        crate::ui::platform::file_drag_in_progress()
    }

    /// Native file drags never start off macOS, so there is nothing to
    /// resolve a drop position for.
    pub fn pointer_cell_position_in_window(&self) -> Option<(f32, f32)> {
        None
    }

    /// Create a TextMeasurer for the proportional font. Called once after
    /// atlas initialization to hand off to the layout engine.
    pub fn create_text_measurer(&self) -> Option<Box<dyn TextMeasurer>> {
        let measurer = PropTextMeasurer::new(self.prop_text_scale_bits.clone())?;
        Some(Box::new(measurer))
    }

    pub fn cell_dimensions(&self) -> (f32, f32) {
        self.atlas
            .as_ref()
            .map(|a| (a.cell_w.max(1) as f32, a.cell_h.max(1) as f32))
            .unwrap_or((8.0, 16.0))
    }

    fn effective_scale(&self) -> f64 {
        let base = if self.window_scale_factor.is_finite() && self.window_scale_factor > 0.0 {
            self.window_scale_factor
        } else {
            self.window
                .as_ref()
                .map(|w| w.scale_factor())
                .unwrap_or(1.0)
        };
        let zoom = if self.ui_zoom.is_finite() && self.ui_zoom > 0.0 {
            self.ui_zoom as f64
        } else {
            1.0
        };
        (base * zoom).max(0.25)
    }

    pub fn set_initial_ui_zoom(&mut self, zoom: f32) {
        if zoom.is_finite() && zoom > 0.0 {
            self.ui_zoom = zoom;
        }
    }

    pub fn set_initial_window_visible(&mut self, visible: bool) {
        self.initial_window_visible = visible;
    }

    pub fn show_window(&mut self) {
        if let Some(window) = &self.window {
            window.set_visible(true);
        }
    }

    pub fn sync_ui_zoom(&mut self, zoom: f32) -> bool {
        if !zoom.is_finite() || zoom <= 0.0 {
            return false;
        }
        self.ui_zoom = zoom;
        let effective = self.effective_scale();
        self.apply_effective_scale(effective)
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
            let gpu = self.gpu.as_ref()?;
            let next = WgpuGlyphAtlas::new(
                &gpu.device,
                &gpu.atlas_layout,
                &gpu.nearest_sampler,
                MONOSPACE_FONT_NAME,
                self.monospace_font_size_pt * zoom as f64 * scale,
            )?;
            self.text_atlas = Some(next);
            self.text_atlas_zoom = zoom;
        }

        self.text_atlas
            .as_ref()
            .map(|a| (a.cell_w.max(1) as f32, a.cell_h.max(1) as f32))
    }

    /// Rebuild scale-dependent resources after `WindowEvent::ScaleFactorChanged`.
    /// Wayland reports scale 1.0 at window creation and delivers the real
    /// (possibly fractional, via wp-fractional-scale-v1) factor only once the
    /// surface maps to an output, so the setup-time atlases can be built at
    /// the wrong size. Also fires when the window moves between monitors.
    fn apply_scale_factor(&mut self, scale: f64) {
        if !scale.is_finite() || scale <= 0.0 {
            return;
        }
        self.window_scale_factor = scale;
        let effective = self.effective_scale();
        self.apply_effective_scale(effective);
    }

    fn apply_effective_scale(&mut self, scale: f64) -> bool {
        if !scale.is_finite() || scale <= 0.0 {
            return false;
        }
        if self.atlas.is_some() && (scale - self.atlas_scale_factor).abs() < 1e-4 {
            return false;
        }
        self.atlas_scale_factor = scale;
        self.prop_text_scale_bits
            .store(scale.to_bits(), Ordering::Relaxed);
        widget_render::set_ui_scale_factor(scale as f32);
        if let Some(gpu) = self.gpu.as_ref() {
            self.atlas = WgpuGlyphAtlas::new(
                &gpu.device,
                &gpu.atlas_layout,
                &gpu.nearest_sampler,
                MONOSPACE_FONT_NAME,
                self.monospace_font_size_pt * scale,
            );
            let text_zoom = if self.text_atlas_zoom.is_finite() && self.text_atlas_zoom > 0.0 {
                self.text_atlas_zoom as f64
            } else {
                1.0
            };
            self.text_atlas = WgpuGlyphAtlas::new(
                &gpu.device,
                &gpu.atlas_layout,
                &gpu.nearest_sampler,
                MONOSPACE_FONT_NAME,
                self.monospace_font_size_pt * text_zoom * scale,
            );
            self.prop_atlas = WgpuPropGlyphAtlas::new(
                &gpu.device,
                &gpu.atlas_layout,
                &gpu.linear_sampler,
                scale,
            );
            self.prop_text_layout_cache = PropTextLayoutCache::new();
            self.retained_widget_scenes.clear();
        }
        if let Some(atlas) = self.atlas.as_ref() {
            let cell_w = atlas.cell_w.max(1) as f64;
            let cell_h = atlas.cell_h.max(1) as f64;
            let exact_col = (self.cursor_physical.x / cell_w).max(0.0) as f32;
            let exact_row = (self.cursor_physical.y / cell_h).max(0.0) as f32;
            self.cursor_pos = (exact_col, exact_row);
            self.cursor_cell = (exact_col.floor() as u16, exact_row.floor() as u16);
        }
        // The cell grid changed size: force a relayout against the new grid.
        if let Some(window) = &self.window {
            let size = window.inner_size();
            self.pending
                .push_back(Event::Resize(size.width as u16, size.height as u16));
            window.request_redraw();
        }
        true
    }

    /// Recompile widget pipelines whose SDF registry sources changed (user
    /// content compiled to WGSL by the shader DSL).
    fn compile_pending_sdf_pipelines(&mut self) -> bool {
        use crate::widget_render::sdf_widget;
        let generation = sdf_widget::sdf_widget_registry_generation();
        if self.sdf_widget_pipeline_registry_generation == generation {
            return false;
        }
        let Some(gpu) = self.gpu.as_mut() else {
            return false;
        };
        let mut changed = false;
        for (name, shader_src) in sdf_widget::sdf_widget_shader_sources() {
            if self
                .sdf_widget_pipeline_sources
                .get(&name)
                .is_some_and(|current| current == &shader_src)
            {
                continue;
            }
            match gpu.compile_widget_pipeline(&name, None, &shader_src) {
                Some(pipeline) => {
                    gpu.widget_pipelines.insert(name.clone(), pipeline);
                    changed = true;
                }
                None => {
                    gpu.widget_pipelines.remove(&name);
                }
            }
            self.sdf_widget_pipeline_sources.insert(name, shader_src);
        }
        self.sdf_widget_pipeline_registry_generation = generation;
        changed
    }

    pub fn poll_editable_shader_overrides(&mut self) -> bool {
        self.compile_pending_sdf_pipelines()
    }

    fn sync_window_theme(&mut self) {
        let bg = theme::BG();
        if self.last_window_bg == Some(bg) {
            return;
        }
        if let Some(window) = &self.window {
            platform::sync_window_theme(window, bg);
            self.last_window_bg = Some(bg);
        }
    }

    pub fn take_pending_image_loads(&mut self) -> bool {
        std::mem::take(&mut self.pending_image_loads)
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
            let Some(gpu) = self.gpu.as_ref() else {
                continue;
            };
            self.image_decode_failed.remove(&result.path);
            self.pending_image_loads = true;
            let texture = gpu.device.create_texture_with_data(
                &gpu.queue,
                &wgpu::TextureDescriptor {
                    label: Some("eseqlisp image"),
                    size: wgpu::Extent3d {
                        width: decoded.width,
                        height: decoded.height,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: wgpu::TextureFormat::Rgba8Unorm,
                    usage: wgpu::TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                },
                wgpu::util::TextureDataOrder::LayerMajor,
                &decoded.rgba,
            );
            let view = texture.create_view(&Default::default());
            let bind_group = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("eseqlisp image bind group"),
                layout: &gpu.atlas_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::Sampler(&gpu.linear_sampler),
                    },
                ],
            });
            self.image_textures.insert(
                result.path,
                ImageTextureResource {
                    bind_group,
                    width: decoded.width,
                    height: decoded.height,
                    modified: result.modified,
                },
            );
            pixel_budget = pixel_budget
                .saturating_sub((decoded.width as usize * decoded.height as usize).max(1));
        }
    }

    fn image_path_and_modified(src: &str) -> Option<(PathBuf, Option<std::time::SystemTime>)> {
        if src.is_empty() {
            return None;
        }
        let mut path = PathBuf::from(src);
        if !path.is_absolute() {
            path = std::env::current_dir().ok()?.join(path);
        }
        let metadata = std::fs::metadata(&path).ok()?;
        let modified = metadata.modified().ok();
        Some((path, modified))
    }

    fn ensure_image_texture(&mut self, src: &str, load_budget: &mut usize) -> Option<PathBuf> {
        let max_dimension = self.gpu.as_ref()?.device.limits().max_texture_dimension_2d;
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
            self.pending_image_loads = true;
            if self.image_decode_in_flight.contains(&path) || *load_budget == 0 {
                return None;
            }
            *load_budget = load_budget.saturating_sub(1);
            if self.image_decode_in_flight.insert(path.clone())
                && self
                    .image_decode_tx
                    .send(ImageDecodeJob {
                        path: path.clone(),
                        modified,
                        max_dimension,
                    })
                    .is_err()
            {
                self.image_decode_in_flight.remove(&path);
            }
            return None;
        }
        self.image_textures.contains_key(&path).then_some(path)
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
            if gpu_scene::angular_distance(predicted, base_angle) < SEEK_SNAP_THRESHOLD_RADIANS {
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

    /// Make sure the peak buffer of `sample_key`'s level exists, rebuilding
    /// it when the sample has grown since it was made
    /// (`waveform_buffer_is_stale`). `bucket_count` is the level's length
    /// the primitive was built against.
    fn ensure_waveform_resource(&mut self, sample_key: &str, samples_per_bucket: u32, bucket_count: u32) -> bool {
        let key = (sample_key.to_string(), samples_per_bucket);
        let stale = self.waveform_buffers.get(&key).is_some_and(|kept| {
            crate::audio::sample::waveform_buffer_is_stale(sample_key, samples_per_bucket, kept.bucket_count, bucket_count)
        });
        if !stale && self.waveform_buffers.contains_key(&key) {
            return true;
        }
        let Some(gpu) = self.gpu.as_ref() else {
            return false;
        };
        let Some(sample) = get_registered_sample(sample_key) else {
            return false;
        };
        let Some(level) = sample
            .levels()
            .iter()
            .find(|level| level.samples_per_bucket as u32 == samples_per_bucket)
        else {
            return false;
        };
        let flattened = level.flattened_pairs();
        let buffer = gpu
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("eseqlisp waveform buckets"),
                contents: bytemuck::cast_slice(&flattened),
                usage: wgpu::BufferUsages::STORAGE,
            });
        let bind_group = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("eseqlisp waveform bind group"),
            layout: &gpu.storage1_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: buffer.as_entire_binding(),
            }],
        });
        self.waveform_buffers.insert(
            key,
            WaveformGpuResource {
                bucket_count: level.buckets.len() as u32,
                bind_group,
            },
        );
        true
    }

    fn ensure_wavetable_resource(
        &mut self,
        bank_key: &str,
        revision: u64,
        data: &Arc<Vec<f32>>,
    ) -> bool {
        if let Some(resource) = self.wavetable_buffers.get(bank_key)
            && resource.revision == revision
        {
            return true;
        }
        let Some(gpu) = self.gpu.as_ref() else {
            return false;
        };
        let buffer = gpu
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("eseqlisp wavetable bank"),
                contents: bytemuck::cast_slice(data.as_slice()),
                usage: wgpu::BufferUsages::STORAGE,
            });
        let bind_group = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("eseqlisp wavetable bind group"),
            layout: &gpu.storage1_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: buffer.as_entire_binding(),
            }],
        });
        self.wavetable_buffers.insert(
            bank_key.to_string(),
            WavetableGpuResource {
                revision,
                bind_group,
            },
        );
        true
    }

    fn ensure_live_spectrogram_resource(&mut self, data_key: &str) -> bool {
        let Some(frame) = live_audio::spectrogram_frame(data_key) else {
            return false;
        };
        let existing = self.live_spectrogram_buffers.get(data_key);
        let needs_upload = existing.is_none_or(|resource| resource.revision != frame.revision);
        let same_shape = existing.is_some_and(|resource| {
            resource.bins == frame.bins
                && resource.time_slices == frame.time_slices
                && resource.waterfall.size() == std::mem::size_of_val(frame.waterfall.as_slice()) as u64
                && resource.smoothed.size() == std::mem::size_of_val(frame.smoothed.as_slice()) as u64
        });
        if needs_upload && same_shape {
            // Live data changes every analysis frame; rewrite the existing
            // buffers rather than allocating and binding new ones each time.
            let Some(gpu) = self.gpu.as_ref() else {
                return false;
            };
            let resource = self.live_spectrogram_buffers.get_mut(data_key).expect("existing resource");
            gpu.queue.write_buffer(&resource.waterfall, 0, bytemuck::cast_slice(frame.waterfall.as_slice()));
            gpu.queue.write_buffer(&resource.smoothed, 0, bytemuck::cast_slice(frame.smoothed.as_slice()));
            resource.revision = frame.revision;
            resource.write_head = frame.write_head;
            resource.sample_rate = frame.sample_rate;
        } else if needs_upload {
            let Some(gpu) = self.gpu.as_ref() else {
                return false;
            };
            let waterfall = gpu
                .device
                .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("eseqlisp spectrogram waterfall"),
                    contents: bytemuck::cast_slice(frame.waterfall.as_slice()),
                    usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                });
            let smoothed = gpu
                .device
                .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("eseqlisp spectrogram smoothed"),
                    contents: bytemuck::cast_slice(frame.smoothed.as_slice()),
                    usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                });
            let bind_group = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("eseqlisp spectrogram bind group"),
                layout: &gpu.storage2_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: waterfall.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: smoothed.as_entire_binding(),
                    },
                ],
            });
            self.live_spectrogram_buffers.insert(
                data_key.to_string(),
                LiveSpectrogramGpuResource {
                    revision: frame.revision,
                    bins: frame.bins,
                    time_slices: frame.time_slices,
                    write_head: frame.write_head,
                    sample_rate: frame.sample_rate,
                    waterfall,
                    smoothed,
                    bind_group,
                },
            );
        } else if let Some(resource) = self.live_spectrogram_buffers.get_mut(data_key) {
            resource.write_head = frame.write_head;
            resource.sample_rate = frame.sample_rate;
        }
        true
    }

    // ── Draw planning ────────────────────────────────────────────────────────

    fn vertex_bytes<T: bytemuck::Pod>(data: &[T]) -> Vec<u8> {
        bytemuck::cast_slice(data).to_vec()
    }

    fn plan_vertices(
        plan: &mut Vec<DrawCmd>,
        scissor: ScissorRect,
        pipeline: PipelineRef,
        verts: &[Vertex],
    ) {
        if verts.is_empty() {
            return;
        }
        plan.push(DrawCmd {
            scissor,
            pipeline,
            geometry: Self::vertex_bytes(verts),
            range: 0..0,
            kind: DrawKind::Vertices(verts.len() as u32),
        });
    }

    fn plan_widget_instances(
        plan: &mut Vec<DrawCmd>,
        scissor: ScissorRect,
        widget_type: &str,
        instances: &[WidgetInstance],
    ) {
        if instances.is_empty() {
            return;
        }
        plan.push(DrawCmd {
            scissor,
            pipeline: PipelineRef::Widget(widget_type.to_string()),
            geometry: Self::vertex_bytes(instances),
            range: 0..0,
            kind: DrawKind::Instanced(instances.len() as u32),
        });
    }

    fn plan_patch_cables(
        plan: &mut Vec<DrawCmd>,
        cables: &[PatchCableDrawInstance],
    ) {
        let mut run_start = 0;
        while run_start < cables.len() {
            let clip = cables[run_start].clip;
            let mut run_end = run_start + 1;
            while run_end < cables.len() && cables[run_end].clip == clip {
                run_end += 1;
            }
            let run: Vec<_> = cables[run_start..run_end]
                .iter()
                .map(|draw| draw.instance)
                .collect();
            plan.push(DrawCmd {
                scissor: clip,
                pipeline: PipelineRef::Cable,
                geometry: Self::vertex_bytes(&run),
                range: 0..0,
                kind: DrawKind::Instanced(run.len() as u32),
            });
            run_start = run_end;
        }
    }

    /// The per-segment dynamic dispatcher: mirrors the Metal
    /// `draw_dynamic_segment_all` draw order exactly.
    #[allow(clippy::too_many_arguments)]
    fn plan_dynamic_segment(
        &mut self,
        plan: &mut Vec<DrawCmd>,
        seg_scissor: ScissorRect,
        seg_prims: &[widget_render::GpuPrimitive],
        cell_w: f32,
        cell_h: f32,
        vp_w: f32,
        vp_h: f32,
        image_load_budget: &mut usize,
        render_time_seconds: f32,
    ) {
        let z_layers = gpu_scene::z_ordered_primitive_layers(seg_prims);
        for seg_prims in &z_layers {
            let (bg_runs, fg_runs) = gpu_scene::partition_widget_instance_runs(seg_prims);
            {
                let gpu = self.gpu.as_ref().expect("gpu initialized");
                for (widget_type, instances) in &bg_runs {
                    if gpu.widget_pipelines.contains_key(widget_type) {
                        Self::plan_widget_instances(
                            plan,
                            seg_scissor,
                            widget_type,
                            instances,
                        );
                    }
                }
            }

            // Images
            let images = gpu_scene::collect_image_primitives(seg_prims);
            for image in &images {
                if !gpu_scene::image_intersects_scissor(image, seg_scissor, cell_w, cell_h) {
                    continue;
                }
                let (pipeline_ref, image_w, image_h, uv_max) = match &image.source {
                    widget_render::GpuImageSource::File(src) => {
                        let Some(path) = self.ensure_image_texture(src, image_load_budget) else {
                            continue;
                        };
                        let Some(resource) = self.image_textures.get(&path) else {
                            continue;
                        };
                        (PipelineRef::Image(path), resource.width, resource.height, [1.0, 1.0])
                    }
                    widget_render::GpuImageSource::OffscreenSurface(key) => {
                        let frame_idx = self.surface_frame_counter;
                        let Some(resource) = self.surface_textures.get_mut(key) else {
                            continue;
                        };
                        resource.last_used_frame = frame_idx;
                        let [cw, ch] = resource.content_px;
                        let [tw, th] = resource.target_px;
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
                        (PipelineRef::OffscreenSurface(key.clone()), cw, ch, [u_max, v_max])
                    }
                    widget_render::GpuImageSource::MeshTarget(_) => continue,
                };
                let rotation = self.effective_image_rotation(image, render_time_seconds);
                let verts = gpu_scene::image_vertices(
                    image, image_w, image_h, uv_max, cell_w, cell_h, vp_w, vp_h, rotation,
                );
                if verts.is_empty() {
                    continue;
                }
                plan.push(DrawCmd {
                    scissor: seg_scissor,
                    pipeline: pipeline_ref,
                    geometry: Self::vertex_bytes(&verts),
                    range: 0..0,
                    kind: DrawKind::Vertices(verts.len() as u32),
                });
            }

            // Solid rects/quads/triangles + monospace glyph runs
            {
                let Some(atlas) = self.atlas.as_mut() else {
                    return;
                };
                let prim_quads = gpu_scene::build_widget_primitive_quads(
                    seg_prims, atlas, cell_w, cell_h, vp_w, vp_h,
                );
                Self::plan_vertices(
                    plan,
                    seg_scissor,
                    PipelineRef::Text { zoomed: false },
                    &prim_quads,
                );
            }

            // Patch cables
            let cables = gpu_scene::collect_patch_cable_primitives(
                seg_prims,
                seg_scissor,
                cell_w,
                cell_h,
                vp_w,
                vp_h,
            );
            {
                Self::plan_patch_cables(plan, &cables);
            }

            // Waveforms
            for primitive in gpu_scene::collect_waveform_primitives(seg_prims) {
                if !self.ensure_waveform_resource(
                    &primitive.sample_key,
                    primitive.samples_per_bucket,
                    primitive.bucket_count,
                ) {
                    continue;
                }
                let key = (primitive.sample_key.clone(), primitive.samples_per_bucket);
                let bucket_count = self.waveform_buffers[&key].bucket_count;
                let instance = WaveformInstance::from_primitive(
                    &primitive,
                    bucket_count,
                    cell_w,
                    cell_h,
                    vp_w,
                    vp_h,
                );
                plan.push(DrawCmd {
                    scissor: seg_scissor,
                    pipeline: PipelineRef::Waveform(key),
                    geometry: Self::vertex_bytes(std::slice::from_ref(&instance)),
                    range: 0..0,
                    kind: DrawKind::Instanced(1),
                });
            }

            // Wavetables
            for primitive in gpu_scene::collect_wavetable_primitives(seg_prims) {
                let expected = (primitive.set_base + primitive.waves_in_set) as usize
                    * primitive.frame_len as usize;
                if primitive.frame_len < 2
                    || primitive.waves_in_set == 0
                    || primitive.data.len() < expected
                {
                    continue;
                }
                if !self.ensure_wavetable_resource(
                    &primitive.bank_key,
                    primitive.data_revision,
                    &primitive.data,
                ) {
                    continue;
                }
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
                plan.push(DrawCmd {
                    scissor: seg_scissor,
                    pipeline: PipelineRef::Wavetable(primitive.bank_key.clone()),
                    geometry: Self::vertex_bytes(std::slice::from_ref(&instance)),
                    range: 0..0,
                    kind: DrawKind::Instanced(1),
                });
            }

            // Live spectrograms
            for primitive in gpu_scene::collect_live_spectrogram_primitives(seg_prims) {
                if !self.ensure_live_spectrogram_resource(&primitive.data_key) {
                    continue;
                }
                let resource = &self.live_spectrogram_buffers[&primitive.data_key];
                if resource.bins < 2 || resource.time_slices == 0 {
                    continue;
                }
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
                    bins: resource.bins,
                    time_slices: resource.time_slices,
                    write_head: resource.write_head,
                    mode: primitive.mode,
                    freq_scale: primitive.freq_scale,
                    sample_rate: resource.sample_rate,
                    display_hz: [primitive.min_hz, primitive.max_hz],
                    scroll: [crate::live_audio::spectrogram_scroll_phase(&primitive.data_key), 0.0],
                    min_color: primitive.min_color.to_rgba(),
                    mid_color: primitive.mid_color.to_rgba(),
                    max_color: primitive.max_color.to_rgba(),
                    eq_line_color: primitive.eq_line_color.to_rgba(),
                    eq_fill_color: primitive.eq_fill_color.to_rgba(),
                    background_color: primitive.background_color.to_rgba(),
                };
                let pipeline = if primitive.mode == 1 {
                    PipelineRef::SpectrogramEq(primitive.data_key.clone())
                } else {
                    PipelineRef::SpectrogramWaterfall(primitive.data_key.clone())
                };
                plan.push(DrawCmd {
                    scissor: seg_scissor,
                    pipeline,
                    geometry: Self::vertex_bytes(std::slice::from_ref(&instance)),
                    range: 0..0,
                    kind: DrawKind::Instanced(1),
                });
            }

            {
                let gpu = self.gpu.as_ref().expect("gpu initialized");
                for (widget_type, instances) in &fg_runs {
                    if gpu.widget_pipelines.contains_key(widget_type) {
                        Self::plan_widget_instances(
                            plan,
                            seg_scissor,
                            widget_type,
                            instances,
                        );
                    }
                }

                let circle_quads =
                    gpu_scene::build_circle_quads(seg_prims, cell_w, cell_h, vp_w, vp_h);
                Self::plan_vertices(
                    plan,
                    seg_scissor,
                    PipelineRef::Text { zoomed: false },
                    &circle_quads,
                );

                let foreground_rect_quads =
                    gpu_scene::build_foreground_rect_quads(seg_prims, cell_w, cell_h, vp_w, vp_h);
                Self::plan_vertices(
                    plan,
                    seg_scissor,
                    PipelineRef::Text { zoomed: false },
                    &foreground_rect_quads,
                );
            }

            // Proportional text
            if let Some(prop_atlas) = self.prop_atlas.as_mut() {
                let prop_verts = gpu_scene::build_proportional_text_quads(
                    seg_prims,
                    &mut prop_atlas.atlas,
                    &mut self.prop_text_layout_cache,
                    cell_w,
                    cell_h,
                    vp_w,
                    vp_h,
                );
                Self::plan_vertices(plan, seg_scissor, PipelineRef::Prop, &prop_verts);
            }
        }
    }

    fn evict_surface_textures_if_over_budget(&mut self) {
        while self.surface_total_bytes > crate::ui::offscreen_surface::SURFACE_POOL_MAX_BYTES {
            let Some(victim) = self
                .surface_textures
                .iter()
                .filter(|(_, entry)| entry.last_used_frame < self.surface_frame_counter)
                .min_by_key(|(_, entry)| entry.last_used_frame)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            if let Some(removed) = self.surface_textures.remove(&victim) {
                self.surface_total_bytes = self.surface_total_bytes.saturating_sub(removed.bytes);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_offscreen_surface_jobs(
        &mut self,
        jobs: &[crate::ui::offscreen_surface::OffscreenSurfaceJob],
        native_cell_w: f32,
        native_cell_h: f32,
        image_load_budget: &mut usize,
        render_time_seconds: f32,
    ) {
        if jobs.is_empty() || self.gpu.is_none() {
            return;
        }
        let frame_idx = self.surface_frame_counter;
        for job in jobs {
            let [target_w, target_h] = job.target_px;
            let [content_w, content_h] = job.content_px;
            if target_w == 0 || target_h == 0 || content_w == 0 || content_h == 0 {
                continue;
            }
            if let Some(existing) = self.surface_textures.get_mut(&job.key)
                && existing.stamp == job.stamp
                && existing.target_px == job.target_px
            {
                existing.last_used_frame = frame_idx;
                continue;
            }

            let needs_alloc = self
                .surface_textures
                .get(&job.key)
                .is_none_or(|e| e.target_px != job.target_px);
            if needs_alloc {
                let gpu = self.gpu.as_ref().expect("gpu initialized");
                let texture = gpu.device.create_texture(&wgpu::TextureDescriptor {
                    label: Some("eseqlisp offscreen preview surface"),
                    size: wgpu::Extent3d {
                        width: target_w,
                        height: target_h,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: gpu.config.format,
                    usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                        | wgpu::TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                });
                let view = texture.create_view(&Default::default());
                let bind_group = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("eseqlisp offscreen preview bind group"),
                    layout: &gpu.atlas_layout,
                    entries: &[
                        wgpu::BindGroupEntry {
                            binding: 0,
                            resource: wgpu::BindingResource::TextureView(&view),
                        },
                        wgpu::BindGroupEntry {
                            binding: 1,
                            resource: wgpu::BindingResource::Sampler(&gpu.linear_sampler),
                        },
                    ],
                });
                if let Some(old) = self.surface_textures.remove(&job.key) {
                    self.surface_total_bytes = self.surface_total_bytes.saturating_sub(old.bytes);
                }
                let bytes = (target_w as usize)
                    .saturating_mul(target_h as usize)
                    .saturating_mul(4);
                self.surface_total_bytes = self.surface_total_bytes.saturating_add(bytes);
                self.surface_textures.insert(
                    job.key.clone(),
                    WgpuSurfaceTextureResource {
                        _texture: texture,
                        view,
                        bind_group,
                        target_px: job.target_px,
                        content_px: job.content_px,
                        stamp: job.stamp.clone(),
                        bytes,
                        last_used_frame: frame_idx,
                    },
                );
            }

            let scaled_cell_w = (content_w as f32 / job.scene_cells[0].max(0.1)).max(0.1);
            let scaled_cell_h = (content_h as f32 / job.scene_cells[1].max(0.1)).max(0.1);
            let px_scale = (scaled_cell_h / native_cell_h.max(1.0))
                .min(scaled_cell_w / native_cell_w.max(1.0))
                .clamp(0.05, 1.0);
            let vp_w = target_w as f32;
            let vp_h = target_h as f32;
            let content_scissor = ScissorRect {
                x: 0,
                y: 0,
                width: content_w.min(target_w),
                height: content_h.min(target_h),
            };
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

            let mut plan: Vec<DrawCmd> = Vec::new();
            for tile in &job.frame.tiles {
                let tile_bg = tile
                    .background_color_name
                    .as_deref()
                    .and_then(theme::named_color)
                    .or(tile.background_color)
                    .unwrap_or_else(theme::BG);
                if !tile.frame.lines.is_empty() {
                    let zoomed = self.text_atlas.is_some();
                    let text_verts = if let Some(text_atlas) = self.text_atlas.as_mut() {
                        gpu_scene::build_tile_text_quads(
                            &tile.frame,
                            &mut text_atlas.atlas,
                            scaled_cell_w,
                            scaled_cell_h,
                            vp_w,
                            vp_h,
                            gpu_scene::TextOffset {
                                origin_col: tile.body_rect.col,
                                origin_row: tile.body_rect.row,
                                scroll_left: tile.frame.widget_scroll_left,
                            },
                            tile_bg,
                        )
                    } else if let Some(atlas) = self.atlas.as_mut() {
                        gpu_scene::build_tile_text_quads(
                            &tile.frame,
                            &mut atlas.atlas,
                            scaled_cell_w,
                            scaled_cell_h,
                            vp_w,
                            vp_h,
                            gpu_scene::TextOffset {
                                origin_col: tile.body_rect.col,
                                origin_row: tile.body_rect.row,
                                scroll_left: tile.frame.widget_scroll_left,
                            },
                            tile_bg,
                        )
                    } else {
                        Vec::new()
                    };
                    Self::plan_vertices(
                        &mut plan,
                        content_scissor,
                        PipelineRef::Text { zoomed },
                        &text_verts,
                    );
                }

                if let Some(ref layout) = tile.frame.widget_layout {
                    let combined_scroll =
                        tile.frame.text_scroll_top as f32 + tile.frame.widget_scroll_top;
                    let max_rows = ((job.scene_cells[1].ceil() as usize).max(1) + 2)
                        .min(u16::MAX as usize) as u16;
                    let viewport = widget_render::WidgetViewport {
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
                    let (raw_prims, _overlays) = widget_render::collect_gpu_primitives(
                        layout,
                        viewport,
                        combined_scroll,
                        max_rows,
                    );
                    let col_off = tile.body_rect.col - tile.frame.widget_layout_scroll_left;
                    let row_off = tile.body_rect.row - combined_scroll;
                    let offset_prims: Vec<_> = raw_prims
                        .into_iter()
                        .filter_map(|p| {
                            let shifted = gpu_scene::offset_primitive(
                                p,
                                col_off,
                                row_off,
                                scaled_cell_w,
                                scaled_cell_h,
                                vp_w,
                                vp_h,
                            );
                            scale_wgpu_offscreen_primitive(shifted, px_scale, &job.key)
                        })
                        .collect();
                    let segments = gpu_scene::split_prim_segment_ranges(
                        &offset_prims,
                        content_scissor,
                        scaled_cell_w,
                        scaled_cell_h,
                    );
                    for (seg_scissor, seg_range) in &segments {
                        self.plan_dynamic_segment(
                            &mut plan,
                            *seg_scissor,
                            &offset_prims[seg_range.clone()],
                            scaled_cell_w,
                            scaled_cell_h,
                            vp_w,
                            vp_h,
                            image_load_budget,
                            render_time_seconds,
                        );
                    }
                }
            }

            {
                let gpu = self.gpu.as_ref().expect("gpu initialized");
                if let Some(atlas) = self.atlas.as_mut() {
                    atlas.sync_texture(&gpu.queue);
                }
                if let Some(atlas) = self.text_atlas.as_mut() {
                    atlas.sync_texture(&gpu.queue);
                }
                if let Some(atlas) = self.prop_atlas.as_mut() {
                    atlas.sync_texture(&gpu.queue);
                }
            }

            let mut geom_bytes = Vec::new();
            for cmd in &mut plan {
                let start = geom_bytes.len() as u64;
                geom_bytes.extend_from_slice(&cmd.geometry);
                cmd.range = start..geom_bytes.len() as u64;
                geom_bytes.resize(
                    geom_bytes.len().next_multiple_of(wgpu::COPY_BUFFER_ALIGNMENT as usize),
                    0,
                );
            }
            self.gpu.as_mut().expect("gpu initialized").sync_sdf_arrays();
            let gpu = self.gpu.as_ref().expect("gpu initialized");
            let vbuf = (!geom_bytes.is_empty()).then(|| {
                gpu.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("eseqlisp offscreen surface geometry"),
                    contents: &geom_bytes,
                    usage: wgpu::BufferUsages::VERTEX,
                })
            });

            let Some(surface_res) = self.surface_textures.get(&job.key) else {
                continue;
            };
            let mut encoder = gpu
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("eseqlisp offscreen surface pass"),
                });
            {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("eseqlisp offscreen surface render"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &surface_res.view,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color {
                                r: clear_color.r as f64,
                                g: clear_color.g as f64,
                                b: clear_color.b as f64,
                                a: clear_color.a as f64,
                            }),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                });
                let atlas_group = self.atlas.as_ref().map(|a| &a.bind_group);
                let text_atlas_group = self.text_atlas.as_ref().map(|a| &a.bind_group);
                let prop_atlas_group = self.prop_atlas.as_ref().map(|a| &a.bind_group);
                if let Some(ref vbuf) = vbuf {
                    for cmd in &plan {
                        let clamped =
                            cmd.scissor.intersect(ScissorRect::full(target_w, target_h));
                        if clamped.width == 0 || clamped.height == 0 {
                            continue;
                        }
                        match &cmd.pipeline {
                            PipelineRef::Text { zoomed } => {
                                let group = if *zoomed {
                                    text_atlas_group.or(atlas_group)
                                } else {
                                    atlas_group
                                };
                                let Some(group) = group else { continue };
                                pass.set_pipeline(&gpu.text_pipeline);
                                pass.set_bind_group(0, group, &[]);
                            }
                            PipelineRef::Prop => {
                                let Some(group) = prop_atlas_group else { continue };
                                pass.set_pipeline(&gpu.prop_pipeline);
                                pass.set_bind_group(0, group, &[]);
                            }
                            PipelineRef::Cable => {
                                pass.set_pipeline(&gpu.cable_pipeline);
                            }
                            PipelineRef::Widget(name) => {
                                let Some(pipeline) = gpu.widget_pipelines.get(name) else {
                                    continue;
                                };
                                pass.set_pipeline(pipeline);
                                if gpu.array_widgets.contains(name) {
                                    let Some((_, _, group)) = &gpu.sdf_arrays else { continue };
                                    pass.set_bind_group(0, group, &[]);
                                }
                            }
                            PipelineRef::Image(path) => {
                                let Some(resource) = self.image_textures.get(path) else {
                                    continue;
                                };
                                pass.set_pipeline(&gpu.image_pipeline);
                                pass.set_bind_group(0, &resource.bind_group, &[]);
                            }
                            PipelineRef::OffscreenSurface(other_key) => {
                                if *other_key == job.key {
                                    continue;
                                }
                                let Some(resource) = self.surface_textures.get(other_key) else {
                                    continue;
                                };
                                pass.set_pipeline(&gpu.image_pipeline);
                                pass.set_bind_group(0, &resource.bind_group, &[]);
                            }
                            PipelineRef::Waveform(k) => {
                                let Some(resource) = self.waveform_buffers.get(k) else {
                                    continue;
                                };
                                pass.set_pipeline(&gpu.waveform_pipeline);
                                pass.set_bind_group(0, &resource.bind_group, &[]);
                            }
                            PipelineRef::Wavetable(k) => {
                                let Some(resource) = self.wavetable_buffers.get(k) else {
                                    continue;
                                };
                                pass.set_pipeline(&gpu.wavetable_pipeline);
                                pass.set_bind_group(0, &resource.bind_group, &[]);
                            }
                            PipelineRef::SpectrogramWaterfall(k) => {
                                let Some(resource) = self.live_spectrogram_buffers.get(k) else {
                                    continue;
                                };
                                pass.set_pipeline(&gpu.spectrogram_pipelines.waterfall);
                                pass.set_bind_group(0, &resource.bind_group, &[]);
                            }
                            PipelineRef::SpectrogramEq(k) => {
                                let Some(resource) = self.live_spectrogram_buffers.get(k) else {
                                    continue;
                                };
                                pass.set_pipeline(&gpu.spectrogram_pipelines.eq);
                                pass.set_bind_group(0, &resource.bind_group, &[]);
                            }
                        }
                        pass.set_scissor_rect(
                            clamped.x,
                            clamped.y,
                            clamped.width,
                            clamped.height,
                        );
                        pass.set_vertex_buffer(0, vbuf.slice(cmd.range.clone()));
                        match cmd.kind {
                            DrawKind::Vertices(count) => pass.draw(0..count, 0..1),
                            DrawKind::Instanced(count) => pass.draw(0..6, 0..count),
                        }
                    }
                }
            }
            gpu.queue.submit(Some(encoder.finish()));

            if let Some(entry) = self.surface_textures.get_mut(&job.key) {
                entry.content_px = job.content_px;
                entry.stamp = job.stamp.clone();
                entry.last_used_frame = frame_idx;
            }
        }
    }

    /// Render a tiled frame with per-tile scissor clipping. Direct port of the
    /// Metal `render_tiled` flow.
    pub fn render_tiled(
        &mut self,
        tiled: &TiledRenderFrame,
    ) -> Result<TiledRenderStatus, BackendError> {
        widget_render::sdf_widget::set_sdf_time_seconds(self.elapsed_time_seconds());
        self.compile_pending_sdf_pipelines();
        let render_time_seconds = self.elapsed_time_seconds();
        self.sync_window_theme();
        self.surface_frame_counter = self.surface_frame_counter.wrapping_add(1);
        let mut image_load_budget = crate::widget_render::image::IMAGE_DECODE_REQUESTS_PER_FRAME;
        self.drain_decoded_images(crate::widget_render::image::IMAGE_UPLOAD_PIXELS_PER_FRAME);

        if !tiled.offscreen_jobs.is_empty()
            && let Some((cw, ch)) = self.atlas.as_ref().map(|a| (a.atlas.cell_w as f32, a.atlas.cell_h as f32))
        {
            self.render_offscreen_surface_jobs(
                &tiled.offscreen_jobs,
                cw,
                ch,
                &mut image_load_budget,
                render_time_seconds,
            );
        }

        let Some(window) = self.window.clone() else {
            return Ok(TiledRenderStatus::NotPresented);
        };
        let size = window.inner_size();
        if size.width == 0 || size.height == 0 {
            return Ok(TiledRenderStatus::NotPresented);
        }
        {
            let Some(gpu) = self.gpu.as_mut() else {
                return Ok(TiledRenderStatus::NotPresented);
            };
            let max_dim = gpu.device.limits().max_texture_dimension_2d.max(1);
            let target = (size.width.clamp(1, max_dim), size.height.clamp(1, max_dim));
            if (gpu.config.width, gpu.config.height) != target {
                gpu.config.width = target.0;
                gpu.config.height = target.1;
                gpu.surface.configure(&gpu.device, &gpu.config);
            }
        }
        let (cell_w, cell_h) = match self.atlas.as_ref() {
            Some(atlas) => (atlas.cell_w as f32, atlas.cell_h as f32),
            None => return Ok(TiledRenderStatus::NotPresented),
        };
        let (vp_w, vp_h) = (size.width as f32, size.height as f32);
        // Raw-px design constants (tile corner radii, autocomplete radii) are
        // authored against the 2x macOS reference; scale them to this window.
        let ui_px_scale = widget_render::ui_px_scale();
        let to_rgba = |c: Color| [c.r, c.g, c.b, c.a];
        let has_multiple_tiles = tiled.tiles.len() > 1;
        let mut mod_patch_ports = Vec::new();
        let mut global_overlay_prims = Vec::new();
        let mut deferred_inspect_overlay: Option<(f32, f32, f32, f32, Color, Color)> = None;
        self.prop_text_layout_cache.begin_frame();
        // Bank keys are per-publisher and never reused (the Filter Table keys
        // its bank by node id), so an unpublished key's GPU buffer would
        // otherwise live until the process exits.
        for key in widget_render::wavetable_viewer::take_retired_bank_keys() {
            self.wavetable_buffers.remove(&key);
        }

        let mut plan: Vec<DrawCmd> = Vec::new();
        let full_scissor = gpu_scene::full_viewport_scissor(vp_w, vp_h);

        // Profiling window for this frame. `widget_scene` accumulates across
        // tiles inside the loop below; the phase boundaries are the same ones
        // the aggregate reports. Kept unconditional and branch-free: the two
        // `Instant::now()` pairs per frame are far below the noise floor of the
        // work they bracket, and a disabled `WgpuFrameStats` drops the sample.
        let scroll_offsets = tiled.tiles.iter().fold((0.0f32, 0.0f32), |acc, tile| {
            (
                acc.0 + tile.frame.widget_layout_scroll_left,
                acc.1 + tile.frame.text_scroll_top as f32 + tile.frame.widget_scroll_top,
            )
        });
        let scrolled = self.frame_stats.note_scroll_offsets(scroll_offsets);
        let mut sample = FrameSample {
            scrolled,
            ..FrameSample::default()
        };
        let plan_start = Instant::now();

        // ── Per-tile planning ────────────────────────────────────────────────
        self.retained_widget_scenes.retain(|id, _|
            tiled.tiles.iter().any(|tile| tile.tile_id == *id));
        self.mod_patch_indices.retain(|id, _|
            tiled.tiles.iter().any(|tile| tile.tile_id == *id));
        for tile in &tiled.tiles {
            // The tile's chrome (background, corners, border) frames its body:
            // a tab strip floats above the tile, on the window background.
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
            let content_top_px = tile_top_px + border_inset_px + tile.header_rows * cell_h;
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

            let tile_bg = tile
                .background_color_name
                .as_deref()
                .and_then(theme::named_color)
                .or(tile.background_color)
                .unwrap_or(theme::BG());

            // Tile chrome background
            if tile_bg.a > 0.0 {
                let gpu = self.gpu.as_ref().expect("gpu initialized");
                let chrome = gpu
                    .widget_pipelines
                    .contains_key("tile-chrome")
                    .then(|| {
                        gpu_scene::tile_chrome_instance_px(
                            frame_left_px,
                            frame_top_px,
                            frame_width_px,
                            frame_height_px,
                            tile.border_radius_px * ui_px_scale,
                            0.0,
                            tile_bg,
                            Color::rgba(0.0, 0.0, 0.0, 0.0),
                            vp_w,
                            vp_h,
                        )
                    })
                    .flatten();
                if let Some(instance) = chrome {
                    Self::plan_widget_instances(
                        &mut plan,
                        tile_scissor,
                        "tile-chrome",
                        std::slice::from_ref(&instance),
                    );
                } else {
                    let mut tile_bg_verts = Vec::new();
                    gpu_scene::push_rounded_rect_fill_px(
                        &mut tile_bg_verts,
                        frame_left_px,
                        frame_top_px,
                        frame_width_px,
                        frame_height_px,
                        tile.border_radius_px * ui_px_scale,
                        tile_bg,
                        vp_w,
                        vp_h,
                    );
                    Self::plan_vertices(
                        &mut plan,
                        tile_scissor,
                        PipelineRef::Text { zoomed: false },
                        &tile_bg_verts,
                    );
                }
            }

            // ── Text content (shifted by horizontal scroll) ──────────────────
            let hscroll = tile.frame.widget_scroll_left;
            let offset = TextOffset {
                origin_col: content_col,
                origin_row: content_row,
                scroll_left: hscroll,
            };
            {
                let zoomed = self.text_atlas.is_some();
                let text_atlas = self.text_atlas.as_mut().or(self.atlas.as_mut());
                if let Some(text_atlas) = text_atlas {
                    let text_verts = gpu_scene::build_tile_text_quads(
                        &tile.frame,
                        &mut text_atlas.atlas,
                        cell_w,
                        cell_h,
                        vp_w,
                        vp_h,
                        offset,
                        tile_bg,
                    );
                    Self::plan_vertices(
                        &mut plan,
                        content_scissor,
                        PipelineRef::Text { zoomed },
                        &text_verts,
                    );
                }
            }

            // ── Widget primitives ────────────────────────────────────────────
            if let Some(ref layout) = tile.frame.widget_layout {
                let time_seconds = self.elapsed_time_seconds();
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
                    overlay_viewport_bottom: vp_h / cell_h - content_row,
                    scroll_top: combined_scroll,
                    scroll_left: tile.frame.widget_layout_scroll_left,
                    inherited_hover: false,
                };
                let widget_col_off = content_col - tile.frame.widget_layout_scroll_left;
                let widget_row_off = content_row - combined_scroll;
                for node in self.mod_patch_indices.entry(tile.tile_id).or_default().nodes(layout) {
                    gpu_scene::collect_mod_patch_port(
                        node,
                        widget_col_off,
                        widget_row_off,
                        cell_w,
                        cell_h,
                        content_scissor,
                        &mut mod_patch_ports,
                    );
                }
                let content_width_cells = ((content_right_px - content_left_px) / cell_w).max(0.0);
                let fill_extra_cols = (content_width_cells - layout.rect.width).max(0.0);

                let widget_scene_start = Instant::now();
                let scene = self.retained_widget_scenes.entry(tile.tile_id).or_default().prepare(
                    layout, tile.frame.widget_layout_cache_key,
                    tile.frame.widget_content_cache_key, &tile.frame.dirty_widget_ids,
                    viewport, crate::layout::Rect {
                        col: tile.frame.widget_layout_scroll_left, row: combined_scroll,
                        width: content_width_cells, height: inner_rows_exact,
                    });
                let primitives = scene.flatten(viewport);
                let overlay_prims = scene.overlay;
                sample.widget_primitives += primitives.len() as u64;
                let offset_prims: Vec<_> = primitives
                    .into_iter()
                    .map(|p| {
                        gpu_scene::offset_primitive(
                            gpu_scene::extend_right_edge_primitive(
                                p,
                                layout.rect.width,
                                fill_extra_cols,
                                cell_w,
                                vp_w,
                            ),
                            widget_col_off,
                            widget_row_off,
                            cell_w,
                            cell_h,
                            vp_w,
                            vp_h,
                        )
                    })
                    .collect();

                let segments = gpu_scene::split_prim_segment_ranges(
                    &offset_prims,
                    content_scissor,
                    cell_w,
                    cell_h,
                );
                // Everything above is scene rebuild: collection, offsetting,
                // and segment splitting. Buffer creation below belongs to the
                // plan total, not to the scene, so the two costs stay separable.
                sample.widget_scene += widget_scene_start.elapsed();
                for (seg_scissor, seg_range) in &segments {
                    self.plan_dynamic_segment(
                        &mut plan,
                        *seg_scissor,
                        &offset_prims[seg_range.clone()],
                        cell_w,
                        cell_h,
                        vp_w,
                        vp_h,
                        &mut image_load_budget,
                        render_time_seconds,
                    );
                }

                // ── Overlay collection (dropdown menus, etc.) ────────────────
                if !overlay_prims.is_empty() {
                    let overlay_col_off = content_col;
                    let overlay_row_off = content_row;
                    let offset_overlay: Vec<_> = overlay_prims
                        .into_iter()
                        .map(|p| {
                            gpu_scene::offset_primitive(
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
            }

            if let Some(overlay) = tile.inspect_overlay {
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
                    let modal_overlay_active = widget_render::topmost_overlay()
                        .is_some_and(|entry| entry.kind == widget_render::OverlayKind::Modal);
                    if modal_overlay_active {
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
                        gpu_scene::push_rect_px(
                            &mut inspect_verts,
                            overlay_x,
                            overlay_y,
                            overlay_w,
                            overlay_h,
                            overlay.fill,
                            vp_w,
                            vp_h,
                        );
                        gpu_scene::push_rounded_rect_border_px(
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
                        Self::plan_vertices(
                            &mut plan,
                            content_scissor,
                            PipelineRef::Text { zoomed: false },
                            &inspect_verts,
                        );
                    }
                }
            }

            // ── Per-tile status bar ──────────────────────────────────────────
            if tile.show_status {
                let status_left_px = content_left_px;
                let status_right_px = content_right_px;
                let status_top_px =
                    (tile_top_px + tile_height_px - border_inset_px - cell_h).max(content_top_px);
                let status_bottom_px =
                    (tile_top_px + tile_height_px - border_inset_px).max(status_top_px);
                let status_scissor = ScissorRect {
                    x: status_left_px.floor().max(0.0) as u32,
                    y: status_top_px.floor().max(0.0) as u32,
                    width: (status_right_px.ceil() - status_left_px.floor()).max(0.0) as u32,
                    height: (status_bottom_px.ceil() - status_top_px.floor()).max(0.0) as u32,
                };
                if let Some(atlas) = self.atlas.as_mut() {
                    let status_verts = gpu_scene::build_status_row_quads(
                        &tile.frame.status_cells,
                        &mut atlas.atlas,
                        status_left_px,
                        status_top_px,
                        status_right_px,
                        status_bottom_px,
                        cell_w,
                        cell_h,
                        vp_w,
                        vp_h,
                    );
                    Self::plan_vertices(
                        &mut plan,
                        status_scissor,
                        PipelineRef::Text { zoomed: false },
                        &status_verts,
                    );
                }
            }

            // ── Rounded corner caps (content scissor is rectangular) ─────────
            {
                let gpu = self.gpu.as_ref().expect("gpu initialized");
                let cap = gpu
                    .widget_pipelines
                    .contains_key("tile-chrome")
                    .then(|| {
                        gpu_scene::tile_corner_cap_instance_px(
                            frame_left_px,
                            frame_top_px,
                            frame_width_px,
                            frame_height_px,
                            tile.border_radius_px * ui_px_scale,
                            border_inset_px,
                            theme::BG(),
                            tile_bg,
                            vp_w,
                            vp_h,
                        )
                    })
                    .flatten();
                if let Some(instance) = cap {
                    Self::plan_widget_instances(
                        &mut plan,
                        tile_scissor,
                        "tile-chrome",
                        std::slice::from_ref(&instance),
                    );
                }
            }

            // ── Thin pixel borders (on top of content) ───────────────────────
            if has_multiple_tiles && tile.show_border {
                let border_color = if tile.is_active {
                    theme::BORDER_ACTIVE()
                } else {
                    theme::BORDER_INACTIVE()
                };
                let gpu = self.gpu.as_ref().expect("gpu initialized");
                let chrome = gpu
                    .widget_pipelines
                    .contains_key("tile-chrome")
                    .then(|| {
                        gpu_scene::tile_chrome_instance_px(
                            frame_left_px,
                            frame_top_px,
                            frame_width_px,
                            frame_height_px,
                            tile.border_radius_px * ui_px_scale,
                            tile.border_width_px * ui_px_scale,
                            Color::rgba(0.0, 0.0, 0.0, 0.0),
                            border_color,
                            vp_w,
                            vp_h,
                        )
                    })
                    .flatten();
                if let Some(mut instance) = chrome {
                    gpu_scene::set_tile_border_rim(&mut instance, tile.is_active);
                    Self::plan_widget_instances(
                        &mut plan,
                        tile_scissor,
                        "tile-chrome",
                        std::slice::from_ref(&instance),
                    );
                } else {
                    let mut bverts = Vec::new();
                    gpu_scene::push_rounded_rect_border_px(
                        &mut bverts,
                        frame_left_px,
                        frame_top_px,
                        frame_width_px,
                        frame_height_px,
                        tile.border_width_px * ui_px_scale,
                        tile.border_radius_px * ui_px_scale,
                        border_color,
                        vp_w,
                        vp_h,
                    );
                    Self::plan_vertices(
                        &mut plan,
                        tile_scissor,
                        PipelineRef::Text { zoomed: false },
                        &bverts,
                    );
                }
            }

            // ── A docked band rounds to its host's corners ───────────────────
            // The band draws after its host, over the host's corner caps and
            // border: repaint both, clipped to the band.
            let has_chrome_pipeline =
                self.gpu.as_ref().expect("gpu initialized").widget_pipelines.contains_key("tile-chrome");
            if let (Some(host), true) = (tile.host_chrome.as_ref(), has_chrome_pipeline) {
                let host_left_px = host.body_rect.col * cell_w;
                let host_top_px = host.body_rect.row * cell_h;
                let host_width_px = host.body_rect.width * cell_w;
                let host_height_px = host.body_rect.height * cell_h;
                let host_radius_px = host.border_radius_px * ui_px_scale;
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
                if let Some(cap) = gpu_scene::tile_corner_cap_instance_px(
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
                    Self::plan_widget_instances(
                        &mut plan,
                        tile_scissor,
                        "tile-chrome",
                        std::slice::from_ref(&cap),
                    );
                    if has_multiple_tiles && host.show_border {
                        let border_color = if host.is_active {
                            theme::BORDER_ACTIVE()
                        } else {
                            theme::BORDER_INACTIVE()
                        };
                        if let Some(mut border) = gpu_scene::tile_chrome_instance_px(
                            host_left_px,
                            host_top_px,
                            host_width_px,
                            host_height_px,
                            host_radius_px,
                            host.border_width_px * ui_px_scale,
                            Color::rgba(0.0, 0.0, 0.0, 0.0),
                            border_color,
                            vp_w,
                            vp_h,
                        ) {
                            gpu_scene::set_tile_border_rim(&mut border, host.is_active);
                            Self::plan_widget_instances(
                                &mut plan,
                                tile_scissor,
                                "tile-chrome",
                                std::slice::from_ref(&border),
                            );
                        }
                    }
                }
            }
        }

        // ── Tile tabs ────────────────────────────────────────────────────────
            let mut tab_overlays = Vec::new();
        let mut tab_instances = Vec::new();
        let mut tab_icon_glyphs = Vec::new();
        let mut tab_text_prims = Vec::new();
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
            gpu_scene::push_tile_tab_instance_cells(
                &mut tab_instances,
                group_left,
                group_visual_top,
                group_width,
                group_visual_height,
                group_bg,
                Color::rgba(0.0, 0.0, 0.0, 0.0),
                gpu_scene::TILE_TAB_TROUGH_LIGHT,
                gpu_scene::TILE_TAB_TROUGH_SHADOW,
                0.0,
                0.95,
                cell_w,
                cell_h,
                vp_w,
                vp_h,
            );
            }
            gpu_scene::push_tile_tab_overlays(
                &mut tab_overlays,
                strip_tabs,
                widget_render::WidgetViewport::window(
                    cell_w,
                    cell_h,
                    vp_w,
                    vp_h,
                    render_time_seconds,
                ),
            );
            for tab in strip_tabs {
                if tab.selected {
                    // The gap between the selected pill and the track around it.
                        let selected_inset_px = crate::ui::gpu_scene::tile_tab_selected_inset_px(cell_h);
                    let selected_x = tab.rect.col + selected_inset_px / cell_w.max(1.0);
                    let selected_y = group_visual_top + selected_inset_px / cell_h.max(1.0);
                    let selected_w =
                        (tab.rect.width - selected_inset_px * 2.0 / cell_w.max(1.0)).max(0.1);
                    let selected_h =
                        (group_visual_height - selected_inset_px * 2.0 / cell_h.max(1.0)).max(0.1);
                    gpu_scene::push_tile_tab_instance_cells(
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
                if let Some(glyph) = gpu_scene::push_tile_tab_icon(
                        &mut tab_instances,
                        tab.icon.as_deref(),
                        tab.icon_fill,
                        None,
                        tab.icon_slot,
                        strip_tile_id,
                        tab.index,
                        widget_render::WidgetViewport::window(
                            cell_w,
                            cell_h,
                            vp_w,
                            vp_h,
                            render_time_seconds,
                        ),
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
        if let Some(preview) = tiled.tile_drop_preview
            && self.gpu.as_ref().is_some_and(|gpu| gpu.widget_pipelines.contains_key("tile-tab"))
        {
            let mut preview_instances = Vec::new();
            gpu_scene::push_tile_drop_preview(
                &mut preview_instances,
                preview,
                WidgetViewport::window(cell_w, cell_h, vp_w, vp_h, 0.0),
            );
            Self::plan_widget_instances(&mut plan, full_scissor, "tile-tab", &preview_instances);
        }
        {
            let gpu = self.gpu.as_ref().expect("gpu initialized");
            let tab_pipeline_key = if gpu.widget_pipelines.contains_key("tile-tab") {
                Some("tile-tab")
            } else if gpu.widget_pipelines.contains_key("box") {
                Some("box")
            } else {
                None
            };
            if let Some(key) = tab_pipeline_key {
                Self::plan_widget_instances(&mut plan, full_scissor, key, &tab_instances);
            }
            for (widget, glyph) in &tab_icon_glyphs {
                if gpu.widget_pipelines.contains_key(*widget) {
                    Self::plan_widget_instances(
                        &mut plan,
                        full_scissor,
                        widget,
                        std::slice::from_ref(glyph),
                    );
                }
            }
        }
        if let Some(prop_atlas) = self.prop_atlas.as_mut() {
            let prop_verts = gpu_scene::build_proportional_text_quads(
                &tab_text_prims,
                &mut prop_atlas.atlas,
                &mut self.prop_text_layout_cache,
                cell_w,
                cell_h,
                vp_w,
                vp_h,
            );
            Self::plan_vertices(&mut plan, full_scissor, PipelineRef::Prop, &prop_verts);
        }
        // Separators go over the tab text.
        if !tab_overlays.is_empty()
            && self.gpu.as_ref().is_some_and(|gpu| gpu.widget_pipelines.contains_key("tile-tab"))
        {
            Self::plan_widget_instances(&mut plan, full_scissor, "tile-tab", &tab_overlays);
        }

        // ── Global patch cables (no tile scissor) ────────────────────────────
        if !mod_patch_ports.is_empty() {
            let cursor_px = (self.cursor_pos.0 * cell_w, self.cursor_pos.1 * cell_h);
            let cables =
                gpu_scene::build_mod_patch_cables(&mod_patch_ports, vp_w, vp_h, cursor_px);
            let highlight =
                gpu_scene::build_mod_patch_drag_highlight(&mod_patch_ports, cursor_px, vp_w, vp_h);
            Self::plan_patch_cables(&mut plan, &cables);
            if let Some((highlight_verts, highlight_clip)) = highlight
                && !highlight_verts.is_empty()
            {
                Self::plan_vertices(
                    &mut plan,
                    highlight_clip,
                    PipelineRef::Text { zoomed: false },
                    &highlight_verts,
                );
            }
        }

        if let Some(palette) = &tiled.palette {
            global_overlay_prims.extend(widget_render::command_palette::primitives(
                palette,
                widget_render::WidgetViewport::window(cell_w, cell_h, vp_w, vp_h, render_time_seconds),
            ));
        } else {
            // Closed: nothing on screen for pointer input to hit.
            widget_render::command_palette::clear_hit_map();
        }

        // ── Global overlay pass (dropdown menus, etc.) ───────────────────────
        if !global_overlay_prims.is_empty() {
            let overlay_prims = std::mem::take(&mut global_overlay_prims);
            let segments = gpu_scene::split_prim_segment_ranges(
                &overlay_prims,
                full_scissor,
                cell_w,
                cell_h,
            );
            for (seg_scissor, seg_range) in &segments {
                self.plan_dynamic_segment(
                    &mut plan,
                    *seg_scissor,
                    &overlay_prims[seg_range.clone()],
                    cell_w,
                    cell_h,
                    vp_w,
                    vp_h,
                    &mut image_load_budget,
                    render_time_seconds,
                );
            }
        }

        // ── Deferred inspect highlight (modal-hosted hover) ──────────────────
        if let Some((overlay_x, overlay_y, overlay_w, overlay_h, fill, border)) =
            deferred_inspect_overlay
        {
            let mut inspect_verts = Vec::new();
            gpu_scene::push_rect_px(
                &mut inspect_verts,
                overlay_x,
                overlay_y,
                overlay_w,
                overlay_h,
                fill,
                vp_w,
                vp_h,
            );
            gpu_scene::push_rounded_rect_border_px(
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
            Self::plan_vertices(
                &mut plan,
                full_scissor,
                PipelineRef::Text { zoomed: false },
                &inspect_verts,
            );
        }

        // ── Completion popup (on top of everything) ──────────────────────────
        if let Some(comp) = &tiled.completion
            && let Some(tile) = tiled.tiles.iter().find(|t| t.is_active)
        {
            let col_off = tile.body_rect.col.round() as usize;
            let row_off = tile.body_rect.row.round() as usize;
            let sel_bg = theme::COMP_SELECTED_BG();
            let pop_cell_w = (cell_w
                * comp.text_cell_width_scale.max(0.001)
                * AUTOCOMPLETE_TEXT_CELL_SCALE)
                .max(1.0);
            let pop_cell_h = (cell_h
                * comp.text_cell_height_scale.max(0.001)
                * AUTOCOMPLETE_TEXT_CELL_SCALE)
                .max(1.0);
            let anchor_x_px =
                (col_off as f32 + comp.anchor.1 as f32 * comp.text_cell_width_scale) * cell_w;
            let anchor_top_px =
                (row_off as f32 + comp.anchor.0 as f32 * comp.text_cell_height_scale) * cell_h;
            let anchor_bottom_px = anchor_top_px + cell_h * comp.text_cell_height_scale.max(0.001);
            let popup_col = (anchor_x_px / pop_cell_w).floor().max(0.0) as usize;
            let anchor_row = (anchor_top_px / pop_cell_h).floor().max(0.0) as usize;
            let popup_row = ((anchor_bottom_px + AUTOCOMPLETE_ANCHOR_GAP_PX * ui_px_scale)
                / pop_cell_h)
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
            let panel_columns =
                completion_panel_columns(popup_col, total_cols, label_w, comp.doc.is_some());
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
                .map(|(_, body)| gpu_scene::wrap_completion_doc_lines(body, doc_text_w));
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
            gpu_scene::push_rounded_instance_cells(
                &mut rounded,
                popup_col as f32,
                panel_row as f32,
                pane_w as f32,
                panel_h as f32,
                panel_bg,
                AUTOCOMPLETE_PANEL_CORNER_RADIUS_PX * ui_px_scale,
                pop_cell_w,
                pop_cell_h,
                vp_w,
                vp_h,
            );
            if show_doc {
                gpu_scene::push_rounded_instance_cells(
                    &mut rounded,
                    doc_col as f32,
                    panel_row as f32,
                    pane_w as f32,
                    panel_h as f32,
                    doc_bg,
                    AUTOCOMPLETE_PANEL_CORNER_RADIUS_PX * ui_px_scale,
                    pop_cell_w,
                    pop_cell_h,
                    vp_w,
                    vp_h,
                );
            }
            {
                let gpu = self.gpu.as_ref().expect("gpu initialized");
                if gpu.widget_pipelines.contains_key("dropdown") {
                    Self::plan_widget_instances(
                        &mut plan,
                        full_scissor,
                        "dropdown",
                        &rounded,
                    );
                }
            }
            gpu_scene::push_rounded_rect_border_px(
                &mut popup_verts,
                popup_col as f32 * pop_cell_w,
                panel_row as f32 * pop_cell_h,
                pane_w as f32 * pop_cell_w,
                panel_h as f32 * pop_cell_h,
                AUTOCOMPLETE_PANEL_BORDER_WIDTH_PX,
                AUTOCOMPLETE_PANEL_CORNER_RADIUS_PX * ui_px_scale,
                panel_border,
                vp_w,
                vp_h,
            );
            if show_doc {
                gpu_scene::push_rounded_rect_border_px(
                    &mut popup_verts,
                    doc_col as f32 * pop_cell_w,
                    panel_row as f32 * pop_cell_h,
                    pane_w as f32 * pop_cell_w,
                    panel_h as f32 * pop_cell_h,
                    AUTOCOMPLETE_PANEL_BORDER_WIDTH_PX,
                    AUTOCOMPLETE_PANEL_CORNER_RADIUS_PX * ui_px_scale,
                    doc_border,
                    vp_w,
                    vp_h,
                );
            }
            if let Some(atlas) = self.atlas.as_mut() {
                for (i, entry) in comp.entries.iter().enumerate() {
                    let row = panel_row + list_pad_top + i * row_step;
                    if row >= panel_row + panel_h {
                        break;
                    }
                    if entry.selected {
                        let mut selected = Vec::new();
                        gpu_scene::push_rounded_instance_cells(
                            &mut selected,
                            popup_col as f32 + 1.0,
                            row as f32 - 0.15,
                            pane_w.saturating_sub(2) as f32,
                            1.18,
                            sel_bg,
                            AUTOCOMPLETE_ROW_CORNER_RADIUS_PX * ui_px_scale,
                            pop_cell_w,
                            pop_cell_h,
                            vp_w,
                            vp_h,
                        );
                        let gpu = self.gpu.as_ref().expect("gpu initialized");
                        if gpu.widget_pipelines.contains_key("dropdown") {
                            Self::plan_widget_instances(
                                &mut plan,
                                full_scissor,
                                "dropdown",
                                &selected,
                            );
                        }
                    }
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
                    gpu_scene::push_text_cells(
                        &mut popup_verts,
                        &mut atlas.atlas,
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
                            gpu_scene::push_text_cells(
                                &mut popup_verts,
                                &mut atlas.atlas,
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
                if show_doc && let Some((title, _)) = &comp.doc {
                    let title_fg = to_rgba(theme::COMP_DOC_TITLE_FG());
                    let doc_fg = to_rgba(theme::COMP_DOC_FG());
                    let doc_bg_rgba = to_rgba(doc_bg);
                    gpu_scene::push_text_cells(
                        &mut popup_verts,
                        &mut atlas.atlas,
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
                    gpu_scene::push_rect_px(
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
                            gpu_scene::push_text_cells(
                                &mut popup_verts,
                                &mut atlas.atlas,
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
                        gpu_scene::push_text_cells(
                            &mut popup_verts,
                            &mut atlas.atlas,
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
            Self::plan_vertices(
                &mut plan,
                full_scissor,
                PipelineRef::Text { zoomed: false },
                &popup_verts,
            );
        }

        // ── Toast (bottom-right, above everything) ───────────────────────────
        if let Some(toast) = &tiled.toast
            && let Some(place) = toast_placement(
                toast,
                (vp_w / cell_w).floor().max(1.0) as usize,
                (vp_h / cell_h).floor().max(1.0) as usize,
            )
        {
            let (bg, border, accent) = toast_colors(toast.kind);
            let mut rounded = Vec::new();
            for shape in toast_shadow_shapes(&place, cell_w, cell_h, ui_px_scale) {
                gpu_scene::push_rounded_instance_cells(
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
            gpu_scene::push_rounded_instance_cells(
                &mut rounded,
                place.panel_col,
                place.panel_row,
                place.panel_cols,
                place.panel_rows,
                bg,
                TOAST_CORNER_RADIUS_PX * ui_px_scale,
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
                gpu_scene::push_rounded_instance_cells(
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
            {
                let gpu = self.gpu.as_ref().expect("gpu initialized");
                if gpu.widget_pipelines.contains_key("dropdown") {
                    Self::plan_widget_instances(
                        &mut plan,
                        full_scissor,
                        "dropdown",
                        &rounded,
                    );
                }
            }
            let mut toast_verts = Vec::new();
            gpu_scene::push_rounded_rect_border_px(
                &mut toast_verts,
                place.panel_col * cell_w,
                place.panel_row * cell_h,
                place.panel_cols * cell_w,
                place.panel_rows * cell_h,
                TOAST_BORDER_WIDTH_PX,
                TOAST_CORNER_RADIUS_PX * ui_px_scale,
                border,
                vp_w,
                vp_h,
            );
            if let Some(atlas) = self.atlas.as_mut() {
                let mut icon = [0u8; 4];
                gpu_scene::push_text_cells(
                    &mut toast_verts,
                    &mut atlas.atlas,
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
                gpu_scene::push_text_cells(
                    &mut toast_verts,
                    &mut atlas.atlas,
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
                    gpu_scene::push_text_cells(
                        &mut toast_verts,
                        &mut atlas.atlas,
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
                    gpu_scene::push_text_cells(
                        &mut toast_verts,
                        &mut atlas.atlas,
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
            }
            Self::plan_vertices(
                &mut plan,
                full_scissor,
                PipelineRef::Text { zoomed: false },
                &toast_verts,
            );
        }

        // ── Encode ───────────────────────────────────────────────────────────
        // Every glyph the plan phase rasterized is in the CPU bitmaps now;
        // upload dirty atlases before sampling them.
        {
            let gpu = self.gpu.as_ref().expect("gpu initialized");
            if let Some(atlas) = self.atlas.as_mut() {
                atlas.sync_texture(&gpu.queue);
            }
            if let Some(atlas) = self.text_atlas.as_mut() {
                atlas.sync_texture(&gpu.queue);
            }
            if let Some(atlas) = self.prop_atlas.as_mut() {
                atlas.sync_texture(&gpu.queue);
            }
        }

        sample.plan = plan_start.elapsed();
        sample.draw_commands = plan.len() as u64;
        // Pack every command's geometry into the shared frame buffer. Offsets
        // stay 4-byte aligned (wgpu's copy and vertex-offset alignment).
        let bytes = &mut self.frame_geometry_bytes;
        bytes.clear();
        for cmd in &mut plan {
            let start = bytes.len() as u64;
            bytes.extend_from_slice(&cmd.geometry);
            cmd.range = start..bytes.len() as u64;
            bytes.resize(bytes.len().next_multiple_of(wgpu::COPY_BUFFER_ALIGNMENT as usize), 0);
        }
        sample.buffer_bytes = bytes.len();
        sample.buffers_created = 0;
        // The frame's primitives are built: their array states are packed.
        self.gpu.as_mut().expect("gpu initialized").sync_sdf_arrays();
        let gpu = self.gpu.as_ref().expect("gpu initialized");
        if !bytes.is_empty() {
            let needed = bytes.len() as u64;
            if self.frame_geometry.as_ref().is_none_or(|buffer| buffer.size() < needed) {
                // The reported stat is the number of buffers created, so a
                // regrowth shows up in it; steady state is zero.
                sample.buffers_created = 1;
                self.frame_geometry = Some(gpu.device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("eseqlisp frame geometry"),
                    size: needed.next_power_of_two().max(64 * 1024),
                    usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                }));
            }
            let buffer = self.frame_geometry.as_ref().expect("frame geometry buffer");
            gpu.queue.write_buffer(buffer, 0, bytes);
        }
        // Under `Fifo` this call blocks until a swapchain image frees up. It is
        // measured on its own so present backpressure is never mistaken for CPU
        // frame cost.
        let acquire_start = Instant::now();
        let frame = match gpu.surface.get_current_texture() {
            Ok(frame) => frame,
            Err(wgpu::SurfaceError::Timeout) => return Ok(TiledRenderStatus::NotPresented),
            Err(wgpu::SurfaceError::Lost | wgpu::SurfaceError::Outdated) => {
                gpu.surface.configure(&gpu.device, &gpu.config);
                return Ok(TiledRenderStatus::NotPresented);
            }
            Err(_) => return Err(BackendError::MetalError),
        };
        sample.acquire = acquire_start.elapsed();
        let encode_start = Instant::now();
        let view = frame.texture.create_view(&Default::default());
        let mut encoder = gpu
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("eseqlisp tiled frame"),
            });
        {
            let bg = theme::BG();
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("eseqlisp tiled pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: bg.r as f64,
                            g: bg.g as f64,
                            b: bg.b as f64,
                            a: 1.0,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            let atlas_group = self.atlas.as_ref().map(|a| &a.bind_group);
            let text_atlas_group = self.text_atlas.as_ref().map(|a| &a.bind_group);
            let prop_atlas_group = self.prop_atlas.as_ref().map(|a| &a.bind_group);
            for cmd in &plan {
                // wgpu validates the scissor against the surface; clamp the
                // cell-derived rects the way Metal implicitly did.
                let clamped = cmd.scissor.intersect(ScissorRect::full(
                    gpu.config.width,
                    gpu.config.height,
                ));
                if clamped.width == 0 || clamped.height == 0 {
                    continue;
                }
                match &cmd.pipeline {
                    PipelineRef::Text { zoomed } => {
                        let group = if *zoomed {
                            text_atlas_group.or(atlas_group)
                        } else {
                            atlas_group
                        };
                        let Some(group) = group else { continue };
                        pass.set_pipeline(&gpu.text_pipeline);
                        pass.set_bind_group(0, group, &[]);
                    }
                    PipelineRef::Prop => {
                        let Some(group) = prop_atlas_group else { continue };
                        pass.set_pipeline(&gpu.prop_pipeline);
                        pass.set_bind_group(0, group, &[]);
                    }
                    PipelineRef::Cable => {
                        pass.set_pipeline(&gpu.cable_pipeline);
                    }
                    PipelineRef::Widget(name) => {
                        let Some(pipeline) = gpu.widget_pipelines.get(name) else {
                            continue;
                        };
                        pass.set_pipeline(pipeline);
                        if gpu.array_widgets.contains(name) {
                            let Some((_, _, group)) = &gpu.sdf_arrays else { continue };
                            pass.set_bind_group(0, group, &[]);
                        }
                    }
                    PipelineRef::Image(path) => {
                        let Some(resource) = self.image_textures.get(path) else {
                            continue;
                        };
                        pass.set_pipeline(&gpu.image_pipeline);
                        pass.set_bind_group(0, &resource.bind_group, &[]);
                    }
                    PipelineRef::OffscreenSurface(key) => {
                        let Some(resource) = self.surface_textures.get(key) else {
                            continue;
                        };
                        pass.set_pipeline(&gpu.image_pipeline);
                        pass.set_bind_group(0, &resource.bind_group, &[]);
                    }
                    PipelineRef::Waveform(key) => {
                        let Some(resource) = self.waveform_buffers.get(key) else {
                            continue;
                        };
                        pass.set_pipeline(&gpu.waveform_pipeline);
                        pass.set_bind_group(0, &resource.bind_group, &[]);
                    }
                    PipelineRef::Wavetable(key) => {
                        let Some(resource) = self.wavetable_buffers.get(key) else {
                            continue;
                        };
                        pass.set_pipeline(&gpu.wavetable_pipeline);
                        pass.set_bind_group(0, &resource.bind_group, &[]);
                    }
                    PipelineRef::SpectrogramWaterfall(key) => {
                        let Some(resource) = self.live_spectrogram_buffers.get(key) else {
                            continue;
                        };
                        pass.set_pipeline(&gpu.spectrogram_pipelines.waterfall);
                        pass.set_bind_group(0, &resource.bind_group, &[]);
                    }
                    PipelineRef::SpectrogramEq(key) => {
                        let Some(resource) = self.live_spectrogram_buffers.get(key) else {
                            continue;
                        };
                        pass.set_pipeline(&gpu.spectrogram_pipelines.eq);
                        pass.set_bind_group(0, &resource.bind_group, &[]);
                    }
                }
                pass.set_scissor_rect(clamped.x, clamped.y, clamped.width, clamped.height);
                if cmd.range.is_empty() {
                    continue;
                }
                let geometry = self.frame_geometry.as_ref().expect("frame geometry buffer");
                pass.set_vertex_buffer(0, geometry.slice(cmd.range.clone()));
                match cmd.kind {
                    DrawKind::Vertices(count) => pass.draw(0..count, 0..1),
                    DrawKind::Instanced(count) => pass.draw(0..6, 0..count),
                }
            }
        }
        gpu.queue.submit(Some(encoder.finish()));
        frame.present();
        self.evict_surface_textures_if_over_budget();
        sample.encode = encode_start.elapsed();
        self.frame_stats.end_frame(sample);
        Ok(TiledRenderStatus::Presented)
    }
}

fn scale_wgpu_offscreen_primitive(
    prim: widget_render::GpuPrimitive,
    px_scale: f32,
    current_key: &crate::ui::offscreen_surface::SurfaceKey,
) -> Option<widget_render::GpuPrimitive> {
    match prim {
        widget_render::GpuPrimitive::ZLayer { z_index, primitive } => {
            let inner = scale_wgpu_offscreen_primitive(*primitive, px_scale, current_key)?;
            Some(widget_render::GpuPrimitive::ZLayer {
                z_index,
                primitive: Box::new(inner),
            })
        }
        widget_render::GpuPrimitive::ProportionalText(mut run) => {
            run.scale = (run.scale * px_scale).max(0.01);
            Some(widget_render::GpuPrimitive::ProportionalText(run))
        }
        widget_render::GpuPrimitive::Image(mut image) => {
            if let widget_render::GpuImageSource::OffscreenSurface(ref key) = image.source
                && key == current_key
            {
                return None;
            }
            image.radius_px *= px_scale;
            Some(widget_render::GpuPrimitive::Image(image))
        }
        widget_render::GpuPrimitive::PatchCable(mut cable) => {
            cable.radius_px = (cable.radius_px * px_scale).max(0.5);
            Some(widget_render::GpuPrimitive::PatchCable(cable))
        }
        other => Some(other),
    }
}

impl Drop for WgpuAppBackend {
    fn drop(&mut self) {
        self.release_platform_resources();
    }
}

#[cfg(target_os = "linux")]
fn create_event_loop() -> Result<EventLoop<()>, winit::error::EventLoopError> {
    let mut builder = winit::event_loop::EventLoopBuilder::new();

    // Production deliberately leaves backend selection to winit: a Wayland
    // session must get a native Wayland surface so fractional-scale events are
    // authoritative, while an actual X11 session naturally selects X11. Winit
    // 0.29 does not support file drops on Wayland; forcing the whole app onto
    // XWayland to obtain XDND breaks that scale contract and is not acceptable.
    //
    // Test binaries create event loops off the main thread, so explicitly pick
    // the available backend there and opt only the test loop into that mode.
    #[cfg(test)]
    if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        use winit::platform::wayland::EventLoopBuilderExtWayland;
        builder.with_wayland().with_any_thread(true);
    } else {
        use winit::platform::x11::EventLoopBuilderExtX11;
        builder.with_x11().with_any_thread(true);
    }

    builder.build()
}

#[cfg(not(target_os = "linux"))]
fn create_event_loop() -> Result<EventLoop<()>, winit::error::EventLoopError> {
    EventLoop::new()
}

impl WgpuAppBackend {
    pub fn presentation_window_state(&self) -> Option<crate::ui::presentation_timing::WindowPresentationState> {
        self.window.as_ref().map(|window| {
            let size = window.inner_size();
            crate::ui::presentation_timing::WindowPresentationState {
                physical_size: [size.width, size.height], focused: window.has_focus(),
                visible: window.is_visible(), occluded: self.window_occluded,
            }
        })
    }

    /// Handle another thread can use to interrupt a blocked poll.
    pub fn event_loop_waker(&self) -> Option<crate::ui::backend::EventLoopWaker> {
        self.event_loop
            .as_ref()
            .map(|event_loop| crate::ui::backend::EventLoopWaker::new(event_loop.create_proxy()))
    }

    /// Signature parity with `MetalBackend::poll_backend_event_with_redraw`.
    /// The live-resize modal-loop stall is macOS-specific; here the callback
    /// is unused and this is a plain poll.
    pub fn poll_backend_event_with_redraw(
        &mut self,
        timeout: Duration,
        _redraw: &mut dyn FnMut(&mut Self),
    ) -> Option<BackendEvent> {
        self.poll_backend_event(timeout)
    }
}

impl Backend for WgpuAppBackend {
    fn initialize(&mut self) -> Result<(), BackendError> {
        // ── Window ───────────────────────────────────────────────────────────
        let event_loop = create_event_loop().map_err(|_| BackendError::MetalError)?;
        let window = winit::window::WindowBuilder::new()
            .with_title("eseq")
            .with_inner_size(self.initial_window_size)
            .with_visible(self.initial_window_visible)
            .build(&event_loop)
            .map_err(|_| BackendError::MetalError)?;
        let window = Arc::new(window);
        let phys = window.inner_size();

        // ── Device / surface ─────────────────────────────────────────────────
        let instance = wgpu::Instance::default();
        let surface = instance
            .create_surface(window.clone())
            .map_err(|_| BackendError::MetalError)?;
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            compatible_surface: Some(&surface),
            force_fallback_adapter: false,
        }))
        .ok_or(BackendError::MetalError)?;
        // Report and assert the selection before any device work: a silent
        // fallback to OpenGL or a software rasterizer renders correct pixels at
        // a completely different cost, so it must not be discovered later from
        // a performance number.
        if !self.reported_adapter {
            self.reported_adapter = true;
            let policy = gpu_adapter::AdapterPolicy::from_env();
            if let Err(message) = gpu_adapter::report_and_check(&adapter.get_info(), &policy) {
                eprintln!("{message}");
                return Err(BackendError::MetalError);
            }
        }
        // `downlevel_defaults` caps textures at 2048px, smaller than a
        // fullscreened window on a HiDPI display; take the adapter's real
        // resolution limits so the swapchain can match the window.
        let (device, queue) = pollster::block_on(adapter.request_device(
            &wgpu::DeviceDescriptor {
                label: Some("eseq wgpu device"),
                required_features: wgpu::Features::empty(),
                required_limits: wgpu::Limits::downlevel_defaults()
                    .using_resolution(adapter.limits()),
                memory_hints: wgpu::MemoryHints::Performance,
            },
            None,
        ))
        .map_err(|_| BackendError::MetalError)?;

        let capabilities = surface.get_capabilities(&adapter);
        // Prefer a non-sRGB format so authored colors match Metal's
        // BGRA8Unorm drawable — see `wgpu_backend::preferred_surface_format`.
        let format = wgpu_backend::preferred_surface_format(&capabilities.formats)
            .ok_or(BackendError::MetalError)?;
        if format.is_srgb() {
            eprintln!(
                "eseq: surface offers only sRGB formats ({format:?}); colors will render lighter than the Metal backend"
            );
        }
        let alpha_mode = capabilities
            .alpha_modes
            .iter()
            .copied()
            .find(|mode| *mode == wgpu::CompositeAlphaMode::Opaque)
            .unwrap_or(capabilities.alpha_modes[0]);
        let max_dim = device.limits().max_texture_dimension_2d.max(1);
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            width: phys.width.clamp(1, max_dim),
            height: phys.height.clamp(1, max_dim),
            present_mode: wgpu::PresentMode::Fifo,
            desired_maximum_frame_latency: 2,
            alpha_mode,
            view_formats: vec![],
        };
        surface.configure(&device, &config);

        // ── Pipelines ────────────────────────────────────────────────────────
        let atlas_layout = pipelines::texture_bind_group_layout(&device, "eseq atlas");
        let storage1_layout = pipelines::storage_bind_group_layout(&device, "eseq data", 1);
        let storage2_layout = pipelines::storage_bind_group_layout(&device, "eseq data2", 2);
        let (text_pipeline, prop_pipeline) =
            pipelines::text_pipelines(&device, &atlas_layout, format);
        let image_pipeline = pipelines::image_pipeline(&device, &atlas_layout, format);
        let cable_pipeline = pipelines::patch_cable_pipeline(&device, format);
        let waveform_pipeline = pipelines::waveform_pipeline(&device, &storage1_layout, format);
        let wavetable_pipeline = pipelines::wavetable_pipeline(&device, &storage1_layout, format);
        let spectrogram_pipelines =
            pipelines::live_spectrogram_pipelines(&device, &storage2_layout, format);

        let sampler = |filter: wgpu::FilterMode, label: &str| {
            device.create_sampler(&wgpu::SamplerDescriptor {
                label: Some(label),
                address_mode_u: wgpu::AddressMode::ClampToEdge,
                address_mode_v: wgpu::AddressMode::ClampToEdge,
                address_mode_w: wgpu::AddressMode::ClampToEdge,
                mag_filter: filter,
                min_filter: filter,
                mipmap_filter: wgpu::FilterMode::Nearest,
                ..Default::default()
            })
        };
        let nearest_sampler = sampler(wgpu::FilterMode::Nearest, "eseq nearest sampler");
        let linear_sampler = sampler(wgpu::FilterMode::Linear, "eseq linear sampler");

        let mut gpu = GpuState {
            surface,
            device,
            queue,
            config,
            text_pipeline,
            prop_pipeline,
            image_pipeline,
            cable_pipeline,
            waveform_pipeline,
            wavetable_pipeline,
            spectrogram_pipelines,
            widget_pipelines: HashMap::new(),
            array_widgets: HashSet::new(),
            sdf_arrays: None,
            sdf_arrays_uploaded: 0,
            atlas_layout,
            storage1_layout,
            storage2_layout,
            nearest_sampler,
            linear_sampler,
        };

        // Built-in widget fragment shaders (ported WGSL bodies).
        for (widget_type, vertex_src, fragment_src) in
            widget_render::widget_shader_sources(widget_render::ShaderBackend::Wgsl)
        {
            if let Some(pipeline) =
                gpu.compile_widget_pipeline(widget_type, vertex_src, fragment_src)
            {
                gpu.widget_pipelines.insert(widget_type.to_string(), pipeline);
            }
        }
        // The shared button surface doubles as the number-picker fill, exactly
        // as the Metal backend compiles shaders/button_surface.metal for both.
        for widget_type in ["button", "number-picker"] {
            if gpu.widget_pipelines.contains_key(widget_type) {
                continue;
            }
            if let Some(pipeline) = gpu.compile_widget_pipeline(
                widget_type,
                None,
                wgsl_shaders::BUTTON_SURFACE_WGSL,
            ) {
                gpu.widget_pipelines.insert(widget_type.to_string(), pipeline);
            }
        }

        // ── Glyph atlases ────────────────────────────────────────────────────
        // On Wayland this is 1.0 until the surface maps to an output; the
        // real factor arrives as ScaleFactorChanged and is applied by
        // `apply_scale_factor`.
        let scale = window.scale_factor();
        self.window_scale_factor = scale;
        let effective_scale = self.effective_scale();
        self.atlas_scale_factor = effective_scale;
        self.prop_text_scale_bits
            .store(effective_scale.to_bits(), Ordering::Relaxed);
        widget_render::set_ui_scale_factor(effective_scale as f32);
        let atlas = WgpuGlyphAtlas::new(
            &gpu.device,
            &gpu.atlas_layout,
            &gpu.nearest_sampler,
            MONOSPACE_FONT_NAME,
            self.monospace_font_size_pt * effective_scale,
        );
        let text_zoom = if self.text_atlas_zoom.is_finite() && self.text_atlas_zoom > 0.0 {
            self.text_atlas_zoom
        } else {
            1.0
        };
        let text_atlas = WgpuGlyphAtlas::new(
            &gpu.device,
            &gpu.atlas_layout,
            &gpu.nearest_sampler,
            MONOSPACE_FONT_NAME,
            self.monospace_font_size_pt * text_zoom as f64 * effective_scale,
        );
        let prop_atlas = WgpuPropGlyphAtlas::new(
            &gpu.device,
            &gpu.atlas_layout,
            &gpu.linear_sampler,
            effective_scale,
        );

        self.atlas = atlas;
        self.text_atlas = text_atlas;
        self.text_atlas_zoom = text_zoom;
        self.prop_atlas = prop_atlas;
        self.prop_text_layout_cache = PropTextLayoutCache::new();
        self.gpu = Some(gpu);
        self.event_loop = Some(event_loop);
        self.window = Some(window);
        self.sync_window_theme();
        // User-content SDF widget shaders registered before the window came up
        // (the editor and its UI load first) compile now.
        self.compile_pending_sdf_pipelines();
        Ok(())
    }

    fn teardown(&mut self) -> Result<(), BackendError> {
        self.release_platform_resources();
        Ok(())
    }

    fn viewport_size(&self) -> (usize, usize) {
        let Some(window) = &self.window else {
            return (80, 24);
        };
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
        if std::mem::take(&mut self.close_requested) {
            return Some(BackendEvent::Quit);
        }
        if let Some((paths, position)) = self.pending_file_drops.pop_front() {
            return Some(BackendEvent::FileDrop(paths, position));
        }
        let terminal_event = self.poll_event(timeout);
        if std::mem::take(&mut self.close_requested) {
            Some(BackendEvent::Quit)
        } else {
            terminal_event.map(BackendEvent::Terminal)
        }
    }

    fn poll_event(&mut self, timeout: Duration) -> Option<Event> {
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
        let Some(event_loop) = &mut self.event_loop else {
            return None;
        };
        let pending = &mut self.pending;
        let pending_drag = &mut self.pending_drag;
        let pending_move = &mut self.pending_move;
        let pending_magnify = &mut self.pending_magnify;
        let pending_scroll = &mut self.pending_scroll;
        let scroll_phase_ended = &mut self.scroll_phase_ended;
        let pending_resize = &mut self.pending_resize;
        let pending_scale_factor = &mut self.pending_scale_factor;
        let close_requested = &mut self.close_requested;
        let window_occluded = &mut self.window_occluded;
        let suppress_scroll_until = &mut self.suppress_scroll_until;
        let modifiers = &mut self.modifiers;
        let pressed_mouse_button = &mut self.pressed_mouse_button;
        let cursor_cell = &mut self.cursor_cell;
        let cursor_pos = &mut self.cursor_pos;
        let cursor_physical = &mut self.cursor_physical;
        let cursor_outside_window = &mut self.cursor_outside_window;
        let press_physical = &mut self.press_physical;
        let hidden_drag = &mut self.hidden_drag;
        let window_ref = self.window.as_deref();
        let cell_size = self
            .atlas
            .as_ref()
            .map(|a| (a.cell_w.max(1) as f64, a.cell_h.max(1) as f64))
            .unwrap_or((8.0, 16.0));
        let wake_at = Instant::now() + timeout;
        let mut dropped_paths = Vec::new();
        let pointer_scale = window_ref.map(|w| w.scale_factor()).unwrap_or(1.0);
        event_loop.pump_events(Some(timeout), |event, elwt| {
            elwt.set_control_flow(if timeout.is_zero() {
                ControlFlow::Poll
            } else {
                ControlFlow::WaitUntil(wake_at)
            });
            // Raw motion is the only pointer stream that survives a cursor
            // grab: while locked, the compositor pins CursorMoved.
            if let WEvent::DeviceEvent {
                event: DeviceEvent::MouseMotion { delta },
                ..
            } = event
            {
                if let Some(drag) = hidden_drag.as_mut() {
                    // winit reports raw deltas in logical points; the virtual
                    // pointer lives in physical pixels like CursorMoved.
                    let delta = (delta.0 * pointer_scale, delta.1 * pointer_scale);
                    let (vx, vy) = drag.accumulate(delta);
                    let exact_col = (vx / cell_size.0) as f32;
                    let exact_row = (vy / cell_size.1) as f32;
                    *cursor_pos = (exact_col, exact_row);
                    *cursor_cell = (
                        exact_col.max(0.0).floor() as u16,
                        exact_row.max(0.0).floor() as u16,
                    );
                    if let Some(button) = pressed_mouse_button {
                        *pending_drag = Some(Event::Mouse(MouseEvent {
                            kind: MouseEventKind::Drag(*button),
                            column: cursor_cell.0,
                            row: cursor_cell.1,
                            modifiers: *modifiers,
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
                    *close_requested = true;
                }
                WindowEvent::Occluded(occluded) => *window_occluded = Some(occluded),
                WindowEvent::Focused(false) => {
                    // Never leave the pointer hidden and grabbed behind an
                    // unfocused window: end the drag and synthesize the
                    // release so the editor tears the gesture down too.
                    if let Some(drag) = hidden_drag.take() {
                        if let Some(w) = window_ref {
                            crate::ui::pointer_input::release_pointer_after_hidden_drag(
                                w,
                                Some(drag),
                            );
                        }
                        *cursor_physical = drag.anchor;
                        if let Some(button) = pressed_mouse_button.take() {
                            pending.push_back(Event::Mouse(MouseEvent {
                                kind: MouseEventKind::Up(button),
                                column: cursor_cell.0,
                                row: cursor_cell.1,
                                modifiers: *modifiers,
                            }));
                        }
                    }
                }
                WindowEvent::Resized(new_size) => {
                    // The surface reconfigures lazily at render time from the
                    // window's inner size; just wake the redraw path.
                    *pending_resize = true;
                    if let Some(w) = window_ref {
                        w.request_redraw();
                    }
                    pending.push_back(Event::Resize(
                        new_size.width as u16,
                        new_size.height as u16,
                    ));
                }
                WindowEvent::RedrawRequested => {
                    pending.push_back(Event::Resize(0, 0));
                }
                WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                    // Applied after the pump returns: the atlas rebuild needs
                    // `&mut self`, which the closure cannot borrow.
                    *pending_scale_factor = Some(scale_factor);
                    *pending_resize = true;
                    if let Some(w) = window_ref {
                        w.request_redraw();
                    }
                }
                WindowEvent::DroppedFile(path) => {
                    dropped_paths.push(path);
                }
                WindowEvent::ModifiersChanged(mods) => {
                    let new = winit_mods_to_crossterm(mods.state());
                    pending.extend(crate::ui::backend::modifier_change_events(*modifiers, new));
                    *modifiers = new;
                }
                WindowEvent::KeyboardInput { event: kev, .. } => {
                    if let Some(ev) = translate_key_with_state(
                        &kev.logical_key,
                        &kev.physical_key,
                        *modifiers,
                        kev.state,
                    ) {
                        pending.push_back(ev);
                    }
                }
                WindowEvent::CursorEntered { .. } => {
                    *cursor_outside_window = false;
                }
                WindowEvent::CursorLeft { .. } => {
                    *cursor_outside_window = true;
                }
                WindowEvent::CursorMoved { position, .. } => {
                    // While the pointer is locked the OS keeps sending
                    // CursorMoved with a frozen position (macOS does this for
                    // every drag event); letting it through would overwrite
                    // the virtual pointer with the anchor on every step.
                    if hidden_drag.is_some() {
                        return;
                    }
                    *cursor_outside_window = window_ref.is_some_and(|w| {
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
                    *cursor_pos = (exact_col, exact_row);
                    *cursor_cell = (col, row);
                    *cursor_physical = position;
                    if let Some(button) = pressed_mouse_button {
                        *pending_drag = Some(Event::Mouse(MouseEvent {
                            kind: MouseEventKind::Drag(*button),
                            column: col,
                            row,
                            modifiers: *modifiers,
                        }));
                    } else {
                        // Coalesce Moved events — only keep the latest for
                        // hover detection.
                        *pending_move = Some(Event::Mouse(MouseEvent {
                            kind: MouseEventKind::Moved,
                            column: col,
                            row,
                            modifiers: *modifiers,
                        }));
                    }
                }
                WindowEvent::MouseInput { state, button, .. } => {
                    let Some(button) = translate_mouse_button(button) else {
                        return;
                    };
                    match state {
                        ElementState::Pressed => {
                            *cursor_outside_window = false;
                            *pressed_mouse_button = Some(button);
                            *press_physical = Some(*cursor_physical);
                            // A coalesced move goes out ahead of the press it
                            // preceded; see `enqueue_mouse_press` in the Metal
                            // backend.
                            if let Some(moved) = pending_move.take() {
                                pending.push_back(moved);
                            }
                            pending.push_back(Event::Mouse(MouseEvent {
                                kind: MouseEventKind::Down(button),
                                column: cursor_cell.0,
                                row: cursor_cell.1,
                                modifiers: *modifiers,
                            }));
                        }
                        ElementState::Released => {
                            let release = Event::Mouse(MouseEvent {
                                kind: MouseEventKind::Up(button),
                                column: cursor_cell.0,
                                row: cursor_cell.1,
                                modifiers: *modifiers,
                            });
                            // Cursor movement is coalesced while a button is
                            // held; flush the final drag before the release so
                            // consumers observe the complete gesture.
                            if let Some(drag) = pending_drag.take() {
                                pending.push_back(drag);
                            }
                            pending.push_back(release);
                            if pressed_mouse_button.as_ref() == Some(&button) {
                                *pressed_mouse_button = None;
                            }
                            *cursor_outside_window = false;
                        }
                    }
                }
                WindowEvent::MouseWheel { delta, phase, .. } => {
                    if matches!(phase, TouchPhase::Ended | TouchPhase::Cancelled) {
                        *scroll_phase_ended = true;
                        return;
                    }
                    if let Some(until) = *suppress_scroll_until {
                        if Instant::now() < until {
                            return;
                        }
                        *suppress_scroll_until = None;
                    }
                    let delta = crate::ui::pointer_input::scroll_delta_pixels(
                        delta,
                        cell_size.1 as f32,
                    );
                    if let Some(magnify_delta) =
                        crate::ui::pointer_input::ctrl_scroll_magnify_delta(*modifiers, delta)
                    {
                        pending_magnify.push_back((magnify_delta, *cursor_pos));
                    } else {
                        pending_scroll.push_back((delta, *cursor_pos));
                    }
                }
                WindowEvent::TouchpadMagnify { delta, phase, .. } => {
                    if matches!(phase, TouchPhase::Ended | TouchPhase::Cancelled) {
                        return;
                    }
                    pending_scroll.clear();
                    *suppress_scroll_until = Some(Instant::now() + Duration::from_millis(120));
                    pending_magnify.push_back((delta, *cursor_pos));
                }
                _ => {}
            }
        });
        if !dropped_paths.is_empty() {
            // No pointer query here: X11/Wayland file drops fall back to the
            // editor's last tracked mouse position.
            self.pending_file_drops.push_back((dropped_paths, None));
        }
        if let Some(scale) = self.pending_scale_factor.take() {
            self.apply_scale_factor(scale);
        }
        if let Some(ev) = self.pending.pop_front() {
            if matches!(ev, Event::Mouse(_)) {
                self.last_precise_mouse = Some(self.cursor_pos);
            }
            Some(ev)
        } else if let Some(ev) = self.pending_drag.take() {
            self.last_precise_mouse = Some(self.cursor_pos);
            Some(ev)
        } else {
            None
        }
    }

    fn render(&mut self, _frame: &RenderFrame) -> Result<(), BackendError> {
        // The app shell renders exclusively through `render_tiled`; the
        // single-frame trait entry point only backs the macOS capture paths.
        Ok(())
    }
}

// ── winit → crossterm translation ────────────────────────────────────────────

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

fn translate_key_with_state(
    key: &Key,
    physical_key: &PhysicalKey,
    mods: KeyModifiers,
    state: ElementState,
) -> Option<Event> {
    let code = if mods.intersects(KeyModifiers::ALT | KeyModifiers::CONTROL | KeyModifiers::SUPER)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn event_loop_uses_the_native_linux_session_backend() {
        use winit::platform::wayland::EventLoopWindowTargetExtWayland;
        use winit::platform::x11::EventLoopWindowTargetExtX11;

        if std::env::var_os("WAYLAND_DISPLAY").is_some() {
            let event_loop = create_event_loop().expect("Wayland event loop should initialize");
            assert!(event_loop.is_wayland());
        } else if std::env::var_os("DISPLAY").is_some() {
            let event_loop = create_event_loop().expect("X11 event loop should initialize");
            assert!(event_loop.is_x11());
        }
    }

    #[test]
    fn close_request_is_reported_as_one_quit_event() {
        let Ok(mut backend) = WgpuAppBackend::new() else {
            panic!("backend construction should succeed");
        };
        backend.close_requested = true;

        assert_eq!(
            backend.poll_backend_event(Duration::ZERO),
            Some(BackendEvent::Quit)
        );
        assert_eq!(backend.poll_backend_event(Duration::ZERO), None);
    }
}
