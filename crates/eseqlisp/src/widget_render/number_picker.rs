use std::cell::RefCell;
use std::collections::HashMap;

use crossterm::event::{KeyCode, KeyModifiers, MouseButton, MouseEventKind};

use super::{
    CellBuffer, EventOutput, MouseEventOutcome, WidgetDefinition, WidgetEvent, WidgetKeyEvent,
    get_bool_prop, get_f32_prop, has_color_prop, plock_active, plock_color, resolve_named_color,
    should_trigger_integer_haptic, styled_cell, trigger_level_change_haptic,
};
use crate::layout::{
    Constraints, DEFAULT_FONT_SIZE, LayoutNode, MeasureCtx, Rect, Size, f64_to_f32, get_prop_num,
};
use crate::theme;
use crate::vm::Value;

use super::knob_number::{knob_taper, taper_denormalize, taper_normalize};

use super::{
    FocusCornerStyle, FocusDecoration, GpuPrimitive, GpuProportionalTextPrimitive,
    GpuRectPrimitive, WidgetInstance, WidgetViewport, ndc_bounds,
};
use crate::backend::Color;

// ── Constants ────────────────────────────────────────────────────────────────

const TEXT_PADDING_H: f32 = 0.5;
const RING_WIDTH: f32 = 0.15;
const TRIANGLE_WIDTH: f32 = 1.4;
/// Full-travel drag distance (in layout rows) used when a hidden-cursor drag
/// is active and the widget does not pin its own `:drag-rows`.
const HIDDEN_DRAG_ROWS: f32 = 8.0;

// ── Internal state ──────────────────────────────────────────────────────────

#[derive(Clone, Debug, Default)]
pub struct NumberPickerEditState {
    /// When true, the user is typing a value. The display shows edit_text
    /// instead of the formatted prop value.
    pub editing: bool,
    pub edit_text: String,
    pub cursor_pos: usize,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numeric_display_aliases_match_model_values_before_scaling() {
        let mut runtime = crate::Runtime::new();
        let labels = runtime.eval_str("'((-1 \"infinite\"))").unwrap().unwrap();
        let props = HashMap::from([
            ("value-labels".to_string(), labels),
            ("value-scale".to_string(), Value::Number(1000.0)),
        ]);
        assert_eq!(formatted_display_value(&props, -1.0, 2, ""), "infinite");
        assert_eq!(formatted_display_value(&props, 0.5, 2, ""), "500.00");
        assert_eq!(formatted_display_value(&props, -0.999, 2, ""), "-999.00");
    }

    #[test]
    fn value_labels_carry_no_unit() {
        let mut runtime = crate::Runtime::new();
        let labels = runtime.eval_str("'((0 \"Off\"))").unwrap().unwrap();
        let props = HashMap::from([("value-labels".to_string(), labels)]);
        assert_eq!(formatted_display_value(&props, 0.0, 0, "ms"), "Off");
        assert_eq!(formatted_display_value(&props, 12.0, 0, "ms"), "12 ms");
        assert_eq!(formatted_display_value(&props, 12.0, 0, ""), "12");
    }

    #[test]
    fn value_offset_shows_and_parses_a_fader_in_db() {
        let props = HashMap::from([
            ("value-scale".to_string(), Value::Number(66.0)),
            ("value-offset".to_string(), Value::Number(-60.0)),
        ]);
        for (db, shown) in [(-27.0, "-27.0"), (0.0, "0.0"), (6.0, "6.0")] {
            let fader = model_value_from_display(&props, db);
            assert_eq!(formatted_display_value(&props, fader, 1, ""), shown);
        }
        assert_eq!(model_value_from_display(&props, 6.0), 1.0);
        assert_eq!(model_value_from_display(&props, -60.0), 0.0);
    }

    fn color_value(r: f64, g: f64, b: f64, a: f64) -> Value {
        Value::List(
            [r, g, b, a]
                .into_iter()
                .map(|value| std::rc::Rc::new(RefCell::new(Value::Number(value))))
                .collect(),
        )
    }

    fn test_viewport() -> WidgetViewport {
        WidgetViewport {
            vp_w: 100.0,
            vp_h: 100.0,
            cell_w: 10.0,
            cell_h: 10.0,
            scroll_top: 0.0,
            focused_widget_id: None,
            focused_branch: false,
            overlay_viewport_bottom: 10.0,
            inherited_hover: false,
            time_seconds: 0.0,
            scroll_left: 0.0,
        }
    }

    fn test_number_picker_node(props: HashMap<String, Value>) -> LayoutNode {
        LayoutNode {
            widget_id: 1,
            stable_widget_id: None,
            subtree_root_id: None,
            parent_subtree_root_id: None,
            stable_key: None,
            widget_type: "number-picker".to_string(),
            rect: Rect {
                row: 2.0,
                col: 4.0,
                width: 8.0,
                height: 1.4,
            },
            props,
            children: Vec::new(),
            focusable: true,
            animation: Default::default(),
        }
    }

    #[test]
    fn value_is_bindable_but_not_size_affecting() {
        assert_eq!(
            NUMBER_PICKER_WIDGET.bindable_props(),
            &[
                "value",
                "active",
                "border-width",
                "corner-radius",
                "plock-active",
                "plock-color-r",
                "plock-color-g",
                "plock-color-b",
                "process-value",
                "process-clamped",
            ]
        );
        assert!(
            !NUMBER_PICKER_WIDGET
                .size_affecting_props()
                .contains(&"value")
        );
        assert!(
            !NUMBER_PICKER_WIDGET
                .size_affecting_props()
                .contains(&"active")
        );
    }

    #[test]
    fn underline_plock_preserves_readout_and_toggles_marker_from_binding() {
        let slots = crate::reactive::ReactiveBindingStore::default();
        slots.write_float("LOCK", "active", 0.0);
        let node = test_number_picker_node(HashMap::from([
            ("value".to_string(), Value::Number(0.58)),
            ("noui".to_string(), Value::Bool(true)),
            ("text-color".to_string(), Value::Keyword("black".to_string())),
            ("plock-style".to_string(), Value::Keyword("underline".to_string())),
            ("plock-active".to_string(), Value::ReactiveRef {
                namespace: "LOCK".to_string(),
                field: "active".to_string(),
                index: None,
                kind: crate::vm::BindingKind::Float,
                slot: slots.slot("LOCK", "active"),
            }),
        ]));
        let unlocked = NumberPickerWidget.build_primitives("number-picker", &node, test_viewport());
        let [GpuPrimitive::ProportionalText(unlocked_text)] = unlocked.as_slice() else {
            panic!("unlocked readout should contain only its value");
        };
        for active in [1.0_f64, 0.0] {
            slots.write_float("LOCK", "active", active);
            let primitives = NumberPickerWidget.build_primitives("number-picker", &node, test_viewport());
            let GpuPrimitive::ProportionalText(text) = &primitives[0] else {
                panic!("locked readout should retain its value");
            };
            assert_eq!(text.text, unlocked_text.text);
            // This is the underline style's contract, independent of the palette.
            assert_eq!(text.fg, unlocked_text.fg);
            if active == 1.0 {
                let [_, GpuPrimitive::Rect(marker)] = primitives.as_slice() else {
                    panic!("locked readout should add one underline");
                };
                assert_eq!(marker.color, text.fg);
                assert!(marker.rect.width.is_finite() && marker.rect.width > 0.0);
                assert!(marker.rect.height.is_finite() && marker.rect.height > 0.0);
            } else {
                assert_eq!(primitives.len(), 1, "clearing the lock removes the underline");
            }
        }
    }

    #[test]
    fn zero_decimal_values_snap_to_integers() {
        let props = HashMap::from([("decimals".to_string(), Value::Number(0.0))]);
        let step = quantize_step(&props, 0);

        assert_eq!(quantize_value(2.49, -12.0, 12.0, step), 2.0);
        assert_eq!(quantize_value(2.50, -12.0, 12.0, step), 3.0);
    }

    #[test]
    fn zero_decimal_scaled_values_snap_in_display_units() {
        let props = HashMap::from([
            ("decimals".to_string(), Value::Number(0.0)),
            ("value-scale".to_string(), Value::Number(100.0)),
        ]);
        let step = quantize_step(&props, 0);

        assert_eq!(step, Some(0.01));
        assert!((quantize_value(0.124, -0.5, 0.5, step) - 0.12).abs() < f32::EPSILON);
        assert!((quantize_value(0.125, -0.5, 0.5, step) - 0.13).abs() < f32::EPSILON);
    }

    fn drag_to(
        props: HashMap<String, Value>,
        start_value: f64,
        start_row: f32,
        to_row: f32,
    ) -> f32 {
        let node = test_number_picker_node(props);
        let gesture = Value::List(vec![
            std::rc::Rc::new(std::cell::RefCell::new(Value::Number(start_value))),
            std::rc::Rc::new(std::cell::RefCell::new(Value::Number(start_row as f64))),
        ]);
        let outcome = NUMBER_PICKER_WIDGET.mouse_event(
            &node,
            MouseEventKind::Drag(MouseButton::Left),
            0.0,
            to_row,
            None,
            Some(&gesture),
            KeyModifiers::empty(),
            10.0,
            10.0,
        );
        let MouseEventOutcome::Dispatch(WidgetEvent::Custom(Value::Number(value))) = outcome else {
            panic!("drag should dispatch a value");
        };
        value as f32
    }

    fn relative_props() -> HashMap<String, Value> {
        let mut props = HashMap::new();
        props.insert("drag".to_string(), Value::Keyword("relative".to_string()));
        props.insert("drag-step".to_string(), Value::Number(0.1));
        props.insert("step".to_string(), Value::Number(0.01));
        props
    }

