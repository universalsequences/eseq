use std::collections::HashMap;

use crossterm::event::{KeyCode, KeyModifiers, MouseButton, MouseEventKind};

use super::{
    CellBuffer, EventOutput, GpuPrimitive, GpuProportionalTextPrimitive, MouseEventOutcome,
    PointerEvent, WidgetDefinition, WidgetEvent, get_bool_prop, get_f32_prop, has_color_prop, label::label_text_row, ndc_bounds,
    plock_active, plock_color, resolve_named_color, styled_cell,
};
use crate::backend::Color;
use crate::layout::{
    Constraints, DEFAULT_FONT_SIZE, LayoutNode, MeasureCtx, Rect, Size, f64_to_f32, get_prop_num,
    get_prop_str,
};
use crate::theme;
use crate::vm::Value;

pub struct ButtonWidget;

pub static BUTTON_WIDGET: ButtonWidget = ButtonWidget;

/// The `defwidget`s that paint a button's and a number picker's bezel, and
/// an active tab button's, when they are defined (content/ui/widgets.lisp).
pub const BEZEL_FACE_WIDGET: &str = "bezel-face";
pub const BEZEL_TAB_FACE_WIDGET: &str = "bezel-tab-face";

/// The bezel faces' `:state`, in the order [`bezel_primitive`] passes them.
const BEZEL_FACE_STATES: [&str; 12] = [
    "radius", "fill-slot", "border-slot", "press",
    "hl-r", "hl-g", "hl-b", "hl-a", "sh-r", "sh-g", "sh-b", "sh-a",
];

/// The theme slot a bezel fills from. The discriminant is the face's
/// `fill-slot`, in the order of widgets.lisp's slot chain.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum BezelFill {
    Primary = 1,
    Secondary,
    Ghost,
    Danger,
    Dropdown,
}

impl BezelFill {
    pub(super) fn slot(self) -> &'static str {
        match self {
            BezelFill::Primary => "button-primary-bg",
            BezelFill::Secondary => "button-secondary-bg",
            BezelFill::Ghost => "button-ghost-bg",
            BezelFill::Danger => "button-danger-bg",
            BezelFill::Dropdown => "dropdown-bg",
        }
    }
}

/// How a control's bezel is painted.
pub(super) struct BezelPaint {
    /// Corner radius over the half-height.
    pub radius: f32,
    pub tab: bool,
    /// The theme slot the fill comes from when the control has no fill of
    /// its own.
    pub fill_slot: Option<BezelFill>,
    /// Whether the border is the theme's `:button-border`.
    pub border_slot: bool,
    /// [`press_shift`] while a button is held.
    pub press: f32,
    pub fill: Color,
    pub border: Color,
    pub highlight: Color,
    pub shadow: Color,
}

