use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use super::{
    CellBuffer, Constraints, LayoutNode, MeasureCtx, GpuPrimitive, Rect, Size, WidgetViewport,
};
use crate::parser::Expression;
use crate::vm::Value;

/// A dynamically-defined SDF widget registered via `defwidget`.
#[derive(Clone)]
pub struct SdfWidgetDef {
    pub name: String,
    pub shader_source: String,
    pub sdf_expr: Expression, // macro-expanded SDF expression for CPU hit testing
    /// One float uniform per entry, in slot order: scalar states (`seed`),
    /// then instance fields (`step.active`; an `:rgb` field is three,
    /// `track.color|r` `|g` `|b`, see [`crate::lang::sdf_codegen::rgb_uniform_name`]).
    pub state_uniforms: Vec<String>,
    /// The `:state` names and the plan over them (kind-bindings spec §7.3).
    pub state: SdfWidgetState,
    pub region_count: usize,
    pub width: f32,
    pub height: f32,
    pub paint_margin: f32,
    pub animates: bool,
    /// Its array states (`(name :floats n)`), fed per instance from the prop
    /// of that name ([`super::sdf_arrays`]). With any, `state_uniforms` ends
    /// with [`crate::lang::sdf_codegen::sdf_array_uniforms`].
    pub arrays: Vec<crate::lang::sdf_codegen::MeshArrayState>,
}

/// Where an instance field uniform finds its instance.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SdfFieldSource {
    /// The widget prop named like the `:state` name (`:step s`).
    Prop(String),
    /// The one instance of a singleton kind (its kind id): `transport.playing`
    /// reads in any shader without being passed in.
    Singleton(String),
}

/// One field of a kind a `defwidget` shader reads (`step.active`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SdfInstanceField {
    pub source: SdfFieldSource,
    /// The field's kind id (`eseq.kinds:step`).
    pub kind: String,
    pub field: String,
    /// The uniform the shader reads: `step.active`, or the `float3` base of
    /// an `:rgb` field's three uniforms.
    pub uniform: String,
    pub rgb: bool,
    /// The `shader-state-*` prop of each float uniform, in slot order: one,
    /// or r, g and b for `:rgb`.
    pub prop_names: Vec<String>,
}

impl SdfInstanceField {
    pub fn new(
        source: SdfFieldSource,
        kind: String,
        field: String,
        uniform: String,
        rgb: bool,
    ) -> Self {
        let mut field = Self {
            source,
            kind,
            field,
            uniform,
            rgb,
            prop_names: Vec::new(),
        };
        field.prop_names = field
            .uniform_names()
            .iter()
            .map(|name| shader_state_prop_name(name))
            .collect();
        field
    }

    /// Floats the field takes: 3 for `:rgb`, else 1.
    pub fn float_count(&self) -> usize {
        if self.rgb { 3 } else { 1 }
    }

    /// Its float uniform names: `step.active`, or `track.color|r` `|g` `|b`.
    pub fn uniform_names(&self) -> Vec<String> {
        if self.rgb {
            crate::lang::sdf_codegen::RGB_UNIFORM_COMPONENTS
                .map(|component| {
                    crate::lang::sdf_codegen::rgb_uniform_name(&self.uniform, component)
                })
                .to_vec()
        } else {
            vec![self.uniform.clone()]
        }
    }
}

/// A `defwidget`'s state (kind-bindings spec §7.3).
#[derive(Clone, Debug, Default)]
pub struct SdfWidgetState {
    /// The declared `:state` names (a material's prop names).
    pub names: Vec<String>,
    /// Its scalar states (the only props that accept a binding ref) and the
    /// instance fields the shader reads, whose `shader-state-*` props the
    /// constructor fills with bindings to the fields' slots.
    pub plan: crate::vm::SdfStatePlan,
    /// [`crate::vm::VM::instance_kind_schema_generation`] when planned:
    /// construction re-checks the plan after a kind hot reload.
    pub kind_generation: std::cell::Cell<u64>,
    /// `shader-state-<uniform>` for each of `state_uniforms`, filled at
    /// registration so per-frame packing formats nothing.
    pub prop_names: Vec<String>,
}

pub const MAX_SDF_STATE_UNIFORMS: usize = 16;
pub const SHADER_TYPE_PROP: &str = "__shader_type";

static SDF_WIDGET_REGISTRY_GENERATION: AtomicU64 = AtomicU64::new(1);

pub fn shader_state_prop_name(name: &str) -> String {
    format!("shader-state-{}", name)
}

/// Per-widget hit state tracked between frames.
#[derive(Clone, PartialEq)]
pub struct SdfHitState {
    pub hit_region: i32, // -1 = none
    pub hit_pressed: bool,
}

impl Default for SdfHitState {
    fn default() -> Self {
        Self {
            hit_region: -1,
            hit_pressed: false,
        }
    }
}

thread_local! {
    static SDF_WIDGETS: RefCell<HashMap<String, Rc<SdfWidgetDef>>> = RefCell::new(HashMap::new());
    /// Hit state keyed by widget_id (from LayoutNode).
    static SDF_HIT_STATES: RefCell<HashMap<u64, SdfHitState>> = RefCell::new(HashMap::new());
    static SDF_VISUAL_SCALE_ANIMS: RefCell<HashMap<u64, VisualScaleAnim>> = RefCell::new(HashMap::new());
    static SDF_TIME_ORIGIN: Instant = Instant::now();
    static SDF_TIME_SECONDS: RefCell<f32> = const { RefCell::new(0.0) };
    /// When `SDF_TIME_SECONDS` was last set, so the fallback clock
    /// continues it between frames.
    static SDF_TIME_SET_AT: RefCell<Option<Instant>> = const { RefCell::new(None) };
    static SDF_LAST_PRESENTED_TIME_SECONDS: RefCell<Option<f32>> = const { RefCell::new(None) };
    static SDF_VISUAL_ANIMATION_UNTIL_SECONDS: RefCell<f32> = const { RefCell::new(0.0) };
}

pub fn set_sdf_hit_state(widget_id: u64, state: SdfHitState) {
    let changed = SDF_HIT_STATES.with(|states| {
        let mut states = states.borrow_mut();
        if states.get(&widget_id) == Some(&state) { return false; }
        states.insert(widget_id, state);
        true
    });
    if changed { super::bump_widget_state_revision(widget_id); }
}

pub fn get_sdf_hit_state(widget_id: u64) -> SdfHitState {
    SDF_HIT_STATES.with(|s| s.borrow().get(&widget_id).cloned().unwrap_or_default())
}

pub fn clear_sdf_hit_states_except(keep_widget_id: Option<u64>) -> bool {
    let changed = SDF_HIT_STATES.with(|states| {
        let mut states = states.borrow_mut();
        let mut changed = false;
        for (widget_id, state) in states.iter_mut() {
            if Some(*widget_id) == keep_widget_id {
                continue;
            }
            if state.hit_region != -1 || state.hit_pressed {
                *state = SdfHitState::default();
                super::bump_widget_state_revision(*widget_id);
                changed = true;
            }
        }
        changed
    });
    changed
}

pub fn set_sdf_time_seconds(time_seconds: f32) {
    SDF_TIME_SECONDS.with(|slot| {
        *slot.borrow_mut() = time_seconds.max(0.0);
    });
    SDF_TIME_SET_AT.with(|slot| *slot.borrow_mut() = Some(Instant::now()));
}

/// Shader `itime` as of this instant, between frames too. An action stamps
/// this as an animation's start, and a shader compares `itime` against it.
pub fn sdf_animation_clock_now() -> f32 {
    current_sdf_time_fallback_seconds()
}

/// Keep frames coming until shader `itime` reaches `until_seconds`, so a
/// one-shot animation runs to its end and then lets the loop idle again.
pub fn request_sdf_animation_until(until_seconds: f32) {
    SDF_VISUAL_ANIMATION_UNTIL_SECONDS.with(|deadline| {
        let mut deadline = deadline.borrow_mut();
        *deadline = (*deadline).max(until_seconds);
    });
}

pub fn current_sdf_time_seconds() -> f32 {
    SDF_TIME_SECONDS.with(|slot| *slot.borrow())
}

/// SDF time outside a render (input hit testing, between frames): the last
/// set time advanced by the wall time since, so it continues the renderer's
/// `itime` clock rather than starting one of its own.
pub fn current_sdf_time_fallback_seconds() -> f32 {
    match SDF_TIME_SET_AT.with(|slot| *slot.borrow()) {
        Some(set_at) => current_sdf_time_seconds() + set_at.elapsed().as_secs_f32(),
        None => SDF_TIME_ORIGIN.with(|origin| origin.elapsed().as_secs_f32()),
    }
}

pub fn note_sdf_frame_presented(time_seconds: f32) {
    SDF_LAST_PRESENTED_TIME_SECONDS.with(|slot| {
        *slot.borrow_mut() = Some(time_seconds.max(0.0));
    });
}

pub fn sdf_visual_animations_active(time_seconds: f32) -> bool {
    let deadline_active =
        SDF_VISUAL_ANIMATION_UNTIL_SECONDS.with(|deadline| time_seconds < *deadline.borrow());
    if deadline_active {
        return true;
    }
    SDF_VISUAL_SCALE_ANIMS.with(|anims| {
        anims.borrow().values().any(|anim| {
            anim.duration > 0.0
                && (time_seconds - anim.start_time) < anim.duration
                && (anim.start_scale - anim.target_scale).abs() > 0.0001
        })
    })
}