    fn relative_drag_event(node: &LayoutNode, gesture: &Value, to_row: f32, modifiers: KeyModifiers) -> f32 {
        let outcome = NUMBER_PICKER_WIDGET.mouse_event(
            node,
            MouseEventKind::Drag(MouseButton::Left),
            0.0,
            to_row,
            None,
            Some(gesture),
            modifiers,
            10.0,
            10.0,
        );
        let MouseEventOutcome::Dispatch(WidgetEvent::Custom(Value::Number(value))) = outcome else {
            panic!("drag should dispatch a value");
        };
        value as f32
    }

    /// A relative (unbounded) picker moves `:drag-step` per row from where
    /// the drag began, with no range and no 0..1 default clamp; Shift is
    /// ten times coarser and re-anchors instead of jumping.
    #[test]
    fn relative_drag_moves_per_row_without_a_range() {
        let near = |actual: f32, expected: f32| {
            assert!((actual - expected).abs() < 1e-3, "{actual} != {expected}");
        };
        near(drag_to(relative_props(), 0.0, 10.0, 7.0), 0.3);
        near(drag_to(relative_props(), 2.5, 10.0, 60.0), -2.5);
        near(drag_to(relative_props(), 5000.0, 10.0, 0.0), 5001.0);

        let node = test_number_picker_node(relative_props());
        let gesture = NUMBER_PICKER_WIDGET
            .begin_gesture(&node, 0.0, 10.0, KeyModifiers::empty())
            .expect("gesture");
        near(relative_drag_event(&node, &gesture, 8.0, KeyModifiers::empty()), 0.2);
        // Shift from row 8 on: 0.2 plus two rows at 1.0 per row.
        near(relative_drag_event(&node, &gesture, 8.0, KeyModifiers::SHIFT), 0.2);
        near(relative_drag_event(&node, &gesture, 6.0, KeyModifiers::SHIFT), 2.2);
    }

    /// The value a relative picker hands its :on-change keeps its open
    /// bounds: it is not clamped to the 0..1 default of a ranged picker, and
    /// a given :min still holds.
    #[test]
    fn a_relative_pickers_dispatched_value_is_not_clamped_to_zero_one() {
        let dispatched = |props: HashMap<String, Value>, value: f64| -> Value {
            let mut props = props;
            props.insert("on-change".to_string(), Value::Keyword("cb".to_string()));
            let node = test_number_picker_node(props);
            let output = NUMBER_PICKER_WIDGET
                .handle_event(&node, WidgetEvent::Custom(Value::Number(value)))
                .expect("a callback");
            output.args[0].clone()
        };
        assert_eq!(dispatched(relative_props(), 50.0), Value::Number(50.0));
        let mut floored = relative_props();
        floored.insert("min".to_string(), Value::Number(0.5));
        assert_eq!(dispatched(floored, -3.0), Value::Number(0.5));
    }

    /// Linear pickers keep their historical feel: no taper, no drag-rows,
    /// five rows of travel from a short strip spans the whole range.
    #[test]
    fn linear_drag_from_a_short_strip_spans_the_range_in_five_rows() {
        let mut props = HashMap::new();
        props.insert("min".to_string(), Value::Number(0.0));
        props.insert("max".to_string(), Value::Number(100.0));
        props.insert("decimals".to_string(), Value::Number(0.0));
        assert_eq!(drag_to(props.clone(), 0.0, 1.0, -4.0), 100.0);
        assert_eq!(drag_to(props, 0.0, 1.0, -1.5), 50.0);
    }

    /// `:drag-snap` snaps a drag to its own grid while the picker keeps its
    /// finer precision for typed values (a semitone-snapped tuning).
    #[test]
    fn drag_snap_lands_drags_on_whole_steps_but_not_typed_values() {
        let mut props = HashMap::new();
        props.insert("min".to_string(), Value::Number(-24.0));
        props.insert("max".to_string(), Value::Number(24.0));
        props.insert("decimals".to_string(), Value::Number(1.0));
        let free = drag_to(props.clone(), 0.3, 1.0, 0.2);
        assert!(free.fract().abs() > 1e-3, "without the snap a drag lands between: {free}");
        props.insert("drag-snap".to_string(), Value::Number(1.0));
        let snapped = drag_to(props.clone(), 0.3, 1.0, 0.2);
        assert_eq!(snapped.fract(), 0.0, "{snapped}");
        // A typed 0.35 arrives as a plain value event and keeps its cents.
        assert!((snap_value(&props, 0.35, -24.0, 24.0, quantize_step(&props, 1)) - 0.35).abs() < 1e-6);
    }

    /// `:drag-snap-origin` offsets the `:drag-snap` grid to `origin + k * snap`
    /// so e.g. an octave-snapping transpose picker on a -4 st key-matched stem
    /// lands on ..., -28, -16, -4, +8, +20, ... instead of jumping to 0.
    #[test]
    fn drag_snap_origin_quantizes_relative_to_base_offset() {
        let mut props = HashMap::new();
        props.insert("drag".to_string(), Value::Keyword("relative".to_string()));
        props.insert("min".to_string(), Value::Number(-48.0));
        props.insert("max".to_string(), Value::Number(48.0));
        props.insert("decimals".to_string(), Value::Number(0.0));
        props.insert("step".to_string(), Value::Number(1.0));
        props.insert("drag-step".to_string(), Value::Number(12.0));
        props.insert("drag-snap".to_string(), Value::Number(12.0));
        props.insert("drag-snap-origin".to_string(), Value::Number(-4.0));

        // Slight nudge stays at -4 (does not jump to 0).
        assert_eq!(drag_to(props.clone(), -4.0, 10.0, 9.8), -4.0);
        // Dragging up 1 row steps one octave relative to -4 -> +8.
        assert_eq!(drag_to(props.clone(), -4.0, 10.0, 9.0), 8.0);
        // Dragging down 1 row steps one octave down -> -16.
        assert_eq!(drag_to(props.clone(), -4.0, 10.0, 11.0), -16.0);
        // Dragging past max stays on the offset octave grid (+44 <= 48, not 48).
        assert_eq!(drag_to(props.clone(), -4.0, 10.0, 0.0), 44.0);
        // Dragging past min stays on the offset octave grid (-40 >= -48, not -48).
        assert_eq!(drag_to(props, -4.0, 10.0, 20.0), -40.0);
    }

    /// A log picker walks normalized position, and `:drag-rows` pins the
    /// full-travel distance regardless of where in the strip the drag began.
    #[test]
    fn log_taper_with_drag_rows_moves_geometrically_over_the_pinned_distance() {
        let mut props = HashMap::new();
        props.insert("min".to_string(), Value::Number(1.0));
        props.insert("max".to_string(), Value::Number(1024.0));
        props.insert("decimals".to_string(), Value::Number(0.0));
        props.insert("taper".to_string(), Value::String("log".to_string()));
        props.insert("drag-rows".to_string(), Value::Number(20.0));
        // From 1 (t = 0): half the pinned travel is the geometric midpoint.
        assert_eq!(drag_to(props.clone(), 1.0, 1.0, -9.0), 32.0);
        // Five rows, which used to be the whole range, is now 1 -> 32^(1/2)·..:
        // t = 0.25 -> 1024^0.25 ≈ 5.66 -> snapped to 6.
        assert_eq!(drag_to(props.clone(), 1.0, 1.0, -4.0), 6.0);
        // The top of the pinned travel still reaches max.
        assert_eq!(drag_to(props.clone(), 1.0, 1.0, -19.0), 1024.0);
        // Dragging down from 32 (t = 0.5): half the travel halves the
        // position (t = 0.25 -> 6), the full travel lands on min.
        assert_eq!(drag_to(props.clone(), 32.0, 1.0, 11.0), 6.0);
        assert_eq!(drag_to(props, 32.0, 1.0, 21.0), 1.0);
    }

    #[test]
    fn square_taper_reaches_one_without_sacrificing_full_range() {
        let mut props = HashMap::new();
        props.insert("min".to_string(), Value::Number(0.0));
        props.insert("max".to_string(), Value::Number(127.0));
        props.insert("decimals".to_string(), Value::Number(0.0));
        props.insert("taper".to_string(), Value::String("square".to_string()));
        props.insert("drag-rows".to_string(), Value::Number(24.0));

        // Two rows reaches the first repeat (the old cube curve needed five).
        assert_eq!(drag_to(props.clone(), 0.0, 1.0, -1.0), 1.0);
        assert_eq!(drag_to(props, 0.0, 1.0, -23.0), 127.0);
    }

    #[test]
    fn explicit_step_snaps_decimal_values() {
        let props = HashMap::from([
            ("decimals".to_string(), Value::Number(2.0)),
            ("step".to_string(), Value::Number(0.25)),
        ]);
        let step = quantize_step(&props, 2);

        assert_eq!(quantize_value(0.62, 0.0, 1.0, step), 0.5);
        assert_eq!(quantize_value(0.63, 0.0, 1.0, step), 0.75);
    }