/// A control's bezel over `rect`: its face (content/ui/widgets.lisp), or
/// the built-in `native` shader when that is not defined. The face fills
/// from the slot only when a package paints it with a widget; otherwise
/// with `fill`, which already has any press in it.
pub(super) fn bezel_primitive(
    paint: &BezelPaint,
    props: &HashMap<String, Value>,
    rect: Rect,
    viewport: super::WidgetViewport,
    native: &str,
) -> GpuPrimitive {
    let fill_slot = paint
        .fill_slot
        .filter(|fill| super::sdf_widget::slot_paints_with_widget(fill.slot()))
        .map_or(0.0, |fill| fill as u8 as f32);
    let flag = |on: bool| if on { 1.0 } else { 0.0 };
    let (hl, sh) = (paint.highlight, paint.shadow);
    let face = super::sdf_widget::face_primitive(
        if paint.tab { BEZEL_TAB_FACE_WIDGET } else { BEZEL_FACE_WIDGET },
        props,
        &BEZEL_FACE_STATES,
        &[
            paint.radius, fill_slot, flag(paint.border_slot), paint.press,
            hl.r, hl.g, hl.b, hl.a, sh.r, sh.g, sh.b, sh.a,
        ],
        rect,
        viewport,
        0.0,
        [paint.fill.to_rgba(), paint.border.to_rgba()],
    );
    super::sdf_widget::as_background(face.unwrap_or_else(|| {
        let (ndc_min, ndc_max) = ndc_bounds(rect, viewport);
        let px_w = rect.width * viewport.cell_w;
        let px_h = rect.height * viewport.cell_h;
        GpuPrimitive::WidgetInstance {
            widget_type: native.to_string(),
            instance: super::WidgetInstance {
                ndc_min,
                ndc_max,
                value_t: 0.0,
                orientation: 0.0,
                itime: viewport.time_seconds,
                uniform_a: [flag(paint.tab), 0.0, 0.0, 0.0],
                uniform_b: [0.0; 4],
                uniform_c: [0.0; 4],
                uniform_d: [0.0; 4],
                color_a: paint.fill.to_rgba(),
                color_b: paint.border.to_rgba(),
                color_c: hl.to_rgba(),
                color_d: sh.to_rgba(),
                corner_radius: paint.radius,
                pixel_aspect: if px_h > 0.0 { px_w / px_h } else { 1.0 },
            },
            is_background: true,
        }
    }))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ButtonVariant {
    Primary,
    Secondary,
    Ghost,
    Danger,
}

fn variant(props: &HashMap<String, Value>) -> ButtonVariant {
    match props.get("variant") {
        Some(Value::Keyword(value)) | Some(Value::String(value)) => match value.as_str() {
            "primary" => ButtonVariant::Primary,
            "ghost" => ButtonVariant::Ghost,
            "danger" => ButtonVariant::Danger,
            _ => ButtonVariant::Secondary,
        },
        // Unstyled buttons are the quiet grey kind; a filled accent button is
        // opt-in so each view has one default action, like a native dialog.
        _ => ButtonVariant::Secondary,
    }
}

fn prop_text(props: &HashMap<String, Value>) -> String {
    match props.get("text") {
        Some(Value::String(text)) => text.clone(),
        Some(value) => crate::vm::format_lisp_value(value),
        None => String::new(),
    }
}

fn resolve_h_align(props: &HashMap<String, Value>) -> f32 {
    match props.get("h-align") {
        Some(Value::Number(value)) => (*value as f32).clamp(0.0, 1.0),
        Some(Value::Keyword(value)) | Some(Value::String(value))
            if value == "left" || value == "start" =>
        {
            0.0
        }
        Some(Value::Keyword(value)) | Some(Value::String(value))
            if value == "right" || value == "end" =>
        {
            1.0
        }
        Some(Value::Keyword(value)) | Some(Value::String(value))
            if value == "center" || value == "middle" =>
        {
            0.5
        }
        _ => 0.5,
    }
}

fn button_is_active(props: &HashMap<String, Value>) -> bool {
    match props.get("active") {
        Some(Value::Bool(active)) => *active,
        Some(Value::Number(active)) => *active != 0.0,
        Some(Value::ReactiveRef { .. }) => get_f32_prop(props, "active", 0.0) != 0.0,
        _ => false,
    }
}

pub(super) fn button_is_active_tab(props: &HashMap<String, Value>) -> bool {
    matches!(
        props.get("shape"),
        Some(Value::Keyword(value)) | Some(Value::String(value)) if value == "tab"
    ) && button_is_active(props)
}

fn variant_bg(props: &HashMap<String, Value>) -> Color {
    let default = match variant(props) {
        ButtonVariant::Primary => theme::BUTTON_PRIMARY_BG(),
        ButtonVariant::Secondary => theme::BUTTON_SECONDARY_BG(),
        ButtonVariant::Ghost => theme::BUTTON_GHOST_BG(),
        ButtonVariant::Danger => theme::BUTTON_DANGER_BG(),
    };
    if button_is_active(props)
        && let Some(active_bg) = props.get("active-background-color")
    {
        return theme::parse_color_value(active_bg).unwrap_or(default);
    }
    resolve_named_color(props, "background-color", default)
}

fn variant_fg(props: &HashMap<String, Value>) -> Color {
    let default = match variant(props) {
        ButtonVariant::Primary => theme::BUTTON_PRIMARY_FG(),
        ButtonVariant::Secondary => theme::BUTTON_SECONDARY_FG(),
        ButtonVariant::Ghost => theme::BUTTON_GHOST_FG(),
        ButtonVariant::Danger => theme::BUTTON_DANGER_FG(),
    };
    if button_is_active(props)
        && let Some(active_fg) = props.get("active-color")
    {
        return theme::parse_color_value(active_fg).unwrap_or(default);
    }
    if get_bool_prop(props, "muted", false)
        && let Some(muted_fg) = props.get("muted-color")
    {
        return theme::parse_color_value(muted_fg).unwrap_or(default);
    }
    resolve_named_color(props, "color", default)
}

/// Filled accent variants draw flat, like a native default button: no lit
/// rim and only a faint top highlight. The grey variants keep their bevel.
fn is_filled(props: &HashMap<String, Value>) -> bool {
    matches!(variant(props), ButtonVariant::Primary | ButtonVariant::Danger)
}

/// The theme slot a button's fill comes from, unless it has its own (as
/// [`variant_bg`] decides).
pub(super) fn button_fill_slot(props: &HashMap<String, Value>) -> Option<BezelFill> {
    if (button_is_active(props) && has_color_prop(props, "active-background-color"))
        || has_color_prop(props, "background-color")
    {
        return None;
    }
    Some(match variant(props) {
        ButtonVariant::Primary => BezelFill::Primary,
        ButtonVariant::Secondary => BezelFill::Secondary,
        ButtonVariant::Ghost => BezelFill::Ghost,
        ButtonVariant::Danger => BezelFill::Danger,
    })
}

/// Whether [`button_border`] is the theme's `:button-border`.
pub(super) fn button_border_is_slot(props: &HashMap<String, Value>) -> bool {
    !plock_active(props) && !is_filled(props) && !has_color_prop(props, "border-color")
}

fn button_border(props: &HashMap<String, Value>) -> Color {
    if plock_active(props) {
        return plock_color(props);
    }
    let default = if is_filled(props) { Color::rgba(0.0, 0.0, 0.0, 0.0) } else { theme::BUTTON_BORDER() };
    resolve_named_color(props, "border-color", default)
}

fn button_highlight(props: &HashMap<String, Value>) -> Color {
    let default = if is_filled(props) { Color::rgba(1.0, 1.0, 1.0, 0.05) } else { theme::BUTTON_HIGHLIGHT() };
    resolve_named_color(props, "highlight-color", default)
}

fn button_shadow(props: &HashMap<String, Value>) -> Color {
    resolve_named_color(props, "shadow-color", theme::BUTTON_SHADOW())
}

fn button_is_disabled(props: &HashMap<String, Value>) -> bool {
    matches!(props.get("disabled"), Some(Value::Bool(true)))
}

/// Pressed bezels shrink this much (fraction of each dimension) at full press.
const PRESSED_SCALE_INSET: f32 = 0.03;

/// The fill a button shows at `amount` (0 = idle, 1 = held). Filled accent
/// buttons darken like a native default button; the grey kinds brighten on
/// a dark fill and darken on a light one, so the press always reads as a
/// change in the bezel's own direction. A transparent fill gains a faint
/// ghost backing so the press is still visible.
fn pressed_background(bg: Color, variant: ButtonVariant, amount: f32) -> Color {
    let amount = amount.clamp(0.0, 1.0);
    if amount <= 0.0 {
        return bg;
    }
    let base = press_base(bg);
    let shift = press_shift(base, variant, amount);
    let mut pressed = base.mix(if shift > 0.0 { Color::WHITE } else { Color::BLACK }, shift.abs());
    pressed.a = base.a + (base.a.max(0.6) - base.a) * amount;
    pressed
}

/// The fill a press moves from: `bg`, or a ghost backing for a transparent
/// one so the press still shows.
fn press_base(bg: Color) -> Color {
    if bg.a < 0.05 {
        let ghost = theme::BUTTON_GHOST_BG();
        Color::rgba(ghost.r, ghost.g, ghost.b, bg.a)
    } else {
        bg
    }
}

/// How far a button held `amount` (0..1) moves its fill `bg` (a
/// [`press_base`]) toward white (+) or black (-).
fn press_shift(bg: Color, variant: ButtonVariant, amount: f32) -> f32 {
    let amount = amount.clamp(0.0, 1.0);
    match variant {
        ButtonVariant::Primary | ButtonVariant::Danger => -0.18 * amount,
        ButtonVariant::Secondary | ButtonVariant::Ghost if bg.luma() < 0.5 => 0.12 * amount,
        ButtonVariant::Secondary | ButtonVariant::Ghost => -0.10 * amount,
    }
}

fn pressed_rect(rect: Rect, amount: f32) -> Rect {
    let inset = PRESSED_SCALE_INSET * amount.clamp(0.0, 1.0) * 0.5;
    Rect {
        row: rect.row + rect.height * inset,
        col: rect.col + rect.width * inset,
        width: rect.width * (1.0 - inset * 2.0),
        height: rect.height * (1.0 - inset * 2.0),
    }
}

pub(super) fn icon_name_value(value: &str) -> Option<f32> {
    match value {
        "plus" | "new" => Some(0.0),
        "sampler" => Some(1.0),
        "waveform" => Some(2.0),
        "piano" | "keys" => Some(3.0),
        "sliders" | "controls" => Some(4.0),
        "note-arrow" | "midi-fx" => Some(5.0),
        "dial" | "preset" => Some(6.0),
        "folder" => Some(7.0),
        "sine" | "lfo" => Some(8.0),
        "drop" | "droplet" | "bubbles" | "audio-fx" => Some(9.0),
        "document" | "project" => Some(10.0),
        "midi" => Some(11.0),
        "check" | "checkmark" => Some(12.0),
        "bookmark" => Some(13.0),
        "heart" | "favorite" => Some(14.0),
        "pencil" | "rename" => Some(15.0),
        "link" | "attach" => Some(16.0),
        "unlink" | "detach" => Some(17.0),
        "export" | "upload" => Some(18.0),
        "ungroup" => Some(19.0),
        "clips" => Some(20.0),
        "save" | "download" => Some(21.0),
        "swatch" | "color" => Some(22.0),
        "lane" | "automation" | "envelope" => Some(23.0),
        "package" | "box" => Some(24.0),
        "list" | "layers" | "chains" => Some(25.0),
        "knob" | "macro" => Some(26.0),
        "module" => Some(27.0),
        "reverse" => Some(28.0),
        "silence" | "mute" => Some(29.0),
        "duplicate" | "copy" => Some(30.0),
        "packs" => Some(31.0),
        "star" => Some(32.0),
        _ => None,
    }
}

/// Fill for the filled (Logic-style) icon variant. `:icon-color` wins; else
/// bound `:track-r/g/b` channels (the sequencer's per-track color) apply, so
/// a track header's device glyph takes the track color. `None` keeps the
/// stroke style in the button's foreground.
fn icon_fill(props: &HashMap<String, Value>) -> Option<Color> {
    if let Some(value) = props.get("icon-color")
        && let Some(color) = theme::parse_color_value(value)
    {
        return Some(color);
    }
    // Track channels arrive either as literal numbers or as reactive refs;
    // `get_f32_prop` reads both. While `muted`, `muted-track-r/-g/-b` (when
    // given) color the glyph instead, as `muted-color` does the label.
    let bound = |key: &str| {
        matches!(
            props.get(key),
            Some(Value::Number(_)) | Some(Value::ReactiveRef { .. })
        )
    };
    let channels = |[r, g, b]: [&str; 3]| {
        (bound(r) && bound(g) && bound(b)).then(|| {
            Color::rgba(
                super::get_f32_prop(props, r, 0.0),
                super::get_f32_prop(props, g, 0.0),
                super::get_f32_prop(props, b, 0.0),
                1.0,
            )
        })
    };
    let fill = channels(["track-r", "track-g", "track-b"])?;
    if get_bool_prop(props, "muted", false) {
        return channels(["muted-track-r", "muted-track-g", "muted-track-b"]).or(Some(fill));
    }
    Some(fill)
}

fn icon_value(props: &HashMap<String, Value>) -> Option<f32> {
    match props.get("icon") {
        Some(Value::Keyword(value)) | Some(Value::String(value)) => icon_name_value(value),
        _ => None,
    }
}

fn normalized_corner_radius(rect: Rect, viewport: super::WidgetViewport, radius_px: f32) -> f32 {
    if radius_px <= 0.0 {
        return 0.001;
    }
    let radius_px = super::ui_design_px(radius_px);
    let px_h = (rect.height * viewport.cell_h).max(1.0);
    ((radius_px * 2.0) / px_h).clamp(0.001, 1.0)
}

/// Square-in-pixels icon box. Cells are taller than they are wide, so a box
/// that is `n` rows by `n` cols renders roughly half as wide as it is tall and
/// the glyph's sides get clipped; the width is corrected by the cell aspect.
fn button_icon_rect(rect: Rect, viewport: super::WidgetViewport) -> Rect {
    let icon_size = rect.height.min(1.12);
    let cell_aspect = cell_aspect(viewport);
    Rect {
        row: rect.row + (rect.height - icon_size).max(0.0) * 0.5,
        col: rect.col + 0.56,
        width: icon_size * cell_aspect.max(1.0),
        height: icon_size,
    }
}

/// A cell's height over its width (1 when unknown).
fn cell_aspect(viewport: super::WidgetViewport) -> f32 {
    if viewport.cell_w > 0.0 {
        viewport.cell_h / viewport.cell_w
    } else {
        1.0
    }
}

/// An icon-only button's glyph: centered and inset from the edges, and
/// shrunk to fit a button narrower than the glyph's square box, so it never
/// spills past the button (the text layout's left-anchored box would).
fn icon_only_rect(rect: Rect, viewport: super::WidgetViewport) -> Rect {
    let cell_aspect = cell_aspect(viewport).max(1.0);
    let size = (rect.height * 0.78)
        .min(1.12)
        .min(rect.width * 0.78 / cell_aspect);
    let width = size * cell_aspect;
    Rect {
        row: rect.row + (rect.height - size) * 0.5,
        col: rect.col + (rect.width - width) * 0.5,
        width,
        height: size,
    }
}

fn button_icon_text_inset(rect: Rect, viewport: super::WidgetViewport) -> f32 {
    let icon_rect = button_icon_rect(rect, viewport);
    (icon_rect.col - rect.col) + icon_rect.width + 0.42
}

const BUTTON_ICON_SHADER: super::ShaderSources = super::ShaderSources::both(
    r#"
float button_icon_box(float2 p, float2 b)
{
    float2 q = abs(p) - b;
    return length(max(q, 0.0)) + min(max(q.x, q.y), 0.0);
}

float button_icon_round_rect(float2 p, float2 b, float r)
{
    float2 q = abs(p) - (b - float2(r));
    return length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - r;
}

float button_icon_segment(float2 p, float2 a, float2 b)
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
    float2 p = float2((uv.x - 0.5) * 2.0 * aspect, (uv.y - 0.5) * 2.0);
    float4 col = in.color_a;
    // Glyphs are authored inside roughly +-0.62; stretch them to fill the
    // shorter side of the box so they read at Ableton-like size.
    p /= max(min(aspect, 1.0), 0.05) / 0.78;
    // uniform_a.x > 0.5 selects the filled "list" style: the folder becomes a
    // Finder-style filled silhouette in color_b, every other glyph sits in
    // white (color_a) on a rounded color_b tile. 0 keeps the stroke style.
    float style = in.uniform_a.x;
    bool filled = style > 0.5;
    // In the filled style `detail_d` carves darker cutouts (key gaps, the
    // folder fold, a dial's face) out of the solid silhouette in `d`.
    float detail_d = 1.0;
    // `shade_d` darkens (rather than cuts out) part of a filled silhouette:
    // the folder's back panel behind its lighter front panel.
    float shade_d = 1.0;

    float d = 1.0;
    float stroke = 0.072;
    if (in.value_t < 0.5) {
        // plus
        float2 bar_v = abs(p) - float2(0.09, 0.38);
        float dv = length(max(bar_v, 0.0)) + min(max(bar_v.x, bar_v.y), 0.0);
        float2 bar_h = abs(p) - float2(0.38, 0.09);
        float dh = length(max(bar_h, 0.0)) + min(max(bar_h.x, bar_h.y), 0.0);
        d = min(dv, dh);
    } else if (in.value_t < 1.5) {
        // sampler: compact Ableton-style device outline with heavier strokes
        p *= 1.08;
        float2 body_q = abs(p) - float2(0.50, 0.35);
        float body_base = length(max(body_q, 0.0)) + min(max(body_q.x, body_q.y), 0.0) - 0.08;
        float body = abs(body_base) - 0.075;
        float2 screen_q = abs(p - float2(-0.18, -0.17)) - float2(0.17, 0.045);
        float screen_base = length(max(screen_q, 0.0)) + min(max(screen_q.x, screen_q.y), 0.0) - 0.03;
        float screen = abs(screen_base) - 0.052;
        float pad = 1.0;
        float pad_fill = 1.0;
        for (int ix = 0; ix < 2; ix++) {
            for (int iy = 0; iy < 2; iy++) {
                float2 center = float2(0.08 + float(ix) * 0.20, -0.05 + float(iy) * 0.18);
                float2 q = abs(p - center) - float2(0.065, 0.055);
                float pd_base = length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - 0.03;
                float pd = abs(pd_base) - 0.045;
                pad = min(pad, pd);
                pad_fill = min(pad_fill, pd_base);
            }
        }
        float knob = abs(length(p - float2(-0.32, 0.16)) - 0.055) - 0.045;
        if (filled) {
            d = body_base;
            detail_d = min(screen_base, min(pad_fill, length(p - float2(-0.32, 0.16)) - 0.10));
        } else {
            d = min(min(body, screen), min(pad, knob));
        }
    } else if (in.value_t < 2.5) {
        // waveform: vertical sample bars, clearer than a tiny sine curve.
        float b0 = button_icon_segment(p, float2(-0.45, -0.16), float2(-0.45, 0.16)) - stroke;
        float b1 = button_icon_segment(p, float2(-0.25, -0.38), float2(-0.25, 0.38)) - stroke;
        float b2 = button_icon_segment(p, float2(-0.05, -0.26), float2(-0.05, 0.26)) - stroke;
        float b3 = button_icon_segment(p, float2(0.15, -0.46), float2(0.15, 0.46)) - stroke;
        float b4 = button_icon_segment(p, float2(0.35, -0.30), float2(0.35, 0.30)) - stroke;
        float b5 = button_icon_segment(p, float2(0.52, -0.14), float2(0.52, 0.14)) - stroke;
        d = min(min(min(b0, b1), min(b2, b3)), min(b4, b5));
    } else if (in.value_t < 3.5) {
        // piano keys: outlined body, four white keys, solid black keys on the dividers.
        float body = abs(button_icon_round_rect(p, float2(0.56, 0.36), 0.055)) - stroke;
        float div_a = button_icon_segment(p, float2(-0.28, 0.00), float2(-0.28, 0.36)) - 0.045;
        float div_b = button_icon_segment(p, float2(0.00, 0.00), float2(0.00, 0.36)) - 0.045;
        float div_c = button_icon_segment(p, float2(0.28, 0.00), float2(0.28, 0.36)) - 0.045;
        float black_a = button_icon_box(p - float2(-0.28, -0.20), float2(0.085, 0.17));
        float black_b = button_icon_box(p - float2(0.00, -0.20), float2(0.085, 0.17));
        float black_c = button_icon_box(p - float2(0.28, -0.20), float2(0.085, 0.17));
        if (filled) {
            d = button_icon_round_rect(p, float2(0.56, 0.36), 0.055);
            detail_d = min(min(div_a, min(div_b, div_c)), min(black_a, min(black_b, black_c)));
        } else {
            d = min(min(body, min(div_a, min(div_b, div_c))), min(black_a, min(black_b, black_c)));
        }
    } else if (in.value_t < 4.5) {
        // sliders
        float a = button_icon_segment(p, float2(-0.52, -0.30), float2(0.52, -0.30)) - stroke;
        float b = button_icon_segment(p, float2(-0.52, 0.00), float2(0.52, 0.00)) - stroke;
        float c = button_icon_segment(p, float2(-0.52, 0.30), float2(0.52, 0.30)) - stroke;
        float ka = length(p - float2(-0.24, -0.30)) - 0.12;
        float kb = length(p - float2(0.20, 0.00)) - 0.12;
        float kc = length(p - float2(-0.02, 0.30)) - 0.12;
        d = min(min(a, b), min(c, min(ka, min(kb, kc))));
    } else if (in.value_t < 5.5) {
        // note with a rightward arrow
        float2 head_p = (p - float2(-0.30, 0.24)) * float2(1.08, 0.92);
        float head = abs(length(head_p) - 0.16) - 0.052;
        float stem = button_icon_segment(p, float2(-0.13, 0.21), float2(-0.13, -0.42)) - stroke;
        float beam = button_icon_segment(p, float2(-0.13, -0.40), float2(0.15, -0.32)) - stroke;
        float shaft = button_icon_segment(p, float2(0.00, 0.18), float2(0.46, 0.18)) - stroke;
        float arrow_a = button_icon_segment(p, float2(0.46, 0.18), float2(0.27, 0.00)) - stroke;
        float arrow_b = button_icon_segment(p, float2(0.46, 0.18), float2(0.27, 0.36)) - stroke;
        d = min(min(head, stem), min(beam, min(shaft, min(arrow_a, arrow_b))));
    } else if (in.value_t < 6.5) {
        // bookmark
        float left = button_icon_segment(p, float2(-0.34, -0.46), float2(-0.34, 0.46)) - stroke;
        float right = button_icon_segment(p, float2(0.34, -0.46), float2(0.34, 0.46)) - stroke;
        float top = button_icon_segment(p, float2(-0.34, -0.46), float2(0.34, -0.46)) - stroke;
        float fold_a = button_icon_segment(p, float2(-0.34, 0.46), float2(0.00, 0.20)) - stroke;
        float fold_b = button_icon_segment(p, float2(0.34, 0.46), float2(0.00, 0.20)) - stroke;
        if (filled) {
            // Logic-style dial: solid rounded square, dark face, pointer notch.
            d = button_icon_round_rect(p, float2(0.50, 0.46), 0.11);
            float face = length(p) - 0.30;
            float pointer = button_icon_segment(p, float2(0.0, 0.0), float2(0.0, -0.27)) - 0.05;
            detail_d = max(face, -pointer);
        } else {
            d = min(min(left, right), min(top, min(fold_a, fold_b)));
        }
    } else if (in.value_t < 7.5) {
        // folder: macOS Finder sidebar glyph, an outlined body-plus-tab
        // silhouette with the fold line across the full width.
        float f_body = button_icon_round_rect(p - float2(0.00, 0.06), float2(0.54, 0.36), 0.09);
        float f_tab = button_icon_round_rect(p - float2(-0.32, -0.30), float2(0.22, 0.12), 0.07);
        float silhouette = min(f_body, f_tab);
        float fold = button_icon_segment(p, float2(-0.54, -0.18), float2(0.54, -0.18)) - stroke;
        if (filled) {
            // Finder-style: darker back panel (with the tab) behind a lighter
            // front panel that covers the lower two thirds. No gaps.
            d = silhouette;
            float front = button_icon_round_rect(p - float2(0.00, 0.13), float2(0.54, 0.29), 0.08);
            shade_d = -front;
        } else {
            d = min(abs(silhouette) - stroke, fold);
        }
    } else if (in.value_t < 8.5) {
        // sine: one cycle sampled from a real sine at 20 short segments so
        // the peaks stay rounded at badge size.
        float s0 = button_icon_segment(p, float2(-0.540, 0.000), float2(-0.486, 0.117)) - stroke;
        float s1 = button_icon_segment(p, float2(-0.486, 0.117), float2(-0.432, 0.223)) - stroke;
        float s2 = button_icon_segment(p, float2(-0.432, 0.223), float2(-0.378, 0.307)) - stroke;
        float s3 = button_icon_segment(p, float2(-0.378, 0.307), float2(-0.324, 0.361)) - stroke;
        float s4 = button_icon_segment(p, float2(-0.324, 0.361), float2(-0.270, 0.380)) - stroke;
        float s5 = button_icon_segment(p, float2(-0.270, 0.380), float2(-0.216, 0.361)) - stroke;
        float s6 = button_icon_segment(p, float2(-0.216, 0.361), float2(-0.162, 0.307)) - stroke;
        float s7 = button_icon_segment(p, float2(-0.162, 0.307), float2(-0.108, 0.223)) - stroke;
        float s8 = button_icon_segment(p, float2(-0.108, 0.223), float2(-0.054, 0.117)) - stroke;
        float s9 = button_icon_segment(p, float2(-0.054, 0.117), float2(0.000, 0.000)) - stroke;
        float s10 = button_icon_segment(p, float2(0.000, 0.000), float2(0.054, -0.117)) - stroke;
        float s11 = button_icon_segment(p, float2(0.054, -0.117), float2(0.108, -0.223)) - stroke;
        float s12 = button_icon_segment(p, float2(0.108, -0.223), float2(0.162, -0.307)) - stroke;
        float s13 = button_icon_segment(p, float2(0.162, -0.307), float2(0.216, -0.361)) - stroke;
        float s14 = button_icon_segment(p, float2(0.216, -0.361), float2(0.270, -0.380)) - stroke;
        float s15 = button_icon_segment(p, float2(0.270, -0.380), float2(0.324, -0.361)) - stroke;
        float s16 = button_icon_segment(p, float2(0.324, -0.361), float2(0.378, -0.307)) - stroke;
        float s17 = button_icon_segment(p, float2(0.378, -0.307), float2(0.432, -0.223)) - stroke;
        float s18 = button_icon_segment(p, float2(0.432, -0.223), float2(0.486, -0.117)) - stroke;
        float s19 = button_icon_segment(p, float2(0.486, -0.117), float2(0.540, -0.000)) - stroke;
        d = s0;
        d = min(d, s1);
        d = min(d, s2);
        d = min(d, s3);
        d = min(d, s4);
        d = min(d, s5);
        d = min(d, s6);
        d = min(d, s7);
        d = min(d, s8);
        d = min(d, s9);
        d = min(d, s10);
        d = min(d, s11);
        d = min(d, s12);
        d = min(d, s13);
        d = min(d, s14);
        d = min(d, s15);
        d = min(d, s16);
        d = min(d, s17);
        d = min(d, s18);
        d = min(d, s19);
    } else if (in.value_t < 9.5) {
        // drop: a single water droplet. Pointed apex at the top, round
        // belly below; the cone between the apex and its tangent points on
        // the belly circle joins the two exactly (30 degree half-angle for
        // r = 0.34 at 0.68 from the apex). A short glint on the lower left.
        float2 dq = float2(abs(p.x), p.y);
        float2 apex = float2(0.0, -0.52);
        float2 belly = float2(0.0, 0.16);
        float belly_r = 0.34;
        float cone_len = 0.589;
        float2 cone_dir = float2(0.5, 0.866);
        float2 cone_n = float2(0.866, -0.5);
        float2 da = dq - apex;
        float t = dot(da, cone_dir);
        float drop = length(dq - belly) - belly_r;
        if (t < 0.0) {
            drop = length(da);
        } else if (t < cone_len) {
            drop = dot(da, cone_n);
        }
        float glint = button_icon_segment(p, float2(-0.17, 0.08), float2(-0.09, 0.28)) - 0.045;
        if (filled) {
            d = drop;
            detail_d = glint;
        } else {
            d = min(abs(drop) - stroke, glint);
        }
    } else if (in.value_t > 31.5) {
        // star: Inigo Quilez's exact 5-point star SDF, pointing up (-y is up).
        float2 sq = float2(p.x, -(p.y - 0.04));
        const float2 k1 = float2(0.809016994375, -0.587785252292);
        const float2 k2 = float2(-k1.x, k1.y);
        sq.x = abs(sq.x);
        sq -= 2.0 * max(dot(k1, sq), 0.0) * k1;
        sq -= 2.0 * max(dot(k2, sq), 0.0) * k2;
        sq.x = abs(sq.x);
        sq.y -= 0.48;
        float2 ba = 0.45 * float2(-k1.y, k1.x) - float2(0.0, 1.0);
        float h = clamp(dot(sq, ba) / dot(ba, ba), 0.0, 0.48);
        float star = length(sq - ba * h) * sign(sq.y * ba.x - sq.x * ba.y);
        if (filled) {
            d = star;
        } else {
            d = abs(star) - stroke;
        }
    } else if (in.value_t > 30.5) {
        // packs: Ableton-style stack of three offset landscape cards (front
        // card with top title bar, two cards stepping back toward top-right).
        float front = button_icon_round_rect(p - float2(-0.09, 0.12), float2(0.36, 0.27), 0.04);
        float front_rule = button_icon_segment(p, float2(-0.43, -0.02), float2(0.25, -0.02)) - stroke * 0.72;
        float mid = button_icon_round_rect(p - float2(0.01, 0.01), float2(0.36, 0.27), 0.04);
        float back = button_icon_round_rect(p - float2(0.11, -0.10), float2(0.36, 0.27), 0.04);
        float front_out = min(abs(front) - stroke, max(front_rule, front));
        float mid_out = max(abs(mid) - stroke, -(front - 0.03));
        float back_out = max(abs(back) - stroke, -(min(front, mid) - 0.03));
        d = min(front_out, min(mid_out, back_out));
    } else if (in.value_t > 29.5) {
        // duplicate: two overlapping rounded squares, back card tucked behind front.
        float front = button_icon_round_rect(p - float2(0.14, 0.14), float2(0.30, 0.32), 0.07);
        float back = button_icon_round_rect(p - float2(-0.14, -0.14), float2(0.30, 0.32), 0.07);
        float front_out = abs(front) - stroke;
        float back_out = max(abs(back) - stroke, -(front - 0.05));
        d = min(front_out, back_out);
    } else if (in.value_t > 28.5) {
        // silence: speaker cone on the left paired with a mute cross on the right.
        float sp_back = button_icon_segment(p, float2(-0.48, -0.15), float2(-0.48, 0.15)) - stroke;
        float sp_top = button_icon_segment(p, float2(-0.48, -0.15), float2(-0.24, -0.15)) - stroke;
        float sp_bot = button_icon_segment(p, float2(-0.48, 0.15), float2(-0.24, 0.15)) - stroke;
        float sp_cone_t = button_icon_segment(p, float2(-0.24, -0.15), float2(0.04, -0.40)) - stroke;
        float sp_cone_b = button_icon_segment(p, float2(-0.24, 0.15), float2(0.04, 0.40)) - stroke;
        float sp_front = button_icon_segment(p, float2(0.04, -0.40), float2(0.04, 0.40)) - stroke;
        float x_a = button_icon_segment(p, float2(0.22, -0.15), float2(0.50, 0.15)) - stroke;
        float x_b = button_icon_segment(p, float2(0.50, -0.15), float2(0.22, 0.15)) - stroke;
        float sp = min(min(sp_back, min(sp_top, sp_bot)), min(sp_front, min(sp_cone_t, sp_cone_b)));
        d = min(sp, min(x_a, x_b));
    } else if (in.value_t > 27.5) {
        // reverse: two opposing horizontal arrows (left on top, right on bottom).
        float top_shaft = button_icon_segment(p, float2(-0.46, -0.22), float2(0.46, -0.22)) - stroke;
        float top_hi = button_icon_segment(p, float2(-0.46, -0.22), float2(-0.22, -0.44)) - stroke;
        float top_lo = button_icon_segment(p, float2(-0.46, -0.22), float2(-0.22, 0.00)) - stroke;
        float bot_shaft = button_icon_segment(p, float2(-0.46, 0.22), float2(0.46, 0.22)) - stroke;
        float bot_hi = button_icon_segment(p, float2(0.46, 0.22), float2(0.22, 0.00)) - stroke;
        float bot_lo = button_icon_segment(p, float2(0.46, 0.22), float2(0.22, 0.44)) - stroke;
        d = min(min(top_shaft, min(top_hi, top_lo)), min(bot_shaft, min(bot_hi, bot_lo)));
    } else if (in.value_t > 26.5) {
        // module: compact Eurorack-style faceplate — rounded vertical unit
        // with a shaded lower patchbay, an upper rotary dial with pointer
        // notch, and two patch-jack sockets along the bottom.
        float plate = button_icon_round_rect(p, float2(0.41, 0.48), 0.10);
        float knob_body = length(p - float2(0.0, -0.15)) - 0.175;
        float knob_ptr = button_icon_segment(p, float2(0.0, -0.15), float2(0.09, -0.25)) - 0.036;
        float jack_l = length(p - float2(-0.165, 0.23)) - 0.082;
        float jack_r = length(p - float2(0.165, 0.23)) - 0.082;
        if (filled) {
            d = plate;
            float bay = button_icon_round_rect(p - float2(0.0, 0.24), float2(0.41, 0.24), 0.08);
            shade_d = -bay;
            detail_d = min(max(knob_body, -knob_ptr), min(jack_l, jack_r));
        } else {
            float outline = abs(plate) - stroke;
            float knob_ring = abs(length(p - float2(0.0, -0.15)) - 0.155) - stroke * 0.85;
            float ptr = button_icon_segment(p, float2(0.0, -0.15), float2(0.08, -0.24)) - stroke * 0.85;
            float jacks = min(jack_l, jack_r);
            d = min(min(outline, min(knob_ring, ptr)), jacks);
        }
    } else if (in.value_t > 25.5) {
        // knob: rotary dial ring with an upper-right pointer tick.
        float ring = abs(length(p) - 0.44) - stroke;
        float pointer = button_icon_segment(p, float2(0.0, 0.0), float2(0.26, -0.26)) - stroke;
        d = min(ring, pointer);
    } else if (in.value_t > 24.5) {
        // list: three bulleted rows with stroke weight matching the sidebar rail.
        d = 1.0;
        for (int i = 0; i < 3; i++) {
            float y = -0.32 + float(i) * 0.32;
            float dot = length(p - float2(-0.44, y)) - 0.082;
            float line = button_icon_segment(p, float2(-0.16, y), float2(0.48, y)) - stroke;
            d = min(d, min(dot, line));
        }
    } else if (in.value_t > 23.5) {
        // package: a box seen from a corner, its three visible faces
        // outlined; the same in either style.
        d = 1.0;
        d = min(d, button_icon_segment(p, float2(0.00, -0.50), float2(0.44, -0.25)) - stroke);
        d = min(d, button_icon_segment(p, float2(0.44, -0.25), float2(0.44, 0.25)) - stroke);
        d = min(d, button_icon_segment(p, float2(0.44, 0.25), float2(0.00, 0.50)) - stroke);
        d = min(d, button_icon_segment(p, float2(0.00, 0.50), float2(-0.44, 0.25)) - stroke);
        d = min(d, button_icon_segment(p, float2(-0.44, 0.25), float2(-0.44, -0.25)) - stroke);
        d = min(d, button_icon_segment(p, float2(-0.44, -0.25), float2(0.00, -0.50)) - stroke);
        d = min(d, button_icon_segment(p, float2(-0.44, -0.25), float2(0.00, 0.00)) - stroke);
        d = min(d, button_icon_segment(p, float2(0.44, -0.25), float2(0.00, 0.00)) - stroke);
        d = min(d, button_icon_segment(p, float2(0.00, 0.00), float2(0.00, 0.50)) - stroke);
    } else if (in.value_t > 22.5) {
        // lane: an automation breakpoint on its line (Ableton's lane
        // toggle), the same in either style.
        float line = button_icon_segment(p, float2(-0.50, 0.0), float2(0.50, 0.0)) - stroke;
        d = min(line, length(p - float2(-0.16, 0.0)) - 0.20);
    } else if (in.value_t > 21.5) {
        // swatch: a solid disc, the same in either style (a color chip whose
        // color is the glyph's own).
        d = length(p) - 0.46;
    } else if (in.value_t > 20.5) {
        // save: a tray with an arrow dropping into it (export's mirror).
        float tray_l = button_icon_segment(p, float2(-0.46, 0.08), float2(-0.46, 0.44)) - stroke;
        float tray_b = button_icon_segment(p, float2(-0.46, 0.44), float2(0.46, 0.44)) - stroke;
        float tray_r = button_icon_segment(p, float2(0.46, 0.44), float2(0.46, 0.08)) - stroke;
        float shaft = button_icon_segment(p, float2(0.0, -0.48), float2(0.0, 0.20)) - stroke;
        float head_a = button_icon_segment(p, float2(0.0, 0.20), float2(-0.21, -0.01)) - stroke;
        float head_b = button_icon_segment(p, float2(0.0, 0.20), float2(0.21, -0.01)) - stroke;
        d = min(min(tray_l, min(tray_b, tray_r)), min(shaft, min(head_a, head_b)));
    } else if (in.value_t > 19.5) {
        // clips: three session-view clip rows, a launch square and a bar each.
        d = 1.0;
        for (int i = 0; i < 3; i++) {
            float y = -0.34 + float(i) * 0.34;
            float launch = button_icon_round_rect(p - float2(-0.38, y), float2(0.10, 0.10), 0.03);
            float bar = button_icon_round_rect(p - float2(0.15, y), float2(0.33, 0.10), 0.03);
            d = min(d, min(launch, bar));
        }
    } else if (in.value_t > 18.5) {
        // ungroup: two outlined squares pulled apart along the diagonal.
        float a = abs(button_icon_round_rect(p - float2(-0.24, -0.22), float2(0.20, 0.20), 0.05)) - stroke;
        float b = abs(button_icon_round_rect(p - float2(0.24, 0.22), float2(0.20, 0.20), 0.05)) - stroke;
        d = min(a, b);
    } else if (in.value_t > 17.5) {
        // export: an open tray with an arrow rising out of it.
        float tray_l = button_icon_segment(p, float2(-0.46, 0.08), float2(-0.46, 0.44)) - stroke;
        float tray_b = button_icon_segment(p, float2(-0.46, 0.44), float2(0.46, 0.44)) - stroke;
        float tray_r = button_icon_segment(p, float2(0.46, 0.44), float2(0.46, 0.08)) - stroke;
        float shaft = button_icon_segment(p, float2(0.0, 0.22), float2(0.0, -0.48)) - stroke;
        float head_a = button_icon_segment(p, float2(0.0, -0.48), float2(-0.21, -0.27)) - stroke;
        float head_b = button_icon_segment(p, float2(0.0, -0.48), float2(0.21, -0.27)) - stroke;
        d = min(min(tray_l, min(tray_b, tray_r)), min(shaft, min(head_a, head_b)));
    } else if (in.value_t > 15.5) {
        // link (16) / unlink (17): two chain links on the rising diagonal,
        // interlocked, or pulled apart with break ticks between them.
        float2 r = float2(p.x - p.y, p.x + p.y) * 0.70711;
        bool broken = in.value_t > 16.5;
        float offset = broken ? 0.31 : 0.19;
        float half_len = broken ? 0.20 : 0.25;
        float la = button_icon_round_rect(r - float2(-offset, 0.0), float2(half_len, 0.13), 0.13);
        float lb = button_icon_round_rect(r - float2(offset, 0.0), float2(half_len, 0.13), 0.13);
        d = min(abs(la) - stroke, abs(lb) - stroke);
        if (broken) {
            float tick_a = button_icon_segment(r, float2(0.0, -0.36), float2(0.0, -0.22)) - 0.05;
            float tick_b = button_icon_segment(r, float2(0.0, 0.22), float2(0.0, 0.36)) - 0.05;
            d = min(d, min(tick_a, tick_b));
        }
    } else if (in.value_t > 14.5) {
        // pencil: a diagonal barrel with an end cap, a ferrule band and a
        // sharpened tip at the lower left.
        float side_a = button_icon_segment(p, float2(-0.115, 0.285), float2(0.445, -0.275)) - stroke;
        float side_b = button_icon_segment(p, float2(-0.285, 0.115), float2(0.275, -0.445)) - stroke;
        float cap = button_icon_segment(p, float2(0.445, -0.275), float2(0.275, -0.445)) - stroke;
        float band = button_icon_segment(p, float2(0.305, -0.135), float2(0.135, -0.305)) - stroke;
        float tip_a = button_icon_segment(p, float2(-0.46, 0.46), float2(-0.115, 0.285)) - stroke;
        float tip_b = button_icon_segment(p, float2(-0.46, 0.46), float2(-0.285, 0.115)) - stroke;
        float base = button_icon_segment(p, float2(-0.115, 0.285), float2(-0.285, 0.115)) - stroke;
        d = min(min(min(side_a, side_b), min(cap, band)), min(min(tip_a, tip_b), base));
    } else if (in.value_t > 13.5) {
        // heart: Inigo Quilez's exact heart SDF, flipped so the point is at
        // the bottom (+y is down here) and scaled into the +-0.46 glyph box.
        float2 hq = float2(abs(p.x), 0.46 - p.y) / 0.84;
        float heart;
        if (hq.y + hq.x > 1.0) {
            heart = length(hq - float2(0.25, 0.75)) - 0.35355;
        } else {
            float2 ha = hq - float2(0.0, 1.0);
            float2 hb = hq - float2(0.5 * max(hq.x + hq.y, 0.0));
            heart = sqrt(min(dot(ha, ha), dot(hb, hb))) * sign(hq.x - hq.y);
        }
        heart *= 0.84;
        if (filled) {
            d = heart;
        } else {
            d = abs(heart) - stroke;
        }
    } else if (in.value_t > 12.5) {
        // bookmark: a ribbon, a tall rounded rect with a V notch cut out of
        // its bottom edge. Filled style is the silhouette; stroke style
        // outlines it.
        float2 q = p;
        float body = button_icon_round_rect(q, float2(0.28, 0.46), 0.05);
        float notch = max(abs(q.x) * 1.6 - (q.y - 0.16), q.y - 0.50);
        float ribbon = max(body, -notch);
        if (filled) {
            d = ribbon;
        } else {
            d = abs(ribbon) - stroke;
        }
    } else if (in.value_t > 11.5) {
        // check: a tick mark. Short down-stroke from the left, long
        // up-stroke to the right; the filled style is simply a fatter stroke
        // so it reads at list-icon size.
        float leg_a = button_icon_segment(p, float2(-0.40, 0.02), float2(-0.13, 0.32));
        float leg_b = button_icon_segment(p, float2(-0.13, 0.32), float2(0.42, -0.30));
        float tick = min(leg_a, leg_b);
        if (filled) {
            d = tick - 0.11;
        } else {
            d = tick - stroke;
        }
    } else if (in.value_t > 10.5) {
        // MIDI: five-pin DIN socket, with an inset key slot and five contacts.
        float body = length(p) - 0.52;
        float notch = button_icon_box(p - float2(0.0, -0.31), float2(0.07, 0.11));
        float pins = min(length(p - float2(-0.30, 0.0)), length(p - float2(0.30, 0.0)));
        pins = min(pins, length(p - float2(-0.21, 0.21)));
        pins = min(pins, length(p - float2(0.21, 0.21)));
        pins = min(pins, length(p - float2(0.0, 0.30))) - 0.075;
        if (filled) {
            d = body;
            detail_d = min(pins, notch);
        } else {
            d = min(abs(body) - 0.055, min(pins, notch));
        }
    } else {
        // document: Finder-style page. Portrait sheet with a folded top-right
        // corner; the fold is a real triangle sitting inside the cut. Stroke
        // style matches Finder's sidebar "Documents" glyph (no text lines);
        // filled style adds two faint lines like Finder's file-list icon.
        float2 q = p - float2(0.0, 0.0);
        float dw = 0.34;
        float dh = 0.46;
        float dk = 0.26;
        float dc = dw - dk;
        float page = button_icon_round_rect(q, float2(dw, dh), 0.05);
        float corner_cut = (q.x - q.y - (dw + dh - dk)) / 1.41421;
        float sheet = max(page, corner_cut);
        float fold_a = button_icon_segment(q, float2(dc, -dh), float2(dc, -dh + dk)) - stroke;
        float fold_b = button_icon_segment(q, float2(dc, -dh + dk), float2(dw, -dh + dk)) - stroke;
        float line_a = button_icon_segment(q, float2(-0.17, 0.04), float2(0.17, 0.04)) - 0.03;
        float line_b = button_icon_segment(q, float2(-0.17, 0.20), float2(0.17, 0.20)) - 0.03;
        if (filled) {
            d = sheet;
            float fold_tri = max(max(dc - q.x, q.y - (-dh + dk)), q.x - q.y - (dw + dh - dk));
            shade_d = fold_tri;
            detail_d = min(line_a, line_b);
        } else {
            float outline = abs(sheet) - stroke;
            d = min(outline, min(fold_a, fold_b));
        }
    }

    float edge = max(fwidth(d), 0.001) * 1.2;
    float mask = smoothstep(edge, -edge, d);
    if (!filled) {
        if (mask < 0.002) { discard_fragment(); }
        return float4(col.rgb, col.a * mask);
    }
    // Filled style: solid silhouette in color_b with details cut out toward
    // color_a (the theme's detail tone, normally near the row background).
    float4 fill = in.color_b;
    if (mask < 0.002) { discard_fragment(); }
    float detail_edge = max(fwidth(detail_d), 0.001) * 1.2;
    float detail_mask = smoothstep(detail_edge, -detail_edge, detail_d);
    float shade_edge = max(fwidth(shade_d), 0.001) * 1.2;
    float shade_mask = smoothstep(shade_edge, -shade_edge, shade_d);
    float3 rgb = mix(fill.rgb, fill.rgb * 0.68, shade_mask);
    rgb = mix(rgb, col.rgb, detail_mask * col.a);
    return float4(rgb, fill.a * mask);
}
"#,
    super::wgsl::BUTTON_ICON_SHADER,
);

