use super::{Align, Justify, WidgetDefinition, distribute_justify, resolve_align, resolve_justify};
use crate::layout::{
    Constraints, LayoutCtx, LayoutNode, MeasureCtx, Rect, Size, f64_to_f32, get_prop_num,
    prop_is_keyword, shrink_constraints_xy,
};
use crate::vm::Value;

pub struct HStackWidget;

pub static HSTACK_WIDGET: HStackWidget = HStackWidget;

impl WidgetDefinition for HStackWidget {
    fn names(&self) -> &'static [&'static str] {
        &["h-stack"]
    }

    fn doc(&self) -> &'static str {
        "Lays children out left to right: the basic row. :gap defaults to 1 cell (v-stack's \
is 0); :padding insets every side. :align places children vertically: :start \
(default), :center, :end, :stretch (each child takes the full row height) or \
:baseline (text baselines line up, e.g. a label beside a number-picker). :justify \
spreads leftover width when no child has :flex: :start (default), :center, :end, \
:space-between, :space-around, :space-evenly. A child's :flex N takes a share of the \
leftover width, but only in a row with :width :fill; otherwise the row is exactly as \
wide as its children and nothing is left over. A child's :min-width floors its width \
even when :flex would otherwise shrink it below that floor (e.g. a trailing fill \
panel that stays readable and scrolls horizontally when siblings fill the viewport). \
In a fill row, flex children are re-measured at their final width, so a wrapping label \
or a wrap inside one sets the row height correctly. Without :width :fill children are \
not width-constrained at all, so long text runs past the edge instead of wrapping. \
Natural size is the summed child widths plus gaps by the tallest child (a :height \
:fill child does not count toward that height). Example: (h-stack :width :fill :gap \
0.5 :align :center (label \"Cutoff\") (slider :bind cutoff :flex 1) (number-picker \
:bind cutoff :decimals 0))"
    }

    fn is_container(&self) -> bool {
        true
    }

    fn size_affecting_props(&self) -> &'static [&'static str] {
        &["padding", "gap", "align", "justify", "width"]
    }

    fn completion_props(&self) -> &'static [&'static str] {
        &[
            "padding",
            "gap",
            "align",
            "justify",
            "width",
            "height",
            "flex",
            "min-width",
        ]
    }

    fn measure(
        &self,
        node: &Value,
        children: &[&Value],
        constraints: Constraints,
        _ctx: &MeasureCtx<'_>,
        measure_child: &mut dyn FnMut(&Value, Constraints) -> Option<Size>,
    ) -> Option<Size> {
        let padding = get_prop_num(node, "padding").map(f64_to_f32).unwrap_or(0.0);
        let pad_y = padding / constraints.aspect;
        let gap = get_prop_num(node, "gap").map(f64_to_f32).unwrap_or(1.0);
        let mut inner = shrink_constraints_xy(constraints, padding, pad_y);
        if !prop_is_keyword(node, "width", "fill") {
            inner.max_width = f32::INFINITY;
        }
        let mut child_sizes: Vec<(&Value, Size)> = children
            .iter()
            .copied()
            .filter_map(|child| {
                let mut child_constraints = inner;
                if child_flex(child) <= 0.0 && child_unconstrained_in_fill_row(child) {
                    child_constraints.max_width = f32::INFINITY;
                }
                let mut size = measure_child(child, child_constraints)?;
                let min_w = child_min_width(child);
                if min_w > 0.0 {
                    size.width = size.width.max(min_w);
                }
                Some((child, size))
            })
            .collect();
        let total_gap = gap * (child_sizes.len() as f32 - 1.0).max(0.0);
        let width = child_sizes.iter().map(|(_, size)| size.width).sum::<f32>() + total_gap;
        // A fill row hands its flex children their final width only in layout,
        // so a width-dependent flex child (a `wrap`, a wrapped label) measured
        // at the full row width here would under-report its height. Re-measure
        // those children at the width layout will actually give them so the
        // row grows to hold them.
        if inner.max_width.is_finite() {
            let entries: Vec<(f32, f32, f32)> = child_sizes
                .iter()
                .map(|(child, size)| {
                    let flex = child_flex(child);
                    let min_w = child_min_width(child);
                    let base = if flex > 0.0 {
                        get_prop_num(child, "width")
                            .map(f64_to_f32)
                            .unwrap_or(0.0)
                            .max(0.0)
                    } else {
                        size.width
                    };
                    (base, flex, min_w)
                })
                .collect();
            if entries.iter().any(|&(_, flex, _)| flex > 0.0) {
                let (final_widths, _) = distribute_widths(&entries, inner.max_width, total_gap);
                for ((child, size), final_width) in child_sizes.iter_mut().zip(final_widths) {
                    if child_flex(child) <= 0.0 {
                        continue;
                    }
                    let mut final_constraints = inner;
                    final_constraints.max_width = final_width;
                    if let Some(final_size) = measure_child(child, final_constraints) {
                        size.height = final_size.height;
                    }
                }
            }
        }
        // Exclude `:height :fill` children from the height max — they consume
        // the full incoming constraint, which would inflate the h-stack's
        // natural height to the parent's max and break sibling-aware layout.
        // :fill children stretch back to the h-stack's height in layout via
        // :align :stretch, so they don't need to contribute to the max.
        let height = child_sizes
            .iter()
            .filter(|(child, _)| !prop_is_keyword(child, "height", "fill"))
            .map(|(_, size)| size.height)
            .fold(0.0_f32, f32::max);
        Some(Size {
            width: width + padding * 2.0,
            height: height + pad_y * 2.0,
        })
    }

    fn layout_children(
        &self,
        node: &Value,
        area: Rect,
        children: &[&Value],
        aspect: f32,
        measure_ctx: &MeasureCtx<'_>,
        _layout_ctx: LayoutCtx,
        measure_child: &mut dyn FnMut(&Value, Constraints) -> Option<Size>,
        build_child: &mut dyn FnMut(&Value, Rect, LayoutCtx) -> LayoutNode,
    ) -> Vec<LayoutNode> {
        let padding = get_prop_num(node, "padding").map(f64_to_f32).unwrap_or(0.0);
        let pad_y = padding / aspect;
        let gap = get_prop_num(node, "gap").map(f64_to_f32).unwrap_or(1.0);
        let align = resolve_align(node, "align", Align::Start);
        let justify = resolve_justify(node, "justify", Justify::Start);

        let inner_width = (area.width - padding * 2.0).max(0.0);
        let inner_height = (area.height - pad_y * 2.0).max(0.0);
        let mut inner_constraints = Constraints {
            min_width: 0.0,
            max_width: inner_width,
            min_height: 0.0,
            max_height: inner_height,
            aspect: 1.0,
        };
        if !prop_is_keyword(node, "width", "fill") {
            inner_constraints.max_width = f32::INFINITY;
        }

        // Pass 1: measure all children, collect flex values and min-width
        // floors. In a fill row, flex children should not consume their
        // intrinsic/default width before flex distribution; they receive the
        // remaining width after fixed children and gaps are reserved (floored
        // at `:min-width`).
        let measured: Vec<(&Value, Size, f32, f32)> = children
            .iter()
            .copied()
            .filter_map(|child| {
                let flex = child_flex(child);
                let min_w = child_min_width(child);
                let mut child_constraints = inner_constraints;
                if prop_is_keyword(node, "width", "fill") {
                    if flex > 0.0 {
                        child_constraints.max_width = 0.0;
                    } else if child_unconstrained_in_fill_row(child) {
                        child_constraints.max_width = f32::INFINITY;
                    }
                }
                let size = measure_child(child, child_constraints)?;
                Some((child, size, flex, min_w))
            })
            .collect();

        let count = measured.len();
        if count == 0 {
            return vec![];
        }

        // Compute final widths: non-flex children keep at least :min-width,
        // flex children split leftover width with :min-width floors.
        let total_gap = gap * (count as f32 - 1.0).max(0.0);
        let entries: Vec<(f32, f32, f32)> = measured
            .iter()
            .map(|(_, s, flex, min_w)| (s.width, *flex, *min_w))
            .collect();
        let (final_widths, justify_remaining) =
            distribute_widths(&entries, inner_width, total_gap);

        let (start_offset, effective_gap) =
            distribute_justify(justify, justify_remaining, count, gap);

        // Flex children were measured at zero width so they would not eat the
        // row before distribution; now that their final width is known,
        // measure them again at it for their height. Widths are unchanged.
        let measured: Vec<(&Value, Size)> = measured
            .into_iter()
            .zip(final_widths)
            .map(|((child, size, flex, _), final_width)| {
                if flex > 0.0 && prop_is_keyword(node, "width", "fill") {
                    let mut final_constraints = inner_constraints;
                    final_constraints.max_width = final_width;
                    let height = measure_child(child, final_constraints)
                        .map(|final_size| final_size.height)
                        .unwrap_or(size.height);
                    (
                        child,
                        Size {
                            width: final_width,
                            height,
                        },
                    )
                } else {
                    (
                        child,
                        Size {
                            width: final_width,
                            height: size.height,
                        },
                    )
                }
            })
            .collect();

        let baseline_offset = |child: &Value, size: &Size| -> f32 {
            super::widget_baseline_offset(child, *size, measure_ctx)
        };

        // For baseline mode: find the maximum rendered baseline offset.
        let max_baseline = if align == Align::Baseline {
            measured
                .iter()
                .map(|(child, size)| baseline_offset(child, size))
                .fold(0.0_f32, f32::max)
        } else {
            0.0
        };

        // Pass 2: position children
        let mut cursor_col = area.col + padding + start_offset;
        measured
            .into_iter()
            .map(|(child, size)| {
                let child_width = size.width;
                let child_height = if align == Align::Stretch {
                    inner_height
                } else {
                    size.height
                };
                let row = match align {
                    Align::Start | Align::Stretch => area.row + pad_y,
                    Align::Center => area.row + pad_y + (inner_height - child_height) / 2.0,
                    Align::End => area.row + pad_y + inner_height - child_height,
                    Align::Baseline => {
                        // Shift the child so its rendered baseline aligns with max_baseline.
                        let child_bl = baseline_offset(child, &size);
                        area.row + pad_y + (max_baseline - child_bl)
                    }
                };
                let rect = Rect {
                    row,
                    col: cursor_col,
                    width: child_width,
                    height: child_height,
                };
                cursor_col += child_width + effective_gap;
                build_child(child, rect, LayoutCtx::default())
            })
            .collect()
    }
}

