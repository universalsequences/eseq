use std::collections::HashMap;

use super::stroke::ShadedMesh;
use super::{
    CellBuffer, GpuProportionalTextPrimitive, WidgetDefinition, get_bool_prop, get_f32_prop,
    resolve_named_color, styled_cell,
};
use crate::backend::Color;
use crate::layout::{Constraints, LayoutNode, MeasureCtx, Rect, Size, f64_to_f32, get_prop_num};
use crate::theme;
use crate::vm::Value;

use super::live_audio::{
    LiveAudioSourceSelector, TapPoint, prop_keyword, source_from_props, tap_point_from_props,
};
use super::{GpuLiveSpectrogramPrimitive, GpuPrimitive, GpuRectPrimitive, WidgetViewport};

pub struct SpectrogramWidget;

pub static SPECTROGRAM_WIDGET: SpectrogramWidget = SpectrogramWidget;

pub const DEFAULT_WIDTH: f32 = 32.0;
pub const DEFAULT_HEIGHT: f32 = 10.0;
pub const DEFAULT_FFT_SIZE: usize = 2048;
pub const DEFAULT_TIME_SLICES: usize = 256;
pub const DEFAULT_MIN_DB: f32 = -60.0;
pub const DEFAULT_MAX_DB: f32 = 0.0;
pub const DEFAULT_SMOOTHING: f32 = 0.65;
const DEFAULT_DISPLAY_MIN_HZ: f32 = 80.0;
const DEFAULT_DISPLAY_MAX_HZ: f32 = 16_000.0;