pub(crate) const BUTTON_SURFACE_SHADER: super::ShaderSources = super::ShaderSources::both(
    r#"
float button_surface_rounded_rect(float2 p, float2 size, float radius)
{
    float2 q = abs(p) - (size - float2(radius));
    return length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - radius;
}

float button_surface_tab(float2 p, float2 size, float radius)
{
    float top_splay = min(size.x * 0.20, 0.22);
    float top_half_width = max(size.x - top_splay, 0.001);
    float t = smoothstep(-size.y + radius * 1.40, size.y, p.y);
    float half_width = mix(top_half_width, size.x, t);
    float2 q = float2(abs(p.x) - half_width, abs(p.y) - size.y);
    float d = length(max(q, 0.0)) + min(max(q.x, q.y), 0.0);

    float2 top_left = p - float2(-top_half_width + radius, -size.y + radius);
    float2 top_right = p - float2(top_half_width - radius, -size.y + radius);
    float top_left_d = length(top_left) - radius;
    float top_right_d = length(top_right) - radius;
    d = (p.x < -top_half_width + radius && p.y < -size.y + radius) ? top_left_d : d;
    d = (p.x > top_half_width - radius && p.y < -size.y + radius) ? top_right_d : d;
    return d;
}

float button_surface_distance(float2 p, float2 size, float radius, float shape)
{
    if (shape > 0.5) {
        return button_surface_tab(p, size, radius);
    }
    return button_surface_rounded_rect(p, size, radius);
}

float button_surface_smooth(float2 p, float2 size, float radius, float edge_min, float edge_max)
{
    return smoothstep(edge_min, edge_max, button_surface_distance(p, size, radius, 0.0));
}

float3 button_surface_normal(float2 p, float2 size, float radius, float shape, float eps)
{
    float right = smoothstep(-0.10, 0.92, button_surface_distance(p + float2(eps, 0.0), size, radius, shape));
    float left = smoothstep(-0.10, 0.92, button_surface_distance(p - float2(eps, 0.0), size, radius, shape));
    float down = smoothstep(-0.10, 0.92, button_surface_distance(p + float2(0.0, eps), size, radius, shape));
    float up = smoothstep(-0.10, 0.92, button_surface_distance(p - float2(0.0, eps), size, radius, shape));
    return normalize(float3((right - left) / (2.0 * eps), (down - up) / (2.0 * eps), 1.0));
}

fragment float4 widget_frag(WidgetVaryings in [[stage_in]])
{
    float aspect = max(in.aspect, 0.001);
    float2 p = float2((in.uv.x - 0.5) * 2.0 * aspect, (in.uv.y - 0.5) * 2.0);
    float2 size = float2(aspect, 1.0);
    float shape = in.uniform_a.x;

    float r = in.corner_radius > 0.0 ? in.corner_radius : 0.75;
    r = min(r, min(aspect, 1.0));
    float d = button_surface_distance(p, size, r, shape);

    float edge = fwidth(d) * 1.2;
    float mask = smoothstep(edge, -edge, d);
    if (mask < 0.002) { discard_fragment(); }

    float px = max(max(fwidth(p.x), fwidth(p.y)), 0.001);
    float border_width = 1.35 * px;
    float2 inner_size = max(size - float2(border_width), float2(0.001));
    float inner_d = button_surface_distance(p, inner_size, max(r - border_width, 0.0), shape);
    float inner_edge = fwidth(inner_d) * 1.2;
    float inner_mask = smoothstep(inner_edge, -inner_edge, inner_d);
    float border_mask = clamp(mask - inner_mask, 0.0, 1.0);

    float3 normal = button_surface_normal(p, size, r, shape, max(px * 1.5, 0.004));
    float3 view_dir = float3(0.0, 0.0, 1.0);
    float3 key_light = normalize(float3(-0.12, -0.32, 1.30));
    float3 bounce_light = normalize(float3(0.82, 0.78, 1.10));
    float key_diffuse = max(0.0, dot(normal, key_light));
    float bounce_diffuse = max(0.0, dot(normal, bounce_light));
    float key_specular = pow(max(0.0, dot(normal, normalize(key_light + view_dir))), 56.0);
    float bounce_specular = pow(max(0.0, dot(normal, normalize(bounce_light + view_dir))), 42.0);
    float edge_fade = smoothstep(0.12, -0.04, d);

    float quadrant_shade = (key_diffuse - 0.34 * bounce_diffuse) * 0.16;
    quadrant_shade += (bounce_diffuse - 0.30 * key_diffuse) * 0.10;
    float3 fill_lit = in.color_a.rgb * (1.0 + quadrant_shade * 0.08);
    fill_lit += in.color_c.rgb * in.color_c.a * key_specular * edge_fade * 0.10;
    fill_lit = mix(fill_lit, in.color_d.rgb, in.color_d.a * (1.0 - key_diffuse) * 0.05);

    float3 border_lit = in.color_b.rgb * (0.72 + 0.34 * key_diffuse + 0.26 * bounce_diffuse);
    border_lit += in.color_c.rgb * in.color_c.a * (key_specular * 1.8 + bounce_specular * 1.25) * edge_fade;
    border_lit = mix(border_lit, in.color_d.rgb, in.color_d.a * (1.0 - max(key_diffuse, bounce_diffuse)) * 0.42);

    float4 fill = float4(fill_lit, in.color_a.a * inner_mask);
    float4 border = float4(border_lit, in.color_b.a * border_mask);
    float out_alpha = fill.a + border.a * (1.0 - fill.a);
    if (out_alpha <= 0.002) { discard_fragment(); }
    float3 out_rgb = (fill.rgb * fill.a + border.rgb * border.a * (1.0 - fill.a)) / out_alpha;
    return float4(out_rgb, out_alpha);
}
"#,
    super::wgsl::BUTTON_SURFACE_SHADER,
);