pub fn sdf_visual_animation_debug_status(time_seconds: f32) -> Option<(usize, usize, f32)> {
    let deadline_remaining =
        SDF_VISUAL_ANIMATION_UNTIL_SECONDS.with(|deadline| *deadline.borrow() - time_seconds);
    SDF_VISUAL_SCALE_ANIMS.with(|anims| {
        let anims = anims.borrow();
        let mut total = 0;
        let mut active = 0;
        let mut max_remaining = deadline_remaining;
        for anim in anims.values() {
            if anim.duration <= 0.0 || (anim.start_scale - anim.target_scale).abs() <= 0.0001 {
                continue;
            }
            total += 1;
            let remaining = anim.start_time + anim.duration - time_seconds;
            max_remaining = max_remaining.max(remaining);
            if remaining > 0.0 {
                active += 1;
            }
        }
        if total > 0 || deadline_remaining > 0.0 {
            Some((total, active, max_remaining))
        } else {
            None
        }
    })
}

fn last_sdf_frame_presented_seconds() -> Option<f32> {
    SDF_LAST_PRESENTED_TIME_SECONDS.with(|slot| *slot.borrow())
}

#[derive(Clone, Copy)]
struct VisualScaleAnim {
    start_scale: f32,
    target_scale: f32,
    start_time: f32,
    duration: f32,
    ease: f32,
}

impl Default for VisualScaleAnim {
    fn default() -> Self {
        Self {
            start_scale: 1.0,
            target_scale: 1.0,
            start_time: 0.0,
            duration: 0.0,
            ease: 1.0,
        }
    }
}

fn ease_value(ease: f32, t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    if (ease - 2.0).abs() < 0.5 {
        return t * t * (3.0 - 2.0 * t);
    }
    if (ease - 3.0).abs() < 0.5 {
        return t;
    }
    let inv = 1.0 - t.clamp(0.0, 1.0);
    1.0 - inv * inv * inv
}

fn visual_scale_at(anim: VisualScaleAnim, now: f32) -> f32 {
    if anim.duration <= 0.0 {
        return anim.target_scale;
    }
    let t = ((now - anim.start_time) / anim.duration).clamp(0.0, 1.0);
    anim.start_scale + (anim.target_scale - anim.start_scale) * ease_value(anim.ease, t)
}

fn map_number(map: &HashMap<String, Rc<RefCell<Value>>>, key: &str) -> Option<f32> {
    match map.get(key).map(|value| value.borrow().clone()) {
        Some(Value::Number(n)) => Some(n as f32),
        Some(Value::Bool(true)) => Some(1.0),
        Some(Value::Bool(false)) => Some(0.0),
        _ => None,
    }
}

fn map_ease(map: &HashMap<String, Rc<RefCell<Value>>>, key: &str) -> f32 {
    match map.get(key).map(|value| value.borrow().clone()) {
        Some(Value::Keyword(name)) | Some(Value::Symbol(name)) | Some(Value::String(name)) => {
            match name.as_str() {
                "smoothstep" | "ease-in-out" | "in-out" => 2.0,
                "linear" => 3.0,
                _ => 1.0,
            }
        }
        _ => 1.0,
    }
}

fn style_state_map<'a>(
    style: &'a HashMap<String, Rc<RefCell<Value>>>,
    state: &str,
) -> Option<std::cell::Ref<'a, HashMap<String, Rc<RefCell<Value>>>>> {
    let value = style.get(state)?.borrow();
    if !matches!(&*value, Value::Map(_)) {
        return None;
    }
    Some(std::cell::Ref::map(value, |value| match value {
        Value::Map(map) => map,
        _ => unreachable!(),
    }))
}

fn visual_style_target_scale(props: &HashMap<String, Value>, hit: &SdfHitState) -> (f32, f32, f32) {
    let Some(Value::Map(style)) = props.get("style") else {
        return (1.0, 0.0, 1.0);
    };

    let active_state = if hit.hit_pressed && hit.hit_region >= 0 {
        "pressed"
    } else if hit.hit_region >= 0 {
        "hover"
    } else {
        ""
    };

    if active_state.is_empty() {
        return (1.0, 0.0, 1.0);
    }

    let Some(state_style) = style_state_map(style, active_state) else {
        return (1.0, 0.0, 1.0);
    };
    let scale = map_number(&state_style, "scale").unwrap_or(1.0);
    let (duration, ease) = match state_style
        .get("transition")
        .map(|value| value.borrow().clone())
    {
        Some(Value::Map(transition)) => (
            map_number(&transition, "scale").unwrap_or(0.0),
            map_ease(&transition, "ease"),
        ),
        _ => (0.0, 1.0),
    };
    (scale.max(0.01), duration.max(0.0), ease)
}

fn visual_style_target_brightness(props: &HashMap<String, Value>, hit: &SdfHitState) -> f32 {
    let Some(Value::Map(style)) = props.get("style") else {
        return 1.0;
    };

    let active_state = if hit.hit_pressed && hit.hit_region >= 0 {
        "pressed"
    } else if hit.hit_region >= 0 {
        "hover"
    } else {
        ""
    };

    if active_state.is_empty() {
        return 1.0;
    }

    let Some(state_style) = style_state_map(style, active_state) else {
        return 1.0;
    };
    map_number(&state_style, "brightness")
        .unwrap_or(1.0)
        .max(0.0)
}

fn visual_scale_anim_uniforms(
    widget_id: u64,
    props: &HashMap<String, Value>,
    hit: &SdfHitState,
    now: f32,
) -> ([f32; 4], f32) {
    let (target_scale, duration, ease) = visual_style_target_scale(props, hit);
    SDF_VISUAL_SCALE_ANIMS.with(|anims| {
        let mut anims = anims.borrow_mut();
        let anim = anims.entry(widget_id).or_default();
        if (anim.target_scale - target_scale).abs() > 0.0001 {
            let last_visible_time = last_sdf_frame_presented_seconds().unwrap_or(now);
            let current = visual_scale_at(*anim, last_visible_time);
            let start_scale = if duration <= 0.0 {
                target_scale
            } else {
                current
            };
            *anim = VisualScaleAnim {
                start_scale,
                target_scale,
                start_time: now,
                duration,
                ease,
            };
            request_sdf_animation_until(now + duration);
        }
        (
            [
                anim.start_scale,
                anim.target_scale,
                anim.start_time,
                -anim.duration.max(0.0001),
            ],
            anim.ease,
        )
    })
}

/// Resolve a state prop value by name — tries direct name, then its
/// `shader-state-*` prop (`prop_name`, precomputed at registration).
fn resolve_state_prop(props: &HashMap<String, Value>, name: &str, prop_name: &str) -> Option<f64> {
    let val = props.get(name).or_else(|| props.get(prop_name));
    match val {
        Some(Value::Number(n)) => Some(*n),
        Some(Value::Bool(true)) => Some(1.0),
        Some(Value::Bool(false)) => Some(0.0),
        Some(Value::ReactiveRef { slot, .. }) => Some(crate::reactive::read_float_slot(slot)),
        _ => None,
    }
}

fn hit_test_uniform_vars(
    props: &HashMap<String, Value>,
    def: &SdfWidgetDef,
) -> HashMap<String, f64> {
    let mut vars = HashMap::new();
    let itime = current_sdf_time_seconds();
    vars.insert(
        "itime".to_string(),
        if itime > 0.0 {
            itime as f64
        } else {
            current_sdf_time_fallback_seconds() as f64
        },
    );
    for (state_name, prop_name) in def.state_uniforms.iter().zip(&def.state.prop_names) {
        if let Some(value) = resolve_state_prop(props, state_name, prop_name) {
            vars.insert(state_name.clone(), value);
        }
    }
    vars
}

/// Perform hit testing on an SDF widget at widget-local layout coordinates.
pub fn sdf_widget_hit_test(
    node: &LayoutNode,
    local_col: f32,
    local_row: f32,
    pixel_aspect: f32,
) -> i32 {
    sdf_widget_hit_region(node, local_col, local_row, pixel_aspect).0
}

fn sdf_widget_hit_region(
    node: &LayoutNode, local_col: f32, local_row: f32, pixel_aspect: f32,
) -> (i32, Option<String>) {
    let def = match sdf_widget_def(&node.widget_type) {
        Some(d) => d,
        None => return (-1, None),
    };
    let (x, y) = crate::lang::sdf_hit::layout_to_sdf_coords(
        local_col,
        local_row,
        node.rect.width,
        node.rect.height,
        pixel_aspect,
    );
    let mut vars = hit_test_uniform_vars(&node.props, &def);
    let aspect = pixel_aspect as f64;
    vars.insert("aspect".to_string(), aspect);
    vars.insert("width".to_string(), aspect.max(1.0));
    vars.insert("height".to_string(), (1.0 / aspect.max(0.0001)).max(1.0));
    crate::lang::sdf_hit::sdf_hit_region_with_vars(&def.sdf_expr, x, y, &vars)
}

/// Resolve the handle once, at pointer-down. The editor owns its lifetime.
pub fn sdf_begin_gesture(node: &LayoutNode, col: f32, row: f32, cell_w: f32, cell_h: f32) -> Value {
    let aspect = node.rect.width * cell_w / (node.rect.height * cell_h).max(0.0001);
    let row = super::scroll::event_content_row(row);
    let (index, name) = sdf_widget_hit_region(node, col - node.rect.col, row - node.rect.row, aspect);
    name.map(Value::Keyword).unwrap_or(Value::Number(index as f64))
}

