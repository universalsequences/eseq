//! The display of the Loudness Meter and Band Analyzer effects.
//!
//! The widget reads a `mix-meter:` keyed `MixMeterFrame` the sequencer's
//! live-audio analyzer publishes for the effect node its `:source` names (the
//! same selector dict as `multiband-meter`). `:mode :loudness` draws
//! momentary, short-term and integrated loudness as bars against a target
//! line, with loudness range, true peak and correlation as text;
//! `:mode :bands` draws 31 third-octave levels and how wide the low end is.
//! Display only: readings repaint without rerunning the panel.

use std::collections::HashMap;

use super::live_audio::{LiveAudioSourceSelector, prop_keyword, source_from_props};
use super::{
    CellBuffer, GpuPrimitive, GpuProportionalTextPrimitive, GpuRectPrimitive, WidgetDefinition,
    WidgetViewport, resolve_named_color,
};
use crate::backend::Color;
use crate::layout::{Constraints, LayoutNode, MeasureCtx, Rect, Size, f64_to_f32, get_prop_num};
use crate::live_audio::{MIX_METER_VALUES, MixMeterFrame};
use crate::theme;
use crate::vm::Value;

pub struct MixMeterWidget;

pub static MIX_METER_WIDGET: MixMeterWidget = MixMeterWidget;

/// Loudness readings, by index into a frame (the Loudness Meter's layout).
const MOMENTARY: usize = 0;
const SHORT_TERM: usize = 1;
const INTEGRATED: usize = 2;
const RANGE: usize = 3;
const TRUE_PEAK: usize = 4;
const CORRELATION: usize = 5;
const TARGET: usize = 6;

/// Band readings (the Band Analyzer's layout): levels, then region sides.
const BANDS: usize = 31;
const REGION_SIDE: usize = BANDS;
/// The first band of each region after the first: sub | bass | low-mid | mid
/// | high-mid | air.
const REGION_STARTS: [usize; 5] = [5, 8, 12, 21, 26];

const SILENT_DB: f32 = -119.0;
/// The loudness bars span this many LU below 0 LUFS.
const LOUDNESS_FLOOR: f32 = -48.0;
/// The band bars span this many dB below full scale.
const BANDS_FLOOR: f32 = -72.0;

#[derive(Clone, Debug, PartialEq)]
pub struct MixMeterRequest {
    pub data_key: String,
    pub source: LiveAudioSourceSelector,
}

pub fn request_from_props(props: &HashMap<String, Value>) -> MixMeterRequest {
    let source = source_from_props(props);
    let data_key = format!("mix-meter:{}", source.key_fragment());
    MixMeterRequest { data_key, source }
}

/// The live meter requests of every visible mix-meter widget, so the host
/// watches only the effect nodes on screen.
pub fn collect_mix_meter_requests(layout: &LayoutNode) -> Vec<MixMeterRequest> {
    let mut requests = Vec::new();
    collect_into(layout, &mut requests);
    requests
}

fn collect_into(layout: &LayoutNode, requests: &mut Vec<MixMeterRequest>) {
    if layout.widget_type == "mix-meter" && layout.rect.width > 0.0 && layout.rect.height > 0.0 {
        requests.push(request_from_props(&layout.props));
    }
    for child in &layout.children {
        collect_into(child, requests);
    }
}

fn silent_frame() -> MixMeterFrame {
    MixMeterFrame { revision: 0, values: [-120.0; MIX_METER_VALUES] }
}

fn db_text(value: f32) -> String {
    if value <= SILENT_DB {
        "-inf".to_string()
    } else {
        format!("{value:.1}")
    }
}

fn text(row: f32, col: f32, width: f32, h_align: f32, body: String, font_size: f32, fg: Color) -> GpuPrimitive {
    GpuPrimitive::ProportionalText(GpuProportionalTextPrimitive {
        row,
        col,
        align_width: width,
        h_align,
        text: body,
        font_size,
        scale: 1.0,
        fg,
        bg: Color::rgba(0.0, 0.0, 0.0, 0.0),
        face: crate::ui::glyph_atlas::TextFace::Regular,
        fade_width: 0.0,
    })
}

fn rect(col: f32, row: f32, width: f32, height: f32, color: Color) -> GpuPrimitive {
    GpuPrimitive::Rect(GpuRectPrimitive { rect: Rect { row, col, width: width.max(0.0), height: height.max(0.0) }, color })
}

struct Palette {
    track: Color,
    bar: Color,
    over: Color,
    mark: Color,
    text: Color,
    dim: Color,
}

