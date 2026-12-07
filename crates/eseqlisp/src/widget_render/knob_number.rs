use std::cell::RefCell;
use std::collections::HashMap;

use crossterm::event::{KeyCode, KeyModifiers, MouseButton, MouseEventKind};

use super::{
    CellBuffer, EventOutput, MouseEventOutcome, WidgetDefinition, WidgetEvent, WidgetKeyEvent,
    get_f32_prop, resolve_named_color, should_trigger_integer_haptic, styled_cell,
    trigger_level_change_haptic,
};
use crate::backend::Color;
use crate::layout::{
    Constraints, DEFAULT_FONT_SIZE, LayoutNode, MeasureCtx, Rect, Size, f64_to_f32,
    get_prop_num, get_prop_str,
};
use crate::theme;
use crate::vm::Value;

use super::{
    FocusCornerStyle, FocusDecoration, GpuPrimitive, GpuProportionalTextPrimitive,
    GpuRectPrimitive, WidgetInstance, WidgetViewport, ndc_bounds,
};

#[derive(Clone, Debug, Default)]
struct KnobNumberState {
    editing: bool,
    edit_text: String,
    cursor_pos: usize,
}

struct ReadoutFontMetrics {
    height: f32,
    cap_height: f32,
    baseline_offset: f32,
    glyph_ink: HashMap<char, (f32, f32)>,
}

const NUMERIC_READOUT_CHARS: &str = "0123456789.- kMG%";

thread_local! {
    static STATES: RefCell<HashMap<u64, KnobNumberState>> = RefCell::new(HashMap::new());
    static CHAR_WIDTHS: RefCell<HashMap<(u32, u32), HashMap<char, f32>>> = RefCell::new(HashMap::new());
    static LINE_HEIGHTS: RefCell<HashMap<(u32, u32), f32>> = RefCell::new(HashMap::new());
    static READOUT_METRICS: RefCell<HashMap<(u32, u32), ReadoutFontMetrics>> = RefCell::new(HashMap::new());
}

fn get_state(widget_id: u64) -> KnobNumberState {
    STATES.with(|s| s.borrow().get(&widget_id).cloned().unwrap_or_default())
}

fn set_state(widget_id: u64, state: KnobNumberState) {
    STATES.with(|s| s.borrow_mut().insert(widget_id, state));
    // Own-widget-only edit/drag state (eseq-eeng): see
    // `bump_widget_state_revision`.
    super::bump_widget_state_revision(widget_id);
}

fn format_value(value: f64, decimals: u32) -> String {
    format!("{:.*}", decimals as usize, value)
}

/// Display text for the current value: the formatted number plus an optional
/// `unit` suffix (e.g. "dB", "%"). Edit mode seeds the plain number so typed
/// input parses without stripping the unit.
fn format_display(props: &HashMap<String, Value>, value: f32, decimals: u32) -> String {
    let text = format_value(display_value(props, value) as f64, decimals);
    match props.get("unit") {
        Some(Value::String(unit)) if !unit.is_empty() => format!("{text} {unit}"),
        _ => text,
    }
}

fn format_display_with_precision(
    props: &HashMap<String, Value>, value: f32, decimals: u32, compact_decimals: u32, unit_space: bool,
) -> String {
    let value = display_value(props, value) as f64;
    let decimals = if value <= -10.0 { 0 } else { decimals };
    let rounded = format_value(value, decimals).parse::<f64>().unwrap_or(value);
    let suffixes = ["", "k", "M", "G"];
    let mut magnitude = 0;
    let mut number = rounded;
    while number.abs() >= 1000.0 && magnitude < suffixes.len() - 1 {
        number /= 1000.0;
        magnitude += 1;
    }
    // Rounding at either compact precision can cross an SI boundary.
    if magnitude > 0 && magnitude < suffixes.len() - 1
        && format_value(number, compact_decimals).parse::<f64>().unwrap_or(number).abs() >= 1000.0
    {
        number /= 1000.0;
        magnitude += 1;
    }
    let suffix = suffixes[magnitude];
    let precision = if magnitude == 0 { decimals } else { compact_decimals };
    let mut text = format_value(number, precision);
    if text.contains('.') {
        text = text.trim_end_matches('0').trim_end_matches('.').to_string();
    }
    if text == "-0" { text = "0".to_string(); }
    text.push_str(suffix);
    match props.get("unit") {
        Some(Value::String(unit)) if !unit.is_empty() => {
            format!("{text}{}{unit}", if unit_space { " " } else { "" })
        }
        _ => text,
    }
}

fn format_display_to_fit(
    props: &HashMap<String, Value>, value: f32, decimals: u32,
    font_size: f32, cell_w: f32, width: f32,
) -> Option<String> {
    // Prefer precision, then remove optional unit spacing, then reduce decimal
    // places. Never turn a nonzero value into zero just to fit the readout.
    for precision in (0..=decimals).rev() {
        let displayed = display_value(props, value);
        if displayed != 0.0 && (displayed * 10.0_f32.powi(precision as i32)).round() == 0.0 {
            continue;
        }
        for unit_space in [true, false] {
            let text = format_display_with_precision(props, value, precision, 1, unit_space);
            if text_width_cells(&text, font_size, cell_w) <= width {
                return Some(text);
            }
        }
    }
    if display_value(props, value).abs() >= 1000.0 {
        for unit_space in [true, false] {
            let text = format_display_with_precision(props, value, decimals, 0, unit_space);
            if text_width_cells(&text, font_size, cell_w) <= width {
                return Some(text);
            }
        }
    }
    None
}

fn knob_edit_color(props: &HashMap<String, Value>) -> Color {
    resolve_named_color(
        props,
        "edit-color",
        FocusCornerStyle::DEFAULT_COLOR,
    )
}