    #[test]
    fn number_picker_metal_background_uses_button_surface_detail_colors() {
        let node = test_number_picker_node(HashMap::from([
            ("value".to_string(), Value::Number(0.5)),
            (
                "background-color".to_string(),
                color_value(0.1, 0.2, 0.3, 1.0),
            ),
            ("border-color".to_string(), color_value(0.4, 0.5, 0.6, 0.7)),
            (
                "highlight-color".to_string(),
                color_value(0.8, 0.85, 0.9, 0.2),
            ),
            ("shadow-color".to_string(), color_value(0.0, 0.0, 0.0, 0.3)),
        ]));

        let prims = NumberPickerWidget.build_primitives("number-picker", &node, test_viewport());
        let instance = prims
            .iter()
            .find_map(|prim| match prim {
                GpuPrimitive::WidgetInstance {
                    widget_type,
                    instance,
                    is_background: true,
                } if widget_type == "number-picker" => Some(instance),
                _ => None,
            })
            .expect("number picker should emit a detailed background primitive");

        assert_eq!(instance.color_a, [0.1, 0.2, 0.3, 1.0]);
        assert_eq!(instance.color_b, [0.4, 0.5, 0.6, 0.7]);
        assert_eq!(instance.color_c, [0.8, 0.85, 0.9, 0.2]);
        assert_eq!(instance.color_d, [0.0, 0.0, 0.0, 0.3]);
        assert!(instance.corner_radius > 0.0);
    }

    #[test]
    fn slider_mode_renders_normalized_fill_without_triangle() {
        let node = test_number_picker_node(HashMap::from([
            ("mode".to_string(), Value::Keyword("slider".to_string())),
            ("value".to_string(), Value::Number(25.0)),
            ("min".to_string(), Value::Number(0.0)),
            ("max".to_string(), Value::Number(100.0)),
            ("corner-radius".to_string(), Value::Number(0.0)),
            ("border-width".to_string(), Value::Number(2.5)),
            ("fill-color".to_string(), color_value(0.1, 0.6, 0.7, 0.8)),
        ]));

        let focus_color = [1.0, 0.7, 0.2, 1.0];
        let focused_viewport = WidgetViewport {
            focused_widget_id: Some(node.widget_id),
            ..test_viewport()
        };
        let mut node = node;
        node.props
            .insert("focus-color".to_string(), color_value(1.0, 0.7, 0.2, 1.0));
        let primitives =
            NumberPickerWidget.build_primitives("number-picker", &node, focused_viewport);
        let fill = primitives
            .iter()
            .find_map(|primitive| match primitive {
                GpuPrimitive::WidgetInstance {
                    widget_type,
                    instance,
                    ..
                } if widget_type == "number-picker-slider" => Some(instance),
                _ => None,
            })
            .expect("slider mode should emit a fill primitive");

        assert!((fill.value_t - 0.25).abs() < f32::EPSILON);
        assert_eq!(fill.color_b, focus_color);
        assert_eq!(fill.color_c, [0.1, 0.6, 0.7, 0.8]);
        assert_eq!(fill.uniform_a[0], 2.5);
        assert_eq!(fill.uniform_a[1], 0.0);
        assert_eq!(fill.corner_radius, 0.001);
        assert_eq!(
            primitives
                .iter()
                .filter(|primitive| matches!(
                    primitive,
                    GpuPrimitive::WidgetInstance { widget_type, .. }
                        if widget_type == "number-picker"
                ))
                .count(),
            0,
            "focused slider mode should not render the button surface or its outer focus ring"
        );
        assert!(primitives.iter().all(|primitive| !matches!(
            primitive,
            GpuPrimitive::WidgetInstance { widget_type, .. }
                if widget_type == "number-picker-tri"
        )));
    }

    #[test]
    fn bipolar_slider_mode_uses_zero_as_the_fill_origin() {
        let node = test_number_picker_node(HashMap::from([
            ("mode".to_string(), Value::Keyword("slider".to_string())),
            ("value".to_string(), Value::Number(-5.0)),
            ("min".to_string(), Value::Number(-10.0)),
            ("max".to_string(), Value::Number(10.0)),
        ]));

        let primitives =
            NumberPickerWidget.build_primitives("number-picker", &node, test_viewport());
        let slider = primitives
            .iter()
            .find_map(|primitive| match primitive {
                GpuPrimitive::WidgetInstance {
                    widget_type,
                    instance,
                    ..
                } if widget_type == "number-picker-slider" => Some(instance),
                _ => None,
            })
            .expect("bipolar slider mode should emit a slider primitive");

        assert!((slider.value_t - 0.25).abs() < f32::EPSILON);
        assert!((slider.uniform_a[1] - 0.5).abs() < f32::EPSILON);
    }

    #[test]
    fn focused_noui_number_picker_uses_shared_focus_corners_only() {
        let rect = Rect {
            row: 2.0,
            col: 4.0,
            width: 8.0,
            height: 1.4,
        };
        let noui_node = test_number_picker_node(HashMap::from([
            ("value".to_string(), Value::Number(34.0)),
            ("noui".to_string(), Value::Bool(true)),
        ]));
        let focused_viewport = WidgetViewport {
            focused_widget_id: Some(noui_node.widget_id),
            ..test_viewport()
        };
        let primitives =
            crate::widget_render::widget_primitives_for_node(&noui_node, focused_viewport);
        let corners: Vec<&GpuRectPrimitive> = primitives
            .iter()
            .filter_map(|primitive| match primitive {
                GpuPrimitive::ForegroundRect(corner) => Some(corner),
                _ => None,
            })
            .collect();

        assert_eq!(corners.len(), 8);
        for corner in corners {
            assert!(corner.rect.col >= rect.col);
            assert!(corner.rect.row >= rect.row);
            assert!(corner.rect.col + corner.rect.width <= rect.col + rect.width);
            assert!(corner.rect.row + corner.rect.height <= rect.row + rect.height);
        }

        let graphical_node = test_number_picker_node(HashMap::from([
            ("value".to_string(), Value::Number(34.0)),
            ("noui".to_string(), Value::Bool(false)),
        ]));
        let graphical_primitives = crate::widget_render::widget_primitives_for_node(
            &graphical_node,
            WidgetViewport {
                focused_widget_id: Some(graphical_node.widget_id),
                ..test_viewport()
            },
        );
        assert!(
            graphical_primitives
                .iter()
                .all(|primitive| !matches!(primitive, GpuPrimitive::ForegroundRect(_)))
        );
    }