fn child_flex(child: &Value) -> f32 {
    get_prop_num(child, "flex")
        .map(f64_to_f32)
        .unwrap_or(0.0)
        .max(0.0)
}

fn child_min_width(child: &Value) -> f32 {
    get_prop_num(child, "min-width")
        .map(f64_to_f32)
        .unwrap_or(0.0)
        .max(0.0)
}

/// Whether a non-flex child of a `:width :fill` `h-stack` lays out horizontally
/// unconstrained (so clamping its measurement to `inner_width` would lie about
/// its laid-out extent and cause subsequent siblings to overlap it).
///
/// A non-fill `h-stack` always measures and lays out its own children with
/// `max_width = INFINITY`; wrapping it in an unsized `box` preserves that
/// unbounded extent.
fn child_unconstrained_in_fill_row(child: &Value) -> bool {
    let Some(widget_type) = crate::layout::get_widget_type(child) else {
        return false;
    };
    if widget_type == "h-stack" {
        return !prop_is_keyword(child, "width", "fill");
    }
    if widget_type == "box"
        && !prop_is_keyword(child, "width", "fill")
        && get_prop_num(child, "width").is_none()
    {
        return crate::layout::with_children(child, |children| {
            children
                .first()
                .is_some_and(|first| child_unconstrained_in_fill_row(first))
        });
    }
    false
}