impl WidgetDefinition for ButtonWidget {
    fn names(&self) -> &'static [&'static str] {
        &["button", "button-icon", "badge"]
    }

    fn size_affecting_props(&self) -> &'static [&'static str] {
        &["text", "icon", "width", "height", "font-size", "padding"]
    }

    fn bindable_props(&self) -> &'static [&'static str] {
        &[
            "active",
            "muted",
            "corner-radius",
            "plock-active",
            "plock-color-r",
            "plock-color-g",
            "plock-color-b",
            "track-r",
            "track-g",
            "track-b",
            "muted-track-r",
            "muted-track-g",
            "muted-track-b",
        ]
    }

    fn doc(&self) -> &'static str {
        "A push button with an optional icon. The label is the first argument (stored \
as :text). :on-click receives one pointer event map (e.phase \"click\", e.shift, \
e.cmd, ...); Enter or Space fire it too when the button is focused, reporting the \
top-left position. For a momentary button give :on-press and :on-release instead: \
each receives a pointer event map (phase \"press\" / \"release\", modifiers false), \
the release arrives even when the pointer leaves, and a button with :on-press no \
longer fires :on-click from the mouse. :disabled true ignores input. :variant picks \
the look: :secondary (default grey), :primary (filled accent, one per view), \
:ghost (no fill) or :danger. :active true shows the on state of a toggle-style \
button (with :active-color / :active-background-color); :shape :tab draws an \
active tab. :icon names a glyph drawn left of the text (:plus, :folder, :piano, \
:sliders, :waveform, :sine, :check, :heart, :pencil, :link, :save, ...); \
:icon-color, or :track-r/-g/-b, fills it. Colours: :color, :background-color, \
:border-color, :muted-color (while :muted); :corner-radius in pixels (default 9), \
:font-size, :padding per side (default 1.9 cells), :h-align (default center). \
`badge` looks the same but ignores clicks and keys (a tag or name chip); \
`button-icon` is the internal icon pass. Example: \
(button \"Save\" :variant :primary :icon :save :on-click (lambda (e) (save-preset)))"
    }

    fn completion_props(&self) -> &'static [&'static str] {
        &[
            "text",
            "icon",
            "icon-color",
            "track-r",
            "track-g",
            "track-b",
            "muted-track-r",
            "muted-track-g",
            "muted-track-b",
            "width",
            "height",
            "font-size",
            "padding",
            "active",
            "disabled",
            "variant",
            "shape",
            "color",
            "active-color",
            "muted",
            "muted-color",
            "background-color",
            "active-background-color",
            "border-color",
            "highlight-color",
            "shadow-color",
            "corner-radius",
            "h-align",
            "v-align",
            "on-click",
            "on-press",
            "on-release",
            "plock-active",
            "plock-color-r",
            "plock-color-g",
            "plock-color-b",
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
        let text = get_prop_str(node, "text").unwrap_or_default();
        let font_size = get_prop_num(node, "font-size")
            .map(f64_to_f32)
            .unwrap_or(ctx.inherited_font_size);
        // Wide side padding, like native dialog buttons: the label sits in
        // a short, roomy pill rather than a tight chip.
        let padding = get_prop_num(node, "padding").map(f64_to_f32).unwrap_or(1.9);
        let text_width = ctx
            .text_measurer
            .map(|measurer| measurer.measure_text_px(&text, font_size) / ctx.cell_w)
            .unwrap_or_else(|| text.chars().count() as f32);
        Some(Size {
            width: get_prop_num(node, "width")
                .map(f64_to_f32)
                .unwrap_or(text_width + padding * 2.0),
            height: get_prop_num(node, "height").map(f64_to_f32).unwrap_or(1.3),
        })
    }

    fn tui_render(&self, props: &HashMap<String, Value>, rect: Rect, buf: &mut CellBuffer) {
        let text = prop_text(props);
        let fg = variant_fg(props);
        let bg = variant_bg(props);
        let row = label_text_row(props, rect).round() as u16;
        let col = rect.col.round() as u16;
        let width = rect.width.round() as u16;
        let text_len = text.chars().count() as u16;
        let icon_offset = if icon_value(props).is_some() { 2 } else { 0 };
        let align_width = width.saturating_sub(icon_offset);
        let align_pad = (align_width.saturating_sub(text_len) as f32 * resolve_h_align(props))
            .round()
            .max(0.0) as u16;
        let start = col + icon_offset + align_pad;
        for i in 0..width {
            buf.set(row, col + i, styled_cell(' ', fg, Some(bg)));
        }
        for (idx, ch) in text.chars().enumerate() {
            let cell_col = start + idx as u16;
            if cell_col < col + width {
                buf.set(row, cell_col, styled_cell(ch, fg, Some(bg)));
            }
        }
    }

    fn begin_gesture(
        &self,
        node: &LayoutNode,
        _local_col: f32,
        _local_row: f32,
        _modifiers: KeyModifiers,
    ) -> Option<Value> {
        node.props
            .get("on-release")
            .filter(|callback| !matches!(callback, Value::Nil | Value::Bool(false)))
            .map(|_| Value::String("button-release".to_string()))
    }

    fn mouse_event(
        &self,
        node: &LayoutNode,
        mouse_kind: MouseEventKind,
        _local_col: f32,
        _local_row: f32,
        _drag_start: Option<(f32, f32)>,
        _gesture: Option<&Value>,
        modifiers: KeyModifiers,
        _cell_w: f32,
        _cell_h: f32,
    ) -> MouseEventOutcome {
        if node.widget_type == "badge" {
            return MouseEventOutcome::Ignore;
        }
        if button_is_disabled(&node.props) {
            return MouseEventOutcome::Consume;
        }
        if matches!(mouse_kind, MouseEventKind::Down(MouseButton::Left)) {
            super::button_press::begin_press(
                node,
                super::sdf_widget::current_sdf_time_fallback_seconds(),
            );
        }
        match mouse_kind {
            MouseEventKind::Down(MouseButton::Left)
                if node.props.get("on-press").is_some_and(|callback| {
                    !matches!(callback, Value::Nil | Value::Bool(false))
                }) =>
            {
                MouseEventOutcome::Dispatch(WidgetEvent::PointerDown(PointerEvent {
                    local_col: _local_col,
                    local_row: _local_row,
                }))
            }
            MouseEventKind::Down(MouseButton::Left) => {
                MouseEventOutcome::Dispatch(WidgetEvent::Activate(modifiers))
            }
            MouseEventKind::Up(MouseButton::Left)
                if node.props.get("on-release").is_some_and(|callback| {
                    !matches!(callback, Value::Nil | Value::Bool(false))
                }) =>
            {
                MouseEventOutcome::Dispatch(WidgetEvent::PointerUp(PointerEvent {
                    local_col: _local_col,
                    local_row: _local_row,
                }))
            }
            _ => MouseEventOutcome::Ignore,
        }
    }

    fn key_event(&self, node: &LayoutNode, key: super::WidgetKeyEvent) -> Option<WidgetEvent> {
        if node.widget_type == "badge" {
            return None;
        }
        if matches!(node.props.get("disabled"), Some(Value::Bool(true))) {
            return None;
        }
        match key.code {
            KeyCode::Enter | KeyCode::Char(' ') => Some(WidgetEvent::Activate(key.modifiers)),
            _ => None,
        }
    }

    fn handle_event(&self, node: &LayoutNode, event: WidgetEvent) -> Option<EventOutput> {
        if node.widget_type == "badge" {
            return None;
        }
        // Activate also comes from Enter/Space and carries no position, so
        // on-click reports the widget's top-left; press/release carry a
        // position but no modifier state.
        let (callback_name, phase, modifiers, col, row) = match event {
            WidgetEvent::Activate(modifiers) => {
                ("on-click", "click", modifiers, node.rect.col, super::scroll::event_viewport_row(node.rect.row))
            }
            WidgetEvent::PointerDown(pe) => {
                ("on-press", "press", KeyModifiers::empty(), pe.local_col, pe.local_row)
            }
            WidgetEvent::PointerUp(pe) => {
                ("on-release", "release", KeyModifiers::empty(), pe.local_col, pe.local_row)
            }
            _ => return None,
        };
        let callback = node.props.get(callback_name)?.clone();
        Some(EventOutput {
            callback,
            args: vec![super::pointer_event_info(phase, modifiers, node, col, row)],
        })
    }

    fn wants_animation_frames(&self, node: &LayoutNode) -> bool {
        node.widget_type == "button"
            && super::button_press::press_animating(
                node,
                super::sdf_widget::current_sdf_time_fallback_seconds(),
            )
    }

    fn animation_frame_policy(&self) -> super::AnimationFramePolicy {
        super::AnimationFramePolicy::RuntimeState
    }

    fn fragment_shader(
        &self,
        widget_type: &str,
        backend: super::ShaderBackend,
    ) -> Option<&'static str> {
        if widget_type == "button-icon" {
            BUTTON_ICON_SHADER.source(backend)
        } else {
            BUTTON_SURFACE_SHADER.source(backend)
        }
    }

    fn build_primitives(
        &self,
        _widget_type: &str,
        node: &LayoutNode,
        viewport: super::WidgetViewport,
    ) -> Vec<GpuPrimitive> {
        let mut prims = Vec::new();
        let press = if node.widget_type == "button" && !button_is_disabled(&node.props) {
            super::button_press::paint_press_amount(node, viewport.time_seconds)
        } else {
            0.0
        };
        let kind = variant(&node.props);
        let idle_bg = variant_bg(&node.props);
        let bg = pressed_background(idle_bg, kind, press);
        if bg.a > 0.0 {
            let surface_rect = pressed_rect(node.rect, press);
            let corner_radius_px = get_f32_prop(&node.props, "corner-radius", 9.0).max(0.0);
            prims.push(bezel_primitive(
                &BezelPaint {
                    radius: normalized_corner_radius(surface_rect, viewport, corner_radius_px),
                    tab: button_is_active_tab(&node.props),
                    fill_slot: button_fill_slot(&node.props),
                    border_slot: button_border_is_slot(&node.props),
                    press: press_shift(press_base(idle_bg), kind, press),
                    fill: bg,
                    border: button_border(&node.props),
                    highlight: button_highlight(&node.props),
                    shadow: button_shadow(&node.props),
                },
                &node.props,
                surface_rect,
                viewport,
                "button",
            ));
        }

        if let Some(icon) = icon_value(&node.props) {
            let icon_rect = if prop_text(&node.props).is_empty() {
                icon_only_rect(node.rect, viewport)
            } else {
                button_icon_rect(node.rect, viewport)
            };
            let (ndc_min, ndc_max) = ndc_bounds(icon_rect, viewport);
            let px_w = icon_rect.width * viewport.cell_w;
            let px_h = icon_rect.height * viewport.cell_h;
            prims.push(GpuPrimitive::WidgetInstance {
                widget_type: "button-icon".to_string(),
                instance: super::WidgetInstance {
                    ndc_min,
                    ndc_max,
                    value_t: icon,
                    orientation: 0.0,
                    itime: viewport.time_seconds,
                    uniform_a: [if icon_fill(&node.props).is_some() { 1.0 } else { 0.0 }, 0.0, 0.0, 0.0],
                    uniform_b: [0.0; 4],
                    uniform_c: [0.0; 4],
                    uniform_d: [0.0; 4],
                    color_a: if icon_fill(&node.props).is_some() {
                        theme::LIST_ICON_DETAIL().to_rgba()
                    } else {
                        variant_fg(&node.props).to_rgba()
                    },
                    color_b: match icon_fill(&node.props) {
                        // Follow the label's alpha so a muted track's glyph
                        // dims with its name.
                        Some(fill) => [fill.r, fill.g, fill.b, fill.a * variant_fg(&node.props).a],
                        None => [0.0; 4],
                    },
                    color_c: [0.0; 4],
                    color_d: [0.0; 4],
                    corner_radius: 0.0,
                    pixel_aspect: if px_h > 0.0 { px_w / px_h } else { 1.0 },
                },
                is_background: false,
            });
        }

        let text = prop_text(&node.props);
        if !text.is_empty() {
            let font_size = super::get_f32_prop(&node.props, "font-size", DEFAULT_FONT_SIZE);
            let has_icon = icon_value(&node.props).is_some();
            let text_inset = if has_icon {
                button_icon_text_inset(node.rect, viewport)
            } else {
                0.0
            };
            let text_col = node.rect.col + text_inset;
            let align_width = if has_icon {
                (node.rect.width - text_inset).max(0.0)
            } else {
                node.rect.width
            };
            let mut text_props = node.props.clone();
            text_props
                .entry("v-align".to_string())
                .or_insert_with(|| Value::Keyword("center".to_string()));
            prims.push(GpuPrimitive::ProportionalText(
                GpuProportionalTextPrimitive {
                    row: label_text_row(&text_props, node.rect),
                    col: text_col,
                    align_width,
                    h_align: resolve_h_align(&node.props),
                    text,
                    font_size,
                    scale: 1.0,
                    fg: variant_fg(&node.props),
                    bg,
                    face: crate::ui::glyph_atlas::TextFace::Regular,
                    // A caption too long for its button fades out at the edge.
                    fade_width: align_width,
                },
            ));
        }

        prims
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    #[test]
    fn a_bezel_fills_from_its_slot_only_while_a_package_paints_it() {
        use super::super::sdf_widget::{SdfWidgetDef, register_sdf_widget};
        let define = |name: &str, states: Vec<String>| {
            register_sdf_widget(SdfWidgetDef {
                name: name.to_string(),
                shader_source: String::new(),
                sdf_expr: crate::parser::Expression::Symbol("shape".to_string()),
                state_uniforms: states,
                state: Default::default(),
                region_count: 0,
                width: 4.0,
                height: 1.0,
                paint_margin: 0.0,
                animates: false, arrays: Vec::new(),
            })
        };
        define(BEZEL_FACE_WIDGET, BEZEL_FACE_STATES.map(String::from).to_vec());
        define("test-brushed", Vec::new());
        struct ClearSlots;
        impl Drop for ClearSlots {
            fn drop(&mut self) {
                theme::set_slot_widget_overrides(std::iter::empty());
            }
        }
        let _clear = ClearSlots;
        let paint = BezelPaint {
            radius: 0.5,
            tab: false,
            fill_slot: Some(BezelFill::Secondary),
            border_slot: true,
            press: 0.1,
            fill: Color::rgba(0.2, 0.2, 0.2, 1.0),
            border: Color::rgba(0.4, 0.4, 0.4, 1.0),
            highlight: Color::rgba(1.0, 1.0, 1.0, 0.1),
            shadow: Color::rgba(0.0, 0.0, 0.0, 0.3),
        };
        let rect = Rect { row: 0.0, col: 0.0, width: 8.0, height: 2.0 };
        let fill_slot = || match bezel_primitive(&paint, &HashMap::new(), rect, test_viewport(), "button") {
            GpuPrimitive::WidgetInstance { widget_type, instance, is_background } => {
                assert_eq!(widget_type, BEZEL_FACE_WIDGET);
                assert!(is_background, "a bezel draws behind its text");
                instance.uniform_a[1]
            }
            _ => panic!("expected the bezel face"),
        };
        let paint_slot = |widget: &str| {
            theme::set_slot_widget_overrides([("button-secondary-bg".to_string(), widget.to_string())])
        };
        // The theme's colour: the control's own fill, press and all.
        assert_eq!(fill_slot(), 0.0);
        // A slot naming no widget is still the theme's colour.
        paint_slot("undefined-widget");
        assert_eq!(fill_slot(), 0.0);
        paint_slot("test-brushed");
        assert_eq!(fill_slot(), 2.0, "secondary is the second fill slot");
    }

    fn color_value(r: f64, g: f64, b: f64, a: f64) -> Value {
        Value::List(
            [r, g, b, a]
                .into_iter()
                .map(|value| Rc::new(RefCell::new(Value::Number(value))))
                .collect(),
        )
    }

    fn test_viewport() -> super::super::WidgetViewport {
        super::super::WidgetViewport {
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

    fn test_button_node(props: HashMap<String, Value>) -> LayoutNode {
        LayoutNode {
            widget_id: 1,
            stable_widget_id: None,
            subtree_root_id: None,
            parent_subtree_root_id: None,
            stable_key: None,
            widget_type: "button".to_string(),
            rect: Rect {
                row: 2.0,
                col: 4.0,
                width: 8.0,
                height: 3.0,
            },
            props,
            children: Vec::new(),
            focusable: true,
            animation: Default::default(),
        }
    }

    #[test]
    fn momentary_button_dispatches_press_and_release_callbacks() {
        let node = test_button_node(HashMap::from([
            ("on-press".to_string(), Value::Symbol("press".to_string())),
            (
                "on-release".to_string(),
                Value::Symbol("release".to_string()),
            ),
        ]));

        assert_eq!(
            ButtonWidget.begin_gesture(&node, 5.0, 3.0, KeyModifiers::empty()),
            Some(Value::String("button-release".to_string())),
            "release-capable buttons must retain the original press target"
        );

        let press = ButtonWidget.mouse_event(
            &node,
            MouseEventKind::Down(MouseButton::Left),
            5.0,
            3.0,
            None,
            None,
            KeyModifiers::empty(),
            1.0,
            1.0,
        );
        let MouseEventOutcome::Dispatch(press) = press else {
            panic!("press should dispatch");
        };
        let press = ButtonWidget
            .handle_event(&node, press)
            .expect("press callback");
        assert_eq!(press.callback, Value::Symbol("press".to_string()));
        assert!(matches!(
            press.args.first(),
            Some(Value::Map(info))
                if matches!(
                    info.get("phase").map(|value| value.borrow().clone()),
                    Some(Value::String(phase)) if phase == "press"
                )
        ));

        let release = ButtonWidget.mouse_event(
            &node,
            MouseEventKind::Up(MouseButton::Left),
            20.0,
            20.0,
            None,
            Some(&Value::String("button-release".to_string())),
            KeyModifiers::empty(),
            1.0,
            1.0,
        );
        let MouseEventOutcome::Dispatch(release) = release else {
            panic!("release should dispatch");
        };
        let release = ButtonWidget
            .handle_event(&node, release)
            .expect("release callback");
        assert_eq!(release.callback, Value::Symbol("release".to_string()));
        assert!(matches!(
            release.args.first(),
            Some(Value::Map(info))
                if matches!(
                    info.get("phase").map(|value| value.borrow().clone()),
                    Some(Value::String(phase)) if phase == "release"
                )
        ));
    }

    #[test]
    fn button_metal_centers_text_vertically() {
        let props = HashMap::from([
            ("text".to_string(), Value::String("Go".to_string())),
            ("variant".to_string(), Value::Keyword("primary".to_string())),
            ("font-size".to_string(), Value::Number(11.0)),
        ]);
        let node = test_button_node(props);
        let viewport = test_viewport();

        let prims = ButtonWidget.build_primitives("button", &node, viewport);
        let background_is_marked_background = prims.iter().any(|prim| {
            matches!(
                prim,
                GpuPrimitive::WidgetInstance {
                    widget_type,
                    is_background: true,
                    ..
                } if widget_type == "button"
            )
        });
        assert!(
            background_is_marked_background,
            "button background must render before proportional text"
        );
        let text = prims
            .iter()
            .find_map(|prim| match prim {
                GpuPrimitive::ProportionalText(text) => Some(text),
                _ => None,
            })
            .expect("button should emit centered text");

        assert!((text.row - 3.0).abs() < 0.0001);
        assert!((text.col - node.rect.col).abs() < 0.0001);
        assert!((text.align_width - node.rect.width).abs() < 0.0001);
        assert!((text.h_align - 0.5).abs() < 0.0001);
    }

    #[test]
    fn button_metal_background_carries_surface_detail_colors() {
        let props = HashMap::from([
            ("text".to_string(), Value::String("Go".to_string())),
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
        ]);
        let node = test_button_node(props);
        let prims = ButtonWidget.build_primitives("button", &node, test_viewport());
        let instance = prims
            .iter()
            .find_map(|prim| match prim {
                GpuPrimitive::WidgetInstance {
                    widget_type,
                    instance,
                    is_background: true,
                } if widget_type == "button" => Some(instance),
                _ => None,
            })
            .expect("button should emit a detailed background primitive");

        assert_eq!(instance.color_a, [0.1, 0.2, 0.3, 1.0]);
        assert_eq!(instance.color_b, [0.4, 0.5, 0.6, 0.7]);
        assert_eq!(instance.color_c, [0.8, 0.85, 0.9, 0.2]);
        assert_eq!(instance.color_d, [0.0, 0.0, 0.0, 0.3]);
    }

    #[test]
    fn active_and_corner_radius_are_bindable_but_not_size_affecting() {
        assert_eq!(
            BUTTON_WIDGET.bindable_props(),
            &[
                "active",
                "muted",
                "corner-radius",
                "plock-active",
                "plock-color-r",
                "plock-color-g",
                "plock-color-b",
                "track-r",
                "track-g",
                "track-b",
                "muted-track-r",
                "muted-track-g",
                "muted-track-b",
            ]
        );
        assert!(!BUTTON_WIDGET.size_affecting_props().contains(&"active"));
        assert!(!BUTTON_WIDGET.size_affecting_props().contains(&"muted"));
        assert!(
            !BUTTON_WIDGET
                .size_affecting_props()
                .contains(&"corner-radius")
        );
    }

    #[test]
    fn source_list_icon_names_resolve_to_button_icons() {
        for icon in [
            "midi",
            "piano",
            "sliders",
            "note-arrow",
            "drop",
            "bubbles",
            "project",
            "dial",
            "folder",
            "sine",
            "lfo",
            "heart",
            "package",
            "module",
            "reverse",
            "silence",
            "duplicate",
            "packs",
            "star",
        ] {
            let props = HashMap::from([("icon".to_string(), Value::Keyword(icon.to_string()))]);
            assert!(icon_value(&props).is_some(), "{icon} should resolve");
        }
    }

    #[test]
    fn tab_shape_is_not_size_affecting_or_bindable() {
        assert!(!BUTTON_WIDGET.size_affecting_props().contains(&"shape"));
        assert!(!BUTTON_WIDGET.bindable_props().contains(&"shape"));
    }

    #[test]
    fn active_tab_button_sets_tab_shape_flag() {
        let node = test_button_node(HashMap::from([
            ("text".to_string(), Value::String("Mod 1".to_string())),
            ("shape".to_string(), Value::Keyword("tab".to_string())),
            ("active".to_string(), Value::Bool(true)),
        ]));

        let prims = ButtonWidget.build_primitives("button", &node, test_viewport());
        let instance = prims
            .iter()
            .find_map(|prim| match prim {
                GpuPrimitive::WidgetInstance {
                    widget_type,
                    instance,
                    is_background: true,
                } if widget_type == "button" => Some(instance),
                _ => None,
            })
            .expect("button background");

        assert_eq!(instance.uniform_a[0], 1.0);
    }

    #[test]
    fn inactive_tab_button_uses_normal_shape_flag() {
        let node = test_button_node(HashMap::from([
            ("text".to_string(), Value::String("Mod 1".to_string())),
            ("shape".to_string(), Value::Keyword("tab".to_string())),
            ("active".to_string(), Value::Bool(false)),
        ]));

        let prims = ButtonWidget.build_primitives("button", &node, test_viewport());
        let instance = prims
            .iter()
            .find_map(|prim| match prim {
                GpuPrimitive::WidgetInstance {
                    widget_type,
                    instance,
                    is_background: true,
                } if widget_type == "button" => Some(instance),
                _ => None,
            })
            .expect("button background");

        assert_eq!(instance.uniform_a[0], 0.0);
    }

    #[test]
    fn button_metal_left_aligns_icon_text_when_requested() {
        let node = test_button_node(HashMap::from([
            ("text".to_string(), Value::String("Samples".to_string())),
            ("icon".to_string(), Value::Keyword("waveform".to_string())),
            ("h-align".to_string(), Value::Keyword("left".to_string())),
            ("font-size".to_string(), Value::Number(11.0)),
        ]));

        let prims = ButtonWidget.build_primitives("button", &node, test_viewport());
        let text = prims
            .iter()
            .find_map(|prim| match prim {
                GpuPrimitive::ProportionalText(text) => Some(text),
                _ => None,
            })
            .expect("button should emit text");

        assert_eq!(text.h_align, 0.0);
        let icon_rect = button_icon_rect(node.rect, test_viewport());
        assert!(
            text.col >= icon_rect.col + icon_rect.width + 0.35,
            "icon text should start after the icon plus a visible gap: icon={icon_rect:?}, text_col={}",
            text.col
        );
    }

    #[test]
    fn bound_track_color_fills_the_button_icon() {
        let node = test_button_node(HashMap::from([
            ("text".to_string(), Value::String("Kick".to_string())),
            ("icon".to_string(), Value::Keyword("piano".to_string())),
            ("track-r".to_string(), Value::Number(0.9)),
            ("track-g".to_string(), Value::Number(0.5)),
            ("track-b".to_string(), Value::Number(0.1)),
        ]));
        let prims = ButtonWidget.build_primitives("badge", &node, test_viewport());
        let icon = prims
            .iter()
            .find_map(|prim| match prim {
                GpuPrimitive::WidgetInstance { widget_type, instance, .. }
                    if widget_type == "button-icon" =>
                {
                    Some(instance)
                }
                _ => None,
            })
            .expect("badge should emit an icon");
        assert_eq!(icon.uniform_a[0], 1.0, "track color selects the filled style");
        assert!((icon.color_b[0] - 0.9).abs() < 1e-6 && (icon.color_b[1] - 0.5).abs() < 1e-6);
    }

    #[test]
    fn muted_track_color_fills_the_icon_while_muted() {
        let icon_fill_of = |muted: bool| {
            let node = test_button_node(HashMap::from([
                ("text".to_string(), Value::String("Kick".to_string())),
                ("icon".to_string(), Value::Keyword("piano".to_string())),
                ("muted".to_string(), Value::Bool(muted)),
                ("track-r".to_string(), Value::Number(0.2)),
                ("track-g".to_string(), Value::Number(0.2)),
                ("track-b".to_string(), Value::Number(0.2)),
                ("muted-track-r".to_string(), Value::Number(0.9)),
                ("muted-track-g".to_string(), Value::Number(0.5)),
                ("muted-track-b".to_string(), Value::Number(0.1)),
            ]));
            icon_fill(&node.props).expect("a track-colored icon")
        };
        assert_eq!((icon_fill_of(false).r, icon_fill_of(false).b), (0.2, 0.2));
        let muted = icon_fill_of(true);
        assert_eq!((muted.r, muted.g, muted.b), (0.9, 0.5, 0.1));
    }

    #[test]
    fn reactive_track_color_fills_the_badge_icon() {
        // A header may bind `:track-r/g/b`, so the props hold reactive refs,
        // not literal numbers.
        use std::sync::{Arc, atomic::AtomicU64};
        let channel = |field: &str, value: f64| Value::ReactiveRef {
            namespace: "SEQ".to_string(),
            field: field.to_string(),
            index: Some(0),
            kind: crate::vm::BindingKind::Float,
            slot: Arc::new(AtomicU64::new(value.to_bits())),
        };
        let node = test_button_node(HashMap::from([
            ("text".to_string(), Value::String("md-snare".to_string())),
            ("icon".to_string(), Value::Keyword("piano".to_string())),
            ("track-r".to_string(), channel("track-r", 0.96)),
            ("track-g".to_string(), channel("track-g", 0.4)),
            ("track-b".to_string(), channel("track-b", 0.5)),
        ]));
        let prims = ButtonWidget.build_primitives("badge", &node, test_viewport());
        let icon = prims
            .iter()
            .find_map(|prim| match prim {
                GpuPrimitive::WidgetInstance { widget_type, instance, .. }
                    if widget_type == "button-icon" =>
                {
                    Some(instance)
                }
                _ => None,
            })
            .expect("badge should emit an icon");
        assert_eq!(icon.uniform_a[0], 1.0, "bound track color selects the filled style");
        assert!((icon.color_b[0] - 0.96).abs() < 1e-6 && (icon.color_b[1] - 0.4).abs() < 1e-6);
    }

    #[test]
    fn button_metal_respects_custom_corner_radius_and_keeps_existing_default() {
        let background = (
            "background-color".to_string(),
            color_value(1.0, 1.0, 1.0, 0.07),
        );
        let custom_node = test_button_node(HashMap::from([
            ("text".to_string(), Value::String("Custom".to_string())),
            background.clone(),
            ("corner-radius".to_string(), Value::Number(4.0)),
        ]));
        let default_node = test_button_node(HashMap::from([
            ("text".to_string(), Value::String("Default".to_string())),
            background.clone(),
        ]));
        let pill_node = test_button_node(HashMap::from([
            ("text".to_string(), Value::String("Pill".to_string())),
            background.clone(),
            ("corner-radius".to_string(), Value::Number(15.0)),
        ]));
        let oversized_node = test_button_node(HashMap::from([
            ("text".to_string(), Value::String("Oversized".to_string())),
            background,
            ("corner-radius".to_string(), Value::Number(100.0)),
        ]));

        let corner_radius = |node: &LayoutNode| {
            ButtonWidget
                .build_primitives("button", node, test_viewport())
                .into_iter()
                .find_map(|prim| match prim {
                    GpuPrimitive::WidgetInstance {
                        widget_type,
                        instance,
                        is_background: true,
                    } if widget_type == "button" => Some(instance.corner_radius),
                    _ => None,
                })
                .expect("button background")
        };

        assert!((corner_radius(&custom_node) - (8.0 / 30.0)).abs() < 0.0001);
        assert!((corner_radius(&default_node) - 0.6).abs() < 0.0001);
        assert!((corner_radius(&pill_node) - 1.0).abs() < 0.0001);
        assert!((corner_radius(&oversized_node) - 1.0).abs() < 0.0001);
    }

    #[test]
    fn button_metal_resolves_reactive_corner_radius_at_draw_time() {
        let slots = crate::reactive::ReactiveBindingStore::default();
        let slot = slots.slot("BUTTON_TEST", "corner-radius");
        slots.write_float("BUTTON_TEST", "corner-radius", 4.0);
        let reactive_radius = Value::ReactiveRef {
            namespace: "BUTTON_TEST".to_string(),
            field: "corner-radius".to_string(),
            index: None,
            kind: crate::vm::BindingKind::Float,
            slot,
        };
        let widget = crate::widgets::build_widget(
            "button",
            vec![
                Value::String("Reactive".to_string()),
                Value::Keyword("corner-radius".to_string()),
                reactive_radius.clone(),
            ],
        );
        let Value::Map(widget) = widget else {
            panic!("expected button widget map");
        };
        assert!(!widget.contains_key("__widget-diagnostic"));

        let node = test_button_node(HashMap::from([
            ("text".to_string(), Value::String("Reactive".to_string())),
            ("corner-radius".to_string(), reactive_radius),
        ]));
        let render_radius = || {
            ButtonWidget
                .build_primitives("button", &node, test_viewport())
                .into_iter()
                .find_map(|prim| match prim {
                    GpuPrimitive::WidgetInstance {
                        widget_type,
                        instance,
                        is_background: true,
                    } if widget_type == "button" => Some(instance.corner_radius),
                    _ => None,
                })
                .expect("button background")
        };

        assert!((render_radius() - (8.0 / 30.0)).abs() < 0.0001);
        slots.write_float("BUTTON_TEST", "corner-radius", 2.0);
        assert!((render_radius() - (4.0 / 30.0)).abs() < 0.0001);
    }

    #[test]
    fn button_metal_resolves_reactive_active_colors_at_draw_time() {
        let slots = crate::reactive::ReactiveBindingStore::default();
        let slot = slots.slot("BUTTON_TEST", "active");
        slots.write_float("BUTTON_TEST", "active", 0.0);
        let node = test_button_node(HashMap::from([
            ("text".to_string(), Value::String("Loop".to_string())),
            (
                "active".to_string(),
                Value::ReactiveRef {
                    namespace: "BUTTON_TEST".to_string(),
                    field: "active".to_string(),
                    index: None,
                    kind: crate::vm::BindingKind::Float,
                    slot,
                },
            ),
            (
                "background-color".to_string(),
                color_value(0.1, 0.2, 0.3, 1.0),
            ),
            (
                "active-background-color".to_string(),
                color_value(0.0, 0.48, 0.95, 1.0),
            ),
            ("color".to_string(), Value::Keyword("dim".to_string())),
            (
                "active-color".to_string(),
                Value::Keyword("white".to_string()),
            ),
        ]));

        let inactive_prims = ButtonWidget.build_primitives("button", &node, test_viewport());
        let inactive_bg = inactive_prims
            .iter()
            .find_map(|prim| match prim {
                GpuPrimitive::WidgetInstance {
                    widget_type,
                    instance,
                    is_background: true,
                } if widget_type == "button" => Some(instance.color_a),
                _ => None,
            })
            .expect("button background");
        assert_eq!(inactive_bg, [0.1, 0.2, 0.3, 1.0]);

        slots.write_float("BUTTON_TEST", "active", 1.0);
        let active_prims = ButtonWidget.build_primitives("button", &node, test_viewport());
        let active_bg = active_prims
            .iter()
            .find_map(|prim| match prim {
                GpuPrimitive::WidgetInstance {
                    widget_type,
                    instance,
                    is_background: true,
                } if widget_type == "button" => Some(instance.color_a),
                _ => None,
            })
            .expect("button background");
        assert_eq!(active_bg, [0.0, 0.48, 0.95, 1.0]);
    }

    #[test]
    fn badge_muted_binding_repaints_without_overriding_active_foreground() {
        let slots = crate::reactive::ReactiveBindingStore::default();
        let muted = Value::ReactiveRef {
            namespace: "BADGE_TEST".into(),
            field: "muted".into(),
            index: None,
            kind: crate::vm::BindingKind::Float,
            slot: slots.slot("BADGE_TEST", "muted"),
        };
        let widget = crate::widgets::build_widget("badge", vec![
            Value::String("Track".into()),
            Value::Keyword("muted".into()), muted.clone(),
        ]);
        let Value::Map(widget) = widget else {
            panic!("badge must accept a muted ReactiveRef: {widget:?}");
        };
        assert!(!widget.contains_key("__widget-diagnostic"));
        let mut props = HashMap::from([
            ("muted".into(), muted),
            ("color".into(), color_value(0.1, 0.2, 0.3, 1.0)),
            ("muted-color".into(), color_value(0.4, 0.5, 0.6, 0.7)),
            ("active-color".into(), color_value(0.8, 0.9, 1.0, 1.0)),
        ]);
        for value in [0.0, 1.0, 0.0] {
            slots.write_float("BADGE_TEST", "muted", value);
            let expected = if value == 0.0 { [0.1, 0.2, 0.3, 1.0] } else { [0.4, 0.5, 0.6, 0.7] };
            let color = variant_fg(&props);
            assert_eq!([color.r, color.g, color.b, color.a], expected);
        }
        slots.write_float("BADGE_TEST", "muted", 1.0);
        props.insert("active".into(), Value::Bool(true));
        let color = variant_fg(&props);
        assert_eq!([color.r, color.g, color.b, color.a], [0.8, 0.9, 1.0, 1.0]);
    }

    // ── Press feedback ─────────────────────────────────────────────────────

    use super::super::button_press::{
        RELEASE_SECONDS, begin_press, end_press, paint_press_amount, pointer_over,
        press_amount, press_animating, press_held, reset_press_state,
    };

    fn surface_fill(node: &LayoutNode, time_seconds: f32) -> [f32; 4] {
        let viewport = super::super::WidgetViewport { time_seconds, ..test_viewport() };
        ButtonWidget
            .build_primitives("button", node, viewport)
            .into_iter()
            .find_map(|primitive| match primitive {
                GpuPrimitive::WidgetInstance { widget_type, instance, .. }
                    if widget_type == "button" =>
                {
                    Some(instance.color_a)
                }
                _ => None,
            })
            .expect("button surface")
    }

    fn press_down(node: &LayoutNode) -> MouseEventOutcome {
        ButtonWidget.mouse_event(
            node,
            MouseEventKind::Down(MouseButton::Left),
            1.0,
            1.0,
            None,
            None,
            KeyModifiers::empty(),
            1.0,
            1.0,
        )
    }

    #[test]
    fn press_state_tracks_hold_drag_out_and_back_in() {
        reset_press_state();
        let node = test_button_node(HashMap::new());
        let elsewhere = LayoutNode {
            widget_id: 2,
            rect: Rect { row: 20.0, col: 4.0, width: 8.0, height: 3.0 },
            ..test_button_node(HashMap::new())
        };

        begin_press(&node, 10.0);
        assert!(press_held());
        assert_eq!(press_amount(&node, 10.0), 1.0, "down presses the button");
        assert_eq!(press_amount(&node, 99.0), 1.0, "a held press does not fade");
        assert_eq!(press_amount(&elsewhere, 10.0), 0.0);

        assert!(pointer_over(Some(&elsewhere), 11.0), "drag-off changes the look");
        assert!(!pointer_over(None, 11.01), "still outside: no change");
        let fading = press_amount(&node, 11.0 + RELEASE_SECONDS * 0.5);
        assert!(fading > 0.0 && fading < 1.0, "drag-off eases out, got {fading}");
        assert_eq!(press_amount(&node, 11.0 + RELEASE_SECONDS), 0.0);

        assert!(pointer_over(Some(&node), 12.0), "drag back on re-presses");
        assert_eq!(press_amount(&node, 12.0 + RELEASE_SECONDS), 1.0);
        assert!(!press_animating(&node, 12.0), "a re-pressed button is static");
    }

    #[test]
    fn release_animates_then_settles_idle() {
        reset_press_state();
        let node = test_button_node(HashMap::new());
        begin_press(&node, 5.0);
        assert!(!press_animating(&node, 5.0), "holding a press needs no frames");

        assert!(end_press(5.5), "release starts the fade");
        assert!(!press_held());
        assert!(!end_press(5.6), "a second mouse-up is a no-op");
        assert!(press_animating(&node, 5.5));
        let early = press_amount(&node, 5.5 + RELEASE_SECONDS * 0.25);
        let late = press_amount(&node, 5.5 + RELEASE_SECONDS * 0.75);
        assert!(1.0 > early && early > late && late > 0.0, "{early} -> {late}");

        // Frames continue until a paint lands on the settled look.
        let settled = 5.5 + RELEASE_SECONDS;
        assert!(press_animating(&node, settled));
        assert_eq!(paint_press_amount(&node, settled), 0.0);
        assert!(!press_animating(&node, settled), "the settled paint ends the frames");
    }

    #[test]
    fn unpainted_release_stops_requesting_frames_after_grace() {
        reset_press_state();
        let node = test_button_node(HashMap::new());
        begin_press(&node, 1.0);
        end_press(1.0);
        assert!(press_animating(&node, 1.0 + RELEASE_SECONDS));
        assert!(!press_animating(&node, 1.0 + 1.0), "a culled button cannot pin frames");
    }

    #[test]
    fn release_outside_does_not_animate_twice() {
        reset_press_state();
        let node = test_button_node(HashMap::new());
        begin_press(&node, 1.0);
        pointer_over(None, 1.0);
        assert!(!end_press(1.5), "already un-pressed by the drag-off");
        assert_eq!(press_amount(&node, 1.5), 0.0);
    }

    #[test]
    fn press_follows_a_rerendered_button_at_the_same_rect() {
        reset_press_state();
        let node = test_button_node(HashMap::new());
        begin_press(&node, 1.0);
        // on-click re-rendered the subtree and minted a fresh id.
        let rerendered = LayoutNode { widget_id: 77, ..test_button_node(HashMap::new()) };
        assert_eq!(press_amount(&rerendered, 1.0), 1.0);
        assert!(!pointer_over(Some(&rerendered), 1.0), "still on the same button");
        assert_eq!(press_amount(&rerendered, 1.0), 1.0);
    }

    #[test]
    fn disabled_and_badge_buttons_ignore_presses() {
        reset_press_state();
        let disabled = test_button_node(HashMap::from([
            ("disabled".to_string(), Value::Bool(true)),
            ("on-click".to_string(), Value::Symbol("go".to_string())),
        ]));
        assert!(matches!(press_down(&disabled), MouseEventOutcome::Consume));
        assert!(!press_held());
        assert_eq!(press_amount(&disabled, 0.0), 0.0);

        let mut badge = test_button_node(HashMap::new());
        badge.widget_type = "badge".to_string();
        assert!(matches!(press_down(&badge), MouseEventOutcome::Ignore));
        assert!(!press_held());
    }

    #[test]
    fn pressing_keeps_click_on_mouse_down() {
        reset_press_state();
        let node = test_button_node(HashMap::from([(
            "on-click".to_string(),
            Value::Symbol("go".to_string()),
        )]));
        let MouseEventOutcome::Dispatch(event) = press_down(&node) else {
            panic!("down still dispatches the click");
        };
        assert!(matches!(event, WidgetEvent::Activate(_)));
        assert!(press_held());
        let up = ButtonWidget.mouse_event(
            &node,
            MouseEventKind::Up(MouseButton::Left),
            1.0,
            1.0,
            None,
            None,
            KeyModifiers::empty(),
            1.0,
            1.0,
        );
        assert!(matches!(up, MouseEventOutcome::Ignore), "mouse-up never clicks");
    }

    #[test]
    fn pressed_fill_differs_from_normal_for_every_variant() {
        for variant in ["primary", "secondary", "ghost", "danger"] {
            reset_press_state();
            let node = test_button_node(HashMap::from([(
                "variant".to_string(),
                Value::Keyword(variant.to_string()),
            )]));
            let normal = surface_fill(&node, 0.0);
            press_down(&node);
            let pressed = surface_fill(&node, 0.0);
            assert_ne!(normal, pressed, "{variant} must show a pressed fill");
            let base = Color::rgba(normal[0], normal[1], normal[2], normal[3]);
            let pressed = Color::rgba(pressed[0], pressed[1], pressed[2], pressed[3]);
            if matches!(variant, "primary" | "danger") {
                assert!(pressed.luma() < base.luma(), "{variant} darkens when pressed");
            }
        }
    }

    #[test]
    fn transparent_button_gains_a_visible_pressed_fill() {
        reset_press_state();
        let node = test_button_node(HashMap::from([(
            "background-color".to_string(),
            color_value(0.0, 0.0, 0.0, 0.0),
        )]));
        let viewport = test_viewport();
        assert!(
            !ButtonWidget
                .build_primitives("button", &node, viewport)
                .iter()
                .any(|p| matches!(p, GpuPrimitive::WidgetInstance { widget_type, .. } if widget_type == "button")),
            "an idle transparent button draws no bezel"
        );
        press_down(&node);
        assert!(surface_fill(&node, 0.0)[3] > 0.0);
    }

    #[test]
    fn pressed_bezel_shrinks_slightly_and_stays_centered() {
        let rect = Rect { row: 2.0, col: 4.0, width: 20.0, height: 3.0 };
        let pressed = pressed_rect(rect, 1.0);
        assert!((pressed.width / rect.width - (1.0 - PRESSED_SCALE_INSET)).abs() < 1e-5);
        assert!((pressed.col + pressed.width * 0.5 - (rect.col + rect.width * 0.5)).abs() < 1e-5);
        assert!((pressed.row + pressed.height * 0.5 - (rect.row + rect.height * 0.5)).abs() < 1e-5);
        assert_eq!(pressed_rect(rect, 0.0), rect);
    }

    #[test]
    fn only_a_releasing_button_requests_animation_frames() {
        reset_press_state();
        let mut node = test_button_node(HashMap::new());
        crate::widget_render::cache_layout_animation_hints(&mut node);
        assert!(!ButtonWidget.wants_animation_frames(&node));
        assert!(!crate::widget_render::layout_wants_animation_frames(&node), "idle");

        let now = crate::widget_render::sdf_widget::current_sdf_time_fallback_seconds();
        begin_press(&node, now);
        assert!(!crate::widget_render::layout_wants_animation_frames(&node), "held");

        end_press(now);
        assert!(crate::widget_render::layout_wants_animation_frames(&node), "releasing");
        assert_eq!(
            crate::widget_render::active_animation_widget_ids(&node),
            vec![node.widget_id]
        );
    }

    #[test]
    fn primitive_cache_key_tracks_the_release_fade() {
        reset_press_state();
        let node = test_button_node(HashMap::new());
        begin_press(&node, 1.0);
        end_press(1.0);
        let at = |t: f32| {
            let viewport = super::super::WidgetViewport { time_seconds: t, ..test_viewport() };
            super::super::widget_primitives_for_node(&node, viewport)
                .into_iter()
                .find_map(|primitive| match primitive {
                    GpuPrimitive::WidgetInstance { instance, .. } => Some(instance.color_a),
                    _ => None,
                })
                .expect("surface")
        };
        let mid = at(1.0 + RELEASE_SECONDS * 0.5);
        let start = at(1.0);
        assert_ne!(start, mid, "a cached frame must not be reused mid-fade");
    }
}
