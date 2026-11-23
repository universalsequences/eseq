//! `tab`: one tile tab as a widget.
//!
//! It draws exactly what a tile's tab strip draws for one tab (the same
//! `tile-tab` shader, pill, icon chip, fading label and hover close button,
//! placed by `tile::tile_tab_layout_in`), so a Lisp buffer can stack tabs
//! however it likes (a sidebar of views, say) and still match the top tabs.

use std::collections::HashMap;

use crossterm::event::{KeyModifiers, MouseButton, MouseEventKind};

use super::{
    CellBuffer, EventOutput, GpuPrimitive, GpuProportionalTextPrimitive, MouseEventOutcome,
    WidgetDefinition, WidgetEvent, WidgetViewport, get_f32_prop, styled_cell,
};
use crate::backend::Color;
use crate::layout::{Constraints, LayoutNode, MeasureCtx, Rect, Size};
use crate::theme;
use crate::tile::{TILE_TAB_STRIP_HEIGHT, TileTabLayout, tile_tab_layout_in};
use crate::ui::glyph_atlas::TextFace;
use crate::ui::gpu_scene::{
    TILE_TAB_ICON_STACK_MAX, TILE_TAB_TROUGH_LIGHT, TILE_TAB_TROUGH_SHADOW, push_tile_tab_icon,
    push_tile_tab_icon_stack, push_tile_tab_instance_cells, tile_tab_icon_auto_fill,
    tile_tab_label_fg, tile_tab_selected_inset_px,
};
use crate::vm::Value;

pub struct TabButtonWidget;

pub static TAB_BUTTON_WIDGET: TabButtonWidget = TabButtonWidget;

/// The pill's corner radius, normalized to its height, as the tile strip uses.
const TAB_RADIUS: f32 = 0.95;
/// Custom event payloads: a click on the body, or on the close button.
const SELECT: f64 = 0.0;
const CLOSE: f64 = 1.0;

fn truthy(props: &HashMap<String, Value>, key: &str) -> bool {
    !matches!(props.get(key), None | Some(Value::Nil | Value::Bool(false)))
}

fn string_prop(props: &HashMap<String, Value>, key: &str) -> Option<String> {
    match props.get(key) {
        Some(Value::String(s) | Value::Keyword(s) | Value::Symbol(s)) => Some(s.clone()),
        _ => None,
    }
}

/// The fills of the chips stacked behind the icon (`:icon-stack`), front to
/// back. Each item is an icon name (its usual colour) or a dict with :icon
/// and/or :fill.
fn icon_stack_fills(props: &HashMap<String, Value>) -> Vec<Color> {
    let Some(Value::List(items)) = props.get("icon-stack") else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| match &*item.borrow() {
            Value::String(name) | Value::Keyword(name) => Some(tile_tab_icon_auto_fill(name)),
            Value::Map(map) => {
                let get = |key: &str| map.get(key).map(|v| v.borrow().clone());
                get("fill")
                    .as_ref()
                    .and_then(theme::parse_color_value)
                    .or_else(|| match get("icon") {
                        Some(Value::String(name) | Value::Keyword(name)) => {
                            Some(tile_tab_icon_auto_fill(&name))
                        }
                        _ => None,
                    })
            }
            _ => None,
        })
        .take(TILE_TAB_ICON_STACK_MAX)
        .collect()
}

/// The tab's layout for `rect`; `hovered` comes from the pointer.
fn layout_for(props: &HashMap<String, Value>, rect: Rect, hovered: bool) -> TileTabLayout {
    let icon_fill = props
        .get("icon-fill")
        .and_then(theme::parse_color_value);
    tile_tab_layout_in(
        rect,
        &string_prop(props, "label").unwrap_or_default(),
        string_prop(props, "icon"),
        icon_fill,
        truthy(props, "on-close"),
        super::get_bool_prop(props, "selected", false),
        hovered,
    )
}