/// Carry pixel-correct hit geometry and the captured region to the callback.
pub fn sdf_map_mouse_event(
    node: &LayoutNode,
    mouse_kind: crossterm::event::MouseEventKind,
    local_col: f32,
    local_row: f32,
    gesture: Option<&Value>,
    modifiers: crossterm::event::KeyModifiers,
    cell_w: f32,
    cell_h: f32,
) -> super::MouseEventOutcome {
    use crossterm::event::{MouseButton, MouseEventKind};
    let phase = match mouse_kind {
        MouseEventKind::Down(MouseButton::Left) => "down",
        MouseEventKind::Drag(MouseButton::Left) => "drag",
        MouseEventKind::Up(MouseButton::Left) => "up",
        _ => return super::MouseEventOutcome::Ignore,
    };
    let region = gesture.cloned().unwrap_or_else(||
        sdf_begin_gesture(node, local_col, local_row, cell_w, cell_h));
    let sx = (local_col - node.rect.col) / node.rect.width * 2.0 - 1.0;
    let sy = (super::scroll::event_content_row(local_row) - node.rect.row) / node.rect.height * 2.0 - 1.0;
    let aspect = node.rect.width * cell_w / (node.rect.height * cell_h).max(0.0001);
    super::MouseEventOutcome::Dispatch(super::WidgetEvent::Custom(Value::List(
        vec![Value::Keyword(phase.into()), Value::Number(sx as f64), Value::Number(sy as f64), region,
             Value::Number(aspect as f64), Value::Number(modifiers.bits() as f64)]
            .into_iter().map(|v| Rc::new(RefCell::new(v))).collect(),
    )))
}

/// The single argument of an `:on-pointer` callback: the gesture phase
/// (`:down`, `:drag`, `:up`), the position normalized across the widget
/// (`sx`, `sy` in -1..1, as the three-argument callbacks get it), the same
/// point in the shader's own `x`/`y` coordinates (aspect-corrected, so a
/// shape at `(sdf/translate a b …)` is under the pointer when `x = a`,
/// `y = b`), the widget's pixel aspect, the captured region and the held
/// modifier keys (`:shift`, `:alt`, `:ctrl`, `:cmd`).
fn sdf_pointer_value(
    phase: &Value,
    sx: f64,
    sy: f64,
    region: Value,
    aspect: f64,
    modifiers: crossterm::event::KeyModifiers,
) -> Value {
    use crossterm::event::KeyModifiers;
    let cell = |value: Value| Rc::new(RefCell::new(value));
    let x = sx * aspect.max(1.0);
    let y = sy * (1.0 / aspect.max(0.0001)).max(1.0);
    let held = |key: KeyModifiers| cell(Value::Bool(modifiers.contains(key)));
    Value::Map(HashMap::from([
        ("shift".into(), held(KeyModifiers::SHIFT)),
        ("alt".into(), held(KeyModifiers::ALT)),
        ("ctrl".into(), held(KeyModifiers::CONTROL)),
        ("cmd".into(), held(KeyModifiers::SUPER)),
        ("phase".into(), cell(phase.clone())),
        ("sx".into(), cell(Value::Number(sx))),
        ("sy".into(), cell(Value::Number(sy))),
        ("x".into(), cell(Value::Number(x))),
        ("y".into(), cell(Value::Number(y))),
        ("aspect".into(), cell(Value::Number(aspect))),
        ("region".into(), cell(region)),
    ]))
}

/// The `:on-pointer` call for a modifier key pressed or released while this
/// widget's pointer gesture is in progress: `{:phase :modifiers :shift …
/// :region …}`, the new modifier state and the captured region, with no
/// position (the pointer has not moved). `None` when the widget takes no
/// `:on-pointer`.
pub fn sdf_modifiers_event(
    node: &LayoutNode,
    gesture: Option<&Value>,
    modifiers: crossterm::event::KeyModifiers,
) -> Option<super::EventOutput> {
    use crossterm::event::KeyModifiers;
    sdf_widget_def(&node.widget_type)?;
    let callback = sdf_callback(node, "on-pointer")?;
    let cell = |value: Value| Rc::new(RefCell::new(value));
    let held = |key: KeyModifiers| cell(Value::Bool(modifiers.contains(key)));
    let region = gesture.cloned().unwrap_or(Value::Number(-1.0));
    Some(super::EventOutput {
        callback,
        args: vec![Value::Map(HashMap::from([
            ("phase".into(), cell(Value::Keyword("modifiers".into()))),
            ("shift".into(), held(KeyModifiers::SHIFT)),
            ("alt".into(), held(KeyModifiers::ALT)),
            ("ctrl".into(), held(KeyModifiers::CONTROL)),
            ("cmd".into(), held(KeyModifiers::SUPER)),
            ("region".into(), cell(region)),
        ]))],
    })
}

/// A callback prop that is set (not nil or false).
fn sdf_callback(node: &LayoutNode, name: &str) -> Option<Value> {
    node.props.get(name).filter(|cb| !matches!(cb, Value::Nil | Value::Bool(false))).cloned()
}

/// Dispatch SDF widget pointer events to Lisp callbacks (:on-click, :on-drag, :on-mouse-up).
/// Coordinates are normalized to [-1,1] matching the shader's coordinate space.
pub fn sdf_handle_event(
    node: &LayoutNode,
    event: &super::WidgetEvent,
) -> Option<super::EventOutput> {
    sdf_widget_def(&node.widget_type)?;

    if let super::WidgetEvent::Custom(Value::List(values)) = event {
        let phase = values.first()?.borrow();
        if super::mesh_widget::mesh_widget_def(&node.widget_type).is_some()
            && let (Value::Keyword(phase), Some(sx), Some(sy)) = (&*phase, values.get(1), values.get(2))
            && let (Value::Number(sx), Value::Number(sy)) = (&*sx.borrow(), &*sy.borrow())
            && super::mesh_widget::mesh_orbit_pointer(node.widget_id, phase, *sx as f32, *sy as f32)
        {
            super::bump_widget_state_revision(node.widget_id);
        }
        let names: &[&str] = match &*phase {
            Value::Keyword(s) if s == "down" => &["on-mouse-down", "on-click"],
            Value::Keyword(s) if s == "drag" => &["on-drag"],
            Value::Keyword(s) if s == "up" => &["on-mouse-up"],
            _ => return None,
        };
        let number = |index: usize| match values.get(index).map(|v| v.borrow().clone()) {
            Some(Value::Number(n)) => n,
            _ => 0.0,
        };
        // `:on-pointer` takes every phase as one dict and wins over the
        // per-phase callbacks.
        if let Some(callback) = sdf_callback(node, "on-pointer") {
            let region = values.get(3).map(|v| v.borrow().clone()).unwrap_or(Value::Number(-1.0));
            let aspect = if values.len() > 4 { number(4) } else { 1.0 };
            let modifiers = crossterm::event::KeyModifiers::from_bits_truncate(number(5) as u8);
            return Some(super::EventOutput {
                callback,
                args: vec![sdf_pointer_value(&phase, number(1), number(2), region, aspect, modifiers)],
            });
        }
        let callback = names.iter().find_map(|name| node.props.get(*name))?.clone();
        if matches!(callback, Value::Nil | Value::Bool(false)) { return None; }
        // (sx sy region): the aspect riding along is for `:on-pointer` only.
        return Some(super::EventOutput {
            callback,
            args: values.iter().skip(1).take(3).map(|v| v.borrow().clone()).collect(),
        });
    }

    let (local_col, local_row, prop_names, phase): (f32, f32, &[&str], &str) = match event {
        super::WidgetEvent::PointerDown(pe) => {
            (pe.local_col, pe.local_row, &["on-mouse-down", "on-click"], "down")
        }
        super::WidgetEvent::PointerDrag(pe) => (pe.local_col, pe.local_row, &["on-drag"], "drag"),
        super::WidgetEvent::PointerUp(pe) => (pe.local_col, pe.local_row, &["on-mouse-up"], "up"),
        _ => return None,
    };

    let pointer = sdf_callback(node, "on-pointer");
    let callback = match &pointer {
        Some(callback) => callback.clone(),
        None => prop_names.iter().find_map(|name| sdf_callback(node, name))?,
    };

    let wc = local_col - node.rect.col;
    let wr = super::scroll::event_content_row(local_row) - node.rect.row;
    let sx = (wc / node.rect.width * 2.0 - 1.0) as f64;
    let sy = (wr / node.rect.height * 2.0 - 1.0) as f64;
    let pixel_aspect = if node.rect.height > 0.0 {
        node.rect.width / node.rect.height
    } else {
        1.0
    };
    let region = sdf_widget_hit_test(node, wc, wr, pixel_aspect);
    if pointer.is_some() {
        let phase = Value::Keyword(phase.into());
        return Some(super::EventOutput {
            callback,
            args: vec![sdf_pointer_value(
                &phase, sx, sy, Value::Number(region as f64), pixel_aspect as f64,
                crossterm::event::KeyModifiers::NONE,
            )],
        });
    }

    Some(super::EventOutput {
        callback,
        args: vec![
            Value::Number(sx),
            Value::Number(sy),
            Value::Number(region as f64),
        ],
    })
}