fn display_decimals(props: &HashMap<String, Value>) -> u32 {
    let decimals = get_f32_prop(props, "decimals", 2.0) as u32;
    let min = get_f32_prop(props, "min", 0.0);
    let max = get_f32_prop(props, "max", 1.0);
    let display_range = ((max - min) * value_scale(props)).abs();
    if display_range < 10.0 {
        decimals
    } else if display_range < 100.0 {
        decimals.min(1)
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::rc::Rc;

    fn numeric_props(min: f64, max: f64, decimals: f64) -> HashMap<String, Value> {
        HashMap::from([
            ("min".to_string(), Value::Number(min)),
            ("max".to_string(), Value::Number(max)),
            ("decimals".to_string(), Value::Number(decimals)),
        ])
    }

    #[test]
    fn display_decimals_preserves_precision_for_small_ranges() {
        let props = numeric_props(0.0, 1.0, 2.0);
        assert_eq!(display_decimals(&props), 2);
    }

    #[test]
    fn display_decimals_removes_precision_for_large_ranges() {
        let props = numeric_props(20.0, 20_000.0, 2.0);
        assert_eq!(display_decimals(&props), 0);
    }

    #[test]
    fn display_decimals_keeps_one_decimal_for_mid_ranges() {
        let props = numeric_props(-24.0, 24.0, 1.0);
        assert_eq!(display_decimals(&props), 1);
        let props = numeric_props(-24.0, 24.0, 2.0);
        assert_eq!(display_decimals(&props), 1);
    }

    #[test]
    fn display_decimals_uses_scaled_display_range() {
        let mut props = numeric_props(0.0, 1.0, 2.0);
        props.insert("value-scale".to_string(), Value::Number(100.0));
        assert_eq!(display_decimals(&props), 0);
    }

    #[test]
    fn compact_readouts_keep_signs_units_and_magnitude() {
        let props = HashMap::new();
        for (value, expected) in [
            (1300.0, "1.3k"), (20_000.0, "20k"), (1_260_000.0, "1.3M"),
            (-60.0, "-60"), (-10.1, "-10"), (-9.8, "-9.8"), (0.80, "0.8"),
        ] {
            assert_eq!(format_display_with_precision(&props, value, 2, 1, true), expected);
        }
        let props = HashMap::from([("unit".to_string(), Value::String("Hz".to_string()))]);
        assert_eq!(format_display_with_precision(&props, 1300.0, 0, 1, true), "1.3k Hz");
        assert_eq!(format_display_with_precision(&props, 999_950.0, 0, 1, true), "1M Hz");
        assert_eq!(format_display_with_precision(&props, 999_500.0, 0, 0, true), "1M Hz");
    }

    #[test]
    fn readout_formatting_obeys_available_width_without_displaying_false_zero() {
        let props = HashMap::new();
        let width = text_width_cells("1.3k", 10.0, 10.0);
        assert_eq!(format_display_to_fit(&props, 1300.0, 0, 10.0, 10.0, width).as_deref(), Some("1.3k"));
        let width = text_width_cells("0.1", 10.0, 10.0);
        assert_eq!(format_display_to_fit(&props, 0.123, 3, 10.0, 10.0, width).as_deref(), Some("0.1"));
        assert!(format_display_to_fit(&props, 0.001, 3, 10.0, 10.0, width).is_none());
        let props = HashMap::from([("unit".to_string(), Value::String("%".to_string()))]);
        let width = text_width_cells("65%", 10.0, 10.0);
        assert_eq!(format_display_to_fit(&props, 65.0, 0, 10.0, 10.0, width).as_deref(), Some("65%"));
    }

    #[test]
    fn compact_readouts_keep_full_numeric_values_when_editing() {
        for (min, max, value, expected) in [
            (0.0, 20_000.0, 1300.25, "1300.25"),
            (-60.0, 12.0, -50.125, "-50.125"),
        ] {
            let mut props = numeric_props(min, max, 2.0);
            props.insert("value".to_string(), Value::Number(value));
            let node = test_knob_node(props);
            set_state(node.widget_id, KnobNumberState::default());
            let enter = WidgetKeyEvent { code: KeyCode::Enter, modifiers: KeyModifiers::empty() };
            KNOB_NUMBER_WIDGET.key_event(&node, enter);
            assert_eq!(get_state(node.widget_id).edit_text, expected);
            let Some(WidgetEvent::Custom(Value::Number(committed))) =
                KNOB_NUMBER_WIDGET.key_event(&node, enter) else { panic!("numeric commit"); };
            assert_eq!(committed, value);
        }
    }

    #[test]
    fn normalized_origin_defaults_to_min_and_supports_bipolar_zero() {
        let mut props = numeric_props(-1.0, 1.0, 2.0);
        props.insert("value".to_string(), Value::Number(0.5));
        assert_eq!(normalized_value_with_origin(&props), (0.75, 0.0));

        props.insert("origin".to_string(), Value::Number(0.0));
        assert_eq!(normalized_value_with_origin(&props), (0.75, 0.5));
    }

    #[test]
    fn log_taper_normalizes_endpoints_and_geometric_midpoint() {
        let taper = KnobTaper::Log;
        assert_eq!(taper_normalize(taper, 40.0, 18_000.0, 40.0), 0.0);
        assert_eq!(taper_normalize(taper, 40.0, 18_000.0, 18_000.0), 1.0);
        // The geometric mean sits at half travel: sqrt(40 * 18000) ≈ 848.5 Hz.
        let mid = (40.0f32 * 18_000.0).sqrt();
        assert!((taper_normalize(taper, 40.0, 18_000.0, mid) - 0.5).abs() < 0.000_01);
        // Round-trip through denormalize.
        for t in [0.0, 0.25, 0.5, 0.75, 1.0] {
            let value = taper_denormalize(taper, 40.0, 18_000.0, t);
            assert!((taper_normalize(taper, 40.0, 18_000.0, value) - t).abs() < 0.000_01);
        }
    }

    #[test]
    fn square_taper_gives_low_values_moderate_precision_and_still_reaches_max() {
        let taper = KnobTaper::Square;
        assert_eq!(taper_normalize(taper, 0.0, 127.0, 0.0), 0.0);
        assert_eq!(taper_normalize(taper, 0.0, 127.0, 127.0), 1.0);
        assert!((taper_denormalize(taper, 0.0, 127.0, 0.5) - 31.75).abs() < 1e-4);
        for t in [0.0f32, 0.1, 0.5, 0.9, 1.0] {
            let value = taper_denormalize(taper, 0.0, 127.0, t);
            assert!((taper_normalize(taper, 0.0, 127.0, value) - t).abs() < 1e-5);
        }
    }

    #[test]
    fn cube_taper_gives_the_low_eighth_half_the_travel_and_still_reaches_max() {
        let taper = KnobTaper::Cube;
        assert_eq!(taper_normalize(taper, 0.0, 127.0, 0.0), 0.0);
        assert_eq!(taper_normalize(taper, 0.0, 127.0, 127.0), 1.0);
        assert!((taper_denormalize(taper, 0.0, 127.0, 0.5) - 15.875).abs() < 1e-4);
        for t in [0.0f32, 0.1, 0.5, 0.9, 1.0] {
            let value = taper_denormalize(taper, 0.0, 127.0, t);
            assert!((taper_normalize(taper, 0.0, 127.0, value) - t).abs() < 1e-5);
        }
        // Degenerate domain falls back to linear rather than dividing by zero.
        assert_eq!(taper_normalize(taper, 1.0, 1.0, 1.0), 0.0);
    }

    #[test]
    fn log_taper_falls_back_to_linear_for_nonpositive_domains() {
        let taper = KnobTaper::Log;
        assert_eq!(taper_normalize(taper, -1.0, 1.0, 0.5), 0.75);
        assert_eq!(taper_denormalize(taper, -1.0, 1.0, 0.75), 0.5);
        assert_eq!(taper_normalize(taper, 0.0, 1.0, 0.25), 0.25);
    }

    #[test]
    fn missing_taper_prop_keeps_the_linear_mapping() {
        let mut props = numeric_props(40.0, 18_000.0, 0.0);
        props.insert("value".to_string(), Value::Number(9_020.0));
        let (value_t, _) = normalized_value_with_origin(&props);
        assert!((value_t - 0.5).abs() < 0.000_01);
    }

    #[test]
    fn log_taper_prop_moves_low_frequencies_onto_most_of_the_arc() {
        let mut props = numeric_props(40.0, 18_000.0, 0.0);
        props.insert("taper".to_string(), Value::String("log".to_string()));
        props.insert("value".to_string(), Value::Number(1_000.0));
        let (value_t, origin_t) = normalized_value_with_origin(&props);
        // 40–1000 Hz occupies ~53% of travel under log (vs ~5% linear).
        assert!((value_t - 0.527_15).abs() < 0.001, "value_t = {value_t}");
        assert_eq!(origin_t, 0.0);
    }

    #[test]
    fn log_taper_drag_moves_in_normalized_space() {
        let mut props = numeric_props(40.0, 18_000.0, 0.0);
        props.insert("taper".to_string(), Value::String("log".to_string()));
        props.insert("value".to_string(), Value::Number(40.0));
        let node = test_knob_node(props);
        // Full travel is drag-cells (8) rows; half travel lands on the
        // geometric mean, not the arithmetic one.
        let gesture = Value::List(vec![
            std::rc::Rc::new(std::cell::RefCell::new(Value::Number(40.0))),
            std::rc::Rc::new(std::cell::RefCell::new(Value::Number(0.0))),
            std::rc::Rc::new(std::cell::RefCell::new(Value::Number(4.0))),
        ]);
        let outcome = KNOB_NUMBER_WIDGET.mouse_event(
            &node,
            MouseEventKind::Drag(MouseButton::Left),
            0.0,
            0.0,
            None,
            Some(&gesture),
            KeyModifiers::empty(),
            10.0,
            10.0,
        );
        let MouseEventOutcome::Dispatch(WidgetEvent::Custom(Value::Number(new_value))) = outcome
        else {
            panic!("drag should dispatch a value");
        };
        let mid = (40.0f64 * 18_000.0).sqrt();
        assert!(
            (new_value - mid).abs() / mid < 0.001,
            "expected ~{mid}, got {new_value}"
        );
    }

    #[test]
    fn linear_drag_behavior_is_unchanged() {
        let mut props = numeric_props(0.0, 100.0, 0.0);
        props.insert("value".to_string(), Value::Number(0.0));
        let node = test_knob_node(props);
        let gesture = Value::List(vec![
            std::rc::Rc::new(std::cell::RefCell::new(Value::Number(0.0))),
            std::rc::Rc::new(std::cell::RefCell::new(Value::Number(0.0))),
            std::rc::Rc::new(std::cell::RefCell::new(Value::Number(4.0))),
        ]);
        let outcome = KNOB_NUMBER_WIDGET.mouse_event(
            &node,
            MouseEventKind::Drag(MouseButton::Left),
            0.0,
            0.0,
            None,
            Some(&gesture),
            KeyModifiers::empty(),
            10.0,
            10.0,
        );
        let MouseEventOutcome::Dispatch(WidgetEvent::Custom(Value::Number(new_value))) = outcome
        else {
            panic!("drag should dispatch a value");
        };
        assert_eq!(new_value, 50.0);
    }

    fn value_cell(value: Value) -> Rc<RefCell<Value>> {
        Rc::new(RefCell::new(value))
    }

    fn mod_range(slot: f64, depth: f64) -> Value {
        Value::Map(HashMap::from([
            ("slot".to_string(), value_cell(Value::Number(slot))),
            ("depth".to_string(), value_cell(Value::Number(depth))),
        ]))
    }

    fn test_viewport() -> WidgetViewport {
        WidgetViewport {
            cell_w: 10.0,
            cell_h: 10.0,
            vp_w: 640.0,
            vp_h: 360.0,
            time_seconds: 0.0,
            focused_widget_id: None,
            focused_branch: false,
            overlay_viewport_bottom: 36.0,
            scroll_top: 0.0,
            scroll_left: 0.0,
            inherited_hover: false,
        }
    }

    fn test_knob_node(props: HashMap<String, Value>) -> LayoutNode {
        LayoutNode {
            widget_id: 42,
            stable_widget_id: None,
            subtree_root_id: None,
            parent_subtree_root_id: None,
            stable_key: None,
            widget_type: "knob-number".to_string(),
            rect: Rect {
                row: 2.0,
                col: 3.0,
                width: 4.0,
                height: 2.8,
            },
            props,
            children: Vec::new(),
            focusable: true,
            animation: Default::default(),
        }
    }

    fn assert_rect_contains(outer: Rect, inner: Rect) {
        let epsilon = 0.000_01;
        assert!(
            inner.row + epsilon >= outer.row,
            "{inner:?} starts above {outer:?}"
        );
        assert!(
            inner.col + epsilon >= outer.col,
            "{inner:?} starts left of {outer:?}"
        );
        assert!(
            inner.row + inner.height <= outer.row + outer.height + epsilon,
            "{inner:?} extends below {outer:?}"
        );
        assert!(
            inner.col + inner.width <= outer.col + outer.width + epsilon,
            "{inner:?} extends right of {outer:?}"
        );
    }

    #[test]
    fn oversized_knob_is_clamped_inside_default_overlay_layout() {
        let mut node = test_knob_node(HashMap::from([
            ("label".to_string(), Value::String("pan".to_string())),
            ("font-size".to_string(), Value::Number(9.0)),
            ("label-font-size".to_string(), Value::Number(8.0)),
            ("knob-size".to_string(), Value::Number(20.0)),
        ]));
        node.rect.width = 3.9;
        node.rect.height = 2.35;
        let viewport = test_viewport();
        let layout = knob_number_component_layout(&node, viewport, "pan", "0.00", true, true);

        assert_rect_contains(node.rect, layout.knob_rect);
        assert_rect_contains(node.rect, layout.label_band.expect("label band"));
        assert_rect_contains(node.rect, layout.value_band.expect("value band"));
        assert!(layout.knob_rect.height < 20.0);
        assert_eq!(
            layout.knob_rect.width * viewport.cell_w,
            layout.knob_rect.height * viewport.cell_h
        );
        let label_bottom = layout.label_band.unwrap().row + layout.label_band.unwrap().height;
        assert!(
            layout.knob_rect.row - label_bottom <= 0.11,
            "label and knob should use only the fixed one-pixel gap: {layout:?}"
        );
    }

    #[test]
    fn knob_size_is_clamped_by_width_with_non_square_cells() {
        let mut node = test_knob_node(HashMap::from([
            ("label".to_string(), Value::String("frequency".to_string())),
            ("font-size".to_string(), Value::Number(9.0)),
            ("label-font-size".to_string(), Value::Number(8.0)),
            ("knob-size".to_string(), Value::Number(20.0)),
        ]));
        node.rect.width = 1.5;
        node.rect.height = 6.0;
        let viewport = WidgetViewport {
            cell_w: 8.0,
            cell_h: 16.0,
            ..test_viewport()
        };
        let layout =
            knob_number_component_layout(&node, viewport, "frequency", "20 kHz", true, true);

        assert_rect_contains(node.rect, layout.knob_rect);
        assert_rect_contains(node.rect, layout.label_band.expect("label band"));
        assert_rect_contains(node.rect, layout.value_band.expect("value band"));
        assert!(layout.knob_rect.width <= node.rect.width);
        assert_eq!(
            layout.knob_rect.width * viewport.cell_w,
            layout.knob_rect.height * viewport.cell_h
        );
    }

    #[test]
    fn short_overlay_layout_does_not_overlap_label_and_value_bands() {
        let mut node = test_knob_node(HashMap::from([
            ("label".to_string(), Value::String("pan".to_string())),
            ("font-size".to_string(), Value::Number(12.0)),
            ("label-font-size".to_string(), Value::Number(12.0)),
            ("knob-size".to_string(), Value::Number(20.0)),
        ]));
        node.rect.height = 0.8;
        let layout =
            knob_number_component_layout(&node, test_viewport(), "pan", "0.00", true, true);
        let label_band = layout.label_band.expect("label band");
        let value_band = layout.value_band.expect("value band");

        assert_rect_contains(node.rect, label_band);
        assert_rect_contains(node.rect, layout.knob_rect);
        assert_rect_contains(node.rect, value_band);
        assert!(label_band.row + label_band.height <= value_band.row);
    }

    #[test]
    fn overlay_value_band_tracks_knob_bottom_instead_of_widget_bottom() {
        let mut node = test_knob_node(HashMap::from([
            ("label".to_string(), Value::String("speed".to_string())),
            ("font-size".to_string(), Value::Number(10.0)),
            ("label-font-size".to_string(), Value::Number(9.0)),
            ("knob-size".to_string(), Value::Number(1.0)),
        ]));
        node.rect.width = 4.7;
        node.rect.height = 5.0;
        let viewport = WidgetViewport {
            cell_w: 20.0,
            cell_h: 43.0,
            ..test_viewport()
        };
        let layout = knob_number_component_layout(&node, viewport, "speed", "1.0", true, true);
        let value_band = layout.value_band.expect("value band");
        let knob_bottom = layout.knob_rect.row + layout.knob_rect.height;
        let value_bottom = value_band.row + value_band.height;

        assert_eq!(layout.value_h_align, 0.0);
        let arc_end_col = layout.knob_rect.col + layout.knob_rect.width * 0.5;
        let readout_gap_px = (layout.value_text_rect.col - arc_end_col) * viewport.cell_w;
        assert!(readout_gap_px > 0.0 && readout_gap_px < 4.0,
            "value should start beside the arc endpoint: {layout:?}");
        assert!(value_band.row < knob_bottom,
            "value should use the dial's empty lower-right quarter: {layout:?}");
        assert!(
            value_bottom < node.rect.row + node.rect.height - 0.5,
            "value should remain attached to a small knob instead of falling to the widget bottom"
        );
    }

    #[test]
    fn value_anchors_are_fixed_across_sign_precision_and_magnitude() {
        for (align, height) in [("right", 2.1), ("center", 2.9)] {
            let mut node = test_knob_node(HashMap::from([
                ("font-size".to_string(), Value::Number(10.5)),
                ("label-font-size".to_string(), Value::Number(9.5)),
                ("knob-size".to_string(), Value::Number(2.8)),
                ("value-align".to_string(), Value::Keyword(align.to_string())),
            ]));
            node.rect.width = 4.7;
            node.rect.height = height;
            let viewport = WidgetViewport { cell_h: 20.0, ..test_viewport() };
            let reference = knob_number_component_layout(&node, viewport, "Pan", "0", true, true);
            for value in ["-0.02", "-1.00", "1.00", "-60", "1.3k", "-100.25"] {
                let layout = knob_number_component_layout(&node, viewport, "Pan", value, true, true);
                assert_eq!(layout.knob_rect, reference.knob_rect);
                assert_eq!(layout.label_band, reference.label_band);
                assert_eq!(layout.value_band, reference.value_band);
                assert_eq!(layout.value_text_rect, reference.value_text_rect);
                assert_eq!(layout.value_h_align, reference.value_h_align);
                assert_rect_contains(node.rect, layout.knob_rect);
                assert_rect_contains(node.rect, layout.value_band.unwrap());
            }
            let cleared = knob_number_component_layout(&node, viewport, "Pan", "", true, true);
            assert_eq!(cleared.knob_rect, reference.knob_rect);
            assert_eq!(cleared.label_band, reference.label_band);
        }
    }

    #[test]
    fn equal_sized_knobs_align_across_percentage_decimal_and_integer_readouts() {
        let mut node = test_knob_node(HashMap::from([
            ("font-size".to_string(), Value::Number(9.5)),
            ("label-font-size".to_string(), Value::Number(9.0)),
            ("knob-size".to_string(), Value::Number(1.85)),
        ]));
        node.rect.width = 4.35;
        node.rect.height = 2.45;
        let viewport = WidgetViewport { cell_h: 20.0, ..test_viewport() };
        let reference = knob_number_component_layout(
            &node, viewport, "Semi", "48", true, true,
        );
        assert_eq!(reference.value_h_align, 0.0);
        for (label, value) in [
            ("intensity", "65 %"),
            ("echo vol", "0.80"),
            ("reverb vol", "0.50"),
            ("tension", "50 %"),
        ] {
            let layout = knob_number_component_layout(
                &node, viewport, label, value, true, true,
            );
            assert_eq!(layout.knob_rect, reference.knob_rect, "{label}");
            assert_eq!(layout.label_band, reference.label_band, "{label}");
            let band = layout.value_band.unwrap();
            assert_rect_contains(node.rect, layout.knob_rect);
            assert_rect_contains(node.rect, band);
            assert!(layout.knob_rect.height > 0.0 && layout.value_font_size > 0.0);
        }
    }

    #[test]
    fn measured_readouts_stay_legible_and_aligned_at_display_scales() {
        struct Measurer(f32);
        impl crate::layout::TextMeasurer for Measurer {
            fn measure_text_px(&self, text: &str, font: f32) -> f32 {
                text.chars().map(|c| match c {
                    '%' => 0.85, '.' => 0.25, '-' => 0.36, ' ' => 0.28, _ => 0.63,
                }).sum::<f32>() * font * self.0
            }
            fn line_height_px(&self, font: f32) -> f32 { font * 1.3 * self.0 }
            fn cap_height_px(&self, font: f32) -> f32 { font * 0.72 * self.0 }
            fn descent_px(&self, font: f32) -> f32 { font * 0.21 * self.0 }
            fn text_ink_extents_px(&self, text: &str, font: f32) -> (f32, f32) {
                let below = if text.contains('g') { 0.21 } else { 0.0 };
                (font * 0.72 * self.0, font * below * self.0)
            }
        }
        for scale in [1.0, 2.0] {
            let viewport = WidgetViewport {
                cell_w: 8.0 * scale, cell_h: 17.5 * scale, ..test_viewport()
            };
            let measurer = Measurer(scale);
            let ctx = MeasureCtx {
                text_measurer: Some(&measurer), cell_w: viewport.cell_w,
                cell_h: viewport.cell_h, inherited_font_size: 9.5,
            };
            let mut reference = None;
            for (value, unit, value_scale) in [(0.45, "%", 100.0), (0.8, "", 1.0), (0.5, "", 1.0), (0.5, "%", 100.0), (1.0, "%", 100.0)] {
                let mut props = numeric_props(0.0, 1.0, 2.0);
                props.extend([
                    ("value".to_string(), Value::Number(value)),
                    ("unit".to_string(), Value::String(unit.to_string())),
                    ("value-scale".to_string(), Value::Number(value_scale)),
                    ("label".to_string(), Value::String("mix".to_string())),
                    ("font-size".to_string(), Value::Number(9.5)),
                    ("label-font-size".to_string(), Value::Number(9.0)),
                    ("knob-size".to_string(), Value::Number(1.85)),
                ]);
                let value_node = Value::Map(props.iter()
                    .map(|(key, value)| (key.clone(), value_cell(value.clone()))).collect());
                let constraints = Constraints {
                    min_width: 0.0, max_width: 4.35, min_height: 0.0, max_height: 2.45, aspect: 1.0,
                };
                KNOB_NUMBER_WIDGET.measure(&value_node, &[], constraints, &ctx, &mut |_, _| None);
                let mut node = test_knob_node(props);
                node.rect.width = 4.35;
                node.rect.height = 2.45;
                set_state(node.widget_id, KnobNumberState::default());
                let primitives = KNOB_NUMBER_WIDGET.build_primitives("knob-number", &node, viewport);
                let GpuPrimitive::WidgetInstance { instance, .. } = &primitives[0] else { panic!("dial"); };
                let bounds = (instance.ndc_min, instance.ndc_max);
                assert_eq!(*reference.get_or_insert(bounds), bounds);
                let readout = primitives.iter().filter_map(|p| match p {
                    GpuPrimitive::ProportionalText(text) => Some(text), _ => None,
                }).last().expect("value text");
                assert!(readout.font_size >= 9.5 * MIN_READOUT_FONT_SCALE * 0.98 - 0.001,
                    "unreadable value: {} at {}", readout.text, readout.font_size);
                assert_eq!(readout.h_align, 0.0, "common short readouts should start beside the arc");
            }
        }
    }

    #[test]
    fn large_centered_knobs_keep_the_full_value_below_the_dial() {
        let mut props = numeric_props(0.0, 8.0, 2.0);
        props.extend([
            ("value".to_string(), Value::Number(4.0)),
            ("label".to_string(), Value::String("harm".to_string())),
            ("font-size".to_string(), Value::Number(10.5)),
            ("value-align".to_string(), Value::Keyword("center".to_string())),
        ]);
        let mut node = test_knob_node(props);
        node.rect.width = 6.0;
        node.rect.height = 4.0;
        let viewport = WidgetViewport { cell_h: 20.0, ..test_viewport() };
        set_state(node.widget_id, KnobNumberState::default());
        let layout = knob_number_component_layout(&node, viewport, "harm", "4.00", true, true);
        let value_band = layout.value_band.unwrap();
        assert_rect_contains(node.rect, layout.knob_rect);
        assert_rect_contains(node.rect, value_band);
        assert!(value_band.row > layout.knob_rect.row + layout.knob_rect.height * 0.862);
        assert_eq!(layout.knob_rect.col + layout.knob_rect.width * 0.5,
            value_band.col + value_band.width * 0.5);
        let primitives = KNOB_NUMBER_WIDGET.build_primitives("knob-number", &node, viewport);
        assert!(primitives.iter().any(|p| matches!(p,
            GpuPrimitive::ProportionalText(text) if text.text == "4.00" && text.h_align == 0.5)));
    }

    #[test]
    fn pan_readout_keeps_its_corner_start_or_below_center_as_values_change() {
        let mut props = numeric_props(-1.0, 1.0, 2.0);
        props.extend([
            ("font-size".to_string(), Value::Number(10.5)),
            ("value-align".to_string(), Value::Keyword("center".to_string())),
        ]);
        let mut node = test_knob_node(props);
        node.rect.width = 5.1;
        node.rect.height = 2.9;
        set_state(node.widget_id, KnobNumberState::default());
        let viewport = WidgetViewport { cell_h: 20.0, ..test_viewport() };
        for (align, h_align) in [("right", 0.0), ("center", 0.5)] {
            node.props.insert("value-align".to_string(), Value::Keyword(align.to_string()));
            let mut anchor = None;
            let mut below_font = None;
            for value in [0.0, -0.02, -1.0, 1.0] {
                node.props.insert("value".to_string(), Value::Number(value));
                let primitives = KNOB_NUMBER_WIDGET.build_primitives("knob-number", &node, viewport);
                let text = primitives.iter().find_map(|p| match p {
                    GpuPrimitive::ProportionalText(text) => Some(text), _ => None,
                }).expect("value readout");
                assert_eq!(text.h_align, h_align);
                let position = (text.row, text.col, text.align_width, text.h_align);
                assert_eq!(*anchor.get_or_insert(position), position);
                if align == "center" {
                    assert_eq!(*below_font.get_or_insert(text.font_size), text.font_size);
                }
            }
        }
    }

    #[test]
    fn hidden_value_does_not_require_a_compact_value_pocket() {
        let node = test_knob_node(HashMap::from([
            ("label".to_string(), Value::String("gain".to_string())),
            ("font-size".to_string(), Value::Number(10.0)),
            ("knob-size".to_string(), Value::Number(1.5)),
        ]));
        let layout =
            knob_number_component_layout(&node, test_viewport(), "gain", "0.00", false, false);

        assert!(layout.value_band.is_none());
        assert_rect_contains(node.rect, layout.knob_rect);
        assert_rect_contains(node.rect, layout.label_band.expect("label band"));
    }

    #[test]
    fn transient_value_does_not_resize_knob() {
        let mut props = numeric_props(0.0, 1.0, 2.0);
        props.extend([
            ("label".to_string(), Value::String("A".to_string())),
            ("font-size".to_string(), Value::Number(10.0)),
        ]);
        let node = test_knob_node(props);
        let hidden =
            knob_number_component_layout(&node, test_viewport(), "A", "0.12", false, false);
        let editing =
            knob_number_component_layout(&node, test_viewport(), "A", "0.12", true, false);
        let persistent =
            knob_number_component_layout(&node, test_viewport(), "A", "0.12", true, true);

        assert_eq!(hidden.knob_rect, editing.knob_rect);
        assert!(editing.value_band.is_some());
        assert!(persistent.knob_rect.height <= hidden.knob_rect.height);
    }

    #[test]
    fn bipolar_values_preserve_dial_geometry() {
        let mut props = numeric_props(-1.0, 1.0, 2.0);
        props.extend([
            ("label".to_string(), Value::String("pan".to_string())),
            ("font-size".to_string(), Value::Number(9.0)),
            ("label-font-size".to_string(), Value::Number(8.0)),
            ("knob-size".to_string(), Value::Number(1.88)),
        ]);
        let mut node = test_knob_node(props);
        node.rect.width = 3.9;
        node.rect.height = 2.35;
        let viewport = test_viewport();
        let positive =
            knob_number_component_layout(&node, viewport, "pan", "0.16", true, true);
        let negative =
            knob_number_component_layout(&node, viewport, "pan", "-0.33", true, true);

        assert_eq!(positive.knob_rect, negative.knob_rect);
        assert_eq!(positive.label_band, negative.label_band);
    }

    #[test]
    fn centered_value_layout_contains_all_three_component_bands() {
        let node = test_knob_node(HashMap::from([
            ("label".to_string(), Value::String("Frequency".to_string())),
            ("font-size".to_string(), Value::Number(10.0)),
            ("label-font-size".to_string(), Value::Number(10.0)),
            ("knob-size".to_string(), Value::Number(30.0)),
            (
                "value-align".to_string(),
                Value::Keyword("center".to_string()),
            ),
        ]));
        let layout = knob_number_component_layout(
            &node,
            test_viewport(),
            "Frequency",
            "191 Hz",
            true,
            true,
        );
        let label_band = layout.label_band.expect("label band");
        let value_band = layout.value_band.expect("value band");

        assert_rect_contains(node.rect, label_band);
        assert_rect_contains(node.rect, layout.knob_rect);
        assert_rect_contains(node.rect, value_band);
        // Label and value may tuck into the arc-free top and bottom of the
        // knob square (above and below the drawn ring), but
        // no further.
        let label_overlap = label_band.row + label_band.height - layout.knob_rect.row;
        assert!(
            label_overlap <= layout.knob_rect.height * 0.08 + 0.000_01,
            "label band overlaps the drawn ring: {layout:?}"
        );
        let knob_bottom = layout.knob_rect.row + layout.knob_rect.height;
        let overlap = knob_bottom - value_band.row;
        assert!(
            overlap <= layout.knob_rect.height * 0.13 + 0.000_01,
            "value band overlaps the drawn arcs: {layout:?}"
        );
        assert_eq!(layout.value_h_align, 0.5);
    }

    #[test]
    fn centered_value_band_reclaims_the_arc_free_bottom_of_a_tall_knob() {
        let mut node = test_knob_node(HashMap::from([
            ("label".to_string(), Value::String("cut".to_string())),
            ("font-size".to_string(), Value::Number(10.8)),
            ("label-font-size".to_string(), Value::Number(9.6)),
            ("knob-size".to_string(), Value::Number(30.0)),
            (
                "value-align".to_string(),
                Value::Keyword("center".to_string()),
            ),
        ]));
        node.rect.width = 4.2;
        node.rect.height = 3.36;
        let viewport = test_viewport();
        let layout = knob_number_component_layout(&node, viewport, "cut", "2500", true, true);
        let value_band = layout.value_band.expect("value band");

        assert_rect_contains(node.rect, layout.knob_rect);
        assert_rect_contains(node.rect, value_band);
        let knob_bottom = layout.knob_rect.row + layout.knob_rect.height;
        // The one-pixel component gap still separates the square from the band.
        let overlap = knob_bottom - value_band.row + 1.0 / viewport.cell_h;
        assert!(
            overlap > 0.0,
            "value band should tuck into the knob square: {layout:?}"
        );
        assert!(
            overlap <= layout.knob_rect.height * 0.13 + 0.000_1,
            "{layout:?}"
        );
        let label_band = layout.label_band.expect("label band");
        let label_overlap =
            label_band.row + label_band.height - layout.knob_rect.row + 1.0 / viewport.cell_h;
        assert!(
            (label_overlap - layout.knob_rect.height * 0.08).abs() < 0.000_1,
            "{layout:?}"
        );
        // The reclaimed height goes to the knob: it is taller than the plain
        // stack (content minus label and value rows) would allow.
        let content_height = node.rect.height - 2.0 / viewport.cell_h;
        let label_band = layout.label_band.expect("label band");
        let plain_stack_knob =
            content_height - label_band.height - value_band.height - 2.0 / viewport.cell_h;
        assert!(
            layout.knob_rect.height > plain_stack_knob + 0.05,
            "{layout:?}"
        );
    }

    #[test]
    fn rich_mod_ranges_emit_base_knob_text_and_range_primitives() {
        let node = test_knob_node(HashMap::from([
            ("label".to_string(), Value::String("cut".to_string())),
            ("value".to_string(), Value::Number(0.0)),
            ("min".to_string(), Value::Number(-1.0)),
            ("max".to_string(), Value::Number(1.0)),
            ("base-value".to_string(), Value::Number(0.0)),
            ("base-min".to_string(), Value::Number(-1.0)),
            ("base-max".to_string(), Value::Number(1.0)),
            ("selected-mod-slot".to_string(), Value::Number(1.0)),
            (
                "mod-ranges".to_string(),
                Value::List(vec![
                    value_cell(mod_range(1.0, 0.5)),
                    value_cell(mod_range(2.0, -0.25)),
                ]),
            ),
        ]));

        let primitives = KNOB_NUMBER_WIDGET.build_primitives("knob-number", &node, test_viewport());
        let base_instances = primitives
            .iter()
            .filter_map(|primitive| match primitive {
                GpuPrimitive::WidgetInstance {
                    widget_type,
                    instance,
                    ..
                } if widget_type == "knob-number" => Some(instance),
                _ => None,
            })
            .collect::<Vec<_>>();
        let range_instances = primitives
            .iter()
            .filter_map(|primitive| match primitive {
                GpuPrimitive::WidgetInstance {
                    widget_type,
                    instance,
                    ..
                } if widget_type == "knob-number-mod-range" => Some(instance),
                _ => None,
            })
            .collect::<Vec<_>>();
        let text = primitives
            .iter()
            .filter_map(|primitive| match primitive {
                GpuPrimitive::ProportionalText(text) => Some(text.text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>();

        assert_eq!(base_instances.len(), 1);
        assert_eq!(base_instances[0].uniform_b[0], 0.0);
        assert_eq!(range_instances.len(), 2);
        assert_eq!(range_instances[0].uniform_b, [0.94, 0.5, 0.75, 1.0]);
        assert!((range_instances[1].uniform_b[0] - 0.905).abs() < 0.000_01);
        assert_eq!(&range_instances[1].uniform_b[1..], &[0.5, 0.375, 0.0]);
        assert!(
            text.contains(&"cut"),
            "knob-number should still emit label/value text primitives: {text:?}"
        );
    }

    /// eseq-hpc: the live modulation dot. It is placed at an *offset* from the
    /// widget's own base — which is what keeps it glued to a knob being
    /// dragged instead of trailing the host's meter-rate sampler — it rides
    /// the base domain (so it still tracks the base while the mods tab
    /// retargets value/min/max to a depth), a zero offset draws nothing, and
    /// it is a pure primitive with no interaction state.
    #[test]
    fn mod_offset_emits_a_live_dot_only_when_modulation_displaces_the_base() {
        let dots = |props: HashMap<String, Value>| {
            let node = test_knob_node(props);
            KNOB_NUMBER_WIDGET
                .build_primitives("knob-number", &node, test_viewport())
                .into_iter()
                .filter_map(|primitive| match primitive {
                    GpuPrimitive::WidgetInstance {
                        widget_type,
                        instance,
                        ..
                    } if widget_type == "knob-number-mod-dot" => Some(instance),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        let base_props = || {
            HashMap::from([
                ("label".to_string(), Value::String("cut".to_string())),
                ("value".to_string(), Value::Number(0.0)),
                ("min".to_string(), Value::Number(-1.0)),
                ("max".to_string(), Value::Number(1.0)),
            ])
        };

        assert!(
            dots(base_props()).is_empty(),
            "no `mod-offset` prop must cost no primitive at all"
        );

        let mut settled = base_props();
        settled.insert("mod-offset".to_string(), Value::Number(0.0));
        assert!(
            dots(settled).is_empty(),
            "an unmodulated param's zero offset draws no dot"
        );

        // Draw order: the dot has to be emitted after the knob's own arc and
        // after the mods-tab range rings, or the arc paints over it — which is
        // most visible when a negative depth puts the dot on the filled side
        // of the arc. Runs are drawn in emission order, so position in this
        // list *is* z-order.
        let mut layered = base_props();
        layered.insert("mod-offset".to_string(), Value::Number(0.5));
        layered.insert("base-value".to_string(), Value::Number(0.0));
        layered.insert("base-min".to_string(), Value::Number(-1.0));
        layered.insert("base-max".to_string(), Value::Number(1.0));
        layered.insert("selected-mod-slot".to_string(), Value::Number(1.0));
        layered.insert(
            "mod-ranges".to_string(),
            Value::List(vec![value_cell(mod_range(1.0, -0.5))]),
        );
        let order = KNOB_NUMBER_WIDGET
            .build_primitives("knob-number", &test_knob_node(layered), test_viewport())
            .into_iter()
            .filter_map(|primitive| match primitive {
                GpuPrimitive::WidgetInstance { widget_type, .. } => Some(widget_type),
                _ => None,
            })
            .collect::<Vec<_>>();
        let dot_at = order
            .iter()
            .position(|widget_type| widget_type == "knob-number-mod-dot")
            .expect("a displaced param emits its dot");
        assert_eq!(
            order.last().map(String::as_str),
            Some("knob-number-mod-dot"),
            "the dot must be drawn above the knob arc and the range rings: {order:?}"
        );
        assert!(
            order
                .iter()
                .position(|widget_type| widget_type == "knob-number")
                .is_some_and(|knob_at| knob_at < dot_at),
            "the knob's own arc comes first: {order:?}"
        );

        let mut modulated = base_props();
        modulated.insert("mod-offset".to_string(), Value::Number(0.5));
        let live = dots(modulated);
        assert_eq!(live.len(), 1);
        assert!(
            (live[0].uniform_b[0] - 0.75).abs() < 0.000_01,
            "the dot sits at base + offset on the arc: {:?}",
            live[0].uniform_b
        );
        assert_eq!(live[0].uniform_b[1], MOD_DOT_RING_RADIUS);
        assert_eq!(
            live[0].uniform_b[2], MOD_DOT_RADIUS,
            "the dot's size is Rust-owned, not baked into the shader",
        );

        // Dragging the knob moves the base; the *same* stale offset has to
        // ride along with it rather than staying where the sampler last saw
        // it, which is what stops a dot flashing beside a moving knob.
        let mut dragged = base_props();
        dragged.insert("value".to_string(), Value::Number(0.5));
        dragged.insert("mod-offset".to_string(), Value::Number(0.5));
        let live = dots(dragged);
        assert_eq!(live.len(), 1);
        assert!(
            (live[0].uniform_b[0] - 1.0).abs() < 0.000_01,
            "the dot follows the dragged base: {:?}",
            live[0].uniform_b
        );

        // Mods tab open: value/min/max carry the depth, base-* carry the base
        // domain, and the dot must follow the base domain.
        let mut depth_edit = base_props();
        depth_edit.insert("value".to_string(), Value::Number(0.25));
        depth_edit.insert("min".to_string(), Value::Number(-1.0));
        depth_edit.insert("max".to_string(), Value::Number(1.0));
        depth_edit.insert("base-value".to_string(), Value::Number(1_000.0));
        depth_edit.insert("base-min".to_string(), Value::Number(0.0));
        depth_edit.insert("base-max".to_string(), Value::Number(2_000.0));
        depth_edit.insert("mod-offset".to_string(), Value::Number(500.0));
        let live = dots(depth_edit);
        assert_eq!(live.len(), 1);
        assert!(
            (live[0].uniform_b[0] - 0.75).abs() < 0.000_01,
            "the dot normalizes against base-min/base-max: {:?}",
            live[0].uniform_b
        );

        // Exponential destinations publish a factor as well, because an
        // offset sampled against a stale base cannot survive a drag: at a
        // 0.5x factor the dot has to halve *this* widget's base, not sit at
        // the displacement the host last measured against another one.
        let mut exponential = base_props();
        exponential.insert("value".to_string(), Value::Number(1_000.0));
        exponential.insert("min".to_string(), Value::Number(0.0));
        exponential.insert("max".to_string(), Value::Number(2_000.0));
        exponential.insert("mod-offset".to_string(), Value::Number(-100.0));
        exponential.insert("mod-scale".to_string(), Value::Number(0.5));
        let live = dots(exponential);
        assert_eq!(live.len(), 1);
        assert!(
            (live[0].uniform_b[0] - 0.25).abs() < 0.000_01,
            "the dot rides the base multiplicatively, ignoring the stale offset: {:?}",
            live[0].uniform_b
        );

        // A neutral factor is what every additive destination publishes, and
        // it must leave the offset path exactly as it was.
        let mut additive = base_props();
        additive.insert("mod-offset".to_string(), Value::Number(0.5));
        additive.insert("mod-scale".to_string(), Value::Number(1.0));
        let live = dots(additive);
        assert_eq!(live.len(), 1);
        assert!(
            (live[0].uniform_b[0] - 0.75).abs() < 0.000_01,
            "a 1.0 factor falls through to the offset: {:?}",
            live[0].uniform_b
        );
    }

    #[test]
    fn metal_knob_receives_normalized_bipolar_origin() {
        let node = test_knob_node(HashMap::from([
            ("label".to_string(), Value::String("pan".to_string())),
            ("value".to_string(), Value::Number(0.5)),
            ("min".to_string(), Value::Number(-1.0)),
            ("max".to_string(), Value::Number(1.0)),
            ("origin".to_string(), Value::Number(0.0)),
        ]));
        let primitives = KNOB_NUMBER_WIDGET.build_primitives("knob-number", &node, test_viewport());
        let instance = primitives
            .iter()
            .find_map(|primitive| match primitive {
                GpuPrimitive::WidgetInstance {
                    widget_type,
                    instance,
                    ..
                } if widget_type == "knob-number" => Some(instance),
                _ => None,
            })
            .expect("knob-number base instance");

        assert_eq!(instance.value_t, 0.75);
        assert_eq!(instance.uniform_a[3], 0.5);
    }

    #[test]
    fn mod_range_arc_uses_display_domain_for_percent_depths() {
        let node = test_knob_node(HashMap::from([
            ("label".to_string(), Value::String("scrub".to_string())),
            ("value".to_string(), Value::Number(100.0)),
            ("min".to_string(), Value::Number(-100.0)),
            ("max".to_string(), Value::Number(100.0)),
            ("base-value".to_string(), Value::Number(0.0)),
            ("base-min".to_string(), Value::Number(-100.0)),
            ("base-max".to_string(), Value::Number(100.0)),
            ("selected-mod-slot".to_string(), Value::Number(1.0)),
            (
                "mod-ranges".to_string(),
                Value::List(vec![value_cell(mod_range(1.0, 100.0))]),
            ),
        ]));

        let primitives = KNOB_NUMBER_WIDGET.build_primitives("knob-number", &node, test_viewport());
        let range = primitives
            .iter()
            .find_map(|primitive| match primitive {
                GpuPrimitive::WidgetInstance {
                    widget_type,
                    instance,
                    ..
                } if widget_type == "knob-number-mod-range" => Some(instance),
                _ => None,
            })
            .expect("full-range scrub modulation depth should emit a range arc");

        assert_eq!(range.uniform_b[1], 0.5);
        assert_eq!(range.uniform_b[2], 1.0);
    }

    #[test]
    fn log_taper_places_mod_range_arcs_at_log_positions() {
        let node = test_knob_node(HashMap::from([
            ("label".to_string(), Value::String("cutoff".to_string())),
            ("taper".to_string(), Value::String("log".to_string())),
            ("value".to_string(), Value::Number(849.0)),
            ("min".to_string(), Value::Number(40.0)),
            ("max".to_string(), Value::Number(18_000.0)),
            ("base-value".to_string(), Value::Number(849.0)),
            ("base-min".to_string(), Value::Number(40.0)),
            ("base-max".to_string(), Value::Number(18_000.0)),
            ("selected-mod-slot".to_string(), Value::Number(1.0)),
            (
                "mod-ranges".to_string(),
                // Depth reaching max: end lands at t=1.0; base sits at the
                // geometric-mean half-travel point, not the linear ~4.5%.
                Value::List(vec![value_cell(mod_range(1.0, 17_151.0))]),
            ),
        ]));

        let primitives = KNOB_NUMBER_WIDGET.build_primitives("knob-number", &node, test_viewport());
        let base = primitives
            .iter()
            .find_map(|primitive| match primitive {
                GpuPrimitive::WidgetInstance {
                    widget_type,
                    instance,
                    ..
                } if widget_type == "knob-number" => Some(instance),
                _ => None,
            })
            .expect("base knob instance");
        let range = primitives
            .iter()
            .find_map(|primitive| match primitive {
                GpuPrimitive::WidgetInstance {
                    widget_type,
                    instance,
                    ..
                } if widget_type == "knob-number-mod-range" => Some(instance),
                _ => None,
            })
            .expect("mod range arc");

        assert!(
            (base.value_t - 0.5).abs() < 0.001,
            "value_t = {}",
            base.value_t
        );
        assert!((range.uniform_b[1] - 0.5).abs() < 0.001);
        assert!((range.uniform_b[2] - 1.0).abs() < 0.001);
    }

    #[test]
    fn outer_mod_range_radius_keeps_stroke_inside_primitive_bounds() {
        let selected_radius = mod_range_ring_radius(0, true);
        let unselected_radius = mod_range_ring_radius(0, false);

        assert!(selected_radius + mod_range_ring_half_width(true) < 1.0);
        assert!(unselected_radius + mod_range_ring_half_width(false) < 1.0);
        assert_eq!(selected_radius, 0.94);
        assert_eq!(unselected_radius, 0.956);
    }

    #[test]
    fn overlong_knob_labels_keep_requested_font_size_and_fade_at_the_edge() {
        let viewport = WidgetViewport {
            cell_w: 10.0,
            cell_h: 20.0,
            ..test_viewport()
        };
        for value_align in [None, Some("center")] {
            let mut label_runs = Vec::new();
            for label in ["rate", "delay modulation"] {
                let mut props = HashMap::from([
                    ("label".to_string(), Value::String(label.to_string())),
                    ("font-size".to_string(), Value::Number(9.5)),
                    ("label-font-size".to_string(), Value::Number(9.0)),
                    ("knob-size".to_string(), Value::Number(3.0)),
                ]);
                if let Some(align) = value_align {
                    props.insert("value-align".to_string(), Value::Keyword(align.to_string()));
                }
                let mut node = test_knob_node(props);
                node.rect.width = 7.0;
                node.rect.height = 3.15;
                set_state(node.widget_id, KnobNumberState::default());
                let primitives = KNOB_NUMBER_WIDGET.build_primitives("knob-number", &node, viewport);
                let label_run = primitives
                    .into_iter()
                    .find_map(|p| match p {
                        GpuPrimitive::ProportionalText(t) if t.text == label => Some(t),
                        _ => None,
                    })
                    .expect("label text primitive");
                assert_eq!(label_run.font_size, 9.0, "label {label:?} must not shrink");
                assert_eq!(label_run.fade_width, label_run.align_width);
                assert!(label_run.fade_width > 0.0 && label_run.fade_width < node.rect.width);
                label_runs.push(label_run);
            }
            // Short label fits without fading; long label triggers TextFade at the edge.
            let short_px = label_runs[0].text.len() as f32 * 5.0;
            let long_px = label_runs[1].text.len() as f32 * 5.0;
            assert!(crate::ui::gpu_scene::TextFade::for_run(&label_runs[0], short_px, viewport.cell_w).is_none());
            assert!(crate::ui::gpu_scene::TextFade::for_run(&label_runs[1], long_px, viewport.cell_w).is_some());
        }
    }

    #[test]
    fn short_label_height_does_not_shrink_label_font_size() {
        let mut node = test_knob_node(HashMap::from([
            ("label".to_string(), Value::String("delay modulation".to_string())),
            ("font-size".to_string(), Value::Number(10.0)),
            ("label-font-size".to_string(), Value::Number(9.5)),
            ("label-height".to_string(), Value::Number(0.5)),
            ("knob-size".to_string(), Value::Number(1.25)),
        ]));
        node.rect.width = 3.8;
        node.rect.height = 1.8;
        let layout = knob_number_component_layout(
            &node,
            test_viewport(),
            "delay modulation",
            "0.50",
            true,
            true,
        );
        assert_eq!(layout.label_font_size, 9.5);
    }
}

fn quantized_value(props: &HashMap<String, Value>, value: f32) -> f32 {
    let min = get_f32_prop(props, "min", 0.0);
    let max = get_f32_prop(props, "max", 1.0);
    let step = get_f32_prop(props, "step", 0.0);
    let clamped = value.clamp(min, max);
    if step.is_finite() && step > 0.0 {
        (min + ((clamped - min) / step).round() * step).clamp(min, max)
    } else {
        clamped
    }
}

/// Knob travel taper: how value-space maps to normalized arc position.
/// `:taper "log"` distributes travel logarithmically (equal arc per octave) —
/// for frequency-like params whose musical action lives in the low decades.
/// `:taper "square"` and `:taper "cube"` are zero-minimum power curves:
/// value grows with the square or cube of travel. Square gives moderate
/// low-value precision; cube reserves half the arc for the bottom eighth of a
/// count-like range (0..127 -> 0..16). Only positional mapping (arc, drag,
/// mod-range rings) tapers; numeric text and typed entry stay in real units.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum KnobTaper {
    Linear,
    Log,
    Square,
    Cube,
}

pub(crate) fn knob_taper(props: &HashMap<String, Value>) -> KnobTaper {
    match props.get("taper") {
        Some(Value::String(taper)) if taper == "log" => KnobTaper::Log,
        Some(Value::String(taper)) if taper == "square" => KnobTaper::Square,
        Some(Value::String(taper)) if taper == "cube" => KnobTaper::Cube,
        _ => KnobTaper::Linear,
    }
}

/// Value → normalized [0,1] position under the taper. Log requires a strictly
/// positive domain; degenerate domains fall back to the linear mapping.
pub(crate) fn taper_normalize(taper: KnobTaper, min: f32, max: f32, value: f32) -> f32 {
    match taper {
        KnobTaper::Log if min > 0.0 && max > min => {
            let ratio = max / min;
            ((value.clamp(min, max) / min).ln() / ratio.ln()).clamp(0.0, 1.0)
        }
        KnobTaper::Square if max > min => ((value.clamp(min, max) - min) / (max - min))
            .sqrt()
            .clamp(0.0, 1.0),
        KnobTaper::Cube if max > min => ((value.clamp(min, max) - min) / (max - min))
            .cbrt()
            .clamp(0.0, 1.0),
        _ => {
            let range = max - min;
            if range == 0.0 {
                0.0
            } else {
                ((value - min) / range).clamp(0.0, 1.0)
            }
        }
    }
}

/// Normalized [0,1] position → value under the taper (inverse of
/// `taper_normalize`).
pub(crate) fn taper_denormalize(taper: KnobTaper, min: f32, max: f32, t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    match taper {
        KnobTaper::Log if min > 0.0 && max > min => min * (max / min).powf(t),
        KnobTaper::Square if max > min => min + (max - min) * t * t,
        KnobTaper::Cube if max > min => min + (max - min) * t * t * t,
        _ => min + (max - min) * t,
    }
}

fn value_scale(props: &HashMap<String, Value>) -> f32 {
    get_f32_prop(props, "value-scale", 1.0).max(0.000001)
}

fn display_value(props: &HashMap<String, Value>, value: f32) -> f32 {
    value * value_scale(props)
}

fn model_value_from_display(props: &HashMap<String, Value>, value: f32) -> f32 {
    value / value_scale(props)
}

fn normalized_value_with_origin(props: &HashMap<String, Value>) -> (f32, f32) {
    let value = quantized_value(props, get_f32_prop(props, "value", 0.0));
    let min = get_f32_prop(props, "min", 0.0);
    let max = get_f32_prop(props, "max", 1.0);
    if max - min > 0.0 {
        let taper = knob_taper(props);
        let value_t = taper_normalize(taper, min, max, value);
        let origin = get_f32_prop(props, "origin", min);
        let origin_t = taper_normalize(taper, min, max, origin);
        (value_t, origin_t)
    } else {
        (0.0, 0.0)
    }
}

fn value_as_f32(value: &Value) -> Option<f32> {
    let value = match value {
        Value::Number(n) => Some(*n as f32),
        Value::ReactiveRef { slot, .. } => Some(crate::reactive::read_float_slot(slot) as f32),
        _ => None,
    }?;
    value.is_finite().then_some(value)
}

fn map_f32(
    map: &HashMap<String, std::rc::Rc<std::cell::RefCell<Value>>>,
    key: &str,
) -> Option<f32> {
    map.get(key).and_then(|value| value_as_f32(&value.borrow()))
}

fn mod_slot_color(slot: i32, selected: bool) -> Color {
    let mut color = match slot {
        1 => Color {
            r: 0.10,
            g: 0.56,
            b: 1.0,
            a: 1.0,
        },
        2 => Color {
            r: 0.96,
            g: 0.50,
            b: 0.18,
            a: 1.0,
        },
        3 => Color {
            r: 0.23,
            g: 0.78,
            b: 0.42,
            a: 1.0,
        },
        4 => Color {
            r: 0.62,
            g: 0.42,
            b: 0.98,
            a: 1.0,
        },
        5 => Color {
            r: 0.00,
            g: 0.78,
            b: 0.86,
            a: 1.0,
        },
        6 => Color {
            r: 0.98,
            g: 0.72,
            b: 0.18,
            a: 1.0,
        },
        7 => Color {
            r: 0.92,
            g: 0.30,
            b: 0.22,
            a: 1.0,
        },
        8 => Color {
            r: 0.18,
            g: 0.70,
            b: 0.95,
            a: 1.0,
        },
        9 => Color {
            r: 0.74,
            g: 0.86,
            b: 0.24,
            a: 1.0,
        },
        10 => Color {
            r: 0.95,
            g: 0.42,
            b: 0.78,
            a: 1.0,
        },
        _ => Color {
            r: 0.85,
            g: 0.85,
            b: 0.85,
            a: 1.0,
        },
    };
    color.a = if selected { 0.95 } else { 0.58 };
    color
}

/// Radius the live modulation dot rides, matching the knob shader's own
/// ring so the dot reads as a marker on the same arc as the base pointer. Keep
/// in sync with `knobRadius` in the knob shaders below.
const MOD_DOT_RING_RADIUS: f32 = 0.64;

/// Arc travel below which the live dot is suppressed: at rest (or with the
/// modulator momentarily at zero) the effective value equals the base value and
/// the dot would just sit under the base pointer.
const MOD_DOT_MIN_TRAVEL: f32 = 0.002;

/// Dot radius in the knob's local (-1..1) space, passed to the shader rather
/// than baked into it. Slightly larger than the base pointer's own notch
/// (0.070) so the live value reads at a glance without the eye mistaking it
/// for the pointer.
const MOD_DOT_RADIUS: f32 = 0.084;

/// Colour of the live modulation dot. Theme-controlled by default
/// (`widget-knob-mod-dot`, tweakable in `content/core/themes.lisp` like any
/// other widget colour) so the accent can be tuned globally; a panel can still
/// override one knob with an explicit `mod-dot-color` prop. Deliberately *not*
/// the modulator slot colour: the dot reads as one consistent "live value"
/// accent across every panel rather than shifting hue with the mods tab.
fn mod_dot_color(props: &HashMap<String, Value>) -> Color {
    resolve_named_color(props, "mod-dot-color", theme::WIDGET_KNOB_MOD_DOT())
}

fn mod_range_ring_half_width(selected: bool) -> f32 {
    // Keep these in sync with the Metal shader's halfWidth constants below;
    // CPU radius clamping relies on the same stroke width to stay in bounds.
    if selected { 0.056 } else { 0.040 }
}

fn mod_range_ring_radius(range_index: usize, selected: bool) -> f32 {
    const OUTER_EDGE_MARGIN: f32 = 0.004;
    // Rings step inward from the outer edge and stop just outside the knob's
    // own active arc (outer edge 0.722 with `knobRadius` 0.64).
    let preferred = (0.98 - (range_index.min(3) as f32 * 0.075)).max(0.76);
    preferred.min(1.0 - mod_range_ring_half_width(selected) - OUTER_EDGE_MARGIN)
}

fn cache_line_height(
    font_size: f32,
    measurer: &dyn crate::layout::TextMeasurer,
    ctx: &MeasureCtx<'_>,
) {
    let height_key = (font_size.to_bits(), ctx.cell_h.to_bits());
    LINE_HEIGHTS.with(|cache| {
        cache
            .borrow_mut()
            .entry(height_key)
            .or_insert_with(|| measurer.line_height_px(font_size) / ctx.cell_h.max(0.000_001));
    });
}

fn cache_font_metrics(
    font_size: f32,
    chars: &str,
    measurer: &dyn crate::layout::TextMeasurer,
    ctx: &MeasureCtx<'_>,
) {
    let width_key = (font_size.to_bits(), ctx.cell_w.to_bits());
    CHAR_WIDTHS.with(|cache| {
        let mut cache = cache.borrow_mut();
        let widths = cache.entry(width_key).or_default();
        for ch in chars.chars() {
            widths.entry(ch).or_insert_with(|| {
                measurer.measure_text_px(&ch.to_string(), font_size) / ctx.cell_w.max(0.000_001)
            });
        }
    });

    cache_line_height(font_size, measurer, ctx);
    let height_key = (font_size.to_bits(), ctx.cell_h.to_bits());
    READOUT_METRICS.with(|cache| {
        let mut cache = cache.borrow_mut();
        let cell_h = ctx.cell_h.max(0.000_001);
        let metrics = cache.entry(height_key).or_insert_with(|| {
            let (above, below) = measurer.text_ink_extents_px(NUMERIC_READOUT_CHARS, font_size);
            ReadoutFontMetrics {
                height: (above + below + 1.0) / cell_h,
                cap_height: measurer.cap_height_px(font_size) / cell_h,
                baseline_offset: (above - below) * 0.5 / cell_h,
                glyph_ink: HashMap::new(),
            }
        });
        for ch in chars.chars() {
            metrics.glyph_ink.entry(ch).or_insert_with(|| {
                let (above, below) = measurer.text_ink_extents_px(&ch.to_string(), font_size);
                (above / cell_h, below / cell_h)
            });
        }
    });
}

fn text_width_cells(text: &str, font_size: f32, cell_w: f32) -> f32 {
    let fallback = font_size * 0.55 / cell_w.max(0.000_001);
    CHAR_WIDTHS.with(|cache| {
        cache
            .borrow()
            .get(&(font_size.to_bits(), cell_w.to_bits()))
            .map(|widths| {
                text.chars()
                    .map(|ch| widths.get(&ch).copied().unwrap_or(fallback))
                    .sum()
            })
            .unwrap_or_else(|| text.chars().count() as f32 * fallback)
    })
}

fn line_height_cells(font_size: f32, cell_h: f32) -> f32 {
    LINE_HEIGHTS.with(|cache| {
        cache
            .borrow()
            .get(&(font_size.to_bits(), cell_h.to_bits()))
            .copied()
            .unwrap_or(font_size * 1.2 / cell_h.max(0.000_001))
    })
}

fn readout_height_cells(font_size: f32, cell_h: f32) -> f32 {
    READOUT_METRICS.with(|cache| cache.borrow()
        .get(&(font_size.to_bits(), cell_h.to_bits())).map(|m| m.height))
        .unwrap_or_else(|| line_height_cells(font_size, cell_h))
}

/// Ink envelope around the fixed numeric baseline, and its offset from cap
/// centering. Neither the baseline nor the anchor follows the current value.
/// Units with descenders fit inside the same numeric band; they never resize
/// the dial or make its geometry differ from an adjacent numeric-only knob.
fn readout_text_metrics(text: &str, font_size: f32, cell_h: f32) -> (f32, f32) {
    READOUT_METRICS.with(|cache| {
        let cache = cache.borrow();
        let Some(metrics) = cache.get(&(font_size.to_bits(), cell_h.to_bits())) else {
            return (line_height_cells(font_size, cell_h), 0.0);
        };
        let (above, below) = text.chars().fold((0.0_f32, 0.0_f32), |(above, below), ch| {
            let (a, b) = metrics.glyph_ink.get(&ch).copied()
                .unwrap_or((metrics.cap_height, (metrics.height - metrics.cap_height).max(0.0)));
            (above.max(a), below.max(b))
        });
        let height = (above - metrics.baseline_offset).max(below + metrics.baseline_offset) * 2.0
            + 1.0 / cell_h.max(0.000_001);
        (height, metrics.cap_height * 0.5 - metrics.baseline_offset)
    })
}

fn compact_overlay_value_text_rect(
    text_rect: Rect,
    pocket_left: f32,
) -> Rect {
    // Both edges are geometry-owned. Value changes may alter formatting, but
    // must never move the readout anchor or switch between corner and below.
    let text_right = text_rect.col + text_rect.width;
    let pocket_left = pocket_left.max(text_rect.col).min(text_right);
    Rect {
        row: text_rect.row,
        col: pocket_left,
        width: (text_right - pocket_left).max(0.0),
        height: text_rect.height,
    }
}

const MIN_READOUT_FONT_SCALE: f32 = 0.8;

fn cursor_x_from_cache(
    text: &str,
    cursor_pos: usize,
    measured_font_size: f32,
    rendered_font_size: f32,
    cell_w: f32,
) -> f32 {
    let key = (measured_font_size.to_bits(), cell_w.to_bits());
    let scale = if measured_font_size > 0.0 {
        rendered_font_size / measured_font_size
    } else {
        1.0
    };
    CHAR_WIDTHS.with(|cw| {
        let cache = cw.borrow();
        if let Some(widths) = cache.get(&key) {
            let fallback = measured_font_size * 0.55 / cell_w;
            text.chars()
                .take(cursor_pos)
                .map(|ch| widths.get(&ch).copied().unwrap_or(fallback))
                .sum::<f32>()
                * scale
        } else {
            cursor_pos as f32 * rendered_font_size * 0.55 / cell_w
        }
    })
}

#[derive(Clone, Copy, Debug)]
struct KnobNumberComponentLayout {
    knob_rect: Rect,
    label_band: Option<Rect>,
    label_font_size: f32,
    value_band: Option<Rect>,
    value_font_size: f32,
    text_rect: Rect,
    value_text_rect: Rect,
    value_h_align: f32,
    value_below: bool,
}

fn fit_font_size(
    text: &str,
    requested_font_size: f32,
    max_width: f32,
    max_height: f32,
    measured_height: f32,
    viewport: WidgetViewport,
) -> f32 {
    if text.is_empty() || requested_font_size <= 0.0 || max_width <= 0.0 || max_height <= 0.0 {
        return 0.0;
    }
    let width = text_width_cells(text, requested_font_size, viewport.cell_w);
    let height = measured_height;
    let width_scale = if width > 0.0 { max_width / width } else { 1.0 };
    let height_scale = if height > 0.0 {
        max_height / height
    } else {
        1.0
    };
    requested_font_size * width_scale.min(height_scale).min(1.0).max(0.0) * 0.98
}

fn knob_number_component_layout(
    node: &LayoutNode,
    viewport: WidgetViewport,
    label: &str,
    value_text: &str,
    value_visible: bool,
    value_persistent: bool,
) -> KnobNumberComponentLayout {
    const CONTENT_INSET_PX: f32 = 1.0;
    const TEXT_RASTER_PAD_PX: f32 = 3.0;
    const COMPONENT_GAP_PX: f32 = 1.0;

    let cell_w = viewport.cell_w.max(0.000_001);
    let cell_h = viewport.cell_h.max(0.000_001);
    let inset_x = (CONTENT_INSET_PX / cell_w).min(node.rect.width * 0.5);
    let inset_y = (CONTENT_INSET_PX / cell_h).min(node.rect.height * 0.5);
    let content = Rect {
        row: node.rect.row + inset_y,
        col: node.rect.col + inset_x,
        width: (node.rect.width - inset_x * 2.0).max(0.0),
        height: (node.rect.height - inset_y * 2.0).max(0.0),
    };
    let text_pad = (TEXT_RASTER_PAD_PX / cell_w).min(content.width * 0.5);
    let text_rect = Rect {
        row: content.row,
        col: content.col + text_pad,
        width: (content.width - text_pad * 2.0).max(0.0),
        height: content.height,
    };

    let font_size = get_f32_prop(&node.props, "font-size", DEFAULT_FONT_SIZE).max(0.0);
    let requested_label_font =
        get_f32_prop(&node.props, "label-font-size", font_size * 0.88).max(0.0);
    let has_label = !label.is_empty();
    let has_value = value_visible && !value_text.is_empty();
    let natural_label_height = if has_label {
        line_height_cells(requested_label_font, cell_h)
    } else {
        0.0
    };
    let requested_label_height = node
        .props
        .get("label-height")
        .and_then(|value| match value {
            Value::Number(height) => Some((*height as f32).max(0.0)),
            _ => None,
        });
    let mut label_height = requested_label_height
        .map(|height| natural_label_height.min(height))
        .unwrap_or(natural_label_height);
    let natural_value_height = if has_value || value_persistent {
        readout_height_cells(font_size, cell_h)
    } else {
        0.0
    };
    let gap = COMPONENT_GAP_PX / cell_h;
    // Reserve a readable short corner budget, including the full percentage
    // range. This reference is identical for every control;
    // current value, range and unit never participate in sizing decisions.
    let min_corner_width = text_width_cells("100%", font_size, cell_w) * MIN_READOUT_FONT_SCALE;
    let corner_start_fraction = 0.5 + MOD_DOT_RADIUS * 0.5;
    let corner_width_limit = ((text_rect.col + text_rect.width - content.col
        - COMPONENT_GAP_PX / cell_w - min_corner_width) / corner_start_fraction)
        * cell_w / cell_h;
    let center_value = matches!(
        node.props.get("value-align"),
        Some(Value::Keyword(align)) if align == "center"
    ) || (value_persistent && corner_width_limit < natural_value_height);
    // Size the dial for an inline readout, independent of the number's width.
    // Formatting happens only after this geometry is fixed.
    // Transient focus/edit values remain overlays so they cannot resize it.
    let reserve_value = value_persistent;
    let mut label_gap = if has_label { gap } else { 0.0 };
    let mut value_gap = if reserve_value { gap } else { 0.0 };
    let mut value_height = if reserve_value {
        natural_value_height
    } else {
        0.0
    };

    let fixed_height = label_height + label_gap + value_gap + value_height;
    if fixed_height > content.height && fixed_height > 0.0 {
        let scale = content.height / fixed_height;
        label_height *= scale;
        label_gap *= scale;
        value_gap *= scale;
        value_height *= scale;
    }

    // The lower-right quadrant is free. Put the readout in its lower portion,
    // leaving clear space around both endpoint markers and the pointer.
    const INLINE_VALUE_OVERLAP_FRACTION: f32 = 0.35;
    // The top of the square is emptier still: the knob's own arc peaks at
    // 0.722 of the half-size, so the top 14% holds nothing but the outermost
    // mod-range ring. The label tucks a little way into that band so it sits
    // tight against the arc instead of floating above the square.
    const CENTER_LABEL_OVERLAP_FRACTION: f32 = 0.08;
    let value_overlap_fraction = if reserve_value {
        if center_value { 0.12 } else { INLINE_VALUE_OVERLAP_FRACTION }
    } else {
        0.0
    };
    let label_overlap_fraction = if has_label {
        CENTER_LABEL_OVERLAP_FRACTION
    } else {
        0.0
    };
    let available_knob_height =
        ((content.height - label_height - label_gap - value_gap - value_height)
            / (1.0 - value_overlap_fraction - label_overlap_fraction))
            .max(0.0);
    let available_square_height =
        ((content.height - label_height - label_gap) / (1.0 - label_overlap_fraction)).max(0.0);
    const DRAWN_KNOB_BOTTOM: f32 = 0.87;
    let available_knob_width_as_height = content.width * cell_w / cell_h;
    // All three knob shaders sweep from the bottom around to the right,
    // leaving the lower-right quadrant empty. The live dot is the largest
    // endpoint marker; convert its shader radius to a fraction of the square
    // and leave an additional pixel for AA.
    const CORNER_INSET_FRACTION: f32 = MOD_DOT_RADIUS * 0.5;
    let max_knob_size = available_knob_height.min(available_square_height)
        .min(available_knob_width_as_height)
        .min(if reserve_value && !center_value { corner_width_limit } else { f32::INFINITY });
    let requested_knob_size = node
        .props
        .get("knob-size")
        .and_then(|value| match value {
            Value::Number(size) => Some(*size as f32),
            _ => None,
        })
        .unwrap_or(max_knob_size)
        .max(0.0);
    let knob_size = requested_knob_size.min(max_knob_size);
    let knob_width = knob_size * cell_h / cell_w;
    let value_overlap = knob_size * value_overlap_fraction;
    let label_overlap = knob_size * label_overlap_fraction;
    let stack_height = label_height + label_gap - label_overlap
        + knob_size.max(knob_size - value_overlap + value_gap + value_height);
    let mut row = content.row + (content.height - stack_height).max(0.0) * 0.5;

    let label_band = has_label.then(|| {
        let band = Rect {
            row,
            col: text_rect.col,
            width: text_rect.width,
            height: label_height,
        };
        row += label_height + label_gap - label_overlap;
        band
    });
    let knob_rect = Rect {
        row,
        col: if center_value {
            content.col + (content.width - knob_width).max(0.0) * 0.5
        } else {
            content.col
        },
        width: knob_width,
        height: knob_size,
    };
    row += knob_size - value_overlap + value_gap;
    const VALUE_KNOB_OVERHANG_PX: f32 = 4.0;
    const VALUE_BOTTOM_INSET_PX: f32 = 5.0;

    let overlay_top = if has_label {
        knob_rect.row
    } else {
        content.row
    };
    let content_bottom = content.row + content.height;
    let near_knob_bottom = (knob_rect.row + knob_rect.height + VALUE_KNOB_OVERHANG_PX / cell_h)
        .min(content_bottom - VALUE_BOTTOM_INSET_PX / cell_h)
        .max(overlay_top);
    let open_sector_left = knob_rect.col
        + knob_rect.width * (0.5 + CORNER_INSET_FRACTION) + COMPONENT_GAP_PX / cell_w;
    let value_text_rect = if !has_value || center_value {
        text_rect
    } else {
        compact_overlay_value_text_rect(text_rect, open_sector_left)
    };
    let value_band = if !has_value {
        None
    } else if reserve_value {
        let value_row = if center_value {
            row.max(knob_rect.row + knob_rect.height * DRAWN_KNOB_BOTTOM + gap)
                .min(content_bottom)
        } else {
            row
        };
        Some(Rect {
            row: value_row,
            col: value_text_rect.col,
            width: value_text_rect.width,
            height: value_height.min((content_bottom - value_row).max(0.0)),
        })
    } else {
        let preferred_bottom = if center_value {
            content_bottom
        } else {
            near_knob_bottom
        }
        .max(overlay_top);
        let overlay_height = natural_value_height.min((preferred_bottom - overlay_top).max(0.0));
        Some(Rect {
            row: preferred_bottom - overlay_height,
            col: value_text_rect.col,
            width: value_text_rect.width,
            height: overlay_height,
        })
    };

    let label_font_size = label_band
        .filter(|band| band.width > 0.0 && band.height > 0.0)
        .map(|_| requested_label_font)
        .unwrap_or(0.0);
    let value_font_size = value_band
        .map(|band| fit_font_size(value_text, font_size, band.width, band.height,
            readout_text_metrics(value_text, font_size, cell_h).0, viewport))
        .unwrap_or(0.0);
    let value_h_align = if center_value {
        0.5
    } else {
        // The corner pocket starts beside the arc endpoint. Keep the text's
        // start there, letting wider values grow into the reserved width.
        0.0
    };

    KnobNumberComponentLayout {
        knob_rect,
        label_band,
        label_font_size,
        value_band,
        value_font_size,
        text_rect,
        value_text_rect,
        value_h_align,
        value_below: center_value,
    }
}

pub struct KnobNumberWidget;
pub static KNOB_NUMBER_WIDGET: KnobNumberWidget = KnobNumberWidget;

/// The `defwidget` that paints the knob ring when one is defined.
pub const KNOB_NUMBER_FACE_WIDGET: &str = "knob-number-face";

/// The face's `:state`, in the order the ring passes their values.
const KNOB_NUMBER_FACE_STATES: [&str; 9] = [
    "plock", "default-t", "origin-t", "arc-slot", "track-slot",
    "track-r", "track-g", "track-b", "track-a",
];

impl WidgetDefinition for KnobNumberWidget {
    fn names(&self) -> &'static [&'static str] {
        &[
            "knob-number",
            "knob-number-mod-range",
            "knob-number-mod-dot",
        ]
    }

    fn size_affecting_props(&self) -> &'static [&'static str] {
        &[
            "width",
            "height",
            "font-size",
            "decimals",
            "step",
            "show-value",
        ]
    }

    fn bindable_props(&self) -> &'static [&'static str] {
        &[
            "value",
            "origin",
            "base-value",
            "base-min",
            "base-max",
            "selected-mod-slot",
            "mod-offset",
            "mod-scale",
            "process-value",
            "mod-range-0-slot",
            "mod-range-0-depth",
            "mod-range-1-slot",
            "mod-range-1-depth",
            "mod-range-2-slot",
            "mod-range-2-depth",
            "mod-range-3-slot",
            "mod-range-3-depth",
            "mod-range-4-slot",
            "mod-range-4-depth",
            "mod-range-5-slot",
            "mod-range-5-depth",
            "mod-range-6-slot",
            "mod-range-6-depth",
            "mod-range-7-slot",
            "mod-range-7-depth",
            "mod-range-8-slot",
            "mod-range-8-depth",
            "mod-range-9-slot",
            "mod-range-9-depth",
            "plock-active",
            "plock-default",
            "plock-color-r",
            "plock-color-g",
            "plock-color-b",
        ]
    }

    fn doc(&self) -> &'static str {
        "The standard labelled parameter knob: a dial with a name above and its value \
below, as on a synth panel. :value is a number in :min..:max (default 0..1); \
:label is the name shown (cut and faded at the right edge when it does not fit); :unit (e.g. \"Hz\", \"dB\", \"%\") follows the number, \
large values compact to k/M, :decimals caps the digits (default 2, fewer for wide \
ranges) and :value-scale multiplies what is shown and typed (0..1 shown as 0..100 \
with :value-scale 100). Drag up (or right, more slowly) to change it, relative to \
the starting value: :drag-cells (default 8) cells of travel cover the whole range. \
When focused, typing digits starts an edit, Enter commits, Esc cancels, and Enter \
alone starts editing the current value. :on-change receives one number, clamped to \
:min..:max and snapped to :step when :step > 0. :taper \"log\" (frequencies), \
\"square\" or \"cube\" spreads the arc unevenly; :origin sets where the arc starts \
(e.g. 0 for a bipolar -1..1 knob). Modulation display: :base-value with \
:mod-offset (or :mod-scale) draws a live dot, :mod-ranges (list of (dict :slot n \
:depth d)) draws range rings, and :plock-active 1 shows a parameter lock. \
:value-align :center puts the value under the dial; :show-value false hides it. \
Colours: :arc-color, :track-color, :text-color, :label-color; :font-size, \
:label-font-size. It is 5.2 by 2.8 cells by default. The -mod-range and -mod-dot \
names are internal draw passes. Example: \
(knob-number :label \"Cutoff\" :value cutoff :min 20 :max 20000 :taper \"log\" \
:unit \"Hz\" :on-change (lambda (v) (set! cutoff v)))"
    }

    fn completion_props(&self) -> &'static [&'static str] {
        &[
            "value", "min", "max", "label", "unit", "decimals", "value-scale", "step",
            "taper", "origin", "drag-cells", "on-change", "show-value", "value-align",
            "font-size", "label-font-size", "label-height", "arc-color", "track-color",
            "text-color", "label-color", "cursor-color", "edit-color", "focus-color",
            "base-value", "base-min", "base-max", "mod-offset", "mod-scale", "mod-ranges",
            "selected-mod-slot", "mod-dot-color", "process-value", "plock-active",
            "plock-default", "plock-color-r", "plock-color-g", "plock-color-b", "width",
            "height",
        ]
    }

    fn measure(
        &self,
        node: &Value,
        _children: &[&Value],
        _constraints: Constraints,
        ctx: &MeasureCtx<'_>,
        _measure_child: &mut dyn FnMut(&Value, Constraints) -> Option<Size>,
    ) -> Option<Size> {
        if let Some(measurer) = ctx.text_measurer {
            let font_size = get_prop_num(node, "font-size")
                .map(f64_to_f32)
                .unwrap_or(ctx.inherited_font_size);
            let label_size = get_prop_num(node, "label-font-size")
                .map(f64_to_f32)
                .unwrap_or(font_size * 0.88);
            let unit = get_prop_str(node, "unit");
            let mut value_chars = String::from(NUMERIC_READOUT_CHARS);
            if let Some(unit) = unit {
                value_chars.push_str(&unit);
            }
            cache_font_metrics(font_size, &value_chars, measurer, ctx);
            cache_line_height(label_size, measurer, ctx);
        }
        Some(Size {
            width: get_prop_num(node, "width").map(f64_to_f32).unwrap_or(5.2),
            height: get_prop_num(node, "height").map(f64_to_f32).unwrap_or(2.8),
        })
    }

    fn captures_drag(&self) -> bool {
        true
    }

    fn unclamped_drag(&self) -> bool {
        true
    }

    fn hidden_drag(&self) -> bool {
        true
    }

    fn begin_gesture(
        &self,
        node: &LayoutNode,
        local_col: f32,
        local_row: f32,
        _modifiers: KeyModifiers,
    ) -> Option<Value> {
        let value = get_f32_prop(&node.props, "value", 0.0);
        Some(Value::List(vec![
            std::rc::Rc::new(std::cell::RefCell::new(Value::Number(value as f64))),
            std::rc::Rc::new(std::cell::RefCell::new(Value::Number(local_col as f64))),
            std::rc::Rc::new(std::cell::RefCell::new(Value::Number(local_row as f64))),
        ]))
    }

    fn mouse_event(
        &self,
        node: &LayoutNode,
        mouse_kind: MouseEventKind,
        local_col: f32,
        local_row: f32,
        _drag_start: Option<(f32, f32)>,
        gesture: Option<&Value>,
        _modifiers: KeyModifiers,
        _cell_w: f32,
        _cell_h: f32,
    ) -> MouseEventOutcome {
        match mouse_kind {
            MouseEventKind::Down(MouseButton::Left) => {
                let mut state = get_state(node.widget_id);
                state.editing = false;
                set_state(node.widget_id, state);
                MouseEventOutcome::Consume
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                let Some(Value::List(gesture_list)) = gesture else {
                    return MouseEventOutcome::Consume;
                };
                let Some(start_value) = gesture_list.first().and_then(|v| match &*v.borrow() {
                    Value::Number(n) => Some(*n as f32),
                    _ => None,
                }) else {
                    return MouseEventOutcome::Consume;
                };
                let Some(start_col) = gesture_list.get(1).and_then(|v| match &*v.borrow() {
                    Value::Number(n) => Some(*n as f32),
                    _ => None,
                }) else {
                    return MouseEventOutcome::Consume;
                };
                let Some(start_row) = gesture_list.get(2).and_then(|v| match &*v.borrow() {
                    Value::Number(n) => Some(*n as f32),
                    _ => None,
                }) else {
                    return MouseEventOutcome::Consume;
                };

                let min = get_f32_prop(&node.props, "min", 0.0);
                let max = get_f32_prop(&node.props, "max", 1.0);
                let dx = local_col - start_col;
                let dy = start_row - local_row;
                let drag_cells = get_f32_prop(&node.props, "drag-cells", 8.0).max(1.0);
                let normalized_delta = ((dy * 1.0) + (dx * 0.15)) / drag_cells;
                let new_value = match knob_taper(&node.props) {
                    // Preserve the historical unclamped-linear drag exactly:
                    // the intermediate value may overshoot the range and is
                    // clamped by quantized_value.
                    KnobTaper::Linear => {
                        let range = (max - min).max(0.0001);
                        start_value + normalized_delta * range
                    }
                    taper => {
                        let start_t = taper_normalize(taper, min, max, start_value);
                        taper_denormalize(taper, min, max, start_t + normalized_delta)
                    }
                };
                let new_value = quantized_value(&node.props, new_value);
                MouseEventOutcome::Dispatch(WidgetEvent::Custom(Value::Number(new_value as f64)))
            }
            _ => MouseEventOutcome::Consume,
        }
    }

    fn key_event(&self, node: &LayoutNode, key: WidgetKeyEvent) -> Option<WidgetEvent> {
        let mut state = get_state(node.widget_id);
        let value = get_f32_prop(&node.props, "value", 0.0);
        match key.code {
            KeyCode::Char(c)
                if (c.is_ascii_digit() || c == '-' || (state.editing && c == '.'))
                    && (key.modifiers.is_empty() || key.modifiers == KeyModifiers::SHIFT) =>
            {
                if !state.editing {
                    state.editing = true;
                    state.edit_text.clear();
                    state.cursor_pos = 0;
                }
                state.edit_text.insert(state.cursor_pos, c);
                state.cursor_pos += 1;
                set_state(node.widget_id, state);
                Some(WidgetEvent::Custom(Value::Nil))
            }
            KeyCode::Backspace if state.editing => {
                if state.cursor_pos > 0 {
                    state.cursor_pos -= 1;
                    state.edit_text.remove(state.cursor_pos);
                }
                if state.edit_text.is_empty() {
                    state.editing = false;
                }
                set_state(node.widget_id, state);
                Some(WidgetEvent::Custom(Value::Nil))
            }
            KeyCode::Left if state.editing => {
                state.cursor_pos = state.cursor_pos.saturating_sub(1);
                set_state(node.widget_id, state);
                Some(WidgetEvent::Custom(Value::Nil))
            }
            KeyCode::Right if state.editing => {
                state.cursor_pos = (state.cursor_pos + 1).min(state.edit_text.len());
                set_state(node.widget_id, state);
                Some(WidgetEvent::Custom(Value::Nil))
            }
            KeyCode::Enter => {
                if state.editing {
                    let min = get_f32_prop(&node.props, "min", 0.0);
                    let max = get_f32_prop(&node.props, "max", 1.0);
                    let parsed = state
                        .edit_text
                        .parse::<f64>()
                        .map(|value| model_value_from_display(&node.props, value as f32) as f64)
                        .unwrap_or(value as f64)
                        .clamp(min as f64, max as f64);
                    let parsed = quantized_value(&node.props, parsed as f32) as f64;
                    state.editing = false;
                    state.edit_text.clear();
                    state.cursor_pos = 0;
                    set_state(node.widget_id, state);
                    Some(WidgetEvent::Custom(Value::Number(parsed)))
                } else {
                    state.editing = true;
                    state.edit_text = display_value(&node.props, value).to_string();
                    state.cursor_pos = state.edit_text.len();
                    set_state(node.widget_id, state);
                    Some(WidgetEvent::Custom(Value::Nil))
                }
            }
            KeyCode::Esc => {
                state.editing = false;
                state.edit_text.clear();
                state.cursor_pos = 0;
                set_state(node.widget_id, state);
                Some(WidgetEvent::Custom(Value::Nil))
            }
            _ => None,
        }
    }

    fn handle_event(&self, node: &LayoutNode, event: WidgetEvent) -> Option<EventOutput> {
        let new_value = match event {
            WidgetEvent::SetNormalized(t) => {
                let min = get_f32_prop(&node.props, "min", 0.0);
                let max = get_f32_prop(&node.props, "max", 1.0);
                taper_denormalize(knob_taper(&node.props), min, max, t)
            }
            WidgetEvent::Custom(Value::Number(n)) => n as f32,
            WidgetEvent::Custom(Value::Nil) => return None,
            _ => return None,
        };
        let new_value = quantized_value(&node.props, new_value);
        let previous = get_f32_prop(&node.props, "value", 0.0);
        let min = get_f32_prop(&node.props, "min", 0.0);
        let max = get_f32_prop(&node.props, "max", 1.0);
        if should_trigger_integer_haptic(node.widget_id, previous, new_value, min, max) {
            trigger_level_change_haptic();
        }
        let callback = node.props.get("on-change")?.clone();
        Some(EventOutput {
            callback,
            args: vec![Value::Number(new_value as f64)],
        })
    }

    fn tui_render(&self, props: &HashMap<String, Value>, rect: Rect, buf: &mut CellBuffer) {
        let label = props
            .get("label")
            .and_then(|v| match v {
                Value::String(s) => Some(s.as_str()),
                _ => None,
            })
            .unwrap_or("");
        let value = quantized_value(props, get_f32_prop(props, "value", 0.0));
        let decimals = display_decimals(props);
        let show_value = !matches!(props.get("show-value"), Some(Value::Bool(false)));
        let text = if show_value {
            format!("{} {}", label, format_display(props, value, decimals))
        } else {
            label.to_string()
        };
        let fg = Color {
            r: 0.9,
            g: 0.9,
            b: 0.9,
            a: 1.0,
        };
        let row = rect.row.round() as u16;
        let col_start = rect.col.round() as u16;
        for (i, ch) in text.chars().enumerate() {
            let c = col_start + i as u16;
            if c >= col_start + rect.width.round() as u16 {
                break;
            }
            buf.set(row, c, styled_cell(ch, fg, None));
        }
    }

    fn renders_own_focus(&self) -> bool {
        true
    }

    fn fragment_shader(
        &self,
        widget_type: &str,
        backend: super::ShaderBackend,
    ) -> Option<&'static str> {
        match widget_type {
            "knob-number" => KNOB_NUMBER_SHADER.source(backend),
            "knob-number-mod-range" => KNOB_NUMBER_MOD_RANGE_SHADER.source(backend),
            "knob-number-mod-dot" => KNOB_NUMBER_MOD_DOT_SHADER.source(backend),
            _ => None,
        }
    }

    fn focus_decoration(&self, node: &LayoutNode) -> FocusDecoration {
        FocusDecoration::Corners(FocusCornerStyle::new(resolve_named_color(
            &node.props,
            "focus-color",
            knob_edit_color(&node.props),
        )))
    }

    fn build_primitives(
        &self,
        widget_type: &str,
        node: &LayoutNode,
        viewport: WidgetViewport,
    ) -> Vec<GpuPrimitive> {
        let value = quantized_value(&node.props, get_f32_prop(&node.props, "value", 0.0));
        let decimals = display_decimals(&node.props);
        let state = get_state(node.widget_id);
        let is_focused = viewport.focused_widget_id == Some(node.widget_id);
        let show_value = !matches!(node.props.get("show-value"), Some(Value::Bool(false)));
        let text_color = resolve_named_color(
            &node.props,
            "text-color",
            Color {
                r: 0.90,
                g: 0.90,
                b: 0.92,
                a: 1.0,
            },
        );
        let label_color = resolve_named_color(
            &node.props,
            "label-color",
            Color {
                r: 0.52,
                g: 0.52,
                b: 0.55,
                a: 1.0,
            },
        );
        let edit_color = knob_edit_color(&node.props);
        let cursor_color = resolve_named_color(
            &node.props,
            "cursor-color",
            Color {
                r: 1.0,
                g: 0.95,
                b: 0.25,
                a: 1.0,
            },
        );
        let plock_active = get_f32_prop(&node.props, "plock-active", 0.0) > 0.5;
        let plock_color = Color {
            r: get_f32_prop(&node.props, "plock-color-r", 0.270_588_25),
            g: get_f32_prop(&node.props, "plock-color-g", 0.784_313_74),
            b: get_f32_prop(&node.props, "plock-color-b", 0.862_745_1),
            a: 1.0,
        };
        // An :arc-color / :track-color that parses replaces the theme slot.
        let own_color = |prop: &str| node.props.get(prop).and_then(theme::parse_color_value);
        let own_arc = own_color("arc-color");
        let own_track = own_color("track-color");
        let arc_color = if plock_active {
            plock_color
        } else {
            own_arc.unwrap_or_else(theme::WIDGET_KNOB_FILLED)
        };
        let track_color = own_track.unwrap_or_else(theme::WIDGET_KNOB_TRACK);
        let formatted = format_display(&node.props, value, decimals);
        let (mut display_text, fg) = if state.editing {
            (state.edit_text.clone(), edit_color)
        } else if is_focused {
            (formatted, edit_color)
        } else if plock_active {
            (formatted, plock_color)
        } else {
            (formatted, text_color)
        };
        let label = node
            .props
            .get("label")
            .and_then(|value| match value {
                Value::String(label) => Some(label.as_str()),
                _ => None,
            })
            .unwrap_or("");
        let value_visible = show_value || state.editing || is_focused;
        let font_size = get_f32_prop(&node.props, "font-size", DEFAULT_FONT_SIZE);
        let mut component_layout = knob_number_component_layout(
            node,
            viewport,
            label,
            &display_text,
            value_visible,
            show_value,
        );
        if value_visible && !state.editing {
            let budget = component_layout.value_text_rect.width;
            if !component_layout.value_below || text_width_cells(&display_text, font_size, viewport.cell_w) > budget {
                display_text = format_display_to_fit(
                    &node.props, value, decimals, font_size, viewport.cell_w, budget,
                ).or_else(|| format_display_to_fit(
                    &node.props, value, decimals, font_size, viewport.cell_w, budget / MIN_READOUT_FONT_SCALE,
                )).unwrap_or_else(|| {
                    // If even a compact value needs smaller type, optional
                    // unit spacing must not make it smaller still.
                    format_display_with_precision(&node.props, value, decimals, 1, false)
                });
            }
            component_layout = knob_number_component_layout(
                node, viewport, label, &display_text, value_visible, show_value,
            );
        }
        let knob_rect = component_layout.knob_rect;
        let (ndc_min, ndc_max) = ndc_bounds(knob_rect, viewport);
        let px_w = knob_rect.width * viewport.cell_w;
        let px_h = knob_rect.height * viewport.cell_h;
        let min = get_f32_prop(&node.props, "min", 0.0);
        let max = get_f32_prop(&node.props, "max", 1.0);
        let taper = knob_taper(&node.props);
        let (value_t, origin_t) = normalized_value_with_origin(&node.props);
        let default_t = if (max - min).abs() > 0.000_001 {
            taper_normalize(
                taper,
                min,
                max,
                get_f32_prop(&node.props, "plock-default", value),
            )
        } else {
            0.0
        };
        // The face paints a part with its theme slot (so a package's material)
        // only where the knob would use the slot's colour.
        let flag = |on: bool| if on { 1.0 } else { 0.0 };
        let ring = super::sdf_widget::face_primitive(
            KNOB_NUMBER_FACE_WIDGET,
            &node.props,
            &KNOB_NUMBER_FACE_STATES,
            &[
                flag(plock_active),
                default_t,
                origin_t,
                flag(!plock_active && own_arc.is_none()),
                flag(own_track.is_none()),
                track_color.r,
                track_color.g,
                track_color.b,
                track_color.a,
            ],
            knob_rect,
            viewport,
            value_t,
            [arc_color.to_rgba(), [0.0; 4]],
        )
        .unwrap_or_else(|| {
            GpuPrimitive::WidgetInstance {
                widget_type: widget_type.to_string(),
                instance: WidgetInstance {
                    ndc_min,
                    ndc_max,
                    value_t,
                    orientation: 0.0,
                    itime: viewport.time_seconds,
                    uniform_a: [flag(is_focused), flag(plock_active), default_t, origin_t],
                    uniform_b: [0.0; 4],
                    uniform_c: [0.0; 4],
                    uniform_d: [0.0; 4],
                    color_a: arc_color.to_rgba(),
                    color_b: track_color.to_rgba(),
                    color_c: edit_color.to_rgba(),
                    color_d: plock_color.to_rgba(),
                    corner_radius: 0.0,
                    pixel_aspect: if px_h > 0.0 { px_w / px_h } else { 1.0 },
                },
                is_background: false,
            }
        });
        let mut prims = vec![ring];

        let base_min = node
            .props
            .get("base-min")
            .and_then(value_as_f32)
            .unwrap_or_else(|| get_f32_prop(&node.props, "min", 0.0));
        let base_max = node
            .props
            .get("base-max")
            .and_then(value_as_f32)
            .unwrap_or_else(|| get_f32_prop(&node.props, "max", 1.0));
        let base_value = node
            .props
            .get("base-value")
            .and_then(value_as_f32)
            .unwrap_or(value);
        let base_range = base_max - base_min;
        let selected_slot = node
            .props
            .get("selected-mod-slot")
            .and_then(value_as_f32)
            .unwrap_or(0.0)
            .round() as i32;
        if base_range.abs() > 0.000_001 {
            let base_t = taper_normalize(taper, base_min, base_max, base_value);
            let mut ranges = Vec::new();

            if let Some(Value::List(mod_ranges)) = node.props.get("mod-ranges") {
                for range in mod_ranges {
                    if let Value::Map(map) = &*range.borrow()
                        && let (Some(slot), Some(depth)) =
                            (map_f32(map, "slot"), map_f32(map, "depth"))
                    {
                        ranges.push((slot, depth));
                    }
                }
            }
            for idx in 0..10 {
                let slot_key = format!("mod-range-{idx}-slot");
                let depth_key = format!("mod-range-{idx}-depth");
                if let (Some(slot), Some(depth)) = (
                    node.props.get(&slot_key).and_then(value_as_f32),
                    node.props.get(&depth_key).and_then(value_as_f32),
                ) {
                    ranges.push((slot, depth));
                }
            }

            for (range_index, (slot_f, depth)) in ranges.into_iter().enumerate() {
                let slot = slot_f.round() as i32;
                if slot <= 0 {
                    continue;
                }
                let end_t = taper_normalize(taper, base_min, base_max, base_value + depth);
                let selected = slot == selected_slot;
                let color = mod_slot_color(slot, selected);
                prims.push(GpuPrimitive::WidgetInstance {
                    widget_type: "knob-number-mod-range".to_string(),
                    instance: WidgetInstance {
                        ndc_min,
                        ndc_max,
                        value_t,
                        orientation: 0.0,
                        itime: viewport.time_seconds,
                        uniform_a: [if is_focused { 1.0 } else { 0.0 }, 0.0, 0.0, 0.0],
                        uniform_b: [
                            mod_range_ring_radius(range_index, selected),
                            base_t,
                            end_t,
                            if selected { 1.0 } else { 0.0 },
                        ],
                        uniform_c: [0.0; 4],
                        uniform_d: [0.0; 4],
                        color_a: [color.r, color.g, color.b, color.a],
                        color_b: [track_color.r, track_color.g, track_color.b, track_color.a],
                        color_c: [edit_color.r, edit_color.g, edit_color.b, edit_color.a],
                        color_d: [0.0; 4],
                        corner_radius: 0.0,
                        pixel_aspect: if px_h > 0.0 { px_w / px_h } else { 1.0 },
                    },
                    is_background: false,
                });
            }
        }

        // Live modulation dot (eseq-hpc). Purely read-only telemetry: the host
        // publishes how far modulation currently pushes the param from its
        // base, and the dot is drawn at that displacement from *this* widget's
        // own base — a thin marker riding the same ring as the base pointer.
        // It is never hit-tested and never written back into widget state, so
        // the solid base pointer stays the drag target and a drag on a
        // modulated knob still edits the base value. The mods-tab range arcs
        // above are untouched.
        //
        // The prop is an offset rather than an absolute value on purpose: the
        // host samples modulation at meter rate, so an absolute value would
        // trail a drag by up to a tick and flash a dot beside a knob nothing
        // is modulating. An offset rides along with the base instead, and an
        // unmodulated param's offset is exactly zero.
        //
        // `base + offset` only composes with a moving base for *additive*
        // modulation. Exponential destinations (an octaves-mode filter cutoff)
        // also publish `mod-scale` = 2^octaves, and there the displacement
        // rides the base multiplicatively: a +2-octave lane sampled at 1 kHz
        // has to draw at 32 kHz once the base is dragged to 8 kHz, not at
        // 11 kHz. `mod-scale` is exactly 1.0 for additive destinations and
        // absent for panels that publish no scale field, so both fall through
        // to the offset. One factor is always enough — the host collapses
        // every lane of one destination into a single mode.
        let mod_scale = node
            .props
            .get("mod-scale")
            .and_then(value_as_f32)
            .filter(|scale| *scale != 1.0 && scale.is_finite());
        if let Some(offset) = node.props.get("mod-offset").and_then(value_as_f32)
            && base_range.abs() > 0.000_001
            && (offset != 0.0 || mod_scale.is_some())
        {
            let modulated = match mod_scale {
                Some(scale) => base_value * scale,
                None => base_value + offset,
            };
            let base_t = taper_normalize(taper, base_min, base_max, base_value);
            let mod_t = taper_normalize(taper, base_min, base_max, modulated);
            if (mod_t - base_t).abs() > MOD_DOT_MIN_TRAVEL {
                let color = mod_dot_color(&node.props);
                prims.push(GpuPrimitive::WidgetInstance {
                    widget_type: "knob-number-mod-dot".to_string(),
                    instance: WidgetInstance {
                        ndc_min,
                        ndc_max,
                        value_t,
                        orientation: 0.0,
                        itime: viewport.time_seconds,
                        uniform_a: [0.0; 4],
                        uniform_b: [mod_t, MOD_DOT_RING_RADIUS, MOD_DOT_RADIUS, 0.0],
                        uniform_c: [0.0; 4],
                        uniform_d: [0.0; 4],
                        color_a: [color.r, color.g, color.b, color.a],
                        color_b: [0.0; 4],
                        color_c: [0.0; 4],
                        color_d: [0.0; 4],
                        corner_radius: 0.0,
                        pixel_aspect: if px_h > 0.0 { px_w / px_h } else { 1.0 },
                    },
                    is_background: false,
                });
            }
        }

        // Process effective value (eseq-p1kg): a second dot in the process
        // accent, at the absolute value a step process last wrote onto this
        // param. Absolute rather than an offset because the scheduler
        // publishes what the instrument received; the knob keeps showing the
        // editable base and the dot rides the arc beside it.
        if let Some(process_value) = node.props.get("process-value").and_then(value_as_f32)
            && base_range.abs() > 0.000_001
            && process_value.is_finite()
        {
            let base_t = taper_normalize(taper, base_min, base_max, base_value);
            let proc_t = taper_normalize(taper, base_min, base_max, process_value);
            if (proc_t - base_t).abs() > MOD_DOT_MIN_TRAVEL {
                let color = theme::PROCESS_LANE_ACCENT();
                prims.push(GpuPrimitive::WidgetInstance {
                    widget_type: "knob-number-mod-dot".to_string(),
                    instance: WidgetInstance {
                        ndc_min,
                        ndc_max,
                        value_t,
                        orientation: 0.0,
                        itime: viewport.time_seconds,
                        uniform_a: [0.0; 4],
                        uniform_b: [proc_t, MOD_DOT_RING_RADIUS, MOD_DOT_RADIUS, 0.0],
                        uniform_c: [0.0; 4],
                        uniform_d: [0.0; 4],
                        color_a: [color.r, color.g, color.b, color.a],
                        color_b: [0.0; 4],
                        color_c: [0.0; 4],
                        color_d: [0.0; 4],
                        corner_radius: 0.0,
                        pixel_aspect: if px_h > 0.0 { px_w / px_h } else { 1.0 },
                    },
                    is_background: false,
                });
            }
        }

        if let Some(label_band) = component_layout.label_band
            && component_layout.label_font_size >= 0.5
        {
            prims.push(GpuPrimitive::ProportionalText(
                GpuProportionalTextPrimitive {
                    row: label_band.row + label_band.height * 0.5 - 0.5,
                    col: component_layout.text_rect.col,
                    align_width: component_layout.text_rect.width,
                    h_align: if component_layout.value_below { 0.5 } else { 0.0 },
                    text: label.to_string(),
                    font_size: component_layout.label_font_size,
                    scale: 1.0,
                    fg: label_color,
                    bg: Color {
                        r: 0.0,
                        g: 0.0,
                        b: 0.0,
                        a: 0.0,
                    },
                    face: crate::ui::glyph_atlas::TextFace::Regular,
                    // A label wider than its knob fades out at the edge instead
                    // of shrinking to a smaller font size than its neighbours.
                    fade_width: component_layout.text_rect.width,
                },
            ));
        }

        if let Some(value_band) = component_layout.value_band
            && component_layout.value_font_size >= 0.5
        {
            prims.push(GpuPrimitive::ProportionalText(
                GpuProportionalTextPrimitive {
                    row: value_band.row + value_band.height * 0.5 - 0.5
                        - readout_text_metrics(&display_text, font_size, viewport.cell_h).1
                            * component_layout.value_font_size / font_size.max(0.000_001),
                    col: component_layout.value_text_rect.col,
                    align_width: component_layout.value_text_rect.width,
                    h_align: component_layout.value_h_align,
                    text: display_text.clone(),
                    font_size: component_layout.value_font_size,
                    scale: 1.0,
                    fg,
                    bg: Color {
                        r: 0.0,
                        g: 0.0,
                        b: 0.0,
                        a: 0.0,
                    },
                    face: crate::ui::glyph_atlas::TextFace::Regular,
                    fade_width: 0.0,
                },
            ));
        }

        if is_focused
            && state.editing
            && let Some(value_band) = component_layout.value_band
            && component_layout.value_font_size >= 0.5
        {
            let requested_value_font =
                get_f32_prop(&node.props, "font-size", DEFAULT_FONT_SIZE).max(0.0);
            let text_scale = if requested_value_font > 0.0 {
                component_layout.value_font_size / requested_value_font
            } else {
                1.0
            };
            let text_width =
                text_width_cells(&display_text, requested_value_font, viewport.cell_w) * text_scale;
            let text_left = component_layout.value_text_rect.col
                + (component_layout.value_text_rect.width - text_width).max(0.0)
                    * component_layout.value_h_align;
            let cursor_x = cursor_x_from_cache(
                &display_text,
                state.cursor_pos,
                requested_value_font,
                component_layout.value_font_size,
                viewport.cell_w,
            );
            let cursor_width =
                (1.0 / viewport.cell_w.max(0.000_001)).min(component_layout.value_text_rect.width);
            let cursor_col = (text_left + cursor_x).clamp(
                component_layout.value_text_rect.col,
                component_layout.value_text_rect.col + component_layout.value_text_rect.width
                    - cursor_width,
            );
            prims.push(GpuPrimitive::Rect(GpuRectPrimitive {
                rect: Rect {
                    row: value_band.row + value_band.height * 0.08,
                    col: cursor_col,
                    width: cursor_width,
                    height: value_band.height * 0.84,
                },
                color: cursor_color,
            }));
        }

        prims
    }
}