    #[test]
    fn second_enter_does_not_reenter_edit_mode_or_show_cursor() {
        let mut node = test_number_picker_node(HashMap::from([
            ("value".to_string(), Value::Number(12.0)),
            ("min".to_string(), Value::Number(0.0)),
            ("max".to_string(), Value::Number(99.0)),
            ("decimals".to_string(), Value::Number(0.0)),
        ]));
        node.widget_id = 99_421;
        clear_number_picker_edit_state(node.widget_id);

        let focused_viewport = WidgetViewport {
            focused_widget_id: Some(node.widget_id),
            ..test_viewport()
        };
        let has_cursor_rect = |node: &LayoutNode| {
            NumberPickerWidget
                .build_primitives("number-picker", node, focused_viewport)
                .iter()
                .any(|prim| matches!(prim, GpuPrimitive::Rect(_)))
        };
        let key = |code: KeyCode| WidgetKeyEvent {
            code,
            modifiers: KeyModifiers::empty(),
        };

        // Idle Enter does not arm edit mode via the edit helper or widget key handler.
        let mut idle_state = NumberPickerEditState::default();
        assert_eq!(
            handle_number_picker_edit_key(&mut idle_state, key(KeyCode::Enter), 12.0, 0.0, 99.0),
            None
        );
        assert!(!idle_state.editing);
        assert!(matches!(
            NUMBER_PICKER_WIDGET.key_event(&node, key(KeyCode::Enter)),
            Some(WidgetEvent::Custom(Value::Nil))
        ));
        assert!(!number_picker_edit_state(node.widget_id).editing);
        assert!(!has_cursor_rect(&node));

        // Typing digits enters edit mode and shows the cursor.
        assert!(matches!(
            NUMBER_PICKER_WIDGET.key_event(&node, key(KeyCode::Char('4'))),
            Some(WidgetEvent::Custom(Value::Nil))
        ));
        assert!(matches!(
            NUMBER_PICKER_WIDGET.key_event(&node, key(KeyCode::Char('2'))),
            Some(WidgetEvent::Custom(Value::Nil))
        ));
        assert!(number_picker_edit_state(node.widget_id).editing);
        assert!(has_cursor_rect(&node));

        // First Enter commits and hides the cursor.
        let Some(WidgetEvent::Custom(Value::Number(committed))) =
            NUMBER_PICKER_WIDGET.key_event(&node, key(KeyCode::Enter))
        else {
            panic!("first Enter should commit the edited value");
        };
        assert_eq!(committed, 42.0);
        assert!(!number_picker_edit_state(node.widget_id).editing);
        assert!(!has_cursor_rect(&node));

        // Second Enter stays idle (no cursor, no second commit).
        assert!(matches!(
            NUMBER_PICKER_WIDGET.key_event(&node, key(KeyCode::Enter)),
            Some(WidgetEvent::Custom(Value::Nil))
        ));
        let state_after = number_picker_edit_state(node.widget_id);
        assert!(!state_after.editing);
        assert!(state_after.edit_text.is_empty());
        assert!(!has_cursor_rect(&node));

        // Typing again starts a fresh edit normally.
        assert!(matches!(
            NUMBER_PICKER_WIDGET.key_event(&node, key(KeyCode::Char('7'))),
            Some(WidgetEvent::Custom(Value::Nil))
        ));
        let resumed = number_picker_edit_state(node.widget_id);
        assert!(resumed.editing);
        assert_eq!(resumed.edit_text, "7");
        assert!(has_cursor_rect(&node));

        clear_number_picker_edit_state(node.widget_id);
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum NumberPickerEditOutcome {
    StateChanged,
    Commit(f64),
}

thread_local! {
    static STATES: RefCell<HashMap<u64, NumberPickerEditState>> = RefCell::new(HashMap::new());
    /// Per-character cell widths for digits, '.', '-' at a given `(font_size, cell_w, ui_scale)`.
    static CHAR_WIDTHS: RefCell<HashMap<(u32, u32, u32), HashMap<char, f32>>> =
        RefCell::new(HashMap::new());
}

fn get_state(widget_id: u64) -> NumberPickerEditState {
    STATES.with(|s| s.borrow().get(&widget_id).cloned().unwrap_or_default())
}

pub fn number_picker_edit_state(widget_id: u64) -> NumberPickerEditState {
    get_state(widget_id)
}

fn set_state(widget_id: u64, state: NumberPickerEditState) {
    STATES.with(|s| s.borrow_mut().insert(widget_id, state));
    // Own-widget-only edit/drag state (eseq-eeng): see
    // `bump_widget_state_revision`.
    super::bump_widget_state_revision(widget_id);
}

pub fn clear_number_picker_edit_state(widget_id: u64) {
    set_state(widget_id, NumberPickerEditState::default());
}

fn format_value(value: f64, decimals: u32) -> String {
    format!("{:.*}", decimals as usize, value)
}

// Optional display aliases for sentinel values, e.g. ((-1 "inf")). Values
// remain numeric for dragging, automation and text editing. Match in the
// model domain, before value-scale is applied.
fn value_label(props: &HashMap<String, Value>, value: f32) -> Option<String> {
    let Some(Value::List(labels)) = props.get("value-labels") else { return None };
    for entry in labels {
        let entry = entry.borrow();
        let Value::List(pair) = &*entry else { continue };
        if pair.len() != 2 { continue; }
        if let (Value::Number(key), Value::String(label)) = (&*pair[0].borrow(), &*pair[1].borrow()) {
            if *key as f32 == value { return Some(label.clone()); }
        }
    }
    None
}

/// The idle readout: the value plus its unit. A value label ("Off",
/// "infinite") names the value outright, so it carries no unit.
fn formatted_display_value(props: &HashMap<String, Value>, value: f32, decimals: u32, unit: &str) -> String {
    if let Some(label) = value_label(props, value) {
        return label;
    }
    let value_text = format_value(display_value(props, value) as f64, decimals);
    if unit.is_empty() { value_text } else { format!("{value_text} {unit}") }
}

fn value_scale(props: &HashMap<String, Value>) -> f32 {
    get_f32_prop(props, "value-scale", 1.0).max(0.000001)
}

/// `:value-offset`, added after the scale: a 0..1 fader shown in dB.
fn value_offset(props: &HashMap<String, Value>) -> f32 {
    get_f32_prop(props, "value-offset", 0.0)
}

fn display_value(props: &HashMap<String, Value>, value: f32) -> f32 {
    value * value_scale(props) + value_offset(props)
}

fn number_picker_edit_color(props: &HashMap<String, Value>) -> Color {
    resolve_named_color(
        props,
        "edit-color",
        Color {
            r: 1.0,
            g: 0.95,
            b: 0.25,
            a: 1.0,
        },
    )
}

fn model_value_from_display(props: &HashMap<String, Value>, value: f32) -> f32 {
    (value - value_offset(props)) / value_scale(props)
}

fn quantize_step(props: &HashMap<String, Value>, decimals: u32) -> Option<f32> {
    let explicit_step = get_f32_prop(props, "step", 0.0);
    if explicit_step > 0.0 {
        Some(explicit_step)
    } else if decimals == 0 {
        Some(1.0 / value_scale(props))
    } else {
        None
    }
}

/// `:drag :relative` — an unbounded picker (expr card inlets,
/// docs/expr-process-spec.md §3.1): a drag moves the value by `:drag-step`
/// per row of travel instead of mapping the travel onto a `min..max` range,
/// Shift moves it ten times faster, and `:min`/`:max` bound it only when
/// given.
fn relative_drag(props: &HashMap<String, Value>) -> bool {
    matches!(
        props.get("drag"),
        Some(Value::Keyword(mode) | Value::String(mode)) if mode == "relative"
    )
}

/// Coarse-drag multiplier of a relative picker.
const RELATIVE_DRAG_COARSE: f32 = 10.0;

fn relative_drag_rate(modifiers: KeyModifiers) -> f32 {
    if modifiers.contains(KeyModifiers::SHIFT) { RELATIVE_DRAG_COARSE } else { 1.0 }
}

/// The picker's value bounds: `:min`/`:max`, which default to 0..1 except on
/// a relative picker, where a missing bound is open.
fn picker_bounds(props: &HashMap<String, Value>) -> (f32, f32) {
    if relative_drag(props) {
        (
            get_f32_prop(props, "min", f32::NEG_INFINITY),
            get_f32_prop(props, "max", f32::INFINITY),
        )
    } else {
        (get_f32_prop(props, "min", 0.0), get_f32_prop(props, "max", 1.0))
    }
}

/// Snap `value` onto the grid `origin + k * step` within `[min, max]`.
/// When `origin` is `Some(o)`, the snapped value stays on the offset grid
/// `o + k * step` even at the bounds (when at least one grid point lies in
/// `[min, max]`), so e.g. `:drag-snap 12 :drag-snap-origin -4` in `[-48, 48]`
/// stays on `..., -40, -28, -16, -4, +8, +20, +32, +44`.
fn snap_value_with_origin(
    props: &HashMap<String, Value>,
    value: f32,
    min: f32,
    max: f32,
    step: Option<f32>,
    snap_origin: Option<f32>,
) -> f32 {
    if let (Some(origin), Some(step)) = (snap_origin, step.filter(|s| *s > 0.0)) {
        let mut k = ((value - origin) / step).round();
        if min.is_finite() && max.is_finite() {
            let k_min = ((min - origin) / step).ceil();
            let k_max = ((max - origin) / step).floor();
            if k_min <= k_max {
                k = k.clamp(k_min, k_max);
            }
        }
        return (origin + k * step).clamp(min, max);
    }
    snap_value(props, value, min, max, step)
}

/// Snap `value` for this picker. A relative picker snaps to multiples of the
/// step from zero: its bounds may be open or huge, and stepping from a huge
/// `min` in f32 would lose the step itself.
fn snap_value(props: &HashMap<String, Value>, value: f32, min: f32, max: f32, step: Option<f32>) -> f32 {
    if !relative_drag(props) {
        return quantize_value(value, min, max, step);
    }
    let snapped = match step.filter(|step| *step > 0.0) {
        Some(step) => (value / step).round() * step,
        None => value,
    };
    snapped.clamp(min, max)
}

fn quantize_value(value: f32, min: f32, max: f32, step: Option<f32>) -> f32 {
    let clamped = value.clamp(min, max);
    let Some(step) = step.filter(|step| *step > 0.0) else {
        return clamped;
    };
    let steps_from_min = ((clamped - min) / step).round();
    (min + steps_from_min * step).clamp(min, max)
}

pub fn number_picker_display_text(state: &NumberPickerEditState) -> String {
    match state.edit_text.as_str() {
        "." => "0.".to_string(),
        "-." => "-0.".to_string(),
        text => text.to_string(),
    }
}

pub fn handle_number_picker_edit_key(
    state: &mut NumberPickerEditState,
    key: WidgetKeyEvent,
    value: f64,
    min: f64,
    max: f64,
) -> Option<NumberPickerEditOutcome> {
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
            Some(NumberPickerEditOutcome::StateChanged)
        }
        KeyCode::Backspace if state.editing => {
            if state.cursor_pos > 0 {
                state.cursor_pos -= 1;
                state.edit_text.remove(state.cursor_pos);
            }
            if state.edit_text.is_empty() {
                state.editing = false;
            }
            Some(NumberPickerEditOutcome::StateChanged)
        }
        KeyCode::Left if state.editing => {
            state.cursor_pos = state.cursor_pos.saturating_sub(1);
            Some(NumberPickerEditOutcome::StateChanged)
        }
        KeyCode::Right if state.editing => {
            state.cursor_pos = (state.cursor_pos + 1).min(state.edit_text.len());
            Some(NumberPickerEditOutcome::StateChanged)
        }
        KeyCode::Enter if state.editing => {
            let parsed = state
                .edit_text
                .parse::<f64>()
                .unwrap_or(value)
                .clamp(min, max);
            state.editing = false;
            state.edit_text.clear();
            state.cursor_pos = 0;
            Some(NumberPickerEditOutcome::Commit(parsed))
        }
        KeyCode::Esc => {
            state.editing = false;
            state.edit_text.clear();
            state.cursor_pos = 0;
            Some(NumberPickerEditOutcome::StateChanged)
        }
        _ => None,
    }
}

pub fn handle_number_picker_edit_key_for_widget(
    widget_id: u64,
    key: WidgetKeyEvent,
    value: f64,
    min: f64,
    max: f64,
) -> Option<NumberPickerEditOutcome> {
    let mut state = get_state(widget_id);
    let outcome = handle_number_picker_edit_key(&mut state, key, value, min, max)?;
    set_state(widget_id, state);
    Some(outcome)
}

/// Compute text X offset in cells by summing cached per-character widths.
fn cursor_x_from_cache(text: &str, cursor_pos: usize, font_size: f32, cell_w: f32) -> f32 {
    let cell_w = cell_w.max(1.0);
    let key = (
        font_size.to_bits(),
        cell_w.to_bits(),
        super::ui_px_scale().to_bits(),
    );
    let has_key = CHAR_WIDTHS.with(|cw| cw.borrow().contains_key(&key));
    if !has_key {
        super::with_render_text_measurer(|measurer| {
            let mut widths = HashMap::new();
            for ch in "0123456789.- %abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ".chars() {
                widths.insert(ch, measurer.char_advance_px(ch, font_size) / cell_w);
            }
            CHAR_WIDTHS.with(|cw| {
                let mut cache = cw.borrow_mut();
                if cache.len() > 64 {
                    cache.clear();
                }
                cache.insert(key, widths);
            });
        });
    }
    CHAR_WIDTHS.with(|cw| {
        let cache = cw.borrow();
        if let Some(widths) = cache.get(&key) {
            let fallback = font_size * 0.55 / cell_w;
            text.chars()
                .take(cursor_pos)
                .map(|ch| widths.get(&ch).copied().unwrap_or(fallback))
                .sum()
        } else {
            cursor_pos as f32 * font_size * 0.55 / cell_w
        }
    })
}