pub fn register_sdf_widget(mut def: SdfWidgetDef) {
    def.state.prop_names = def
        .state_uniforms
        .iter()
        .map(|name| shader_state_prop_name(name))
        .collect();
    let name = def.name.clone();
    SDF_WIDGETS.with(|w| w.borrow_mut().insert(name, Rc::new(def)));
    SDF_WIDGET_REGISTRY_GENERATION.fetch_add(1, Ordering::Relaxed);
}

/// Register a compiled shader for use as a built-in widget's visual override.
/// Unlike full SdfWidgetDef, this doesn't need width/height since the built-in
/// widget handles layout and hit testing; sdf_expr is kept only so the shader
/// can be re-emitted when the theme changes.
pub fn register_inline_shader(
    name: String,
    shader_source: String,
    sdf_expr: Expression,
    state_uniforms: Vec<String>,
    state: SdfWidgetState,
    paint_margin: f32,
) {
    register_sdf_widget(SdfWidgetDef {
        name,
        shader_source,
        sdf_expr,
        state_uniforms,
        state,
        region_count: 0,
        width: 1.0,
        height: 1.0,
        paint_margin,
        animates: false, arrays: Vec::new(),
    });
}

/// Resolve every keyword in `def`'s shader expression as a theme color, the
/// way the shader codegen bakes them. Called inside
/// [`crate::theme::record_slot_reads`], this reports the theme slots the
/// shader paints with; keywords that are not colors (`:light`, `:color`)
/// resolve to nothing and are not recorded.
pub fn resolve_theme_keywords(def: &SdfWidgetDef) {
    let mut stack = vec![&def.sdf_expr];
    while let Some(expr) = stack.pop() {
        match expr {
            Expression::Keyword(name) => {
                let _ = crate::theme::named_color(name);
            }
            Expression::List(items) | Expression::QuoteList(items) => stack.extend(items.iter()),
            Expression::Quasiquote(inner)
            | Expression::Unquote(inner)
            | Expression::UnquoteSplicing(inner) => stack.push(inner),
            _ => {}
        }
    }
}

/// Whether `name` is the face a built-in control paints with
/// (content/ui/widgets.lisp), never a box background.
pub fn is_builtin_face(name: &str) -> bool {
    BUILTIN_FACES.contains(&name)
}

/// Whether a package or the theme paints theme slot `slot` with a defined
/// widget, as a box background or a shader reading the slot would.
pub fn slot_paints_with_widget(slot: &str) -> bool {
    crate::theme::named_widget(slot).is_some_and(|widget| sdf_widget_def(&widget).is_some())
}

/// The defined widget that paints theme slot `slot` for a node with
/// `props`: what its containers' `:faces` give the slot, else a package's
/// or the theme's widget for it.
pub fn slot_widget(props: &HashMap<String, Value>, slot: &str) -> Option<String> {
    inherited_face(props, slot)
        .or_else(|| crate::theme::named_widget(slot))
        .filter(|widget| sdf_widget_def(widget).is_some())
}

/// `primitive` drawn as its widget's background (behind its text).
pub fn as_background(mut primitive: GpuPrimitive) -> GpuPrimitive {
    if let GpuPrimitive::WidgetInstance { is_background, .. } = &mut primitive {
        *is_background = true;
    }
    primitive
}

pub fn sdf_widget_def(name: &str) -> Option<Rc<SdfWidgetDef>> {
    SDF_WIDGETS.with(|w| w.borrow().get(name).cloned())
}

pub fn sdf_widget_defs() -> Vec<Rc<SdfWidgetDef>> {
    SDF_WIDGETS.with(|w| w.borrow().values().cloned().collect())
}

pub fn sdf_widget_registry_generation() -> u64 {
    SDF_WIDGET_REGISTRY_GENERATION.load(Ordering::Relaxed)
}

/// Instance dimensions override the intrinsic size declared by defwidget.
pub fn sdf_widget_measure(
    widget_type: &str,
    node: &Value,
    _children: &[&Value],
    _constraints: Constraints,
    _ctx: &MeasureCtx<'_>,
) -> Option<Size> {
    let def = sdf_widget_def(widget_type)?;
    Some(Size {
        width: crate::layout::get_prop_num(node, "width").map(|v| v as f32).unwrap_or(def.width).max(0.0),
        height: crate::layout::get_prop_num(node, "height").map(|v| v as f32).unwrap_or(def.height).max(0.0),
    })
}

/// TUI rendering for SDF widgets — placeholder.
pub fn sdf_widget_tui_render(
    _widget_type: &str,
    _props: &HashMap<String, Value>,
    _rect: Rect,
    _buf: &mut CellBuffer,
) {
    // Future: Milestone 6 TUI fallback rendering
}

/// A control's own face (`:face "widget"`).
pub const FACE_PROP: &str = "face";
/// A container's faces for the controls under it (`:faces (dict :knob-face "widget")`).
pub const FACES_PROP: &str = "faces";
/// The faces a control's containers give it, filled in at layout: the id of
/// a face map ([`faces_with`]), so it copies and compares as a number.
pub const INHERITED_FACES_PROP: &str = "__inherited-faces";

/// The built-in faces a package can replace (content/ui/widgets.lisp).
pub const BUILTIN_FACES: [&str; 7] = [
    super::knob::KNOB_FACE_WIDGET,
    super::knob_number::KNOB_NUMBER_FACE_WIDGET,
    super::button::BEZEL_FACE_WIDGET,
    super::button::BEZEL_TAB_FACE_WIDGET,
    super::dropdown::DROPDOWN_FACE_WIDGET,
    super::dropdown::DROPDOWN_BADGE_FACE_WIDGET,
    super::dropdown::DROPDOWN_CHEVRON_FACE_WIDGET,
];

thread_local! {
    /// Every face map `:faces` has built (face -> widget), each once: a
    /// handful per session.
    static FACE_MAPS: RefCell<Vec<std::collections::BTreeMap<String, String>>> =
        const { RefCell::new(Vec::new()) };
}

/// The face map `inherited` (an id from this function) with the `:faces`
/// `own` over it, as an id; None when `own` is not a map.
pub fn faces_with(inherited: Option<&Value>, own: &Value) -> Option<Value> {
    let Value::Map(own) = own else {
        return None;
    };
    FACE_MAPS.with(|maps| {
        let mut maps = maps.borrow_mut();
        let mut faces = face_map_id(inherited)
            .and_then(|id| maps.get(id).cloned())
            .unwrap_or_default();
        faces.extend(own.iter().filter_map(|(face, widget)| {
            Some((face.clone(), super::live_audio::keyword_or_string(&widget.borrow())?))
        }));
        let id = maps.iter().position(|map| *map == faces).unwrap_or_else(|| {
            maps.push(faces);
            maps.len() - 1
        });
        Some(Value::Number(id as f64))
    })
}

fn face_map_id(faces: Option<&Value>) -> Option<usize> {
    match faces {
        Some(Value::Number(id)) => Some(*id as usize),
        _ => None,
    }
}

/// What the `:faces` of a node's containers give `name`: a built-in face
/// or a theme slot (`mixer-control-bg`), so a container can repaint a slot
/// only inside itself.
pub fn inherited_face(props: &HashMap<String, Value>, name: &str) -> Option<String> {
    let id = face_map_id(props.get(INHERITED_FACES_PROP))?;
    FACE_MAPS.with(|maps| maps.borrow().get(id)?.get(name).cloned())
}

/// Faces that paint one part of a control whose own `:face` replaces
/// another (a dropdown's trigger), so that `:face` does not reach them.
const PART_FACES: [&str; 2] = [
    super::dropdown::DROPDOWN_BADGE_FACE_WIDGET,
    super::dropdown::DROPDOWN_CHEVRON_FACE_WIDGET,
];

/// A uniform's 1 for `on`, 0 otherwise.
pub fn flag(on: bool) -> f32 {
    if on { 1.0 } else { 0.0 }
}