fn palette(props: &HashMap<String, Value>) -> Palette {
    Palette {
        track: resolve_named_color(props, "track-color", Color::rgba(0.10, 0.10, 0.115, 1.0)),
        bar: resolve_named_color(props, "bar-color", Color::rgba(0.27, 0.62, 0.96, 1.0)),
        over: resolve_named_color(props, "over-color", Color::rgba(0.96, 0.62, 0.20, 1.0)),
        mark: resolve_named_color(props, "mark-color", Color::rgba(0.92, 0.92, 0.94, 0.9)),
        text: resolve_named_color(props, "text-color", theme::WIDGET_LABEL_FG()),
        dim: resolve_named_color(props, "label-color", theme::FG_MUTED()),
    }
}

/// Where `value` sits on a scale from `floor` up to 0, as 0..1.
fn scale(value: f32, floor: f32) -> f32 {
    ((value - floor) / -floor).clamp(0.0, 1.0)
}

fn loudness_primitives(node: &LayoutNode, frame: &MixMeterFrame, font_size: f32) -> Vec<GpuPrimitive> {
    let colors = palette(&node.props);
    let area = node.rect;
    let values = &frame.values;
    let target = if values[TARGET] <= SILENT_DB { -14.0 } else { values[TARGET] };
    let (label_width, value_width) = (2.2f32.min(area.width * 0.2), 6.4f32.min(area.width * 0.35));
    let bar_col = area.col + label_width;
    let bar_width = (area.width - label_width - value_width).max(1.0);
    let row_height = area.height / 4.0;
    let bar_height = (row_height * 0.5).max(0.25);
    let mut prims = Vec::with_capacity(16);
    for (index, (label, reading)) in [("M", MOMENTARY), ("S", SHORT_TERM), ("I", INTEGRATED)].into_iter().enumerate() {
        let row = area.row + row_height * index as f32;
        let bar_row = row + (row_height - bar_height) * 0.5;
        let text_row = row + (row_height - 1.0) * 0.5;
        let value = values[reading];
        prims.push(text(text_row, area.col, label_width, 0.0, label.to_string(), font_size, colors.dim));
        prims.push(rect(bar_col, bar_row, bar_width, bar_height, colors.track));
        let fill = scale(value, LOUDNESS_FLOOR);
        let to_target = scale(target, LOUDNESS_FLOOR);
        prims.push(rect(bar_col, bar_row, bar_width * fill.min(to_target), bar_height, colors.bar));
        if fill > to_target {
            prims.push(rect(bar_col + bar_width * to_target, bar_row, bar_width * (fill - to_target), bar_height, colors.over));
        }
        prims.push(text(
            text_row,
            bar_col + bar_width,
            value_width,
            1.0,
            format!("{} LUFS", db_text(value)),
            font_size,
            colors.text,
        ));
    }
    // The target, across the three bars.
    let mark_col = bar_col + bar_width * scale(target, LOUDNESS_FLOOR);
    prims.push(rect(mark_col - 0.04, area.row + row_height * 0.15, 0.08, row_height * 2.7, colors.mark));
    let footer = format!(
        "range {:.1} LU    true peak {} dBTP    correlation {:+.2}",
        values[RANGE].max(0.0),
        db_text(values[TRUE_PEAK]),
        if values[CORRELATION] <= SILENT_DB { 0.0 } else { values[CORRELATION] },
    );
    prims.push(text(area.row + row_height * 3.0 + (row_height - 1.0) * 0.5, area.col, area.width, 0.0, footer, font_size, colors.dim));
    prims
}