/// A number picker's own fill, if it has one; otherwise it is `:dropdown-bg`.
pub(super) fn number_picker_own_bg(props: &HashMap<String, Value>) -> Option<Color> {
    props
        .get("background-color")
        .and_then(theme::parse_color_value)
        .or_else(|| props.get("bg-color").and_then(theme::parse_color_value))
}

fn number_picker_bg(props: &HashMap<String, Value>) -> Color {
    number_picker_own_bg(props).unwrap_or_else(theme::DROPDOWN_BG)
}

fn number_picker_border(props: &HashMap<String, Value>) -> Color {
    resolve_named_color(props, "border-color", theme::BUTTON_BORDER())
}

fn number_picker_highlight(props: &HashMap<String, Value>) -> Color {
    resolve_named_color(props, "highlight-color", theme::BUTTON_HIGHLIGHT())
}

fn number_picker_shadow(props: &HashMap<String, Value>) -> Color {
    resolve_named_color(props, "shadow-color", theme::BUTTON_SHADOW())
}

/// Whether its bezel's border is the theme's `:button-border` (the slider
/// mode draws no bezel).
pub(super) fn number_picker_border_is_slot(props: &HashMap<String, Value>) -> bool {
    !plock_active(props) && !has_color_prop(props, "border-color")
}

pub(super) fn number_picker_slider_mode(props: &HashMap<String, Value>) -> bool {
    matches!(
        props.get("mode"),
        Some(Value::Keyword(mode) | Value::String(mode)) if mode == "slider"
    )
}

fn number_picker_fill(props: &HashMap<String, Value>) -> Color {
    resolve_named_color(props, "fill-color", theme::WIDGET_SLIDER_FILLED())
}

fn normalized_corner_radius(rect: Rect, viewport: WidgetViewport, radius_px: f32) -> f32 {
    if radius_px <= 0.0 {
        return 0.001;
    }
    let px_h = (rect.height * viewport.cell_h).max(1.0);
    ((super::ui_design_px(radius_px) * 2.0) / px_h).clamp(0.001, 0.5)
}

// ── Widget definition ───────────────────────────────────────────────────────

pub struct NumberPickerWidget;
pub static NUMBER_PICKER_WIDGET: NumberPickerWidget = NumberPickerWidget;