const KNOB_NUMBER_SHADER: super::ShaderSources = super::ShaderSources::both(
    r#"
fragment float4 widget_frag(WidgetVaryings in [[stage_in]])
{
    float2 uv = in.uv;
    float2 p = float2((uv.x - 0.5) * 2.0, (uv.y - 0.5) * 2.0);
    float r = length(p);
    float a = atan2(p.y, p.x);

    float start = 1.57079633;
    float sweep = 4.71238898;
    float rel = fmod((a - start + 6.2831853), 6.2831853);
    float inRange = step(rel, sweep);
    float valueRel = sweep * clamp(in.value_t, 0.0, 1.0);
    float originRel = sweep * clamp(in.uniform_a.w, 0.0, 1.0);
    float fillLo = min(valueRel, originRel);
    float fillHi = max(valueRel, originRel);
    float fillSpan = fillHi - fillLo;
    float active = step(fillLo, rel) * step(rel, fillHi) * step(0.001, fillSpan);

    float knobRadius = 0.64;
    float ring = abs(r - knobRadius) - 0.070;
    float activeRing = abs(r - knobRadius) - 0.082;
    float aa = max(fwidth(r), 0.0015);
    float ringMask = smoothstep(aa, -aa, ring) * inRange;
    float activeMask = smoothstep(aa, -aa, activeRing) * inRange * active;
    float glowRing = abs(r - knobRadius) - 0.150;
    float glowMask = smoothstep(aa * 4.0, -aa * 4.0, glowRing) * inRange * active * step(0.5, in.uniform_a.y);
    float trackMask = ringMask * (1.0 - active);

    float notchAngle = start + valueRel;
    float2 n = float2(cos(notchAngle), sin(notchAngle));
    float notch = length(p - n * knobRadius) - 0.070;
    float notchMask = smoothstep(aa, -aa, notch);
    float lineAlong = dot(p, n);
    float lineAcross = abs(p.x * n.y - p.y * n.x);
    float lineSegment = step(0.0, lineAlong) * step(lineAlong, 0.58);
    float line = lineAcross - 0.070;
    float lineMask = smoothstep(aa, -aa, line) * lineSegment;
    float defaultAngle = start + sweep * clamp(in.uniform_a.z, 0.0, 1.0);
    float2 dn = float2(cos(defaultAngle), sin(defaultAngle));
    float defaultNotch = length(p - dn * knobRadius) - 0.046;
    float defaultMask = smoothstep(aa, -aa, defaultNotch)
        * step(0.5, in.uniform_a.y)
        * step(0.01, abs(in.uniform_a.z - in.value_t));

    float4 col = float4(0.0);
    col = mix(col, float4(in.color_d.rgb, 0.20), glowMask);
    col = mix(col, in.color_b, trackMask);
    col = mix(col, in.color_a, activeMask);
    col = mix(col, in.color_b, lineMask);
    col = mix(col, in.color_a, notchMask);
    col = mix(col, float4(0.36, 0.36, 0.41, 0.95), defaultMask);
    if (col.a < 0.01) { discard_fragment(); }
    return col;
}
"#,
    super::wgsl::KNOB_NUMBER_SHADER,
);