const MIN_FFT_SIZE: usize = 256;
const MAX_FFT_SIZE: usize = 8192;
const MIN_TIME_SLICES: usize = 8;
const MAX_TIME_SLICES: usize = 512;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum SpectrogramMode {
    Waterfall,
    Eq,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum SpectrogramFreqScale {
    Log,
    Linear,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SpectrogramRequest {
    pub data_key: String,
    pub source: LiveAudioSourceSelector,
    pub tap_point: TapPoint,
    pub fft_size: usize,
    pub time_slices: usize,
    pub min_db: f32,
    pub max_db: f32,
    pub smoothing: f32,
    pub required_ring_frames: usize,
}

impl SpectrogramMode {
    fn metal_value(self) -> u32 {
        match self {
            SpectrogramMode::Waterfall => 0,
            SpectrogramMode::Eq => 1,
        }
    }
}

impl SpectrogramFreqScale {
    fn metal_value(self) -> u32 {
        match self {
            SpectrogramFreqScale::Log => 0,
            SpectrogramFreqScale::Linear => 1,
        }
    }
}

impl WidgetDefinition for SpectrogramWidget {
    fn names(&self) -> &'static [&'static str] {
        &["spectrogram"]
    }

    fn doc(&self) -> &'static str {
        "A live spectrum analyzer of one point in the mix. :mode :waterfall (default) \
scrolls a colour-mapped history of the spectrum; :mode :eq \
draws the current spectrum as a filled curve, like an EQ analyzer. Display only, no \
callbacks. :source picks what to watch: :master (default) or a selector dict such as \
(dict :kind :track :index 0); also :track-effect (:index :slot), :bus, :bus-effect, \
:rack-slot, :rack-effect. :tap-point :pre-fx or :post-fx (default). Analysis: \
:fft-size (2048, power of two 256..8192), :time-slices of history (256, 8..512), \
:min-db/:max-db colour range (-60..0), :smoothing 0..0.98 (0.65). Display range: \
:freq-min/:freq-max in Hz (80..16000), :freq-scale :log (default) or :linear. Colours: \
:min-color, :mid-color, :max-color (waterfall ramp), :line-color and :fill-color (eq \
mode), :background-color. :width :fill and :height :fill take what the parent offers. In eq mode \
:peak-readout true marks the loudest partial in the displayed range and labels it \
with its level, frequency and nearest note (\"-6.8 dB | 41.83 Hz | E1 +26 cents\"; \
:readout-color, :readout-font-size 10); a larger :fft-size reads the frequency finer. \
Example: (spectrogram :source :master :mode :waterfall :fft-size 2048 :min-db -64 :width 20 :height 7)"
    }

    fn completion_props(&self) -> &'static [&'static str] {
        &[
            "source", "tap-point", "mode", "freq-scale", "fft-size", "time-slices", "min-db",
            "max-db", "smoothing", "freq-min", "freq-max", "min-color", "mid-color", "max-color",
            "line-color", "fill-color", "background-color", "peak-readout", "readout-color",
            "readout-font-size", "width", "height",
        ]
    }

    fn size_affecting_props(&self) -> &'static [&'static str] {
        &["width", "height"]
    }

    fn bindable_props(&self) -> &'static [&'static str] {
        &[
            "fft-size",
            "time-slices",
            "min-db",
            "max-db",
            "smoothing",
            "freq-min",
            "freq-max",
        ]
    }

    fn measure(
        &self,
        node: &Value,
        _children: &[&Value],
        constraints: Constraints,
        _ctx: &MeasureCtx<'_>,
        _measure_child: &mut dyn FnMut(&Value, Constraints) -> Option<Size>,
    ) -> Option<Size> {
        let width = super::scope::fill_extent(node, "width", constraints.max_width)
            .unwrap_or(DEFAULT_WIDTH)
            .clamp(1.0, constraints.max_width.max(1.0));
        let height = super::scope::fill_extent(node, "height", constraints.max_height)
            .unwrap_or(DEFAULT_HEIGHT)
            .max(1.0);
        Some(Size { width, height })
    }

    fn tui_render(&self, props: &HashMap<String, Value>, rect: Rect, buf: &mut CellBuffer) {
        let bg = background_color(props);
        let fg = resolve_named_color(props, "line-color", Color::rgba(0.72, 0.94, 1.0, 1.0));
        let rows = rect.height.round().max(0.0) as u16;
        let cols = rect.width.round().max(0.0) as u16;
        for row_offset in 0..rows {
            let row = rect.row.round() as u16 + row_offset;
            for col_offset in 0..cols {
                let col = rect.col.round() as u16 + col_offset;
                let border = row_offset == 0
                    || row_offset + 1 == rows
                    || col_offset == 0
                    || col_offset + 1 == cols;
                buf.set(
                    row,
                    col,
                    styled_cell(if border { '.' } else { ' ' }, fg, Some(bg)),
                );
            }
        }
    }

    fn build_primitives(
        &self,
        _widget_type: &str,
        node: &LayoutNode,
        viewport: WidgetViewport,
    ) -> Vec<GpuPrimitive> {
        let request = request_from_props(&node.props);
        let mode = mode_from_props(&node.props);
        let freq_scale = freq_scale_from_props(&node.props);
        let (min_hz, max_hz) =
            display_hz_range(&node.props, DEFAULT_DISPLAY_MIN_HZ, DEFAULT_DISPLAY_MAX_HZ);
        let readout = if mode == SpectrogramMode::Eq && get_bool_prop(&node.props, "peak-readout", false) {
            peak_readout_primitives(node, &request, freq_scale, min_hz, max_hz, viewport)
        } else {
            Vec::new()
        };
        let mut primitives = vec![
            GpuPrimitive::Rect(GpuRectPrimitive {
                rect: node.rect,
                color: background_color(&node.props),
            }),
            GpuPrimitive::LiveSpectrogram(GpuLiveSpectrogramPrimitive {
                rect: node.rect,
                data_key: request.data_key,
                mode: mode.metal_value(),
                freq_scale: freq_scale.metal_value(),
                min_hz,
                max_hz,
                min_color: resolve_named_color(
                    &node.props,
                    "min-color",
                    Color::rgba(0.04, 0.04, 0.10, 1.0),
                ),
                mid_color: resolve_named_color(
                    &node.props,
                    "mid-color",
                    Color::rgba(0.12, 0.68, 0.86, 1.0),
                ),
                max_color: resolve_named_color(
                    &node.props,
                    "max-color",
                    Color::rgba(1.00, 0.74, 0.30, 1.0),
                ),
                eq_line_color: resolve_named_color(
                    &node.props,
                    "line-color",
                    Color::rgba(0.78, 0.98, 1.0, 1.0),
                ),
                eq_fill_color: resolve_named_color(
                    &node.props,
                    "fill-color",
                    Color::rgba(0.18, 0.78, 0.86, 0.26),
                ),
                background_color: background_color(&node.props),
            }),
        ];
        primitives.extend(readout);
        primitives
    }
}

/// The loudest partial of a spectrum.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpectrumPeak {
    /// Fractional bin of the peak (parabolic fit through its neighbours).
    pub bin: f32,
    /// Normalized level at the peak, 0..1 over the request's dB range.
    pub level: f32,
    pub hz: f32,
}