impl WidgetDefinition for TabButtonWidget {
    fn names(&self) -> &'static [&'static str] {
        &["tab"]
    }

    fn doc(&self) -> &'static str {
        "One tab, drawn exactly like a tile's tab strip draws its tabs: the selected pill, \
an icon chip (:icon names a defwidget, :icon-fill a color, :icon-border a bezel color \
round the chip; without :icon the chip is an \
empty placeholder so labels line up), the :label fading out when too long, and, when \
:on-close is given, a close button that shows while the pointer is over the tab. \
:selected marks the current tab. A click calls :on-select with no arguments; a click on \
the close button calls :on-close instead; a right-click (or ctrl+click) calls \
:on-right-click with the pointer event map, as a box's does. :trough true draws the strip's track behind \
the tab (for a tab standing alone). :icon-stack lists what else the tab holds, front to \
back: each item an icon name or a dict with :icon and/or :fill; up to two chips show \
behind the icon chip as coloured tops, the way a multiplexer tab shows a pane holding \
several apps. The width fills the parent unless :width is set; \
the height is the tile strip's (1.78 cells) unless :height is set. :drag-type and \
:drag-payload make it a drag source (it then acts on release); :on-drop with \
:drop-types takes drops like a box, showing as selected while one hovers. Stack tabs in a \
v-stack for a sidebar. Example: (tab :label \"Seq\" :icon \"seq-tab-icon\" :selected \
true :on-select (lambda () (select-view \"Seq\")))"
    }

    fn completion_props(&self) -> &'static [&'static str] {
        &[
            "label", "icon", "icon-fill", "icon-border", "icon-stack", "selected", "on-select", "on-close", "trough",
            "drag-type", "drag-payload", "on-drop", "drop-types", "on-right-click", "width", "height", "key",
        ]
    }

    fn size_affecting_props(&self) -> &'static [&'static str] {
        &["height"]
    }

    fn measure(
        &self,
        node: &Value,
        _children: &[&Value],
        constraints: Constraints,
        _ctx: &MeasureCtx<'_>,
        _measure_child: &mut dyn FnMut(&Value, Constraints) -> Option<Size>,
    ) -> Option<Size> {
        let props = crate::layout::get_map(node).unwrap_or_default();
        let height = get_f32_prop(&props, "height", TILE_TAB_STRIP_HEIGHT);
        // An explicit :width (a number) sizes the tab; otherwise it fills.
        let width = match props.get("width") {
            Some(Value::Number(w)) => (*w as f32).clamp(0.0, constraints.max_width.max(0.0)),
            _ => constraints.max_width,
        };
        Some(Size {
            width,
            height: height.clamp(constraints.min_height, constraints.max_height.max(constraints.min_height)),
        })
    }

    fn tui_render(&self, props: &HashMap<String, Value>, rect: Rect, buf: &mut CellBuffer) {
        let fg = if super::get_bool_prop(props, "selected", false) { theme::WHITE() } else { theme::BRIGHT_BLACK() };
        let row = rect.row.round() as u16;
        let col = rect.col.round() as u16 + 1;
        for (i, ch) in string_prop(props, "label").unwrap_or_default().chars().enumerate() {
            if (i as f32) + 1.0 >= rect.width {
                break;
            }
            buf.set(row, col + i as u16, styled_cell(ch, fg, None));
        }
    }

    fn begin_gesture(
        &self,
        node: &LayoutNode,
        _local_col: f32,
        _local_row: f32,
        _modifiers: KeyModifiers,
    ) -> Option<Value> {
        // `:drag-type` makes the tab a drag source, like a box's.
        let drag_type = string_prop(&node.props, "drag-type")?;
        Some(super::box_widget::box_drag_value(node, &drag_type))
    }

    fn mouse_event(
        &self,
        node: &LayoutNode,
        mouse_kind: MouseEventKind,
        local_col: f32,
        local_row: f32,
        _drag_start: Option<(f32, f32)>,
        _gesture: Option<&Value>,
        modifiers: KeyModifiers,
        _cell_w: f32,
        _cell_h: f32,
    ) -> MouseEventOutcome {
        // A right-click reaches `:on-right-click` through the shared
        // dispatch (`map_mouse_event`); ctrl+click is its macOS synonym.
        if matches!(mouse_kind, MouseEventKind::Down(MouseButton::Left))
            && modifiers.contains(KeyModifiers::CONTROL)
            && node.props.get("on-right-click").is_some_and(|v| !matches!(v, Value::Nil))
        {
            return MouseEventOutcome::Dispatch(WidgetEvent::Custom(super::pointer_event_info(
                "right-click",
                modifiers,
                node,
                local_col,
                local_row,
            )));
        }
        // A draggable tab acts on release, so a drag never selects it first.
        let acts_on = if node.props.contains_key("drag-type") {
            MouseEventKind::Up(MouseButton::Left)
        } else {
            MouseEventKind::Down(MouseButton::Left)
        };
        if mouse_kind != acts_on {
            return if matches!(mouse_kind, MouseEventKind::Down(MouseButton::Left)) {
                MouseEventOutcome::Consume
            } else {
                MouseEventOutcome::Ignore
            };
        }
        let local_row = super::scroll::event_content_row(local_row);
        // A press can only land here while the pointer is over the tab, so
        // the close button is showing.
        let layout = layout_for(&node.props, node.rect, true);
        let on_close = layout.close_rect.is_some_and(|r| {
            local_col >= r.col && local_col < r.col + r.width && local_row >= r.row && local_row < r.row + r.height
        });
        MouseEventOutcome::Dispatch(WidgetEvent::Custom(Value::Number(if on_close { CLOSE } else { SELECT })))
    }

    fn handle_event(&self, node: &LayoutNode, event: WidgetEvent) -> Option<EventOutput> {
        let which = match event {
            WidgetEvent::Custom(Value::Number(which)) => which,
            // The pointer event map: a right-click.
            WidgetEvent::Custom(info @ Value::Map(_)) => {
                let callback = node.props.get("on-right-click").filter(|v| !matches!(v, Value::Nil)).cloned()?;
                return Some(EventOutput { callback, args: vec![info] });
            }
            _ => return None,
        };
        let key = if which == CLOSE { "on-close" } else { "on-select" };
        let callback = node.props.get(key).filter(|v| !matches!(v, Value::Nil)).cloned()?;
        Some(EventOutput { callback, args: Vec::new() })
    }

    fn build_primitives(
        &self,
        _widget_type: &str,
        node: &LayoutNode,
        viewport: WidgetViewport,
    ) -> Vec<GpuPrimitive> {
        let WidgetViewport { cell_w, cell_h, vp_w, vp_h, .. } = viewport;
        if cell_w <= 0.0 || cell_h <= 0.0 || node.rect.width <= 0.0 || node.rect.height <= 0.0 {
            return Vec::new();
        }
        let mut tab = layout_for(&node.props, node.rect, super::pointer_hovered(node.widget_id));
        // A drag that would land on the tab (`:on-drop` + `:drop-types`)
        // shows it as the one it would go to.
        tab.selected |= super::drop_target_hovered(node.widget_id);
        let bar_bg = theme::BUFFER_TAB_BAR_BG();
        let selected_bg = theme::BUFFER_TAB_SELECTED_BG();
        let clear = Color::rgba(0.0, 0.0, 0.0, 0.0);
        let mut instances = Vec::new();
        if super::get_bool_prop(&node.props, "trough", false) {
            push_tile_tab_instance_cells(
                &mut instances, tab.rect.col, tab.rect.row, tab.rect.width, tab.rect.height,
                bar_bg, clear, TILE_TAB_TROUGH_LIGHT, TILE_TAB_TROUGH_SHADOW,
                0.0, TAB_RADIUS, cell_w, cell_h, vp_w, vp_h,
            );
        }
        if tab.selected {
            // The gap between the selected pill and the track around it.
            let inset_px = tile_tab_selected_inset_px(cell_h);
            push_tile_tab_instance_cells(
                &mut instances,
                tab.rect.col + inset_px / cell_w,
                tab.rect.row + inset_px / cell_h,
                (tab.rect.width - inset_px * 2.0 / cell_w).max(0.1),
                (tab.rect.height - inset_px * 2.0 / cell_h).max(0.1),
                selected_bg,
                theme::BUFFER_TAB_SELECTED_BORDER(),
                theme::BUFFER_TAB_SELECTED_HIGHLIGHT(),
                theme::BUFFER_TAB_SELECTED_SHADOW(),
                1.0, TAB_RADIUS, cell_w, cell_h, vp_w, vp_h,
            );
        }
        push_tile_tab_icon_stack(&mut instances, &icon_stack_fills(&node.props), tab.icon_slot, viewport);
        // Icon glyph ids derive from (tile, tab); keep this widget's clear of
        // real tile ids, which are small.
        let icon_owner = 0x8000 | (node.widget_id as usize & 0x7fff);
        let border = node.props.get("icon-border").and_then(theme::parse_color_value);
        let glyph = push_tile_tab_icon(
            &mut instances, tab.icon.as_deref(), tab.icon_fill, border, tab.icon_slot, icon_owner, 0, viewport,
        );
        let mut prims: Vec<GpuPrimitive> = instances
            .into_iter()
            .map(|instance| GpuPrimitive::WidgetInstance {
                widget_type: "tile-tab".to_string(),
                instance,
                is_background: false,
            })
            .collect();
        if let (Some(instance), Some(widget)) = (glyph, tab.icon.clone()) {
            prims.push(GpuPrimitive::WidgetInstance { widget_type: widget, instance, is_background: false });
        }
        let fg = tile_tab_label_fg(&tab);
        let bg = if tab.selected { selected_bg } else { bar_bg };
        prims.push(GpuPrimitive::ProportionalText(GpuProportionalTextPrimitive {
            row: tab.label_rect.row + (tab.label_rect.height - 1.0) * 0.5,
            col: tab.label_rect.col,
            align_width: tab.label_rect.width.max(0.0),
            h_align: 0.0,
            text: tab.label.clone(),
            font_size: 12.0,
            scale: 1.0,
            fg,
            bg,
            face: TextFace::Regular,
            // A label too long for its tab fades out at the edge.
            fade_width: tab.label_rect.width.max(0.0),
        }));
        if tab.close_visible
            && let Some(close) = tab.close_rect
        {
            prims.push(GpuPrimitive::ProportionalText(GpuProportionalTextPrimitive {
                row: close.row + (close.height - 1.0) * 0.5 - 0.08,
                col: close.col,
                align_width: close.width.max(0.0),
                h_align: 0.5,
                text: "×".to_string(),
                font_size: 16.0,
                scale: 1.0,
                fg,
                bg,
                face: TextFace::Regular,
                fade_width: 0.0,
            }));
        }
        prims
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn props(pairs: &[(&str, Value)]) -> HashMap<String, Value> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.clone())).collect()
    }

    const RECT: Rect = Rect { row: 0.0, col: 0.0, width: 20.0, height: TILE_TAB_STRIP_HEIGHT };

    #[test]
    fn lays_out_like_a_tile_strip_tab() {
        let p = props(&[
            ("label", Value::String("Seq".into())),
            ("icon", Value::String("seq-tab-icon".into())),
            ("selected", Value::Bool(true)),
        ]);
        let tab = layout_for(&p, RECT, false);
        let strip = crate::tile::tile_tab_layout_in(RECT, "Seq", Some("seq-tab-icon".into()), None, false, true, false);
        assert_eq!(tab, strip);
        assert!(tab.selected && tab.close_rect.is_none());
    }

    #[test]
    fn icon_stack_takes_names_or_dicts_and_keeps_two() {
        use std::cell::RefCell;
        use std::rc::Rc;
        let cell = |v: Value| Rc::new(RefCell::new(v));
        let mut fill = HashMap::new();
        fill.insert("fill".to_string(), cell(Value::List(vec![
            cell(Value::Number(1.0)), cell(Value::Number(0.0)), cell(Value::Number(0.0)),
        ])));
        let p = props(&[("icon-stack", Value::List(vec![
            cell(Value::String("mixer-chip-icon".into())),
            cell(Value::Map(fill)),
            cell(Value::String("fx-chip-icon".into())),
        ]))]);
        let fills = icon_stack_fills(&p);
        assert_eq!(fills.len(), 2);
        assert_eq!(fills[0], tile_tab_icon_auto_fill("mixer-chip-icon"));
        assert_eq!((fills[1].r, fills[1].g, fills[1].b), (1.0, 0.0, 0.0));
    }

    #[test]
    fn close_button_needs_on_close_and_shows_on_hover() {
        let p = props(&[("label", Value::String("Seq".into())), ("on-close", Value::Bool(true))]);
        assert!(!layout_for(&p, RECT, false).close_visible);
        assert!(layout_for(&p, RECT, true).close_visible);
    }
}