impl WidgetDefinition for NumberPickerWidget {
    fn names(&self) -> &'static [&'static str] {
        &["number-picker", "number-picker-tri", "number-picker-slider"]
    }

    fn size_affecting_props(&self) -> &'static [&'static str] {
        &["width", "height", "font-size", "decimals", "noui", "unit", "value-labels"]
    }

    fn bindable_props(&self) -> &'static [&'static str] {
        &[
            "value",
            "active",
            "border-width",
            "corner-radius",
            "plock-active",
            "plock-color-r",
            "plock-color-g",
            "plock-color-b",
            "process-value",
            "process-clamped",
        ]
    }

    fn doc(&self) -> &'static str {
        "A compact numeric field you drag or type into (BPM, a step count, a time in \
ms): a pill with a small triangle and the value. :value is a number in :min..:max \
(default 0..1); :decimals (default 2) sets the digits shown, and with 0 decimals \
the value snaps to whole numbers; :step snaps explicitly. :unit is appended to the \
readout, :value-scale multiplies what is shown and typed, :value-offset is added \
after it (a 0..1 fader as dB: scale 66, offset -60), and :value-labels names \
special values, e.g. '((0 \"Off\") (-1 \"inf\")). Drag up or down to change it: \
dragging up toward the top of the view reaches :max (:drag-rows N pins the \
travel instead, and :taper \"log\"/\"square\"/\"cube\" bends it); :drag :relative \
moves :drag-step per row instead (Shift is 10x) with :min/:max open unless given. \
:drag-snap N snaps a drag to multiples of N while a typed value keeps the picker's \
own precision (a semitone-snapped tuning that still takes cents); :drag-snap-origin O \
offsets the snap grid to O + k*N (e.g. octave snapping around a key-matched offset); \
Shift drags freely. \
When focused, typing digits starts an edit, Enter commits, Esc \
cancels. :on-change receives one number, already clamped and snapped; \
:on-release receives no arguments when a drag ends; :on-press \
is its twin, called when the pointer goes down on the picker. :mode :slider draws a filled \
bar instead of the triangle; :noui true draws only the text. Colours: \
:text-color, :background-color, :border-color, :fill-color (slider mode), \
:tri-color, :edit-color; :corner-radius in pixels (default 12). :plock-active 1 \
marks a parameter lock (:plock-style :underline for just a line). It is 8 by 1.4 \
cells by default. The -tri and -slider names are internal draw passes. Example: \
(number-picker :value bpm :min 40 :max 240 :decimals 0 :unit \"bpm\" \
:on-change (lambda (v) (set! bpm v)))"
    }

    fn completion_props(&self) -> &'static [&'static str] {
        &[
            "value",
            "min",
            "max",
            "step",
            "decimals",
            "unit",
            "value-scale",
            "value-offset",
            "value-labels",
            "taper",
            "drag-rows",
            "drag",
            "drag-step",
            "drag-snap",
            "drag-snap-origin",
            "width",
            "height",
            "font-size",
            "noui",
            "mode",
            "text-align",
            "text-color",
            "active-color",
            "background-color",
            "bg-color",
            "border-color",
            "cursor-color",
            "edit-color",
            "fill-color",
            "focus-color",
            "highlight-color",
            "ring-color",
            "shadow-color",
            "tri-color",
            "border-width",
            "corner-radius",
            "active",
            "on-change",
            "on-release",
            "on-press",
            "plock-active",
            "plock-style",
            "plock-color-r",
            "plock-color-g",
            "plock-color-b",
            "process-value",
            "process-clamped",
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
        // Cache per-character widths for digit rendering
        if let Some(measurer) = ctx.text_measurer {
            let font_size = get_prop_num(node, "font-size")
                .map(f64_to_f32)
                .unwrap_or(ctx.inherited_font_size);
            let cell_w = ctx.cell_w.max(1.0);
            let key = (
                font_size.to_bits(),
                cell_w.to_bits(),
                super::ui_px_scale().to_bits(),
            );
            CHAR_WIDTHS.with(|cw| {
                let mut cache = cw.borrow_mut();
                if !cache.contains_key(&key) {
                    if cache.len() > 64 {
                        cache.clear();
                    }
                    let mut widths = HashMap::new();
                    for ch in
                        "0123456789.- %abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ".chars()
                    {
                        let px = measurer.char_advance_px(ch, font_size);
                        widths.insert(ch, px / cell_w);
                    }
                    cache.insert(key, widths);
                }
            });
        }
        Some(Size {
            width: get_prop_num(node, "width").map(f64_to_f32).unwrap_or(8.0),
            height: get_prop_num(node, "height").map(f64_to_f32).unwrap_or(1.4),
        })
    }

    fn baseline_offset(&self, node: &Value, size: Size, ctx: &MeasureCtx<'_>) -> Option<f32> {
        let font_size = get_prop_num(node, "font-size")
            .map(f64_to_f32)
            .unwrap_or(ctx.inherited_font_size);
        Some(super::proportional_text_baseline_offset(
            font_size,
            (size.height - 1.0) * 0.5,
            ctx,
        ))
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
        _local_col: f32,
        local_row: f32,
        modifiers: KeyModifiers,
    ) -> Option<Value> {
        // Store start value and start row (layout-space).
        // local_row ≈ screen_row_from_content_top + scroll, so for non-scrolled
        // views it equals the screen distance from the content area top.
        // A relative picker also stores its current drag rate, so switching
        // Shift mid-drag re-anchors instead of jumping.
        let value = get_f32_prop(&node.props, "value", 0.0);
        let cell = |v: f64| std::rc::Rc::new(std::cell::RefCell::new(Value::Number(v)));
        let mut gesture = vec![cell(value as f64), cell(local_row as f64)];
        if relative_drag(&node.props) {
            gesture.push(cell(relative_drag_rate(modifiers) as f64));
        }
        Some(Value::List(gesture))
    }

    fn mouse_event(
        &self,
        node: &LayoutNode,
        mouse_kind: MouseEventKind,
        _local_col: f32,
        local_row: f32,
        _drag_start: Option<(f32, f32)>,
        gesture: Option<&Value>,
        modifiers: KeyModifiers,
        _cell_w: f32,
        _cell_h: f32,
    ) -> MouseEventOutcome {
        match mouse_kind {
            MouseEventKind::Down(MouseButton::Left) => {
                // Exit any existing edit mode on fresh click
                let mut state = get_state(node.widget_id);
                state.editing = false;
                set_state(node.widget_id, state);
                // Gesture start: fire the optional on-press callback, the
                // twin of on-release (a typed value fires neither).
                if node
                    .props
                    .get("on-press")
                    .is_some_and(|v| !matches!(v, Value::Nil | Value::Bool(false)))
                {
                    MouseEventOutcome::Dispatch(WidgetEvent::Custom(Value::Keyword(
                        "press".to_string(),
                    )))
                } else {
                    MouseEventOutcome::Consume
                }
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                let Some(Value::List(gesture_list)) = gesture else {
                    return MouseEventOutcome::Consume;
                };
                let (start_value, start_row) = match (gesture_list.first(), gesture_list.get(1)) {
                    (Some(v), Some(r)) => {
                        let sv = match &*v.borrow() {
                            Value::Number(n) => *n as f32,
                            _ => return MouseEventOutcome::Consume,
                        };
                        let sr = match &*r.borrow() {
                            Value::Number(n) => *n as f32,
                            _ => return MouseEventOutcome::Consume,
                        };
                        (sv, sr)
                    }
                    _ => return MouseEventOutcome::Consume,
                };

                let (min, max) = picker_bounds(&node.props);
                let decimals = get_f32_prop(&node.props, "decimals", 2.0) as u32;
                // `:drag-snap` snaps a drag (not a typed value) to its own,
                // coarser grid (optionally offset by `:drag-snap-origin`); Shift drags freely.
                let step = quantize_step(&node.props, decimals);
                let drag_snap = get_f32_prop(&node.props, "drag-snap", 0.0);
                let using_drag_snap = drag_snap > 0.0 && !modifiers.contains(KeyModifiers::SHIFT);
                let snap = if using_drag_snap {
                    Some(drag_snap)
                } else {
                    step
                };
                let snap_origin = if using_drag_snap && node.props.contains_key("drag-snap-origin")
                {
                    Some(get_f32_prop(&node.props, "drag-snap-origin", 0.0))
                } else {
                    None
                };
                let delta_rows = start_row - local_row; // positive = dragging up

                if relative_drag(&node.props) {
                    let per_row = match get_f32_prop(&node.props, "drag-step", 0.0) {
                        rate if rate > 0.0 => rate,
                        _ => step.unwrap_or_else(|| 10f32.powi(-(decimals as i32))),
                    };
                    let stored_rate = gesture_list
                        .get(2)
                        .and_then(|cell| match &*cell.borrow() {
                            Value::Number(rate) => Some(*rate as f32),
                            _ => None,
                        })
                        .unwrap_or(1.0);
                    let rate = relative_drag_rate(modifiers);
                    let new_value = start_value + delta_rows * per_row * stored_rate;
                    if rate != stored_rate && gesture_list.len() > 2 {
                        // Shift toggled mid-drag: continue from here at the
                        // new rate rather than rescaling the whole travel.
                        *gesture_list[0].borrow_mut() = Value::Number(new_value as f64);
                        *gesture_list[1].borrow_mut() = Value::Number(local_row as f64);
                        *gesture_list[2].borrow_mut() = Value::Number(rate as f64);
                    }
                    let new_value =
                        snap_value_with_origin(&node.props, new_value, min, max, snap, snap_origin);
                    return MouseEventOutcome::Dispatch(WidgetEvent::Custom(Value::Number(
                        new_value as f64,
                    )));
                }

                // Dynamic sensitivity: dragging up to the content-area top
                // (start_row rows above) reaches max; equal distance below → min.
                // Minimum of 5 rows to avoid division-by-near-zero. `:drag-rows`
                // pins the full-travel distance instead, for pickers that sit
                // in a short strip but span a wide range (the *step* panel's
                // retrig pickers): there the content-area rule made five rows
                // of motion cover the whole range.
                // Under a hidden-cursor drag the pointer is virtual and can
                // walk far past the window, so "distance to the content-area
                // top" is meaningless; use a fixed travel distance instead.
                let room = match get_f32_prop(&node.props, "drag-rows", 0.0) {
                    rows if rows > 0.0 => rows,
                    _ if super::hidden_drag_event_active() => HIDDEN_DRAG_ROWS,
                    _ => start_row.max(5.0),
                };

                // `:taper` (see knob_number): the drag walks normalized
                // position, so a log/cube picker spends its travel where the
                // musical action is instead of racing to max.
                let taper = knob_taper(&node.props);
                let start_t = taper_normalize(taper, min, max, start_value);
                let new_t = if delta_rows >= 0.0 {
                    // Dragging up → towards max
                    let frac = (delta_rows / room).min(1.0);
                    start_t + frac * (1.0 - start_t)
                } else {
                    // Dragging down → towards min
                    let frac = ((-delta_rows) / room).min(1.0);
                    start_t - frac * start_t
                };
                let new_value = taper_denormalize(taper, min, max, new_t);
                let new_value = if snap_origin.is_some() {
                    snap_value_with_origin(&node.props, new_value, min, max, snap, snap_origin)
                } else {
                    quantize_value(new_value, min, max, snap)
                };

                MouseEventOutcome::Dispatch(WidgetEvent::Custom(Value::Number(new_value as f64)))
            }
            MouseEventKind::Up(MouseButton::Left) => {
                // Gesture end: fire the optional on-release callback (the
                // drag capture routes the Up here even when the pointer left
                // the widget). Number payloads mean value changes, so the
                // release rides a keyword sentinel.
                if node
                    .props
                    .get("on-release")
                    .is_some_and(|v| !matches!(v, Value::Nil | Value::Bool(false)))
                {
                    MouseEventOutcome::Dispatch(WidgetEvent::Custom(Value::Keyword(
                        "release".to_string(),
                    )))
                } else {
                    MouseEventOutcome::Consume
                }
            }
            _ => MouseEventOutcome::Consume,
        }
    }

    fn key_event(&self, node: &LayoutNode, key: WidgetKeyEvent) -> Option<WidgetEvent> {
        let mut state = get_state(node.widget_id);
        if !state.editing && key.code == KeyCode::Enter && key.modifiers == KeyModifiers::NONE {
            return Some(WidgetEvent::Custom(Value::Nil));
        }
        let value = get_f32_prop(&node.props, "value", 0.0) as f64;
        let decimals = get_f32_prop(&node.props, "decimals", 2.0) as u32;
        let (min, max) = picker_bounds(&node.props);
        let (min, max) = (min as f64, max as f64);
        let displayed_value = display_value(&node.props, value as f32) as f64;
        let displayed_min = display_value(&node.props, min as f32) as f64;
        let displayed_max = display_value(&node.props, max as f32) as f64;

        match handle_number_picker_edit_key(
            &mut state,
            key,
            displayed_value,
            displayed_min,
            displayed_max,
        )? {
            NumberPickerEditOutcome::StateChanged => {
                set_state(node.widget_id, state);
                Some(WidgetEvent::Custom(Value::Nil))
            }
            NumberPickerEditOutcome::Commit(value) => {
                let value = model_value_from_display(&node.props, value as f32) as f64;
                let step = quantize_step(&node.props, decimals);
                let value = snap_value(&node.props, value as f32, min as f32, max as f32, step) as f64;
                set_state(node.widget_id, state);
                Some(WidgetEvent::Custom(Value::Number(value)))
            }
        }
    }

    fn handle_event(&self, node: &LayoutNode, event: WidgetEvent) -> Option<EventOutput> {
        let WidgetEvent::Custom(ref value) = event else {
            return None;
        };
        // Nil = cursor/edit state change only, no callback
        if matches!(value, Value::Nil) {
            return None;
        }
        // :press / :release sentinels = the pointer gesture began / ended;
        // route to on-press / on-release.
        if let Value::Keyword(keyword) = value
            && keyword == "press"
        {
            let callback = node
                .props
                .get("on-press")
                .filter(|v| !matches!(v, Value::Nil | Value::Bool(false)))
                .cloned()?;
            return Some(EventOutput {
                callback,
                args: Vec::new(),
            });
        }
        if matches!(value, Value::Keyword(keyword) if keyword == "release") {
            let callback = node
                .props
                .get("on-release")
                .filter(|v| !matches!(v, Value::Nil | Value::Bool(false)))
                .cloned()?;
            return Some(EventOutput {
                callback,
                args: Vec::new(),
            });
        }
        let Value::Number(new_value) = value else {
            return None;
        };
        let previous = get_f32_prop(&node.props, "value", 0.0);
        let (min, max) = picker_bounds(&node.props);
        let decimals = get_f32_prop(&node.props, "decimals", 2.0) as u32;
        let step = quantize_step(&node.props, decimals);
        let new_value = snap_value(&node.props, *new_value as f32, min, max, step);
        if should_trigger_integer_haptic(node.widget_id, previous, new_value, min, max) {
            trigger_level_change_haptic();
        }
        let callback = node
            .props
            .get("on-change")
            .filter(|v| !matches!(v, Value::Nil | Value::Bool(false)))
            .cloned()?;
        Some(EventOutput {
            callback,
            args: vec![Value::Number(new_value as f64)],
        })
    }

    fn tui_render(&self, props: &HashMap<String, Value>, rect: Rect, buf: &mut CellBuffer) {
        let value = get_f32_prop(props, "value", 0.0);
        let decimals = get_f32_prop(props, "decimals", 2.0) as u32;
        let unit = match props.get("unit") {
            Some(Value::String(unit)) => unit.as_str(),
            _ => "",
        };
        let display_value = formatted_display_value(props, value, decimals, unit);
        let text = if number_picker_slider_mode(props) {
            display_value
        } else {
            format!("▶ {display_value}")
        };
        let fg = resolve_named_color(props, "text-color", theme::BUTTON_SECONDARY_FG());
        let row = rect.row.round() as u16;
        let col_start = rect.col.round() as u16;
        let max_col = col_start + rect.width.round() as u16;
        for (i, ch) in text.chars().enumerate() {
            let c = col_start + i as u16;
            if c >= max_col {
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
            "number-picker" => super::button::BUTTON_SURFACE_SHADER.source(backend),
            "number-picker-tri" => NUMBER_PICKER_TRI_SHADER.source(backend),
            "number-picker-slider" => NUMBER_PICKER_SLIDER_SHADER.source(backend),
            _ => None,
        }
    }

    fn focus_decoration(&self, node: &LayoutNode) -> FocusDecoration {
        if !get_bool_prop(&node.props, "noui", false) {
            return FocusDecoration::None;
        }
        FocusDecoration::Corners(FocusCornerStyle::new(resolve_named_color(
            &node.props,
            "focus-color",
            number_picker_edit_color(&node.props),
        )))
    }

    fn build_primitives(
        &self,
        _widget_type: &str,
        node: &LayoutNode,
        viewport: WidgetViewport,
    ) -> Vec<GpuPrimitive> {
        let value = get_f32_prop(&node.props, "value", 0.0);
        let decimals = get_f32_prop(&node.props, "decimals", 2.0) as u32;
        let state = get_state(node.widget_id);
        let is_focused = viewport.focused_widget_id == Some(node.widget_id);
        let effective_focused = is_focused || state.editing;
        let noui = get_bool_prop(&node.props, "noui", false);
        let slider_mode = number_picker_slider_mode(&node.props);
        let corner_radius = get_f32_prop(&node.props, "corner-radius", 12.0);
        let unit = match node.props.get("unit") {
            Some(Value::String(unit)) => unit.as_str(),
            _ => "",
        };
        let text_align = match node.props.get("text-align") {
            Some(Value::Keyword(align)) => align.as_str(),
            _ => "start",
        };

        let font_size = get_f32_prop(&node.props, "font-size", DEFAULT_FONT_SIZE);

        let active = get_bool_prop(&node.props, "active", false);
        let plocked = plock_active(&node.props);
        let normal_text_color =
            resolve_named_color(&node.props, "text-color", theme::BUTTON_SECONDARY_FG());
        // Display panels supply ink that contrasts with their own surface.
        // Underline-only locks retain that ink for both the value and marker;
        // a global lock accent may be indistinguishable from the panel itself.
        let plock_color = if matches!(node.props.get("plock-style"),
            Some(Value::Keyword(style)) if style == "underline")
        {
            normal_text_color
        } else {
            plock_color(&node.props)
        };
        let active_color = resolve_named_color(
            &node.props,
            "active-color",
            Color::rgba(113.0 / 255.0, 191.0 / 255.0, 207.0 / 255.0, 1.0),
        );
        let text_color = if active {
            active_color
        } else if plocked {
            plock_color
        } else {
            normal_text_color
        };
        let edit_color = number_picker_edit_color(&node.props);
        let focus_color = resolve_named_color(&node.props, "focus-color", edit_color);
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

        let mut prims = Vec::new();

        if !noui {
            let bg_color = number_picker_bg(&node.props);
            let ring_color = resolve_named_color(&node.props, "ring-color", theme::DROPDOWN_RING());
            let tri_color =
                resolve_named_color(&node.props, "tri-color", theme::BUTTON_SECONDARY_FG());
            let border_color = if slider_mode && effective_focused {
                focus_color
            } else if plocked {
                plock_color
            } else {
                number_picker_border(&node.props)
            };
            let highlight_color = number_picker_highlight(&node.props);
            let shadow_color = number_picker_shadow(&node.props);

            // ── Focus ring ──
            if effective_focused && !slider_mode {
                let ring_v = RING_WIDTH;
                let ring_h = RING_WIDTH * viewport.cell_h / viewport.cell_w;
                let ring_rect = Rect {
                    row: node.rect.row - ring_v,
                    col: node.rect.col - ring_h,
                    width: node.rect.width + ring_h * 2.0,
                    height: node.rect.height + ring_v * 2.0,
                };
                let (ndc_min, ndc_max) = ndc_bounds(ring_rect, viewport);
                let px_w = ring_rect.width * viewport.cell_w;
                let px_h = ring_rect.height * viewport.cell_h;
                prims.push(GpuPrimitive::WidgetInstance {
                    widget_type: "number-picker".to_string(),
                    instance: WidgetInstance {
                        ndc_min,
                        ndc_max,
                        value_t: 0.0,
                        orientation: 0.0,
                        itime: viewport.time_seconds,
                        uniform_a: [0.0; 4],
                        uniform_b: [0.0; 4],
                        uniform_c: [0.0; 4],
                        uniform_d: [0.0; 4],
                        color_a: ring_color.to_rgba(),
                        color_b: [0.0; 4],
                        color_c: [0.0; 4],
                        color_d: [0.0; 4],
                        corner_radius: normalized_corner_radius(ring_rect, viewport, corner_radius),
                        pixel_aspect: if px_h > 0.0 { px_w / px_h } else { 1.0 },
                    },
                    is_background: true,
                });
            }

            // Slider mode uses one flat surface primitive below. The standard
            // mode keeps the softly lit button surface.
            if !slider_mode {
                prims.push(super::button::bezel_primitive(
                    &super::button::BezelPaint {
                        radius: normalized_corner_radius(node.rect, viewport, corner_radius),
                        tab: false,
                        fill_slot: number_picker_own_bg(&node.props)
                            .is_none()
                            .then_some(super::button::BezelFill::Dropdown),
                        border_slot: number_picker_border_is_slot(&node.props),
                        press: 0.0,
                        fill: bg_color,
                        border: border_color,
                        highlight: highlight_color,
                        shadow: shadow_color,
                    },
                    &node.props,
                    node.rect,
                    viewport,
                    "number-picker",
                ));
            }

            if slider_mode {
                let min = get_f32_prop(&node.props, "min", 0.0);
                let max = get_f32_prop(&node.props, "max", 1.0);
                let range = max - min;
                let normalized_value = if range > 0.0 {
                    ((value - min) / range).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let fill_origin = if min < 0.0 && max > 0.0 {
                    (-min / range).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let (ndc_min, ndc_max) = ndc_bounds(node.rect, viewport);
                let px_w = node.rect.width * viewport.cell_w;
                let px_h = node.rect.height * viewport.cell_h;
                prims.push(GpuPrimitive::WidgetInstance {
                    widget_type: "number-picker-slider".to_string(),
                    instance: WidgetInstance {
                        ndc_min,
                        ndc_max,
                        value_t: normalized_value,
                        orientation: 0.0,
                        itime: viewport.time_seconds,
                        uniform_a: [
                            get_f32_prop(&node.props, "border-width", 2.0).max(0.0),
                            fill_origin,
                            0.0,
                            0.0,
                        ],
                        uniform_b: [0.0; 4],
                        uniform_c: [0.0; 4],
                        uniform_d: [0.0; 4],
                        color_a: bg_color.to_rgba(),
                        color_b: border_color.to_rgba(),
                        color_c: number_picker_fill(&node.props).to_rgba(),
                        color_d: [0.0; 4],
                        corner_radius: normalized_corner_radius(node.rect, viewport, corner_radius),
                        pixel_aspect: if px_h > 0.0 { px_w / px_h } else { 1.0 },
                    },
                    is_background: true,
                });
            } else {
                // ── Triangle indicator ──
                let tri_h = node.rect.height * 0.5;
                let tri_w = tri_h * 1.5;
                let tri_rect = Rect {
                    row: node.rect.row + (node.rect.height - tri_h) * 0.5,
                    col: node.rect.col + TEXT_PADDING_H * 0.6,
                    width: tri_w,
                    height: tri_h,
                };
                let (ndc_min, ndc_max) = ndc_bounds(tri_rect, viewport);
                let px_w = tri_rect.width * viewport.cell_w;
                let px_h = tri_rect.height * viewport.cell_h;
                prims.push(GpuPrimitive::WidgetInstance {
                    widget_type: "number-picker-tri".to_string(),
                    instance: WidgetInstance {
                        ndc_min,
                        ndc_max,
                        value_t: 0.0,
                        orientation: 0.0,
                        itime: viewport.time_seconds,
                        uniform_a: [0.0; 4],
                        uniform_b: [0.0; 4],
                        uniform_c: [0.0; 4],
                        uniform_d: [0.0; 4],
                        color_a: tri_color.to_rgba(),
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

        // ── Process effective-value bar (eseq-p1kg) ──
        // A thin strip along the bottom edge, anchored at the base value and
        // running to the value a step process last wrote onto this param.
        // Drawn inside the widget's own bounds so mapping a param never
        // reflows the panel, and drawn in `noui` mode too, since the compact
        // grid picker is `noui`. Direction reads as sign; a brighter cap at
        // the far end marks a write that hit the range end and clamped.
        if let Some(process_value) = node.props.get("process-value").and_then(|v| match v {
            Value::Number(n) if n.is_finite() => Some(*n as f32),
            _ => None,
        }) {
            let min = get_f32_prop(&node.props, "min", 0.0);
            let max = get_f32_prop(&node.props, "max", 100.0);
            if (max - min).abs() > 0.000_001 && process_value.is_finite() {
                let taper = knob_taper(&node.props);
                let base_t = taper_normalize(taper, min, max, value).clamp(0.0, 1.0);
                let proc_t = taper_normalize(taper, min, max, process_value).clamp(0.0, 1.0);
                let accent = theme::PROCESS_LANE_ACCENT();
                let inset = TEXT_PADDING_H.min(node.rect.width * 0.1);
                let span_col = node.rect.col + inset;
                let span_w = (node.rect.width - inset * 2.0).max(0.0);
                let bar_h = (super::ui_design_px(2.0) / viewport.cell_h).min(node.rect.height * 0.2);
                let px_w = |px: f32| super::ui_design_px(px) / viewport.cell_w;
                let row = node.rect.row + node.rect.height - bar_h;
                let x_of = |t: f32| span_col + t * span_w;
                let (lo_t, hi_t) = if proc_t >= base_t { (base_t, proc_t) } else { (proc_t, base_t) };
                if hi_t - lo_t > 0.002 {
                    prims.push(GpuPrimitive::Rect(GpuRectPrimitive {
                        rect: Rect {
                            row,
                            col: x_of(lo_t),
                            width: (x_of(hi_t) - x_of(lo_t)).max(px_w(1.0)),
                            height: bar_h,
                        },
                        color: Color { a: accent.a * 0.8, ..accent },
                    }));
                }
                // Anchor tick at the base, so a near-zero offset still shows
                // where the strip grows from.
                let tick_w = px_w(2.0);
                prims.push(GpuPrimitive::Rect(GpuRectPrimitive {
                    rect: Rect {
                        row,
                        col: (x_of(base_t) - tick_w * 0.5).clamp(span_col, span_col + span_w - tick_w),
                        width: tick_w,
                        height: bar_h,
                    },
                    color: accent,
                }));
                if get_f32_prop(&node.props, "process-clamped", 0.0) >= 0.5 {
                    let cap_w = px_w(3.0);
                    prims.push(GpuPrimitive::Rect(GpuRectPrimitive {
                        rect: Rect {
                            row: row - bar_h * 0.5,
                            col: (x_of(proc_t) - cap_w * 0.5).clamp(span_col, span_col + span_w - cap_w),
                            width: cap_w,
                            height: bar_h * 1.5,
                        },
                        color: Color {
                            r: (accent.r + 0.5).min(1.0),
                            g: (accent.g + 0.5).min(1.0),
                            b: (accent.b + 0.5).min(1.0),
                            a: 1.0,
                        },
                    }));
                }
            }
        }

        // ── Value text ──
        let base_text_col = if noui || slider_mode {
            node.rect.col + TEXT_PADDING_H
        } else {
            node.rect.col + TEXT_PADDING_H + TRIANGLE_WIDTH
        };
        let text_row = node.rect.row + (node.rect.height - 1.0) * 0.5;
        let transparent = Color {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 0.0,
        };

        let display_value = formatted_display_value(&node.props, value, decimals, unit);
        let (display_text, fg) = if state.editing {
            (state.edit_text.clone(), edit_color)
        } else if effective_focused {
            (display_value, edit_color)
        } else {
            (display_value, text_color)
        };
        let text_width = cursor_x_from_cache(
            &display_text,
            display_text.chars().count(),
            font_size,
            viewport.cell_w,
        );
        let text_col = match text_align {
            "center" => node.rect.col + ((node.rect.width - text_width).max(0.0) * 0.5),
            "right" => node.rect.col + (node.rect.width - text_width - TEXT_PADDING_H).max(0.0),
            _ => base_text_col,
        };

        if !display_text.is_empty() {
            prims.push(GpuPrimitive::ProportionalText(
                GpuProportionalTextPrimitive {
                    row: text_row,
                    col: text_col,
                    align_width: 0.0,
                    h_align: 0.0,
                    text: display_text.clone(),
                    font_size,
                    scale: 1.0,
                    fg,
                    bg: transparent,
                    face: crate::ui::glyph_atlas::TextFace::Regular,
                    fade_width: 0.0,
                },
            ));
        }

        // ── Cursor (when editing) ──
        if effective_focused && state.editing {
            let cursor_pos = state.cursor_pos;
            let cursor_x =
                cursor_x_from_cache(&display_text, cursor_pos, font_size, viewport.cell_w);
            let cursor_col = text_col + cursor_x;
            let cursor_rect = Rect {
                row: node.rect.row + 0.15,
                col: cursor_col,
                width: 0.08,
                height: node.rect.height - 0.3,
            };
            prims.push(GpuPrimitive::Rect(GpuRectPrimitive {
                rect: cursor_rect,
                color: cursor_color,
            }));
        }

        if plocked || active {
            let underline_rect = Rect {
                row: node.rect.row + node.rect.height - 0.08,
                col: node.rect.col,
                width: node.rect.width,
                height: 0.06,
            };
            prims.push(GpuPrimitive::Rect(GpuRectPrimitive {
                rect: underline_rect,
                color: if active { active_color } else { plock_color },
            }));
        }

        prims
    }
}

// ── GPU shaders ──────────────────────────────────────────────────────────────

const NUMBER_PICKER_SLIDER_SHADER: super::ShaderSources = super::ShaderSources::both(
    r#"
float number_picker_slider_rounded_rect(float2 p, float2 size, float radius)
{
    float2 q = abs(p) - (size - float2(radius));
    return length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - radius;
}

fragment float4 widget_frag(WidgetVaryings in [[stage_in]])
{
    float aspect = max(in.aspect, 0.001);
    float2 p = float2((in.uv.x - 0.5) * 2.0 * aspect, (in.uv.y - 0.5) * 2.0);
    float2 size = float2(aspect, 1.0);
    float radius = min(in.corner_radius, min(aspect, 1.0));

    float outer_distance = number_picker_slider_rounded_rect(p, size, radius);
    float outer_edge = fwidth(outer_distance) * 1.2;
    float outer_mask = smoothstep(outer_edge, -outer_edge, outer_distance);

    float px = max(max(fwidth(p.x), fwidth(p.y)), 0.001);
    float border_width = in.uniform_a.x * px;
    float2 inner_size = max(size - float2(border_width), float2(0.001));
    float inner_distance = number_picker_slider_rounded_rect(
        p,
        inner_size,
        max(radius - border_width, 0.0)
    );
    float inner_edge = fwidth(inner_distance) * 1.2;
    float inner_mask = smoothstep(inner_edge, -inner_edge, inner_distance);
    float border_mask = clamp(outer_mask - inner_mask, 0.0, 1.0);

    float cutoff_edge = max(fwidth(in.uv.x), 0.0005);
    float segment_start = min(in.value_t, in.uniform_a.y);
    float segment_end = max(in.value_t, in.uniform_a.y);
    float left_mask = smoothstep(segment_start - cutoff_edge, segment_start + cutoff_edge, in.uv.x);
    float right_mask = smoothstep(segment_end + cutoff_edge, segment_end - cutoff_edge, in.uv.x);
    float segment_mask = left_mask * right_mask * step(0.0001, abs(in.value_t - in.uniform_a.y));
    float fill_alpha = in.color_c.a * segment_mask;
    float inner_alpha = fill_alpha + in.color_a.a * (1.0 - fill_alpha);
    float3 inner_rgb = (
        in.color_c.rgb * fill_alpha
        + in.color_a.rgb * in.color_a.a * (1.0 - fill_alpha)
    ) / max(inner_alpha, 0.0001);

    float surface_alpha = inner_alpha * inner_mask;
    float border_alpha = in.color_b.a * border_mask;
    float out_alpha = border_alpha + surface_alpha * (1.0 - border_alpha);
    if (out_alpha < 0.002) { discard_fragment(); }
    float3 out_rgb = (
        in.color_b.rgb * border_alpha
        + inner_rgb * surface_alpha * (1.0 - border_alpha)
    ) / out_alpha;
    return float4(out_rgb, out_alpha);
}
"#,
    super::wgsl::NUMBER_PICKER_SLIDER_SHADER,
);

const NUMBER_PICKER_TRI_SHADER: super::ShaderSources = super::ShaderSources::both(
    r#"
float number_picker_segment_distance(float2 p, float2 a, float2 b)
{
    float2 pa = p - a;
    float2 ba = b - a;
    float h = clamp(dot(pa, ba) / max(dot(ba, ba), 0.0001), 0.0, 1.0);
    return length(pa - ba * h);
}

fragment float4 widget_frag(WidgetVaryings in [[stage_in]])
{
    float2 uv = in.uv;
    float aspect = in.aspect;
    float4 col = in.color_a;

    // Aspect-corrected coordinates
    float2 p = float2((uv.x - 0.5) * 2.0 * aspect, (uv.y - 0.5) * 2.0);

    // Right-pointing filled triangle (play button style)
    // Vertices: left-top (-0.5a, -0.7), left-bottom (-0.5a, 0.7), right (0.6a, 0)
    float2 a = float2(-0.5 * aspect, -0.7);
    float2 b = float2(-0.5 * aspect,  0.7);
    float2 c = float2( 0.6 * aspect,  0.0);

    float d1 = (b.x - a.x) * (p.y - a.y) - (b.y - a.y) * (p.x - a.x);
    float d2 = (c.x - b.x) * (p.y - b.y) - (c.y - b.y) * (p.x - b.x);
    float d3 = (a.x - c.x) * (p.y - c.y) - (a.y - c.y) * (p.x - c.x);

    bool has_neg = (d1 < 0.0) || (d2 < 0.0) || (d3 < 0.0);
    bool has_pos = (d1 > 0.0) || (d2 > 0.0) || (d3 > 0.0);
    bool inside = !(has_neg && has_pos);
    float edge_distance = min(
        number_picker_segment_distance(p, a, b),
        min(number_picker_segment_distance(p, b, c), number_picker_segment_distance(p, c, a))
    );
    float signed_distance = inside ? -edge_distance : edge_distance;
    float aa = max(fwidth(signed_distance), 0.001) * 1.35;
    float mask = smoothstep(aa, -aa, signed_distance);

    if (mask < 0.002) { discard_fragment(); }
    return float4(col.rgb, col.a * mask);
}
"#,
    super::wgsl::NUMBER_PICKER_TRI_SHADER,
);