/// Below this normalized level a spectrum is treated as silent: no readout.
const PEAK_READOUT_FLOOR: f32 = 0.06;

/// A Hann window halves a sine's bin magnitude; the readout adds it back so
/// a full-scale sine reads 0 dB.
const HANN_COHERENT_GAIN_DB: f32 = 6.02;

/// The loudest bin of `spectrum` (normalized dB per bin, bin `b`
/// at `b * sample_rate / (2 * len)` Hz) between `min_hz` and `max_hz`, its
/// position refined by a parabola through the three bins around it: on a dB
/// scale that places a steady partial well inside a bin. `None` when nothing
/// in range rises above the floor.
pub fn spectrum_peak(spectrum: &[f32], sample_rate: f32, min_hz: f32, max_hz: f32) -> Option<SpectrumPeak> {
    let bins = spectrum.len();
    if bins < 4 || sample_rate <= 0.0 {
        return None;
    }
    let hz_per_bin = sample_rate * 0.5 / bins as f32;
    let lo = ((min_hz / hz_per_bin).floor() as usize).clamp(1, bins - 2);
    let hi = ((max_hz / hz_per_bin).ceil() as usize).clamp(lo, bins - 2);
    let mut best = lo;
    for bin in lo..=hi {
        if spectrum[bin] > spectrum[best] {
            best = bin;
        }
    }
    let level = spectrum[best];
    if !(level > PEAK_READOUT_FLOOR) {
        return None;
    }
    let (left, right) = (spectrum[best - 1], spectrum[best + 1]);
    let curvature = left - 2.0 * level + right;
    let offset = if curvature < -1.0e-6 {
        (0.5 * (left - right) / curvature).clamp(-0.5, 0.5)
    } else {
        0.0
    };
    let bin = best as f32 + offset;
    Some(SpectrumPeak {
        bin,
        level: level - 0.25 * (left - right) * offset,
        hz: bin * hz_per_bin,
    })
}

const NOTE_NAMES: [&str; 12] = ["C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B"];

/// The equal-tempered note nearest `hz` (A4 = 440) and how many cents `hz`
/// sits above it: 41.83 Hz is ("E1", 26).
pub fn nearest_note(hz: f32) -> Option<(String, i32)> {
    if !(hz.is_finite() && hz > 1.0) {
        return None;
    }
    let midi = 69.0 + 12.0 * (hz / 440.0).log2();
    let nearest = midi.round();
    let cents = ((midi - nearest) * 100.0).round() as i32;
    let note = nearest as i32;
    let name = NOTE_NAMES[note.rem_euclid(12) as usize];
    Some((format!("{name}{}", note.div_euclid(12) - 1), cents))
}

pub fn peak_readout_text(peak: SpectrumPeak, min_db: f32, max_db: f32) -> String {
    let db = (min_db + peak.level * (max_db - min_db) + HANN_COHERENT_GAIN_DB).min(max_db.max(0.0));
    let hz = if peak.hz >= 1000.0 {
        format!("{:>7.3} kHz", peak.hz / 1000.0)
    } else {
        format!("{:>8.2} Hz", peak.hz)
    };
    // Every field keeps its width whatever it reads, so in the readout's
    // monospaced face nothing slides sideways as the peak moves.
    let note = match nearest_note(peak.hz) {
        Some((note, cents)) => format!("{note:<3} {cents:>+3} cents"),
        None => " ".repeat(13),
    };
    format!("{db:>5.1} dB | {hz} | {note}")
}

/// Where the shader draws bin `bin` across the widget, 0..1: the inverse of
/// `spectrogram_bin_for_uv` in the spectrogram shaders.
fn display_t_for_bin(
    bin: f32,
    bins: usize,
    freq_scale: SpectrogramFreqScale,
    sample_rate: f32,
    min_hz: f32,
    max_hz: f32,
) -> f32 {
    let max_bin = (bins.max(2) - 1) as f32;
    let fraction = (bin / max_bin).clamp(0.0, 1.0);
    if freq_scale == SpectrogramFreqScale::Linear {
        return fraction;
    }
    let nyquist = (sample_rate * 0.5).max(160.0);
    let hi_hz = max_hz.clamp(2.0, nyquist);
    let lo_hz = min_hz.clamp(1.0, hi_hz * 0.5);
    let hz = (fraction * nyquist).max(lo_hz);
    ((hz / lo_hz).log2() / (hi_hz / lo_hz).log2()).clamp(0.0, 1.0)
}