/// Live modulation marker (eseq-hpc): one small dot on the knob's ring at
/// the effective value's arc position. `uniform_b.x` is the normalized value,
/// `uniform_b.y` the ring radius (kept equal to the knob shader's `knobRadius`
/// so the dot rides the same arc as the base pointer).
const KNOB_NUMBER_MOD_DOT_SHADER: super::ShaderSources = super::ShaderSources::both(
    r#"
fragment float4 widget_frag(WidgetVaryings in [[stage_in]])
{
    float2 uv = in.uv;
    float2 p = float2((uv.x - 0.5) * 2.0, (uv.y - 0.5) * 2.0);
    float r = length(p);

    float start = 1.57079633;
    float sweep = 4.71238898;
    float t = clamp(in.uniform_b.x, 0.0, 1.0);
    float ringRadius = clamp(in.uniform_b.y, 0.10, 1.0);
    float dotRadius = clamp(in.uniform_b.z, 0.005, 0.40);
    float angle = start + sweep * t;
    float2 n = float2(cos(angle), sin(angle));
    float aa = max(fwidth(r), 0.0015);
    float d = length(p - n * ringRadius) - dotRadius;
    float mask = smoothstep(aa, -aa, d);
    float4 col = float4(in.color_a.rgb, in.color_a.a * mask);
    if (col.a < 0.01) { discard_fragment(); }
    return col;
}
"#,
    super::wgsl::KNOB_NUMBER_MOD_DOT_SHADER,
);