/// The widget a control with built-in face `face` paints with: its own
/// `:face` (for its main face), else what its containers' `:faces` give
/// `face`, else a package's `restyle-face`, else `face` itself.
pub fn chosen_face(face: &'static str, props: &HashMap<String, Value>) -> Cow<'static, str> {
    (!PART_FACES.contains(&face))
        .then(|| super::live_audio::prop_keyword(props, FACE_PROP))
        .flatten()
        .or_else(|| inherited_face(props, face))
        .or_else(|| crate::theme::face_override(face))
        .map_or(Cow::Borrowed(face), Cow::Owned)
}

/// The widget that paints a control with built-in face `face`: the
/// [`chosen_face`] when it is defined, else `face` when that is, else None.
pub fn painted_face(face: &'static str, props: &HashMap<String, Value>) -> Option<Cow<'static, str>> {
    let chosen = chosen_face(face, props);
    if sdf_widget_def(&chosen).is_some() {
        Some(chosen)
    } else {
        sdf_widget_def(face).map(|_| Cow::Borrowed(face))
    }
}

/// A face, cached for one registry generation: its definition and, for the
/// caller's state names, the uniform slot each name fills.
struct FaceEntry {
    /// The built-in face the caller paints, whose state names it passes.
    face: &'static str,
    /// The widget that paints it ([`chosen_face`]).
    widget: String,
    generation: u64,
    def: Option<Rc<SdfWidgetDef>>,
    /// Index into the caller's `names` for each of the face's uniform slots.
    slots: Vec<Option<usize>>,
    /// The caller's `names`, which `slots` indexes (checked in debug).
    names_len: usize,
}

thread_local! {
    static FACES: RefCell<Vec<FaceEntry>> = const { RefCell::new(Vec::new()) };
}

/// The definition of `widget` painting built-in face `face`, and the
/// uniforms `values` fill for it, or None if `widget` is not defined.
fn face_uniforms(
    face: &'static str,
    widget: &str,
    names: &[&str],
    values: &[f32],
) -> Option<(Rc<SdfWidgetDef>, [f32; MAX_SDF_STATE_UNIFORMS])> {
    let generation = sdf_widget_registry_generation();
    FACES.with(|faces| {
        let mut faces = faces.borrow_mut();
        let index = match faces.iter().position(|entry| entry.face == face && entry.widget == widget) {
            Some(index) => index,
            None => {
                faces.push(FaceEntry {
                    face,
                    widget: widget.to_string(),
                    generation: 0,
                    def: None,
                    slots: Vec::new(),
                    names_len: names.len(),
                });
                faces.len() - 1
            }
        };
        let entry = &mut faces[index];
        debug_assert_eq!(entry.names_len, names.len(), "{face} called with other state names");
        if entry.generation != generation {
            entry.generation = generation;
            entry.def = sdf_widget_def(widget);
            entry.slots = entry.def.as_ref().map_or_else(Vec::new, |def| {
                def.state_uniforms
                    .iter()
                    .take(MAX_SDF_STATE_UNIFORMS)
                    .map(|uniform| names.iter().position(|name| name == uniform))
                    .collect()
            });
        }
        let def = entry.def.clone()?;
        let mut uniforms = [0.0; MAX_SDF_STATE_UNIFORMS];
        for (slot, index) in entry.slots.iter().enumerate() {
            if let Some(value) = index.and_then(|i| values.get(i)) {
                uniforms[slot] = *value;
            }
        }
        Some((def, uniforms))
    })
}

/// Paint a built-in control at `rect` with its face: the `defwidget` `face`
/// (content/ui/widgets.lisp), or the one [`painted_face`] picks for it from
/// `props`, or None if neither is defined. The face reads the control's
/// value as `value_t`, `colors` as `input-color` and `second-color`, and
/// `values[i]` as its `:state` `names[i]`; a state it does not declare is
/// dropped, one it declares but is not given reads 0. `names` must be the
/// same for every call with one `face`.
#[allow(clippy::too_many_arguments)]
pub fn face_primitive(
    face: &'static str,
    props: &HashMap<String, Value>,
    names: &[&str],
    values: &[f32],
    rect: Rect,
    viewport: WidgetViewport,
    value_t: f32,
    colors: [[f32; 4]; 2],
) -> Option<GpuPrimitive> {
    let widget = painted_face(face, props)?;
    let (def, uniforms) = face_uniforms(face, &widget, names, values)?;
    let quad = |i: usize| [uniforms[i], uniforms[i + 1], uniforms[i + 2], uniforms[i + 3]];
    let paint_rect = sdf_widget_paint_rect(rect, def.paint_margin);
    let (ndc_min, ndc_max) = super::ndc_bounds(paint_rect, viewport);
    let px_w = rect.width * viewport.cell_w;
    let px_h = rect.height * viewport.cell_h;
    Some(GpuPrimitive::WidgetInstance {
        widget_type: widget.into_owned(),
        instance: super::WidgetInstance {
            ndc_min,
            ndc_max,
            value_t,
            orientation: 0.0,
            itime: viewport.time_seconds,
            uniform_a: quad(0),
            uniform_b: quad(4),
            uniform_c: quad(8),
            uniform_d: quad(12),
            color_a: colors[0],
            color_b: [0.0; 4],
            color_c: sdf_widget_logical_uv_bounds(rect, paint_rect),
            // A negative alpha would read as a hover-scale animation.
            color_d: colors[1].map(|c| c.max(0.0)),
            corner_radius: sdf_design_px(rect, viewport),
            pixel_aspect: if px_h > 0.0 { px_w / px_h } else { 1.0 },
        },
        is_background: false,
    })
}

/// Build the material overlay layer (Layer 2) for a slider with a :material shader.
/// Packs state uniforms and returns the overlay GpuPrimitive.
pub fn build_material_overlay(
    node: &LayoutNode,
    def: &SdfWidgetDef,
    shader_type: &str,
    viewport: WidgetViewport,
    value_t: f32,
) -> GpuPrimitive {
    let paint_rect = sdf_widget_paint_rect(node.rect, def.paint_margin);
    let (ndc_min, ndc_max) = super::ndc_bounds(paint_rect, viewport);
    let logical_uv = sdf_widget_logical_uv_bounds(node.rect, paint_rect);
    let hit = get_sdf_hit_state(node.widget_id);

    let mut uniform_a = [0.0; 4];
    let mut uniform_b = [0.0; 4];
    let mut uniform_c = [0.0; 4];
    let mut uniform_d = [0.0; 4];
    for (idx, prop_name) in def
        .state
        .prop_names
        .iter()
        .take(MAX_SDF_STATE_UNIFORMS)
        .enumerate()
    {
        let val = super::get_f32_prop(&node.props, prop_name, 0.0);
        if idx < 4 {
            uniform_a[idx] = val;
        } else if idx < 8 {
            uniform_b[idx - 4] = val;
        } else if idx < 12 {
            uniform_c[idx - 8] = val;
        } else {
            uniform_d[idx - 12] = val;
        }
    }

    let px_w = node.rect.width * viewport.cell_w;
    let px_h = node.rect.height * viewport.cell_h;
    let pixel_aspect = if px_h > 0.0 { px_w / px_h } else { 1.0 };

    GpuPrimitive::WidgetInstance {
        widget_type: shader_type.to_string(),
        instance: super::WidgetInstance {
            ndc_min,
            ndc_max,
            value_t,
            orientation: 0.0,
            itime: viewport.time_seconds,
            uniform_a,
            uniform_b,
            uniform_c,
            uniform_d,
            color_a: [0.0; 4],
            color_b: [
                hit.hit_region as f32,
                if hit.hit_pressed { 1.0 } else { 0.0 },
                0.0,
                0.0,
            ],
            color_c: logical_uv,
            color_d: [0.0; 4],
            corner_radius: sdf_design_px(node.rect, viewport),
            pixel_aspect,
        },
        is_background: false,
    }
}

pub fn sdf_widget_paint_rect(rect: Rect, paint_margin: f32) -> Rect {
    if paint_margin <= 0.0 {
        return rect;
    }
    Rect {
        row: rect.row - paint_margin,
        col: rect.col - paint_margin,
        width: rect.width + paint_margin * 2.0,
        height: rect.height + paint_margin * 2.0,
    }
}

/// Conservative bounds for every declared hover/press scale and any transition
/// still in flight from a previous style. Used before invoking the painter.
pub(super) fn visual_style_paint_bounds(widget_id: u64, props: &HashMap<String, Value>, rect: Rect) -> Option<Rect> {
    let mut scale = 1.0_f32;
    if let Some(Value::Map(style)) = props.get("style") {
        for state in ["hover", "pressed"] {
            if let Some(style) = style_state_map(style, state) {
                let value = map_number(&style, "scale").unwrap_or(1.0);
                if !value.is_finite() { return None; }
                scale = scale.max(value);
            }
        }
    }
    SDF_VISUAL_SCALE_ANIMS.with(|anims| {
        if let Some(anim) = anims.borrow().get(&widget_id) {
            scale = scale.max(anim.start_scale).max(anim.target_scale);
        }
    });
    Some(Rect { col: rect.col - rect.width * (scale - 1.0) * 0.5,
        row: rect.row - rect.height * (scale - 1.0) * 0.5,
        width: rect.width * scale, height: rect.height * scale })
}

/// The shader's `design-px`: SDF units per design pixel for a widget laid out
/// at `rect`. The SDF space spans 2 units across the widget's shorter side,
/// so a shader sizes chrome in the units a box's `:corner-radius` and
/// `:border-width` use (e.g. to match its box's rounded corners) at any
/// window scale. Carried in the instance's `corner_radius` slot, which SDF
/// widgets do not otherwise read.
pub fn sdf_design_px(rect: Rect, viewport: WidgetViewport) -> f32 {
    let short_px = (rect.width * viewport.cell_w).min(rect.height * viewport.cell_h);
    if short_px > 0.0 { 2.0 * super::ui_design_px(1.0) / short_px } else { 0.0 }
}

pub fn sdf_widget_logical_uv_bounds(logical_rect: Rect, paint_rect: Rect) -> [f32; 4] {
    if paint_rect.width <= 0.0 || paint_rect.height <= 0.0 {
        return [0.0, 0.0, 1.0, 1.0];
    }
    let u0 = ((logical_rect.col - paint_rect.col) / paint_rect.width).clamp(0.0, 1.0);
    let v0 = ((logical_rect.row - paint_rect.row) / paint_rect.height).clamp(0.0, 1.0);
    let u1 = ((logical_rect.col + logical_rect.width - paint_rect.col) / paint_rect.width)
        .clamp(0.0, 1.0);
    let v1 = ((logical_rect.row + logical_rect.height - paint_rect.row) / paint_rect.height)
        .clamp(0.0, 1.0);
    [u0, v0, u1, v1]
}

fn numeric_literal(expr: &Expression) -> Option<f32> {
    match expr {
        Expression::Number(n) => Some(*n as f32),
        _ => None,
    }
}

fn prop_uniform_value(props: &HashMap<String, Value>, name: &str, prop_name: &str) -> f32 {
    resolve_state_prop(props, name, prop_name)
        .or_else(|| resolve_color_component_prop(props, name))
        .unwrap_or(0.0) as f32
}

/// Resolve the shader's `input-color`. SDF widgets may provide a
/// `selected-color` alongside a literal or reactive `selected` prop without
/// consuming three of the fixed state-uniform slots.
fn resolve_sdf_input_color(
    props: &HashMap<String, Value>,
    default: crate::backend::Color,
) -> crate::backend::Color {
    let key =
        if super::get_bool_prop(props, "selected", false) && props.contains_key("selected-color") {
            "selected-color"
        } else {
            "color"
        };
    super::resolve_named_color(props, key, default)
}

fn resolve_color_component_prop(props: &HashMap<String, Value>, name: &str) -> Option<f64> {
    let (base, component) = name
        .strip_suffix("-r")
        .map(|base| (base, 'r'))
        .or_else(|| name.strip_suffix("-g").map(|base| (base, 'g')))
        .or_else(|| name.strip_suffix("-b").map(|base| (base, 'b')))
        .or_else(|| name.strip_suffix("-a").map(|base| (base, 'a')))?;
    let value = props
        .get(base)
        .or_else(|| props.get(&shader_state_prop_name(base)))?;
    let color = crate::theme::parse_color_value(value)?;
    Some(match component {
        'r' => color.r,
        'g' => color.g,
        'b' => color.b,
        'a' => color.a,
        _ => return None,
    } as f64)
}

fn vec2_literal(expr: &Expression) -> Option<(f32, f32)> {
    let Expression::List(items) = expr else {
        return None;
    };
    let [Expression::Symbol(head), x, y] = items.as_slice() else {
        return None;
    };
    if head != "vec2" {
        return None;
    }
    Some((numeric_literal(x)?, numeric_literal(y)?))
}

fn shadow_extent_norm(expr: &Expression) -> Option<f32> {
    let Expression::List(items) = expr else {
        return None;
    };
    let Some(Expression::Symbol(head)) = items.first() else {
        return None;
    };
    if head != "shadow" {
        return None;
    }

    let mut blur = 0.0;
    let mut spread = 0.0;
    let mut offset = (0.0, 0.0);
    let mut saw_blur = false;
    let mut i = 1;
    while i + 1 < items.len() {
        if let Expression::Keyword(key) = &items[i] {
            match key.as_str() {
                "blur" => {
                    blur = numeric_literal(&items[i + 1])?;
                    saw_blur = true;
                }
                "spread" => {
                    spread = numeric_literal(&items[i + 1])?;
                }
                "offset" => {
                    offset = vec2_literal(&items[i + 1])?;
                }
                _ => {}
            }
            i += 2;
        } else {
            i += 1;
        }
    }

    if !saw_blur {
        return None;
    }

    Some(offset.0.abs().max(offset.1.abs()) + blur + spread)
}

fn max_shadow_extent_norm(expr: &Expression) -> f32 {
    match expr {
        Expression::List(items) if !items.is_empty() => {
            let mut max_extent: f32 = 0.0;
            if let Some(Expression::Symbol(head)) = items.first()
                && head == "material"
            {
                let mut i = 1;
                while i + 1 < items.len() {
                    if let Expression::Keyword(key) = &items[i]
                        && key == "shadow"
                        && let Some(extent) = shadow_extent_norm(&items[i + 1])
                    {
                        max_extent = max_extent.max(extent);
                        i += 2;
                        continue;
                    }
                    i += 1;
                }
            }
            for item in items {
                max_extent = max_extent.max(max_shadow_extent_norm(item));
            }
            max_extent
        }
        _ => 0.0,
    }
}

pub fn estimate_shadow_paint_margin(expr: &Expression, width: f32, height: f32) -> f32 {
    let extent_norm = max_shadow_extent_norm(expr);
    if extent_norm <= 0.0 {
        return 0.0;
    }
    let cells = (extent_norm * (width.max(height) * 0.5)).ceil();
    cells.max(1.0)
}

/// `def`'s state uniforms read from `props`, in slot order, four per register.
fn state_uniform_values(def: &SdfWidgetDef, props: &HashMap<String, Value>) -> [[f32; 4]; 4] {
    let mut uniforms = [[0.0; 4]; 4];
    for (idx, (name, prop_name)) in def
        .state_uniforms
        .iter()
        .zip(&def.state.prop_names)
        .take(MAX_SDF_STATE_UNIFORMS)
        .enumerate()
    {
        uniforms[idx / 4][idx % 4] = prop_uniform_value(props, name, prop_name);
    }
    uniforms
}

/// Build Metal primitives for an SDF widget.
pub fn sdf_widget_primitives(
    widget_type: &str,
    node: &LayoutNode,
    viewport: WidgetViewport,
) -> Vec<GpuPrimitive> {
    use super::{WidgetInstance, ndc_bounds};

    let def = match sdf_widget_def(widget_type) {
        Some(d) => d,
        None => return Vec::new(),
    };
    // A mesh widget renders offscreen through its own vertex stage and
    // paints the image of that render (widget_render/mesh_widget.rs).
    if let Some(mesh) = super::mesh_widget::mesh_widget_def(widget_type) {
        let state = state_uniform_values(&def, &node.props);
        return super::mesh_widget::mesh_widget_primitives(&mesh, node, viewport, state);
    }

    let paint_rect = sdf_widget_paint_rect(node.rect, def.paint_margin);
    let (ndc_min, ndc_max) = ndc_bounds(paint_rect, viewport);
    let logical_uv_bounds = sdf_widget_logical_uv_bounds(node.rect, paint_rect);
    let px_w = node.rect.width * viewport.cell_w;
    let px_h = node.rect.height * viewport.cell_h;

    let value_t = super::get_f32_prop(&node.props, "value", 0.0);
    let color_a = resolve_sdf_input_color(&node.props, crate::theme::GREEN()).to_rgba();

    let pixel_aspect = if px_h > 0.0 { px_w / px_h } else { 1.0 };
    let hit = get_sdf_hit_state(node.widget_id);
    let visual_brightness = visual_style_target_brightness(&node.props, &hit);
    let (visual_scale, visual_ease) =
        visual_scale_anim_uniforms(node.widget_id, &node.props, &hit, viewport.time_seconds);
    let [uniform_a, uniform_b, uniform_c, uniform_d] = instance_uniform_values(&def, node.widget_id, &node.props);

    vec![GpuPrimitive::WidgetInstance {
        widget_type: widget_type.to_string(),
        instance: WidgetInstance {
            ndc_min,
            ndc_max,
            value_t,
            orientation: 0.0,
            itime: viewport.time_seconds,
            uniform_a,
            uniform_b,
            uniform_c,
            uniform_d,
            color_a,
            color_b: [
                hit.hit_region as f32,
                if hit.hit_pressed { 1.0 } else { 0.0 },
                visual_ease,
                visual_brightness,
            ],
            color_c: logical_uv_bounds,
            color_d: visual_scale,
            corner_radius: sdf_design_px(node.rect, viewport),
            pixel_aspect,
        },
        is_background: false,
    }]
}

/// [`state_uniform_values`] for one drawn instance: with array states, its
/// arrays are packed from `props` into the instance's block of the shared
/// buffer and the block rides in the two reserved uniforms.
fn instance_uniform_values(def: &SdfWidgetDef, widget_id: u64, props: &HashMap<String, Value>) -> [[f32; 4]; 4] {
    let mut uniforms = state_uniform_values(def, props);
    if !def.arrays.is_empty() {
        let (base, rev) = super::sdf_arrays::pack_instance(widget_id, &def.arrays, props);
        // The two reserved uniforms end `state_uniforms`.
        let first = def.state_uniforms.len().saturating_sub(2);
        for (idx, value) in (first..).zip([base, rev]) {
            if idx < MAX_SDF_STATE_UNIFORMS {
                uniforms[idx / 4][idx % 4] = value;
            }
        }
    }
    uniforms
}

/// Build Metal primitives for an SDF widget used as a container background.
/// Uses the container's rect instead of the widget's own rect.
pub fn sdf_widget_background_primitives(
    widget_type: &str,
    widget_id: u64,
    rect: Rect,
    viewport: WidgetViewport,
    props: &HashMap<String, Value>,
) -> Vec<GpuPrimitive> {
    use super::{WidgetInstance, ndc_bounds};

    let def = match sdf_widget_def(widget_type) {
        Some(d) => d,
        None => return Vec::new(),
    };

    let paint_rect = sdf_widget_paint_rect(rect, def.paint_margin);
    let (ndc_min, ndc_max) = ndc_bounds(paint_rect, viewport);
    let logical_uv_bounds = sdf_widget_logical_uv_bounds(rect, paint_rect);
    let px_w = rect.width * viewport.cell_w;
    let px_h = rect.height * viewport.cell_h;
    let pixel_aspect = if px_h > 0.0 { px_w / px_h } else { 1.0 };
    let hit = get_sdf_hit_state(widget_id);
    let visual_brightness = visual_style_target_brightness(props, &hit);
    let (visual_scale, visual_ease) =
        visual_scale_anim_uniforms(widget_id, props, &hit, viewport.time_seconds);

    // Resolve state uniforms, and array states, from the box's props
    let [uniform_a, uniform_b, uniform_c, uniform_d] = instance_uniform_values(&def, widget_id, props);

    vec![GpuPrimitive::WidgetInstance {
        widget_type: widget_type.to_string(),
        instance: WidgetInstance {
            ndc_min,
            ndc_max,
            value_t: 0.0,
            orientation: 0.0,
            itime: viewport.time_seconds,
            uniform_a,
            uniform_b,
            uniform_c,
            uniform_d,
            color_a: resolve_sdf_input_color(
                props,
                crate::backend::Color::rgba(0.0, 0.0, 0.0, 0.0),
            )
            .to_rgba(),
            color_b: [
                hit.hit_region as f32,
                if hit.hit_pressed { 1.0 } else { 0.0 },
                visual_ease,
                visual_brightness,
            ],
            color_c: logical_uv_bounds,
            color_d: visual_scale,
            corner_radius: sdf_design_px(rect, viewport),
            pixel_aspect,
        },
        is_background: true,
    }]
}

/// Collect shader sources for all registered SDF widgets.
pub fn sdf_widget_shader_sources() -> Vec<(String, String)> {
    SDF_WIDGETS.with(|w| {
        w.borrow()
            .iter()
            .map(|(name, def)| (name.clone(), def.shader_source.clone()))
            .collect()
    })
}

/// Look up the shader source for a single registered SDF widget by name.
pub fn sdf_widget_shader_source(name: &str) -> Option<String> {
    SDF_WIDGETS.with(|w| w.borrow().get(name).map(|def| def.shader_source.clone()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::Expression;

    #[test]
    fn a_face_reads_the_states_it_declares_by_name() {
        register_sdf_widget(SdfWidgetDef {
            name: "test-face".to_string(),
            shader_source: String::new(),
            sdf_expr: Expression::Symbol("shape".to_string()),
            state_uniforms: ["b", "unpassed", "a"].map(String::from).to_vec(),
            state: Default::default(),
            region_count: 0,
            width: 1.0,
            height: 1.0,
            paint_margin: 0.0,
            animates: false, arrays: Vec::new(),
        });
        let viewport = WidgetViewport {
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
        };
        let rect = Rect { row: 0.0, col: 0.0, width: 2.0, height: 2.0 };
        // `undeclared` is dropped, `unpassed` reads 0, the rest by name.
        let names = ["a", "undeclared", "b"];
        let face = |values: &[f32]| {
            face_primitive("test-face", &HashMap::new(), &names, values, rect, viewport, 0.5, [[1.0; 4], [0.5; 4]])
        };
        let Some(GpuPrimitive::WidgetInstance { widget_type, instance, .. }) = face(&[1.0, 9.0, 2.0])
        else {
            panic!("a defined face paints the control");
        };
        assert_eq!(widget_type, "test-face");
        assert_eq!(instance.uniform_a, [2.0, 0.0, 1.0, 0.0]);
        assert_eq!((instance.value_t, instance.color_a, instance.color_d), (0.5, [1.0; 4], [0.5; 4]));

        assert!(face_primitive("no-such-face", &HashMap::new(), &[], &[], rect, viewport, 0.0, [[0.0; 4]; 2]).is_none());

        // A face standing in for it gets the same states by name; a control's
        // own :face wins over its containers', and one not defined leaves the
        // control's own face.
        register_sdf_widget(SdfWidgetDef {
            name: "test-other-face".to_string(),
            state_uniforms: ["a"].map(String::from).to_vec(),
            ..sdf_widget_def("test-face").unwrap().as_ref().clone()
        });
        let painted = |props: &HashMap<String, Value>| {
            match face_primitive("test-face", props, &names, &[1.0, 9.0, 2.0], rect, viewport, 0.5, [[1.0; 4]; 2]) {
                Some(GpuPrimitive::WidgetInstance { widget_type, instance, .. }) => (widget_type, instance.uniform_a[0]),
                _ => panic!("painted"),
            }
        };
        let inherited = faces_with(
            None,
            &Value::Map(HashMap::from([(
                "test-face".to_string(),
                Rc::new(RefCell::new(Value::Keyword("no-such-face".into()))),
            )])),
        )
        .unwrap();
        let mut props = HashMap::from([(INHERITED_FACES_PROP.to_string(), inherited)]);
        assert_eq!(painted(&props), ("test-face".to_string(), 2.0));
        props.insert("face".to_string(), Value::String("test-other-face".into()));
        assert_eq!(painted(&props), ("test-other-face".to_string(), 1.0));
    }

    #[test]
    fn animation_clock_follows_itime_and_deadline_keeps_frames_until_it_passes() {
        set_sdf_time_seconds(40.0);
        // Input events re-stamp SDF time from the fallback between frames;
        // that must not move the clock off the renderer's.
        set_sdf_time_seconds(current_sdf_time_fallback_seconds());
        let now = sdf_animation_clock_now();
        assert!((40.0..40.5).contains(&now), "clock {now} should continue the last itime");
        request_sdf_animation_until(now + 0.5);
        assert!(sdf_visual_animations_active(now + 0.25));
        assert!(!sdf_visual_animations_active(now + 0.6));
    }

    fn number_cell(n: f64) -> Rc<RefCell<Value>> {
        Rc::new(RefCell::new(Value::Number(n)))
    }

    fn map_value(entries: &[(&str, Value)]) -> Value {
        Value::Map(
            entries
                .iter()
                .map(|(key, value)| (key.to_string(), Rc::new(RefCell::new(value.clone()))))
                .collect(),
        )
    }

    #[test]
    fn instance_dimensions_override_intrinsic_size() {
        let mut runtime = crate::runtime::Runtime::new();
        runtime.eval_str("(defwidget sdf-instance-size :width 12 :height 4 :shader (sdf/circle 0.5))").unwrap();
        let constraints = Constraints { min_width: 0.0, max_width: 100.0, min_height: 0.0, max_height: 100.0, aspect: 1.0 };
        let ctx = MeasureCtx { cell_w: 1.0, cell_h: 1.0, text_measurer: None, inherited_font_size: 14.0 };
        for (source, width, height) in [
            ("(sdf-instance-size)", 12.0, 4.0),
            ("(sdf-instance-size :width 8 :height 1.5)", 8.0, 1.5),
            ("(sdf-instance-size :height 2)", 12.0, 2.0),
        ] {
            let node = runtime.eval_str(source).unwrap().unwrap();
            let size = sdf_widget_measure("sdf-instance-size", &node, &[], constraints, &ctx).unwrap();
            assert_eq!(size, Size { width, height });
        }
    }

    #[test]
    fn sdf_input_color_uses_selected_color_only_while_selected() {
        let mut props = HashMap::from([
            ("color".to_string(), Value::Keyword("red".to_string())),
            (
                "selected-color".to_string(),
                Value::Keyword("blue".to_string()),
            ),
            ("selected".to_string(), Value::Number(0.0)),
        ]);

        assert_eq!(
            resolve_sdf_input_color(&props, crate::theme::GREEN()),
            crate::theme::RED()
        );
        props.insert("selected".to_string(), Value::Number(1.0));
        assert_eq!(
            resolve_sdf_input_color(&props, crate::theme::GREEN()),
            crate::theme::BLUE()
        );
    }

    #[test]
    fn paint_rect_expands_uniformly() {
        let rect = Rect {
            row: 10.0,
            col: 20.0,
            width: 2.0,
            height: 3.0,
        };
        let expanded = sdf_widget_paint_rect(rect, 1.0);
        assert_eq!(
            expanded,
            Rect {
                row: 9.0,
                col: 19.0,
                width: 4.0,
                height: 5.0,
            }
        );
    }

    #[test]
    fn zero_paint_margin_keeps_rect() {
        let rect = Rect {
            row: 1.0,
            col: 2.0,
            width: 3.0,
            height: 4.0,
        };
        assert_eq!(sdf_widget_paint_rect(rect, 0.0), rect);
    }

    #[test]
    fn visual_style_prefers_pressed_scale_over_hover() {
        let style = map_value(&[
            (
                "pressed",
                map_value(&[
                    ("scale", Value::Number(1.10)),
                    ("transition", map_value(&[("scale", Value::Number(0.08))])),
                ]),
            ),
            (
                "hover",
                map_value(&[
                    ("scale", Value::Number(1.04)),
                    ("transition", map_value(&[("scale", Value::Number(0.12))])),
                ]),
            ),
        ]);
        let props = HashMap::from([("style".to_string(), style)]);

        let (scale, duration, ease) = visual_style_target_scale(
            &props,
            &SdfHitState {
                hit_region: 0,
                hit_pressed: true,
            },
        );

        assert!((scale - 1.10).abs() < 0.0001);
        assert!((duration - 0.08).abs() < 0.0001);
        assert!((ease - 1.0).abs() < 0.0001);
    }

    #[test]
    fn visual_style_uses_identity_scale_without_hit() {
        let style = Value::Map(HashMap::from([(
            "hover".to_string(),
            Rc::new(RefCell::new(Value::Map(HashMap::from([(
                "scale".to_string(),
                number_cell(1.04),
            )])))),
        )]));
        let props = HashMap::from([("style".to_string(), style)]);

        let (scale, duration, _ease) = visual_style_target_scale(
            &props,
            &SdfHitState {
                hit_region: -1,
                hit_pressed: false,
            },
        );

        assert_eq!(scale, 1.0);
        assert_eq!(duration, 0.0);
    }

    #[test]
    fn sdf_hit_test_injects_width_and_height_vars() {
        let node = LayoutNode {
            widget_id: 42,
            stable_widget_id: None,
            subtree_root_id: None,
            parent_subtree_root_id: None,
            stable_key: None,
            widget_type: "sdf-hit-width-height".to_string(),
            rect: Rect {
                row: 0.0,
                col: 0.0,
                width: 2.8,
                height: 1.4,
            },
            props: HashMap::new(),
            children: Vec::new(),
            focusable: false,
            animation: Default::default(),
        };
        register_sdf_widget(SdfWidgetDef {
            name: "sdf-hit-width-height".to_string(),
            shader_source: String::new(),
            sdf_expr: Expression::List(vec![
                Expression::Symbol("sdf/layer".to_string()),
                Expression::List(vec![
                    Expression::Symbol("sdf/fill".to_string()),
                    Expression::List(vec![
                        Expression::Symbol("-".to_string()),
                        Expression::List(vec![
                            Expression::Symbol("abs".to_string()),
                            Expression::Symbol("x".to_string()),
                        ]),
                        Expression::Symbol("height".to_string()),
                    ]),
                    Expression::Keyword("accent".to_string()),
                ]),
            ]),
            state_uniforms: Vec::new(),
            state: Default::default(),
            region_count: 1,
            width: 2.8,
            height: 1.4,
            paint_margin: 0.0,
            animates: false, arrays: Vec::new(),
        });

        assert_eq!(sdf_widget_hit_test(&node, 1.4, 0.7, 1.0), 0);
    }

    #[test]
    fn sdf_drag_preserves_named_region_with_pixel_correct_hit_testing() {
        let mut runtime = crate::Runtime::new();
        runtime.eval_str("(defwidget sdf-drag-regression :state (offset) :shader (sdf/region :handle (sdf/translate offset 0 (sdf/circle 0.05)) :accent (sdf/translate offset 0 (sdf/circle 0.2))))").unwrap();
        let mut node = LayoutNode {
            widget_id: 999, stable_widget_id: None, subtree_root_id: None,
            parent_subtree_root_id: None, stable_key: None,
            widget_type: "sdf-drag-regression".into(),
            rect: Rect { row: 2.0, col: 3.0, width: 8.0, height: 2.0 },
            props: HashMap::from([("offset".into(), Value::Number(1.0)), ("on-drag".into(), Value::Bool(true))]),
            children: Vec::new(), focusable: false, animation: Default::default(),
        };
        // Cell dimensions make the pixel aspect 2, not the layout aspect 4.
        let captured = sdf_begin_gesture(&node, 9.0, 3.0, 10.0, 20.0);
        assert_eq!(captured, Value::Keyword("handle".into()));
        node.props.insert("offset".into(), Value::Number(-1.0));
        let outcome = sdf_map_mouse_event(&node,
            crossterm::event::MouseEventKind::Drag(crossterm::event::MouseButton::Left),
            20.0, 8.0, Some(&captured), crossterm::event::KeyModifiers::NONE, 10.0, 20.0);
        let super::super::MouseEventOutcome::Dispatch(event) = outcome else { panic!("dispatch"); };
        let output = sdf_handle_event(&node, &event).unwrap();
        assert_eq!(output.args[2], captured);
    }

    #[test]
    fn on_pointer_gets_one_dict_with_shader_coordinates_and_aspect() {
        let mut runtime = crate::Runtime::new();
        runtime.eval_str("(defwidget sdf-pointer-dict :shader (sdf/region :pad (sdf/circle 0.5) :accent))").unwrap();
        let node = |props: Vec<(&str, Value)>| LayoutNode {
            widget_id: 998, stable_widget_id: None, subtree_root_id: None,
            parent_subtree_root_id: None, stable_key: None,
            widget_type: "sdf-pointer-dict".into(),
            rect: Rect { row: 0.0, col: 0.0, width: 8.0, height: 2.0 },
            props: props.into_iter().map(|(k, v)| (k.to_string(), v)).collect(),
            children: Vec::new(), focusable: false, animation: Default::default(),
        };
        let field = |value: &Value, key: &str| match value {
            Value::Map(map) => map.get(key).map(|v| v.borrow().clone()).unwrap(),
            other => panic!("expected a map, got {other:?}"),
        };
        // 8x2 cells of 10x20 px: a pixel aspect of 2.
        let pointer = node(vec![("on-pointer", Value::Bool(true)), ("on-drag", Value::Bool(true))]);
        let outcome = sdf_map_mouse_event(&pointer,
            crossterm::event::MouseEventKind::Drag(crossterm::event::MouseButton::Left),
            6.0, 1.5, None, crossterm::event::KeyModifiers::SHIFT, 10.0, 20.0);
        let super::super::MouseEventOutcome::Dispatch(event) = outcome else { panic!("dispatch"); };
        let output = sdf_handle_event(&pointer, &event).unwrap();
        assert_eq!(output.args.len(), 1);
        let arg = &output.args[0];
        assert_eq!(field(arg, "phase"), Value::Keyword("drag".into()));
        assert_eq!(field(arg, "sx"), Value::Number(0.5));
        assert_eq!(field(arg, "sy"), Value::Number(0.5));
        assert_eq!(field(arg, "aspect"), Value::Number(2.0));
        // x spans -aspect..aspect, y -1..1, as in the shader.
        assert_eq!(field(arg, "x"), Value::Number(1.0));
        assert_eq!(field(arg, "y"), Value::Number(0.5));
        assert_eq!(field(arg, "shift"), Value::Bool(true));
        assert_eq!(field(arg, "cmd"), Value::Bool(false));

        // Without :on-pointer the three-argument callbacks are unchanged.
        let legacy = node(vec![("on-drag", Value::Bool(true))]);
        let output = sdf_handle_event(&legacy, &event).unwrap();
        assert_eq!(output.args.len(), 3);
        assert_eq!(output.args[0], Value::Number(0.5));
    }

    #[test]
    fn logical_uv_bounds_cover_center_subrect() {
        let logical = Rect {
            row: 10.0,
            col: 20.0,
            width: 2.0,
            height: 2.0,
        };
        let paint = sdf_widget_paint_rect(logical, 1.0);
        assert_eq!(
            sdf_widget_logical_uv_bounds(logical, paint),
            [0.25, 0.25, 0.75, 0.75]
        );
    }

    #[test]
    fn background_primitives_apply_paint_margin() {
        use super::super::{GpuPrimitive, WidgetViewport};

        register_sdf_widget(SdfWidgetDef {
            name: "sdf-background-margin".to_string(),
            shader_source: String::new(),
            sdf_expr: Expression::Symbol("shape".to_string()),
            state_uniforms: Vec::new(),
            state: Default::default(),
            region_count: 0,
            width: 1.0,
            height: 1.0,
            paint_margin: 0.5,
            animates: false, arrays: Vec::new(),
        });

        let viewport = WidgetViewport {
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
        };
        let rect = Rect {
            row: 2.0,
            col: 3.0,
            width: 4.0,
            height: 2.0,
        };

        let prims = sdf_widget_background_primitives(
            "sdf-background-margin",
            1,
            rect,
            viewport,
            &HashMap::new(),
        );

        let GpuPrimitive::WidgetInstance { instance, .. } = &prims[0] else {
            panic!("expected widget instance");
        };
        for (actual, expected) in instance
            .color_c
            .iter()
            .zip([0.1, 0.16666667, 0.9, 0.8333333])
        {
            assert!((actual - expected).abs() < 0.0001);
        }
        assert!((instance.ndc_min[0] - -0.5).abs() < 0.0001);
        assert!((instance.ndc_max[0] - 0.5).abs() < 0.0001);
        assert!((instance.ndc_min[1] - 0.7).abs() < 0.0001);
        assert!((instance.ndc_max[1] - 0.1).abs() < 0.0001);
    }

    #[test]
    fn estimate_shadow_paint_margin_from_constant_shadow() {
        let expr = Expression::List(vec![
            Expression::Symbol("sdf/layer".into()),
            Expression::List(vec![
                Expression::Symbol("sdf/fill".into()),
                Expression::Symbol("shape".into()),
                Expression::List(vec![
                    Expression::Symbol("material".into()),
                    Expression::Keyword("color".into()),
                    Expression::Keyword("accent".into()),
                    Expression::Keyword("shadow".into()),
                    Expression::List(vec![
                        Expression::Symbol("shadow".into()),
                        Expression::Keyword("color".into()),
                        Expression::List(vec![
                            Expression::Symbol("rgba".into()),
                            Expression::Number(0.0),
                            Expression::Number(0.0),
                            Expression::Number(0.0),
                            Expression::Number(0.2),
                        ]),
                        Expression::Keyword("blur".into()),
                        Expression::Number(0.5),
                        Expression::Keyword("offset".into()),
                        Expression::List(vec![
                            Expression::Symbol("vec2".into()),
                            Expression::Number(0.0),
                            Expression::Number(0.5),
                        ]),
                    ]),
                ]),
            ]),
        ]);
        assert_eq!(estimate_shadow_paint_margin(&expr, 4.0, 4.0), 2.0);
    }

    #[test]
    fn estimate_shadow_paint_margin_is_zero_without_constant_shadow() {
        let expr = Expression::List(vec![
            Expression::Symbol("sdf/layer".into()),
            Expression::List(vec![
                Expression::Symbol("sdf/fill".into()),
                Expression::Symbol("shape".into()),
                Expression::List(vec![
                    Expression::Symbol("material".into()),
                    Expression::Keyword("color".into()),
                    Expression::Keyword("accent".into()),
                ]),
            ]),
        ]);
        assert_eq!(estimate_shadow_paint_margin(&expr, 4.0, 4.0), 0.0);
    }
}