/// The eq curve's height for a normalized level, 0..1: the shaders'
/// `eq_spectrum_display_value`.
fn eq_display_value(level: f32) -> f32 {
    let v = level.clamp(0.0, 1.0);
    (v * v * (3.0 - 2.0 * v)).powf(0.72)
}

/// A hairline dropped from the top of the plot to the peak, a tick on the
/// peak itself, and the readout text in the top corner away from the peak.
fn peak_readout_primitives(
    node: &LayoutNode,
    request: &SpectrogramRequest,
    freq_scale: SpectrogramFreqScale,
    min_hz: f32,
    max_hz: f32,
    viewport: WidgetViewport,
) -> Vec<GpuPrimitive> {
    // Reading the frame here is what repaints the readout as frames arrive.
    let Some(frame) = crate::live_audio::spectrogram_frame(&request.data_key) else {
        return Vec::new();
    };
    let Some(peak) = spectrum_peak(&frame.smoothed, frame.sample_rate, min_hz, max_hz) else {
        return Vec::new();
    };
    let rect = node.rect;
    let color = resolve_named_color(&node.props, "readout-color", Color::rgba(0.92, 0.96, 1.0, 0.95));
    let t = display_t_for_bin(peak.bin, frame.smoothed.len(), freq_scale, frame.sample_rate, min_hz, max_hz);
    let x = rect.col + rect.width * t;
    let y = rect.row + rect.height * (1.0 - eq_display_value(peak.level));
    let mut mesh = ShadedMesh::new();
    mesh.push_polyline(
        &[[x, rect.row + 0.15], [x, (y - 0.25).max(rect.row + 0.15)]],
        color.with_alpha(0.35),
        viewport,
        0.5,
    );
    let aspect = if viewport.cell_h > 0.0 { viewport.cell_w / viewport.cell_h } else { 0.5 };
    let tick_h = 0.16;
    let tick_w = tick_h / aspect.max(0.05);
    mesh.push_polyline(
        &[[x - tick_w, y], [x, y - tick_h], [x + tick_w, y], [x, y + tick_h], [x - tick_w, y]],
        color,
        viewport,
        0.6,
    );
    let mut primitives = Vec::new();
    mesh.push_into(&mut primitives);
    let inset = 0.6_f32.min(rect.width * 0.5);
    primitives.push(GpuPrimitive::ProportionalText(GpuProportionalTextPrimitive {
        row: rect.row + 0.25,
        col: rect.col + inset,
        align_width: (rect.width - inset * 2.0).max(0.0),
        // The label sits in the corner the peak is not under.
        h_align: if t < 0.5 { 1.0 } else { 0.0 },
        text: peak_readout_text(peak, request.min_db, request.max_db),
        font_size: get_f32_prop(&node.props, "readout-font-size", 10.0).clamp(6.0, 24.0),
        scale: 1.0,
        fg: color,
        bg: background_color(&node.props).with_alpha(0.0),
        face: crate::ui::glyph_atlas::TextFace::Mono,
        fade_width: 0.0,
    }));
    primitives
}

pub fn collect_spectrogram_requests(layout: &LayoutNode) -> Vec<SpectrogramRequest> {
    let mut requests = Vec::new();
    collect_spectrogram_requests_into(layout, super::sdf_arrays::any_feeds(), &mut requests);
    requests
}

/// `fed`: some shader widget feeds an array state from a spectrum
/// (widget_render/sdf_arrays.rs).
fn collect_spectrogram_requests_into(layout: &LayoutNode, fed: bool, requests: &mut Vec<SpectrogramRequest>) {
    let needs_live_spectrum = matches!(layout.widget_type.as_str(), "spectrogram" | "eq8-editor")
        || (layout.widget_type == "phaser-notch"
            && get_f32_prop(&layout.props, "mode", 0.0).round() == 0.0);
    let visible = layout.rect.width > 0.0 && layout.rect.height > 0.0;
    if needs_live_spectrum && visible {
        requests.push(request_from_props(&layout.props));
    } else if fed && visible && let Some(feeds) = super::sdf_arrays::feed_requests(layout) {
        requests.extend(feeds.spectrograms);
    }
    for child in &layout.children {
        collect_spectrogram_requests_into(child, fed, requests);
    }
}