const KNOB_NUMBER_MOD_RANGE_SHADER: super::ShaderSources = super::ShaderSources::both(
    r#"
fragment float4 widget_frag(WidgetVaryings in [[stage_in]])
{
    float2 uv = in.uv;
    float2 p = float2((uv.x - 0.5) * 2.0, (uv.y - 0.5) * 2.0);
    float r = length(p);
    float a = atan2(p.y, p.x);

    float start = 1.57079633;
    float sweep = 4.71238898;
    float rel = fmod((a - start + 6.2831853), 6.2831853);
    float inRange = step(rel, sweep);
    float aa = max(fwidth(r), 0.0015);

    float ringRadius = clamp(in.uniform_b.x, 0.62, 1.02);
    float t0 = clamp(in.uniform_b.y, 0.0, 1.0);
    float t1 = clamp(in.uniform_b.z, 0.0, 1.0);
    float lo = min(t0, t1) * sweep;
    float hi = max(t0, t1) * sweep;
    float selected = step(0.5, in.uniform_b.w);
    float radius = ringRadius;
    float halfWidth = mix(0.040, 0.056, selected);
    float modRing = abs(r - radius) - halfWidth;
    float arcMask = step(lo, rel) * step(rel, hi) * inRange;
    float mask = smoothstep(aa, -aa, modRing) * arcMask;
    float4 col = float4(in.color_a.rgb, in.color_a.a * mask);
    if (col.a < 0.01) { discard_fragment(); }
    return col;
}
"#,
    super::wgsl::KNOB_NUMBER_MOD_RANGE_SHADER,
);