fn band_primitives(node: &LayoutNode, frame: &MixMeterFrame, font_size: f32) -> Vec<GpuPrimitive> {
    let colors = palette(&node.props);
    let area = node.rect;
    let values = &frame.values;
    let footer_height = 1.2f32.min(area.height * 0.3);
    let plot_height = (area.height - footer_height).max(0.5);
    let slot = area.width / BANDS as f32;
    let gap = (slot * 0.18).min(0.12);
    let mut prims = Vec::with_capacity(BANDS * 2 + 12);
    prims.push(rect(area.col, area.row, area.width, plot_height, colors.track));
    for band in 0..BANDS {
        let level = scale(values[band], BANDS_FLOOR);
        let height = plot_height * level;
        let color = if values[band] > -6.0 { colors.over } else { colors.bar };
        prims.push(rect(area.col + slot * band as f32 + gap * 0.5, area.row + plot_height - height, slot - gap, height, color));
    }
    for start in REGION_STARTS {
        let col = area.col + slot * start as f32;
        prims.push(rect(col - 0.06, area.row, 0.12, plot_height, Color::rgba(colors.mark.r, colors.mark.g, colors.mark.b, 0.14)));
    }
    let footer_row = area.row + plot_height + (footer_height - 1.0) * 0.5;
    let regions = [("sub", 0usize, 5usize), ("bass", 5, 8), ("low-mid", 8, 12), ("mid", 12, 21), ("high-mid", 21, 26), ("air", 26, 31)];
    for (index, (name, first, end)) in regions.into_iter().enumerate() {
        let side = values[REGION_SIDE + index];
        // Width matters where it hurts: say it for the low end.
        let label = if index < 2 && side > SILENT_DB { format!("{name} {:.0}% side", side.max(0.0)) } else { name.to_string() };
        prims.push(text(
            footer_row,
            area.col + slot * first as f32,
            slot * (end - first) as f32,
            0.5,
            label,
            font_size,
            colors.dim,
        ));
    }
    prims
}