pub fn request_from_props(props: &HashMap<String, Value>) -> SpectrogramRequest {
    let source = source_from_props(props);
    let tap_point = tap_point_from_props(props);
    let fft_size = power_of_two_prop(
        props,
        "fft-size",
        DEFAULT_FFT_SIZE,
        MIN_FFT_SIZE,
        MAX_FFT_SIZE,
    );
    let time_slices = usize_prop(props, "time-slices", DEFAULT_TIME_SLICES)
        .clamp(MIN_TIME_SLICES, MAX_TIME_SLICES);
    let mut min_db = get_f32_prop(props, "min-db", DEFAULT_MIN_DB);
    let mut max_db = get_f32_prop(props, "max-db", DEFAULT_MAX_DB);
    if !min_db.is_finite() {
        min_db = DEFAULT_MIN_DB;
    }
    if !max_db.is_finite() {
        max_db = DEFAULT_MAX_DB;
    }
    if max_db <= min_db + 1.0 {
        max_db = min_db + 1.0;
    }
    let smoothing = get_f32_prop(props, "smoothing", DEFAULT_SMOOTHING).clamp(0.0, 0.98);
    let required_ring_frames = (fft_size * 4).next_power_of_two();
    let data_key = format!(
        "spectrogram:{}:{}:fft={}:slices={}:min={:08x}:max={:08x}:smooth={:08x}",
        source.key_fragment(),
        tap_point.key_fragment(),
        fft_size,
        time_slices,
        min_db.to_bits(),
        max_db.to_bits(),
        smoothing.to_bits()
    );
    SpectrogramRequest {
        data_key,
        source,
        tap_point,
        fft_size,
        time_slices,
        min_db,
        max_db,
        smoothing,
        required_ring_frames,
    }
}

fn mode_from_props(props: &HashMap<String, Value>) -> SpectrogramMode {
    match prop_keyword(props, "mode").as_deref() {
        Some("eq") => SpectrogramMode::Eq,
        _ => SpectrogramMode::Waterfall,
    }
}

fn freq_scale_from_props(props: &HashMap<String, Value>) -> SpectrogramFreqScale {
    match prop_keyword(props, "freq-scale").as_deref() {
        Some("linear") => SpectrogramFreqScale::Linear,
        _ => SpectrogramFreqScale::Log,
    }
}

fn usize_prop(props: &HashMap<String, Value>, key: &str, default: usize) -> usize {
    match props.get(key) {
        Some(Value::Number(value)) if value.is_finite() => (*value).round().max(0.0) as usize,
        Some(Value::ReactiveRef { slot, .. }) => {
            crate::reactive::read_float_slot(slot).round().max(0.0) as usize
        }
        _ => default,
    }
}

fn power_of_two_prop(
    props: &HashMap<String, Value>,
    key: &str,
    default: usize,
    min: usize,
    max: usize,
) -> usize {
    usize_prop(props, key, default)
        .clamp(min, max)
        .next_power_of_two()
        .clamp(min, max)
}

fn background_color(props: &HashMap<String, Value>) -> Color {
    resolve_named_color(props, "background-color", theme::BG())
}