/// Compute final widths for children of an `h-stack`, respecting each child's
/// `:flex` weight and `:min-width` floor.
///
/// Non-flex children keep `base_width.max(min_width)`. Flex children split
/// leftover `inner_width` proportionally; any flex child whose share falls
/// below its `:min-width` is pinned to `:min-width` and the rest is
/// redistributed among the remaining flex children.
fn distribute_widths(
    entries: &[(f32, f32, f32)],
    inner_width: f32,
    total_gap: f32,
) -> (Vec<f32>, f32) {
    let mut widths: Vec<f32> = entries
        .iter()
        .map(|&(base, flex, min_w)| if flex > 0.0 { base } else { base.max(min_w) })
        .collect();
    let total_base: f32 = widths.iter().sum();
    let remaining = (inner_width - total_base - total_gap).max(0.0);

    let mut active: Vec<usize> = entries
        .iter()
        .enumerate()
        .filter_map(|(i, &(_, flex, _))| (flex > 0.0).then_some(i))
        .collect();
    if active.is_empty() {
        return (widths, remaining);
    }

    let mut extra_pool = remaining;
    while !active.is_empty() {
        let total_flex: f32 = active.iter().map(|&i| entries[i].1).sum();
        let pool = extra_pool;
        let mut clamped_any = false;
        let mut next_active = Vec::with_capacity(active.len());
        for &i in &active {
            let (base, flex, min_w) = entries[i];
            let floor = base.max(min_w);
            let share = if total_flex > 0.0 {
                pool * (flex / total_flex)
            } else {
                0.0
            };
            if base + share < floor {
                widths[i] = floor;
                extra_pool = (extra_pool - (floor - base)).max(0.0);
                clamped_any = true;
            } else {
                next_active.push(i);
            }
        }
        if !clamped_any {
            for &i in &active {
                let (base, flex, _) = entries[i];
                let share = if total_flex > 0.0 {
                    pool * (flex / total_flex)
                } else {
                    0.0
                };
                widths[i] = base + share;
            }
            break;
        }
        active = next_active;
    }

    (widths, 0.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::TextMeasurer;
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::rc::Rc;

    struct BaselineMeasurer;

    impl TextMeasurer for BaselineMeasurer {
        fn measure_text_px(&self, text: &str, font_size: f32) -> f32 {
            text.chars().count() as f32 * font_size * 0.5
        }

        fn line_height_px(&self, font_size: f32) -> f32 {
            font_size
        }

        fn cap_height_px(&self, font_size: f32) -> f32 {
            font_size * 0.7
        }
    }

    fn widget(widget_type: &str, font_size: f64) -> Value {
        Value::Map(HashMap::from([
            (
                "type".to_string(),
                Rc::new(RefCell::new(Value::Keyword(widget_type.to_string()))),
            ),
            (
                "font-size".to_string(),
                Rc::new(RefCell::new(Value::Number(font_size))),
            ),
        ]))
    }

    fn baseline_stack() -> Value {
        Value::Map(HashMap::from([(
            "align".to_string(),
            Rc::new(RefCell::new(Value::Keyword("baseline".to_string()))),
        )]))
    }

    #[test]
    fn baseline_alignment_uses_rendered_label_and_number_picker_baselines() {
        let children = vec![widget("label", 8.0), widget("number-picker", 10.0)];
        let ctx = MeasureCtx {
            text_measurer: Some(&BaselineMeasurer),
            cell_w: 10.0,
            cell_h: 20.0,
            inherited_font_size: 14.0,
        };
        let sizes = [
            Size {
                width: 2.0,
                height: 0.4,
            },
            Size {
                width: 4.0,
                height: 1.0,
            },
        ];
        let mut rects = Vec::new();
        HSTACK_WIDGET.layout_children(
            &baseline_stack(),
            Rect {
                row: 0.0,
                col: 0.0,
                width: 10.0,
                height: 1.0,
            },
            &children.iter().collect::<Vec<_>>(),
            2.0,
            &ctx,
            LayoutCtx::default(),
            &mut |child, _| {
                let widget_type = crate::layout::get_widget_type(child)?;
                Some(if widget_type == "label" { sizes[0] } else { sizes[1] })
            },
            &mut |child, rect, _| {
                rects.push(rect);
                LayoutNode {
                    widget_id: rects.len() as u64,
                    stable_widget_id: None,
                    subtree_root_id: None,
                    parent_subtree_root_id: None,
                    stable_key: None,
                    widget_type: crate::layout::get_widget_type(child).unwrap(),
                    rect,
                    props: HashMap::new(),
                    children: Vec::new(),
                    focusable: false,
                    animation: Default::default(),
                }
            },
        );

        assert_eq!(rects.len(), 2);
        let label_baseline = rects[0].row
            + super::super::widget_baseline_offset(&children[0], sizes[0], &ctx);
        let picker_baseline = rects[1].row
            + super::super::widget_baseline_offset(&children[1], sizes[1], &ctx);
        assert!((label_baseline - picker_baseline).abs() < 0.0001);
        // Rendered baselines, not widget bottoms: aligning the bottom edges of
        // a 0.4-cell label and a 1.0-cell picker would leave the label a long
        // way below where its own text actually sits.
        assert!(
            ((rects[0].row + sizes[0].height) - (rects[1].row + sizes[1].height)).abs() > 0.0001
        );
    }

    fn fill_stack() -> Value {
        Value::Map(HashMap::from([(
            "width".to_string(),
            Rc::new(RefCell::new(Value::Keyword("fill".to_string()))),
        )]))
    }

    fn flex_widget(widget_type: &str, flex: f64) -> Value {
        Value::Map(HashMap::from([
            (
                "type".to_string(),
                Rc::new(RefCell::new(Value::Keyword(widget_type.to_string()))),
            ),
            ("flex".to_string(), Rc::new(RefCell::new(Value::Number(flex)))),
        ]))
    }

    /// A width-dependent child (like `wrap`) that needs 10 cells of width per
    /// row: its height is the number of rows it wraps into.
    fn wrapping_measure(constraints: Constraints) -> Size {
        let width = constraints.max_width;
        if !width.is_finite() || width <= 0.0 {
            return Size {
                width: 0.0,
                height: 1.0,
            };
        }
        let rows = (30.0 / width).ceil().max(1.0);
        Size {
            width: width.min(30.0),
            height: rows,
        }
    }

    #[test]
    fn fill_row_measures_flex_children_at_their_final_width() {
        // 20-cell row, 4-cell fixed child, 1-cell gap: the flex child gets 15.
        let children = vec![widget("label", 8.0), flex_widget("wrap", 1.0)];
        let ctx = MeasureCtx {
            text_measurer: Some(&BaselineMeasurer),
            cell_w: 10.0,
            cell_h: 20.0,
            inherited_font_size: 14.0,
        };
        let mut measure = |child: &Value, constraints: Constraints| {
            let widget_type = crate::layout::get_widget_type(child)?;
            Some(if widget_type == "label" {
                Size {
                    width: 4.0,
                    height: 1.0,
                }
            } else {
                wrapping_measure(constraints)
            })
        };
        let constraints = Constraints {
            min_width: 0.0,
            max_width: 20.0,
            min_height: 0.0,
            max_height: 100.0,
            aspect: 1.0,
        };
        let size = HSTACK_WIDGET
            .measure(&fill_stack(), &children.iter().collect::<Vec<_>>(), constraints, &ctx, &mut measure)
            .unwrap();
        // 30 cells of content at 15 cells wide wraps into two rows, not the
        // single row the child reports when measured at the full 20 cells.
        assert!((size.height - 2.0).abs() < 0.0001, "height {}", size.height);

        let mut rects = Vec::new();
        HSTACK_WIDGET.layout_children(
            &fill_stack(),
            Rect {
                row: 0.0,
                col: 0.0,
                width: 20.0,
                height: size.height,
            },
            &children.iter().collect::<Vec<_>>(),
            1.0,
            &ctx,
            LayoutCtx::default(),
            &mut measure,
            &mut |child, rect, _| {
                rects.push(rect);
                LayoutNode {
                    widget_id: rects.len() as u64,
                    stable_widget_id: None,
                    subtree_root_id: None,
                    parent_subtree_root_id: None,
                    stable_key: None,
                    widget_type: crate::layout::get_widget_type(child).unwrap(),
                    rect,
                    props: HashMap::new(),
                    children: Vec::new(),
                    focusable: false,
                    animation: Default::default(),
                }
            },
        );
        assert_eq!(rects.len(), 2);
        assert!((rects[1].width - 15.0).abs() < 0.0001, "width {}", rects[1].width);
        assert!((rects[1].height - 2.0).abs() < 0.0001, "height {}", rects[1].height);
    }

    fn flex_min_widget(widget_type: &str, flex: f64, min_width: f64) -> Value {
        Value::Map(HashMap::from([
            (
                "type".to_string(),
                Rc::new(RefCell::new(Value::Keyword(widget_type.to_string()))),
            ),
            ("flex".to_string(), Rc::new(RefCell::new(Value::Number(flex)))),
            (
                "min-width".to_string(),
                Rc::new(RefCell::new(Value::Number(min_width))),
            ),
        ]))
    }

    fn min_widget(widget_type: &str, min_width: f64) -> Value {
        Value::Map(HashMap::from([
            (
                "type".to_string(),
                Rc::new(RefCell::new(Value::Keyword(widget_type.to_string()))),
            ),
            (
                "min-width".to_string(),
                Rc::new(RefCell::new(Value::Number(min_width))),
            ),
        ]))
    }

    #[test]
    fn flex_min_width_fills_when_room_and_holds_floor_when_tight_or_overflowing() {
        let ctx = MeasureCtx {
            text_measurer: Some(&BaselineMeasurer),
            cell_w: 10.0,
            cell_h: 20.0,
            inherited_font_size: 14.0,
        };
        let children = vec![widget("box", 8.0), flex_min_widget("box", 1.0, 36.0)];
        let run = |row_width: f32, fixed_width: f32| -> Vec<Rect> {
            let mut rects = Vec::new();
            HSTACK_WIDGET.layout_children(
                &fill_stack(),
                Rect {
                    row: 0.0,
                    col: 0.0,
                    width: row_width,
                    height: 10.0,
                },
                &children.iter().collect::<Vec<_>>(),
                1.0,
                &ctx,
                LayoutCtx::default(),
                &mut |child, constraints| {
                    let is_flex = get_prop_num(child, "flex").is_some();
                    Some(Size {
                        width: if is_flex {
                            constraints.max_width.min(0.0)
                        } else {
                            fixed_width
                        },
                        height: 10.0,
                    })
                },
                &mut |child, rect, _| {
                    rects.push(rect);
                    LayoutNode {
                        widget_id: rects.len() as u64,
                        stable_widget_id: None,
                        subtree_root_id: None,
                        parent_subtree_root_id: None,
                        stable_key: None,
                        widget_type: crate::layout::get_widget_type(child).unwrap(),
                        rect,
                        props: HashMap::new(),
                        children: Vec::new(),
                        focusable: false,
                        animation: Default::default(),
                    }
                },
            );
            rects
        };

        // Plenty of room: flex fills the rest (160 - 20 - 1 gap = 139).
        let roomy = run(160.0, 20.0);
        assert!((roomy[1].width - 139.0).abs() < 0.0001, "{roomy:?}");
        assert!((roomy[1].col - 21.0).abs() < 0.0001, "{roomy:?}");

        // Tight (remaining 9 < 36): flex holds its min-width floor of 36.
        let tight = run(120.0, 110.0);
        assert!((tight[1].width - 36.0).abs() < 0.0001, "{tight:?}");
        assert!((tight[1].col - 111.0).abs() < 0.0001, "{tight:?}");

        // Overflowing (fixed 200 > viewport 120): flex still holds 36 after fixed + gap.
        let overflow = run(120.0, 200.0);
        assert!((overflow[1].width - 36.0).abs() < 0.0001, "{overflow:?}");
        assert!((overflow[1].col - 201.0).abs() < 0.0001, "{overflow:?}");
    }

    #[test]
    fn distribute_widths_preserves_flex_ratios_and_clamps_order_independently() {
        // Enough room for both floors: exact 1:1 split (50 / 50).
        let (w, rem) = distribute_widths(&[(0.0, 1.0, 30.0), (0.0, 1.0, 18.0)], 100.0, 0.0);
        assert_eq!(rem, 0.0);
        assert!((w[0] - 50.0).abs() < 0.0001 && (w[1] - 50.0).abs() < 0.0001, "{w:?}");

        // Tight for first child only (25 < 30, 25 >= 18): pins first to 30, gives second 20.
        let (w_ab, _) = distribute_widths(&[(0.0, 1.0, 30.0), (0.0, 1.0, 18.0)], 50.0, 0.0);
        assert!((w_ab[0] - 30.0).abs() < 0.0001 && (w_ab[1] - 20.0).abs() < 0.0001, "{w_ab:?}");

        // Reversed order must yield the exact same allocation.
        let (w_ba, _) = distribute_widths(&[(0.0, 1.0, 18.0), (0.0, 1.0, 30.0)], 50.0, 0.0);
        assert!((w_ba[0] - 20.0).abs() < 0.0001 && (w_ba[1] - 30.0).abs() < 0.0001, "{w_ba:?}");

        // Both floors exceed available: both pin to their floors.
        let (w_over, _) = distribute_widths(&[(0.0, 1.0, 30.0), (0.0, 1.0, 18.0)], 20.0, 0.0);
        assert!((w_over[0] - 30.0).abs() < 0.0001 && (w_over[1] - 18.0).abs() < 0.0001, "{w_over:?}");
    }

    #[test]
    fn non_flex_min_width_floors_measure_and_layout() {
        let ctx = MeasureCtx {
            text_measurer: Some(&BaselineMeasurer),
            cell_w: 10.0,
            cell_h: 20.0,
            inherited_font_size: 14.0,
        };
        let children = vec![min_widget("box", 12.0), widget("box", 8.0)];
        let size = HSTACK_WIDGET
            .measure(
                &fill_stack(),
                &children.iter().collect::<Vec<_>>(),
                Constraints {
                    min_width: 0.0,
                    max_width: 100.0,
                    min_height: 0.0,
                    max_height: 100.0,
                    aspect: 1.0,
                },
                &ctx,
                &mut |_, _| {
                    Some(Size {
                        width: 4.0,
                        height: 2.0,
                    })
                },
            )
            .unwrap();
        // 12 (floored from 4) + 1 gap + 4 = 17.
        assert!((size.width - 17.0).abs() < 0.0001, "width {}", size.width);
    }
}