impl WidgetDefinition for MixMeterWidget {
    fn names(&self) -> &'static [&'static str] {
        &["mix-meter"]
    }

    fn doc(&self) -> &'static str {
        "The display of the built-in Loudness Meter and Band Analyzer effects. Display only, and \
specific to those devices: it reads the readings they publish. :mode :loudness draws momentary (M), \
short-term (S) and integrated (I) loudness in LUFS as bars against the effect's target, with \
loudness range, true peak and stereo correlation beneath; :mode :bands draws 31 third-octave \
levels (20 Hz to 20 kHz, -72 to 0 dB) with the six mix regions marked and how much of the sub \
and bass is side. :source is the effect selector, (dict :kind :track-effect :index track :slot \
slot) or :bus-effect. Colours: :bar-color, :over-color (above target, or a band above -6 dB), \
:track-color, :mark-color, :text-color, :label-color. \
Example: (mix-meter :mode :loudness :source (effect-source fx) :width 26 :height 6)"
    }

    fn completion_props(&self) -> &'static [&'static str] {
        &["source", "mode", "font-size", "bar-color", "over-color", "track-color", "mark-color", "text-color", "label-color", "width", "height"]
    }

    fn size_affecting_props(&self) -> &'static [&'static str] {
        &["width", "height"]
    }

    fn measure(
        &self,
        node: &Value,
        _children: &[&Value],
        constraints: Constraints,
        _ctx: &MeasureCtx<'_>,
        _measure_child: &mut dyn FnMut(&Value, Constraints) -> Option<Size>,
    ) -> Option<Size> {
        let width = get_prop_num(node, "width").map(f64_to_f32).unwrap_or(26.0).clamp(8.0, constraints.max_width.max(8.0));
        let height = get_prop_num(node, "height").map(f64_to_f32).unwrap_or(6.0).max(2.0);
        Some(Size { width, height })
    }

    fn tui_render(&self, _props: &HashMap<String, Value>, _rect: Rect, _buf: &mut CellBuffer) {}

    fn build_primitives(&self, _widget_type: &str, node: &LayoutNode, _viewport: WidgetViewport) -> Vec<GpuPrimitive> {
        let request = request_from_props(&node.props);
        let frame = crate::live_audio::mix_meter_frame(&request.data_key).unwrap_or_else(silent_frame);
        let font_size = super::get_f32_prop(&node.props, "font-size", 9.5);
        match prop_keyword(&node.props, "mode").as_deref() {
            Some("bands") => band_primitives(node, &frame, font_size),
            _ => loudness_primitives(node, &frame, font_size),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::live_audio::publish_mix_meter_frame;
    use std::cell::RefCell;
    use std::rc::Rc;

    fn props(mode: &str, slot: f64) -> HashMap<String, Value> {
        let cell = |value: Value| Rc::new(RefCell::new(value));
        let mut source = HashMap::new();
        source.insert("kind".to_string(), cell(Value::Keyword("track-effect".to_string())));
        source.insert("index".to_string(), cell(Value::Number(0.0)));
        source.insert("slot".to_string(), cell(Value::Number(slot)));
        let mut props = HashMap::new();
        props.insert("source".to_string(), Value::Map(source));
        props.insert("mode".to_string(), Value::Keyword(mode.to_string()));
        props
    }

    fn node(mode: &str, slot: f64) -> LayoutNode {
        LayoutNode {
            widget_id: 1,
            stable_widget_id: None,
            subtree_root_id: None,
            parent_subtree_root_id: None,
            stable_key: None,
            widget_type: "mix-meter".to_string(),
            rect: Rect { row: 0.0, col: 0.0, width: 31.0, height: 8.0 },
            props: props(mode, slot),
            children: Vec::new(),
            focusable: false,
            animation: Default::default(),
        }
    }

    fn texts(prims: &[GpuPrimitive]) -> Vec<String> {
        prims
            .iter()
            .filter_map(|prim| match prim {
                GpuPrimitive::ProportionalText(text) => Some(text.text.clone()),
                _ => None,
            })
            .collect()
    }

    fn rects(prims: &[GpuPrimitive]) -> Vec<Rect> {
        prims
            .iter()
            .filter_map(|prim| match prim {
                GpuPrimitive::Rect(rect) => Some(rect.rect),
                _ => None,
            })
            .collect()
    }

    fn viewport() -> WidgetViewport {
        WidgetViewport::window(8.0, 16.0, 800.0, 600.0, 0.0)
    }

    #[test]
    fn a_visible_meter_asks_for_its_effects_readings() {
        let mut layout = node("loudness", 3.0);
        let requests = collect_mix_meter_requests(&layout);
        assert_eq!(requests.len(), 1);
        assert!(requests[0].data_key.starts_with("mix-meter:"));
        layout.rect.width = 0.0;
        assert!(collect_mix_meter_requests(&layout).is_empty());
    }

    #[test]
    fn loudness_mode_writes_the_readings_and_fills_bars_to_them() {
        let layout = node("loudness", 4.0);
        let key = request_from_props(&layout.props).data_key;
        let mut values = [-120.0f32; MIX_METER_VALUES];
        values[MOMENTARY] = -12.0;
        values[SHORT_TERM] = -24.0;
        values[INTEGRATED] = -16.3;
        values[RANGE] = 5.2;
        values[TRUE_PEAK] = -0.4;
        values[CORRELATION] = 0.85;
        values[TARGET] = -14.0;
        publish_mix_meter_frame(key, MixMeterFrame { revision: 1, values });
        let prims = MIX_METER_WIDGET.build_primitives("mix-meter", &layout, viewport());
        let written = texts(&prims);
        assert!(written.contains(&"-16.3 LUFS".to_string()), "{written:?}");
        assert!(written.iter().any(|line| line.contains("range 5.2 LU") && line.contains("true peak -0.4 dBTP")), "{written:?}");
        // Momentary is over the target: its bar has a second, "over" part.
        let over = prims.iter().filter(|prim| matches!(prim, GpuPrimitive::Rect(rect) if rect.color.r > 0.9 && rect.color.b < 0.3)).count();
        assert_eq!(over, 1);
        for rect in rects(&prims) {
            assert!(rect.width.is_finite() && rect.height.is_finite() && rect.width >= 0.0 && rect.height >= 0.0);
            assert!(rect.col + rect.width <= layout.rect.width + 0.1, "inside the widget: {rect:?}");
        }
    }

    #[test]
    fn bands_mode_draws_one_bar_a_band_and_names_the_low_ends_width() {
        let layout = node("bands", 5.0);
        let key = request_from_props(&layout.props).data_key;
        let mut values = [-120.0f32; MIX_METER_VALUES];
        values[4] = -18.0;
        values[17] = -72.0;
        values[REGION_SIDE] = 12.0;
        values[REGION_SIDE + 1] = 3.0;
        values[REGION_SIDE + 3] = 40.0;
        publish_mix_meter_frame(key, MixMeterFrame { revision: 1, values });
        let prims = MIX_METER_WIDGET.build_primitives("mix-meter", &layout, viewport());
        let bars: Vec<Rect> = rects(&prims).into_iter().skip(1).take(BANDS).collect();
        assert_eq!(bars.len(), BANDS);
        assert!(bars[4].height > bars[17].height && bars[17].height == 0.0);
        assert!(bars[4].height < layout.rect.height);
        let written = texts(&prims);
        assert!(written.contains(&"sub 12% side".to_string()) && written.contains(&"bass 3% side".to_string()), "{written:?}");
        assert!(written.contains(&"mid".to_string()), "only the low end says its width: {written:?}");
    }

    #[test]
    fn a_meter_with_no_readings_draws_empty() {
        let layout = node("loudness", 99.0);
        let written = texts(&MIX_METER_WIDGET.build_primitives("mix-meter", &layout, viewport()));
        assert!(written.contains(&"-inf LUFS".to_string()), "{written:?}");
    }
}