pub fn display_hz_range(
    props: &HashMap<String, Value>,
    default_min_hz: f32,
    default_max_hz: f32,
) -> (f32, f32) {
    let mut min_hz = get_f32_prop(props, "freq-min", default_min_hz).max(1.0);
    let mut max_hz = get_f32_prop(props, "freq-max", default_max_hz).max(min_hz + 1.0);
    if !min_hz.is_finite() {
        min_hz = default_min_hz.max(1.0);
    }
    if !max_hz.is_finite() {
        max_hz = default_max_hz.max(min_hz + 1.0);
    }
    if max_hz <= min_hz + 1.0 {
        max_hz = min_hz + 1.0;
    }
    (min_hz, max_hz)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::sync::Arc;
    use std::sync::atomic::AtomicU64;

    fn rc(value: Value) -> Rc<RefCell<Value>> {
        Rc::new(RefCell::new(value))
    }

    fn map(entries: Vec<(&str, Value)>) -> Value {
        Value::Map(
            entries
                .into_iter()
                .map(|(key, value)| (key.to_string(), rc(value)))
                .collect(),
        )
    }

    fn layout_node(props: HashMap<String, Value>) -> LayoutNode {
        LayoutNode {
            widget_id: 1,
            stable_widget_id: None,
            subtree_root_id: None,
            parent_subtree_root_id: None,
            stable_key: None,
            widget_type: "spectrogram".to_string(),
            rect: Rect {
                row: 1.0,
                col: 2.0,
                width: 24.0,
                height: 8.0,
            },
            props,
            children: Vec::new(),
            focusable: false,
            animation: Default::default(),
        }
    }

    fn constraints() -> Constraints {
        Constraints {
            min_width: 0.0,
            max_width: 80.0,
            min_height: 0.0,
            max_height: 24.0,
            aspect: 1.0,
        }
    }

    fn measure_ctx() -> MeasureCtx<'static> {
        MeasureCtx {
            text_measurer: None,
            cell_w: 10.0,
            cell_h: 20.0,
            inherited_font_size: 12.0,
        }
    }

    #[test]
    fn measures_to_finite_nonzero_rect() {
        let node = map(vec![
            ("width", Value::Number(22.0)),
            ("height", Value::Number(7.0)),
        ]);
        let mut measure_child = |_value: &Value, _constraints: Constraints| None;
        let size = SPECTROGRAM_WIDGET
            .measure(
                &node,
                &[],
                constraints(),
                &measure_ctx(),
                &mut measure_child,
            )
            .unwrap();
        assert_eq!(size.width, 22.0);
        assert_eq!(size.height, 7.0);
    }

    #[test]
    fn accepts_reactive_processor_props() {
        assert!(SPECTROGRAM_WIDGET.bindable_props().contains(&"fft-size"));
        assert!(SPECTROGRAM_WIDGET.bindable_props().contains(&"time-slices"));
        assert!(SPECTROGRAM_WIDGET.bindable_props().contains(&"min-db"));
        assert!(SPECTROGRAM_WIDGET.bindable_props().contains(&"max-db"));
        assert!(SPECTROGRAM_WIDGET.bindable_props().contains(&"smoothing"));
        assert!(SPECTROGRAM_WIDGET.bindable_props().contains(&"freq-min"));
        assert!(SPECTROGRAM_WIDGET.bindable_props().contains(&"freq-max"));
    }

    #[test]
    fn parses_track_source_and_normalizes_processing_props() {
        let props = HashMap::from([
            (
                "source".to_string(),
                map(vec![
                    ("kind", Value::Keyword("track".to_string())),
                    ("index", Value::Number(3.0)),
                ]),
            ),
            (
                "tap-point".to_string(),
                Value::Keyword("pre-fx".to_string()),
            ),
            ("fft-size".to_string(), Value::Number(3000.0)),
            ("time-slices".to_string(), Value::Number(12.0)),
            ("min-db".to_string(), Value::Number(-72.0)),
            ("max-db".to_string(), Value::Number(-6.0)),
            ("smoothing".to_string(), Value::Number(0.7)),
        ]);
        let request = request_from_props(&props);
        assert_eq!(request.source, LiveAudioSourceSelector::Track { index: 3 });
        assert_eq!(request.tap_point, TapPoint::PreFx);
        assert_eq!(request.fft_size, 4096);
        assert_eq!(request.time_slices, 12);
        assert_eq!(request.required_ring_frames, 16_384);
        assert!(request.data_key.contains("track:3"));
    }

    #[test]
    fn parses_bus_source_by_stable_id() {
        let props = HashMap::from([(
            "source".to_string(),
            map(vec![
                ("kind", Value::Keyword("bus".to_string())),
                ("id", Value::Number(42.0)),
                ("index", Value::Number(2.0)),
            ]),
        )]);
        let request = request_from_props(&props);
        assert_eq!(
            request.source,
            LiveAudioSourceSelector::Bus {
                id: Some(42),
                index: Some(2)
            }
        );
        assert!(request.data_key.contains("bus-id:42"));
    }

    #[test]
    fn parses_effect_slot_output_sources() {
        let track_props = HashMap::from([(
            "source".to_string(),
            map(vec![
                ("kind", Value::Keyword("track-effect".to_string())),
                ("index", Value::Number(2.0)),
                ("slot", Value::Number(5.0)),
            ]),
        )]);
        let track_request = request_from_props(&track_props);
        assert_eq!(
            track_request.source,
            LiveAudioSourceSelector::TrackEffect { index: 2, slot: 5 }
        );
        assert!(track_request.data_key.contains("track-effect:2:5"));

        let rack_props = HashMap::from([(
            "source".to_string(),
            map(vec![
                ("kind", Value::Keyword("rack-effect".to_string())),
                ("index", Value::Number(2.0)),
                ("rack-slot", Value::Number(4.0)),
                ("slot", Value::Number(1.0)),
            ]),
        )]);
        let rack_request = request_from_props(&rack_props);
        assert_eq!(
            rack_request.source,
            LiveAudioSourceSelector::RackEffect {
                index: 2,
                rack_slot: 4,
                slot: 1,
            }
        );
        assert!(rack_request.data_key.contains("rack-effect:2:4:1"));

        let bus_props = HashMap::from([(
            "source".to_string(),
            map(vec![
                ("kind", Value::Keyword("bus-effect".to_string())),
                ("id", Value::Number(99.0)),
                ("index", Value::Number(1.0)),
                ("slot-idx", Value::Number(3.0)),
            ]),
        )]);
        let bus_request = request_from_props(&bus_props);
        assert_eq!(
            bus_request.source,
            LiveAudioSourceSelector::BusEffect {
                id: Some(99),
                index: Some(1),
                slot: 3
            }
        );
        assert!(bus_request.data_key.contains("bus-effect-id:99:3"));
    }

    #[test]
    fn reads_reactive_fft_size_for_request_key() {
        let slot = Arc::new(AtomicU64::new((1024.0f64).to_bits()));
        let props = HashMap::from([(
            "fft-size".to_string(),
            Value::ReactiveRef {
                namespace: "test".to_string(),
                field: "fft".to_string(),
                index: None,
                kind: crate::vm::BindingKind::Float,
                slot,
            },
        )]);
        let request = request_from_props(&props);
        assert_eq!(request.fft_size, 1024);
        assert!(request.data_key.contains("fft=1024"));
    }

    /// A Hann-windowed sine between two bins: the parabolic fit places it
    /// well inside a bin, where the loudest bin alone is off by up to half.
    #[test]
    fn spectrum_peak_interpolates_between_bins() {
        let (sample_rate, bins) = (48_000.0_f32, 2048_usize);
        let hz_per_bin = sample_rate * 0.5 / bins as f32;
        for target_hz in [41.83_f32, 440.0, 1234.5] {
            let centre = target_hz / hz_per_bin;
            // The Hann main lobe in dB, normalized over -72..0.
            let spectrum: Vec<f32> = (0..bins)
                .map(|bin| {
                    let d = bin as f32 - centre;
                    let lobe = if d.abs() < 1.0e-4 {
                        1.0
                    } else if (d.abs() - 1.0).abs() < 1.0e-4 {
                        0.5
                    } else {
                        ((std::f32::consts::PI * d).sin() / (std::f32::consts::PI * d * (1.0 - d * d))).abs()
                    };
                    ((20.0 * (0.5 * lobe).max(1.0e-10).log10() + 72.0) / 72.0).clamp(0.0, 1.0)
                })
                .collect();
            let peak = spectrum_peak(&spectrum, sample_rate, 20.0, 20_000.0).unwrap();
            assert!(
                (peak.hz - target_hz).abs() < hz_per_bin * 0.12,
                "{target_hz} Hz read as {} Hz",
                peak.hz
            );
        }
        assert!(spectrum_peak(&vec![0.01; 512], 48_000.0, 20.0, 20_000.0).is_none(), "silence");
        // Out-of-range energy is ignored.
        let mut low = vec![0.0_f32; 512];
        low[1] = 0.9;
        low[200] = 0.4;
        let peak = spectrum_peak(&low, 48_000.0, 1_000.0, 20_000.0).unwrap();
        assert!((peak.bin - 200.0).abs() < 0.01);
    }

    #[test]
    fn readout_names_the_nearest_note_and_its_cents() {
        assert_eq!(nearest_note(440.0), Some(("A4".to_string(), 0)));
        assert_eq!(nearest_note(41.83), Some(("E1".to_string(), 26)));
        assert_eq!(nearest_note(261.0), Some(("C4".to_string(), -4)));
        assert_eq!(nearest_note(0.0), None);
        let text = peak_readout_text(SpectrumPeak { bin: 7.1, level: 0.75, hz: 41.83 }, -72.0, 0.0);
        assert_eq!(text, "-12.0 dB |    41.83 Hz | E1  +26 cents");
        let other = peak_readout_text(SpectrumPeak { bin: 7.1, level: 0.9, hz: 12543.9 }, -72.0, 0.0);
        assert_eq!(text.chars().count(), other.chars().count(), "{text:?} vs {other:?}");
        let text = peak_readout_text(SpectrumPeak { bin: 7.1, level: 0.5, hz: 2500.0 }, -72.0, 0.0);
        assert!(text.contains("2.500 kHz") && text.contains("D#7"), "{text}");
    }

    /// The readout only exists in eq mode with :peak-readout, and then draws
    /// a marker mesh and one line of text inside the widget.
    #[test]
    fn eq_mode_peak_readout_adds_marker_and_text() {
        let mut props = HashMap::from([
            ("mode".to_string(), Value::Keyword("eq".to_string())),
            ("peak-readout".to_string(), Value::Bool(true)),
            ("fft-size".to_string(), Value::Number(512.0)),
        ]);
        let request = request_from_props(&props);
        let mut smoothed = vec![0.02_f32; 256];
        smoothed[19] = 0.5;
        smoothed[20] = 0.8;
        smoothed[21] = 0.5;
        crate::live_audio::publish_spectrogram_frame(
            request.data_key.clone(),
            crate::live_audio::SpectrogramFrame {
                revision: 1,
                bins: 256,
                time_slices: 8,
                write_head: 0,
                sample_rate: 48_000.0,
                waterfall: Arc::new(vec![0.0; 256 * 8]),
                smoothed: Arc::new(smoothed),
            },
        );
        let node = layout_node(props.clone());
        let primitives = SPECTROGRAM_WIDGET.build_primitives("spectrogram", &node, viewport());
        let text = primitives
            .iter()
            .find_map(|primitive| match primitive {
                GpuPrimitive::ProportionalText(text) => Some(text),
                _ => None,
            })
            .expect("readout text");
        assert!(text.text.contains("1.875 kHz"), "{}", text.text);
        assert!(text.row >= node.rect.row && text.col >= node.rect.col);
        assert!(primitives.iter().any(|primitive| matches!(primitive, GpuPrimitive::ForegroundMesh(_))));

        props.remove("peak-readout");
        let plain = SPECTROGRAM_WIDGET.build_primitives("spectrogram", &layout_node(props), viewport());
        assert_eq!(plain.len(), 2);
    }

    fn viewport() -> WidgetViewport {
        WidgetViewport {
            cell_w: 10.0,
            cell_h: 20.0,
            vp_w: 800.0,
            vp_h: 600.0,
            time_seconds: 0.0,
            focused_widget_id: None,
            focused_branch: false,
            overlay_viewport_bottom: 24.0,
            scroll_top: 0.0,
            scroll_left: 0.0,
            inherited_hover: false,
        }
    }

    #[test]
    fn collect_requests_walks_child_layouts() {
        let child = layout_node(HashMap::new());
        let root = LayoutNode {
            widget_id: 9,
            stable_widget_id: None,
            subtree_root_id: None,
            parent_subtree_root_id: None,
            stable_key: None,
            widget_type: "box".to_string(),
            rect: Rect {
                row: 0.0,
                col: 0.0,
                width: 40.0,
                height: 20.0,
            },
            props: HashMap::new(),
            children: vec![child],
            focusable: false,
            animation: Default::default(),
        };
        assert_eq!(collect_spectrogram_requests(&root).len(), 1);
    }

    #[test]
    fn collect_requests_includes_eq8_editor_widgets() {
        let mut node = layout_node(HashMap::new());
        node.widget_type = "eq8-editor".to_string();
        assert_eq!(collect_spectrogram_requests(&node).len(), 1);
    }

    #[test]
    fn collect_requests_includes_phaser_notch_widgets() {
        let mut node = layout_node(HashMap::new());
        node.widget_type = "phaser-notch".to_string();
        assert_eq!(collect_spectrogram_requests(&node).len(), 1);

        node.props.insert("mode".to_string(), Value::Number(1.0));
        assert!(collect_spectrogram_requests(&node).is_empty());
    }

    #[test]
    fn emits_live_spectrogram_metal_primitive() {
        let node = layout_node(HashMap::new());
        let viewport = WidgetViewport {
            cell_w: 10.0,
            cell_h: 20.0,
            vp_w: 800.0,
            vp_h: 600.0,
            time_seconds: 0.0,
            focused_widget_id: None,
            focused_branch: false,
            overlay_viewport_bottom: 24.0,
            scroll_top: 0.0,
            scroll_left: 0.0,
            inherited_hover: false,
        };
        let primitives = SPECTROGRAM_WIDGET.build_primitives("spectrogram", &node, viewport);
        assert!(matches!(
            primitives.get(1),
            Some(GpuPrimitive::LiveSpectrogram(_))
        ));
    }
}
