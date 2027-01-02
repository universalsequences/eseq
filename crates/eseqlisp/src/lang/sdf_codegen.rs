use crate::parser::Expression;
use crate::theme;
use crate::vm::Value;
use std::collections::{HashMap, HashSet};
use std::fmt::Write;

mod arrays;
mod geometry;
mod mesh;
mod shading;

pub use arrays::{
    SDF_ARRAY_BASE_UNIFORM, SDF_ARRAY_HEADER_FLOATS, SDF_ARRAY_REV_UNIFORM,
    SDF_ARRAYS_FRAGMENT_BUFFER_INDEX, SDF_ARRAYS_WGSL_BINDING, sdf_array_uniforms,
};
pub use mesh::{
    MAX_MESH_ARRAY_FLOATS, MAX_MESH_ARRAYS, MAX_MESH_VARYINGS, MESH_PREAMBLE_MSL,
    MESH_PREAMBLE_WGSL, MeshArrayState, MeshShaderOutput, MeshVarying, mesh_array_offsets,
};

/// The colour of the theme slot a widget is painting for (see
/// `ShaderEmitter::emit_slot_material`).
pub const SLOT_COLOR_SYMBOL: &str = "slot-color";

/// A built-in control face's second input colour (the first is
/// `input-color`), e.g. a button's border.
pub const SECOND_COLOR_SYMBOL: &str = "second-color";

/// The symbols a shader reads as a colour without declaring it.
fn is_color_symbol(name: &str) -> bool {
    name == "input-color" || name == SLOT_COLOR_SYMBOL || name == SECOND_COLOR_SYMBOL
}

#[derive(Debug)]
pub enum CodegenError {
    UnsupportedExpression(String),
    UnknownFunction(String),
    UnknownThemeColor(String),
}

impl std::fmt::Display for CodegenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnsupportedExpression(s) => write!(f, "unsupported expression: {}", s),
            Self::UnknownFunction(s) => write!(f, "unknown function: {}", s),
            Self::UnknownThemeColor(s) => write!(f, "unknown theme color: :{}", s),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ShaderLanguage {
    Metal,
    Wgsl,
}

/// Cost/quality policy for generated material lighting.
///
/// `Flat` keeps the authored color expression but supplies neutral lighting
/// bindings, avoiding all offset field samples and lighting ALU. It is intended
/// as a deliberate low-end GPU fallback, not as a different material syntax.
#[derive(Clone, Copy, Debug, Default, Hash, PartialEq, Eq)]
pub enum SdfLightingQuality {
    #[default]
    Full,
    Flat,
}

impl SdfLightingQuality {
    pub fn parse(value: &str) -> Result<Self, String> {
        match value {
            "full" => Ok(Self::Full),
            "flat" => Ok(Self::Flat),
            _ => Err(format!(
                "invalid ESEQ_SDF_LIGHTING_QUALITY value {value:?}; expected 'full' or 'flat'"
            )),
        }
    }
}

/// Options shared by the Metal and WGSL SDF emitters.
#[derive(Clone, Copy, Debug, Default, Hash, PartialEq, Eq)]
pub struct SdfShaderOptions {
    pub lighting_quality: SdfLightingQuality,
    /// Leave out the rounded-box clip mask: for a built-in control's face,
    /// which is never painted as a box's background.
    pub skip_box_clip: bool,
}

impl SdfShaderOptions {
    pub const fn flat_lighting() -> Self {
        Self {
            lighting_quality: SdfLightingQuality::Flat,
            skip_box_clip: false,
        }
    }

    /// Read the process-level quality override used by application runtimes.
    /// An absent variable preserves full authored lighting.
    pub fn from_env() -> Result<Self, String> {
        let lighting_quality = match std::env::var("ESEQ_SDF_LIGHTING_QUALITY") {
            Ok(value) => SdfLightingQuality::parse(&value)?,
            Err(std::env::VarError::NotPresent) => SdfLightingQuality::Full,
            Err(error) => return Err(format!("cannot read ESEQ_SDF_LIGHTING_QUALITY: {error}")),
        };
        Ok(Self { lighting_quality, skip_box_clip: false })
    }
}

struct ShaderEmitter {
    language: ShaderLanguage,
    options: SdfShaderOptions,
    next_var: usize,
    statements: Vec<String>,
    scopes: Vec<HashMap<String, String>>,
    type_scopes: Vec<HashMap<String, &'static str>>,
    uniform_symbols: HashMap<String, String>,
    /// Uniforms that are not plain floats (an `:rgb` field is a `float3`).
    uniform_types: HashMap<String, &'static str>,
    theme: theme::Theme,
    current_region_id: Option<usize>,
    next_region_id: usize,
    /// Theme slots whose widget is being inlined, innermost last: the slot's
    /// own keyword inside its widget is the plain colour.
    splicing: Vec<String>,
    /// Set while emitting a stage of a mesh widget (`mesh.rs`).
    mesh: Option<mesh::MeshEmit>,
    /// A 2-D widget's array states (`arrays.rs`): name -> (slot, offset, len).
    arrays: HashMap<String, (usize, usize, usize)>,
    /// Helper functions the shader calls (`shading.rs`), emitted before it.
    helpers: Vec<shading::Helper>,
}

struct MaterialSpec<'a> {
    color_expr: &'a Expression,
    shadow: Option<ShadowSpec<'a>>,
    lighting: Option<LightingSpec<'a>>,
}

struct ShadowSpec<'a> {
    color_expr: &'a Expression,
    blur_expr: &'a Expression,
    offset_expr: Option<&'a Expression>,
    spread_expr: Option<&'a Expression>,
}

struct LightingSpec<'a> {
    edge_min_expr: &'a Expression,
    edge_max_expr: &'a Expression,
    eps_expr: Option<&'a Expression>,
    light_expr: Option<&'a Expression>,
    shininess_expr: Option<&'a Expression>,
    bump_expr: Option<&'a Expression>,
}

impl ShaderEmitter {
    fn metal(uniform_symbols: HashMap<String, String>) -> Self {
        Self::metal_with_theme(uniform_symbols, theme::current())
    }

    fn metal_with_theme(uniform_symbols: HashMap<String, String>, theme: theme::Theme) -> Self {
        Self::metal_with_theme_and_options(uniform_symbols, theme, SdfShaderOptions::default())
    }

    fn metal_with_theme_and_options(
        uniform_symbols: HashMap<String, String>,
        theme: theme::Theme,
        options: SdfShaderOptions,
    ) -> Self {
        Self::new(ShaderLanguage::Metal, uniform_symbols, theme, options)
    }

    fn wgsl(uniform_symbols: HashMap<String, String>) -> Self {
        Self::wgsl_with_theme(uniform_symbols, theme::current())
    }

    fn wgsl_with_theme(uniform_symbols: HashMap<String, String>, theme: theme::Theme) -> Self {
        Self::wgsl_with_theme_and_options(uniform_symbols, theme, SdfShaderOptions::default())
    }

    fn wgsl_with_theme_and_options(
        uniform_symbols: HashMap<String, String>,
        theme: theme::Theme,
        options: SdfShaderOptions,
    ) -> Self {
        Self::new(ShaderLanguage::Wgsl, uniform_symbols, theme, options)
    }

    fn new(
        language: ShaderLanguage,
        uniform_symbols: HashMap<String, String>,
        theme: theme::Theme,
        options: SdfShaderOptions,
    ) -> Self {
        Self {
            language,
            options,
            next_var: 0,
            statements: Vec::new(),
            scopes: Vec::new(),
            type_scopes: Vec::new(),
            uniform_types: uniform_vec3_bases(uniform_symbols.keys())
                .map(|base| (base, "float3"))
                .collect(),
            uniform_symbols,
            theme,
            current_region_id: None,
            next_region_id: 0,
            splicing: Vec::new(),
            mesh: None,
            arrays: HashMap::new(),
            helpers: Vec::new(),
        }
    }

    /// A theme slot that holds a widget (`override-theme-slot`) paints with
    /// that widget's shader wherever the slot's keyword is read, with
    /// `slot-color` bound to the slot's colour. Only a widget whose shader is
    /// a colour and takes no state, no hit regions and no time can stand in;
    /// otherwise, or if it fails to emit here, the keyword stays the colour.
    fn emit_slot_material(&mut self, slot: &str) -> Option<String> {
        if self.splicing.iter().any(|s| s == slot) {
            return None;
        }
        let widget = theme::slot_widget_in(&self.theme, slot)?;
        let def = crate::widget_render::sdf_widget::sdf_widget_def(&widget)?;
        if !def.state_uniforms.is_empty()
            || def.region_count > 0
            || def.animates
            || !expr_returns_float4(&def.sdf_expr)
        {
            return None;
        }
        let spliced = Expression::List(vec![
            Expression::Symbol("let".into()),
            Expression::List(vec![Expression::List(vec![
                Expression::Symbol(SLOT_COLOR_SYMBOL.into()),
                Expression::Keyword(slot.to_string()),
            ])]),
            def.sdf_expr.clone(),
        ]);
        let statements = self.statements.len();
        let regions = (self.current_region_id, self.next_region_id);
        // The widget's free names (x, y, uv, ...) are its own coordinates,
        // not whatever the face around the slot keyword rebound them to:
        // hide the outer `let` scopes while the splice is emitted.
        let scopes = std::mem::take(&mut self.scopes);
        let type_scopes = std::mem::take(&mut self.type_scopes);
        self.splicing.push(slot.to_string());
        let result = self.emit_expr(&spliced);
        self.splicing.pop();
        self.scopes = scopes;
        self.type_scopes = type_scopes;
        match result {
            Ok(out) => Some(out),
            Err(error) => {
                eprintln!("theme slot :{slot} widget '{widget}' not inlined: {error}");
                self.statements.truncate(statements);
                (self.current_region_id, self.next_region_id) = regions;
                None
            }
        }
    }

    fn fresh_var(&mut self) -> String {
        let name = format!("_v{}", self.next_var);
        self.next_var += 1;
        name
    }

    fn input_name(&self) -> &'static str {
        match self.language {
            ShaderLanguage::Metal => "in",
            ShaderLanguage::Wgsl => "input",
        }
    }

    fn type_name(&self, metal_name: &'static str) -> &'static str {
        match (self.language, metal_name) {
            (ShaderLanguage::Wgsl, "float") => "f32",
            (ShaderLanguage::Wgsl, "float2") => "vec2<f32>",
            (ShaderLanguage::Wgsl, "float3") => "vec3<f32>",
            (ShaderLanguage::Wgsl, "float4") => "vec4<f32>",
            _ => metal_name,
        }
    }

    fn declaration(&self, type_name: &'static str, name: &str, value: &str) -> String {
        match self.language {
            ShaderLanguage::Metal => format!("{} {} = {};", type_name, name, value),
            ShaderLanguage::Wgsl => {
                format!("let {}: {} = {};", name, self.type_name(type_name), value)
            }
        }
    }

    fn mutable_declaration(&self, type_name: &'static str, name: &str, value: &str) -> String {
        match self.language {
            ShaderLanguage::Metal => format!("{} {} = {};", type_name, name, value),
            ShaderLanguage::Wgsl => {
                format!("var {}: {} = {};", name, self.type_name(type_name), value)
            }
        }
    }

    fn constructor(&self, type_name: &'static str) -> &'static str {
        self.type_name(type_name)
    }

    fn resolve_symbol(&self, name: &str) -> String {
        // Hit contextual variables
        match name {
            "itime" => return "itime".to_string(),
            "aspect" => return "aspect".to_string(),
            "design-px" => return "design_px".to_string(),
            "input-color" => return format!("{}.color_a", self.input_name()),
            SECOND_COLOR_SYMBOL => return format!("{}.color_d", self.input_name()),
            "hit/hover" => {
                return if let Some(rid) = self.current_region_id {
                    match self.language {
                        ShaderLanguage::Metal => format!("(hit_region == {})", rid),
                        ShaderLanguage::Wgsl => format!("(hit_region == {rid}.0)"),
                    }
                } else {
                    "false".to_string()
                };
            }
            "hit/active" => {
                return if let Some(rid) = self.current_region_id {
                    match self.language {
                        ShaderLanguage::Metal => {
                            format!("((hit_region == {}) && (hit_pressed != 0))", rid)
                        }
                        ShaderLanguage::Wgsl => {
                            format!("((hit_region == {rid}.0) && hit_pressed)")
                        }
                    }
                } else {
                    "false".to_string()
                };
            }
            "hit/region" => return "hit_region".to_string(),
            _ => {}
        }

        for scope in self.scopes.iter().rev() {
            if let Some(metal_name) = scope.get(name) {
                return metal_name.clone();
            }
        }
        if let Some(uniform_name) = self.uniform_symbols.get(name) {
            return uniform_name.clone();
        }
        // Outside a slot it stands in for, a slot material is drawn as its
        // own widget: its slot colour is the widget's input colour.
        if name == SLOT_COLOR_SYMBOL {
            return self.resolve_symbol("input-color");
        }
        // `v.xy`: a component swizzle of a bound vector.
        if let Some((base, suffix)) = self.split_swizzle(name) {
            return format!("{}.{}", self.resolve_symbol(base), suffix);
        }
        // Remap Lisp names to Metal-safe identifiers
        name.replace('-', "_")
    }

    fn resolve_symbol_type(&self, name: &str) -> Option<&'static str> {
        for scope in self.type_scopes.iter().rev() {
            if let Some(type_name) = scope.get(name) {
                return Some(*type_name);
            }
        }
        if self.scopes.iter().any(|scope| scope.contains_key(name)) {
            return None;
        }
        if let Some(type_name) = self.uniform_types.get(name) {
            return Some(*type_name);
        }
        // A one-component swizzle is a float, the default (`None`).
        self.split_swizzle(name)
            .map(|(_, suffix)| shading::swizzle_type(suffix.len()))
            .filter(|type_name| *type_name != "float")
    }

    /// Emit a color expression, widening a `float3` (an `:rgb` field such
    /// as `track.color`, or a `vec3`) to an opaque `float4`.
    fn emit_color_expr(&mut self, expr: &Expression) -> Result<String, CodegenError> {
        let color = self.emit_expr(expr)?;
        Ok(if self.expr_type(expr) == Some("float3") {
            format!("{}({}, 1.0)", self.constructor("float4"), color)
        } else {
            color
        })
    }

    fn expr_is_bool(&self, expr: &Expression) -> bool {
        match expr {
            Expression::Symbol(name) => {
                matches!(name.as_str(), "true" | "false" | "hit/hover" | "hit/active")
                    || self.resolve_symbol_type(name) == Some("bool")
            }
            Expression::List(items) => matches!(
                items.first(),
                Some(Expression::Symbol(head))
                    if matches!(head.as_str(), "=" | "<" | ">" | "<=" | ">=" | "and" | "or" | "not")
            ),
            _ => false,
        }
    }

    /// `expr` as a bool: a comparison or bool as it is, a number as true
    /// when nonzero (WGSL converts neither implicitly).
    fn emit_condition(&mut self, expr: &Expression) -> Result<String, CodegenError> {
        let value = self.emit_expr(expr)?;
        Ok(if self.expr_is_bool(expr) { value } else { format!("({value} != 0.0)") })
    }

    /// `(and a b …)` / `(or a b …)`: every argument as a condition, joined
    /// by `op`; both shader languages short-circuit.
    fn emit_logical(&mut self, op: &str, args: &[Expression]) -> Result<String, CodegenError> {
        if args.is_empty() {
            return Ok(if op == "&&" { "true" } else { "false" }.to_string());
        }
        let conditions = args
            .iter()
            .map(|arg| self.emit_condition(arg))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(format!("({})", conditions.join(&format!(" {op} "))))
    }

    fn expr_type(&self, expr: &Expression) -> Option<&'static str> {
        match expr {
            Expression::Keyword(_) => Some("float4"),
            Expression::Symbol(name) if is_color_symbol(name) => Some("float4"),
            Expression::Symbol(name) => self.resolve_symbol_type(name),
            Expression::List(items) if items.is_empty() => None,
            Expression::List(items) => {
                let Some(Expression::Symbol(head)) = items.first() else {
                    return None;
                };
                if let Some(type_name) = self.mesh_expr_type(head) {
                    return Some(type_name);
                }
                match head.as_str() {
                    "vec2" => Some("float2"),
                    "vec3" | "cross" => Some("float3"),
                    "vec4" | "rgba" | "sdf/region" | "sdf/fill" | "sdf/paint" | "sdf/stroke" | "sdf/stroke-px" | "sdf/layer" => {
                        Some("float4")
                    }
                    "let" | "do" => items.last().and_then(|expr| self.expr_type(expr)),
                    "sdf/fold" => match items.get(2) {
                        Some(Expression::List(acc_pair)) if acc_pair.len() == 2 => {
                            self.expr_type(&acc_pair[1])
                        }
                        _ => None,
                    },
                    "if" => items
                        .get(2)
                        .and_then(|expr| self.expr_type(expr))
                        .or_else(|| items.get(3).and_then(|expr| self.expr_type(expr))),
                    "mix" => items
                        .get(1)
                        .and_then(|expr| self.expr_type(expr))
                        .or_else(|| items.get(2).and_then(|expr| self.expr_type(expr))),
                    // Componentwise intrinsics keep their (first) input's type.
                    "normalize" | "abs" | "fract" | "floor" | "ceil" | "round" | "sin" | "cos"
                    | "exp" | "sqrt" | "fwidth" | "dfdx" | "dfdy" | "clamp" | "min" | "max" => {
                        items.get(1).and_then(|expr| self.expr_type(expr))
                    }
                    // Arithmetic broadcasts a scalar: the widest operand's type,
                    // so `(* u normal)` is a float3 like `(* normal u)`.
                    "+" | "-" | "*" | "/" => items[1..]
                        .iter()
                        .filter_map(|expr| self.expr_type(expr))
                        .max_by_key(|type_name| vector_width(type_name)),
                    _ => self.shading_form_type(head, &items[1..]),
                }
            }
            _ => None,
        }
    }

    fn emit_expr(&mut self, expr: &Expression) -> Result<String, CodegenError> {
        match expr {
            Expression::Number(n) => Ok(format_float(*n)),

            Expression::Symbol(name) => Ok(self.resolve_symbol(name)),

            Expression::Keyword(name) => {
                if let Some(spliced) = self.emit_slot_material(name) {
                    return Ok(spliced);
                }
                let color = theme::named_color_in(&self.theme, name)
                    .ok_or_else(|| CodegenError::UnknownThemeColor(name.clone()))?;
                Ok(format!(
                    "{}({}, {}, {}, {})",
                    self.constructor("float4"),
                    format_float(color.r as f64),
                    format_float(color.g as f64),
                    format_float(color.b as f64),
                    format_float(color.a as f64),
                ))
            }

            Expression::List(items) if items.is_empty() => Ok("0.0".to_string()),

            Expression::List(items) => {
                let Some(Expression::Symbol(head)) = items.first() else {
                    return Err(CodegenError::UnsupportedExpression(
                        "list head must be a symbol".into(),
                    ));
                };
                let args = &items[1..];
                if self.mesh.is_some()
                    && let Some(result) = self.emit_mesh_form(head, args)
                {
                    return result;
                }
                if let Some(result) = self.emit_array_form(head, args) {
                    return result;
                }
                match head.as_str() {
                    // Special forms
                    "let" => self.emit_let(args),
                    "if" => self.emit_if(args),
                    "do" => self.emit_do(args),

                    // Arithmetic operators (variadic)
                    "+" | "-" | "*" | "/" => self.emit_arithmetic(head, args),

                    // Comparison operators
                    "=" => self.emit_binary_op("==", args),
                    "<" | ">" | "<=" | ">=" => self.emit_binary_op(head, args),

                    // Logic, over conditions (a number is true when nonzero)
                    "and" => self.emit_logical("&&", args),
                    "or" => self.emit_logical("||", args),
                    "not" => match args {
                        [arg] => Ok(format!("(!{})", self.emit_condition(arg)?)),
                        _ => Err(CodegenError::UnsupportedExpression("not takes 1 arg".into())),
                    },

                    // min/max are variadic in Lisp, binary in Metal
                    "min" | "max" => self.emit_variadic_func(head, args),

                    // Vector constructors
                    "vec2" => self.emit_func_call(self.constructor("float2"), args),
                    "vec3" => self.emit_func_call(self.constructor("float3"), args),
                    "vec4" => self.emit_func_call(self.constructor("float4"), args),
                    "rgba" => self.emit_func_call(self.constructor("float4"), args),

                    // 1-arg math intrinsics (same name in Metal)
                    "exp" | "abs" | "sin" | "cos" | "sqrt" | "fract" | "floor" | "ceil" | "round"
                    | "length" | "normalize" | "fwidth" => self.emit_func_call(head, args),

                    // Screen-space derivatives (a mesh face's normal is
                    // `(normalize (cross (dfdx p) (dfdy p)))`).
                    "dfdx" | "dfdy" => {
                        let name = match (self.language, head.as_str()) {
                            (ShaderLanguage::Wgsl, "dfdx") => "dpdx",
                            (ShaderLanguage::Wgsl, _) => "dpdy",
                            _ => head.as_str(),
                        };
                        self.emit_func_call(name, args)
                    }

                    // 2-arg math intrinsics
                    "pow" | "atan2" | "dot" | "cross" => self.emit_func_call(head, args),
                    "mod" if self.language == ShaderLanguage::Metal => {
                        self.emit_func_call("fmod", args)
                    }
                    "mod" => self.emit_binary_op("%", args),

                    // 3-arg math intrinsics
                    "clamp" => self.emit_clamp(args),
                    "smoothstep" => self.emit_func_call(head, args),
                    "mix" => self.emit_mix(args),

                    // SDF compositing forms (Milestone 2)
                    "sdf/layer" => self.emit_sdf_layer(args),
                    "sdf/fill" => self.emit_sdf_fill(args),
                    "sdf/region" => self.emit_sdf_region(args),
                    "sdf/paint" => self.emit_sdf_paint(args),
                    "sdf/stroke" => self.emit_sdf_stroke(args),
                    "sdf/ellipse" => self.emit_ellipse(args),
                    "sdf/stroke-px" => self.emit_pixel_stroke(args),
                    "sdf/fold" => self.emit_sdf_fold(args),

                    _ => self
                        .emit_shading_form(head, args)
                        .unwrap_or_else(|| Err(CodegenError::UnknownFunction(head.clone()))),
                }
            }

            // Quasiquote/Unquote should be expanded before codegen
            Expression::Quasiquote(_) | Expression::Unquote(_) | Expression::UnquoteSplicing(_) => {
                Err(CodegenError::UnsupportedExpression(
                    "unexpanded quasiquote/unquote".into(),
                ))
            }

            Expression::String(s) => Err(CodegenError::UnsupportedExpression(format!(
                "string literal: \"{}\"",
                s
            ))),

            Expression::QuoteSymbol(s) => Err(CodegenError::UnsupportedExpression(format!(
                "quoted symbol: '{}'",
                s
            ))),

            Expression::QuoteList(_) => {
                Err(CodegenError::UnsupportedExpression("quoted list".into()))
            }
        }
    }

    // ── SDF compositing forms ────────────────────────────────────────────

    fn emit_sdf_layer(&mut self, children: &[Expression]) -> Result<String, CodegenError> {
        let layer_var = self.fresh_var();
        let zero = format!("{}(0.0, 0.0, 0.0, 0.0)", self.constructor("float4"));
        self.statements
            .push(self.mutable_declaration("float4", &layer_var, &zero));

        for child in children {
            let child_color = self.emit_expr(child)?;
            let c = self.fresh_var();
            self.statements
                .push(self.declaration("float4", &c, &child_color));
            self.statements
                .push(format!("{0} = {1} + {0} * (1.0 - {1}.a);", layer_var, c));
        }

        Ok(layer_var)
    }

    /// Shared logic for sdf/fill and sdf/paint.
    /// If `is_fill` is true, assigns a hit region and sets contextual variables.
    fn emit_sdf_shape_color(
        &mut self,
        sdf_expr: &Expression,
        material_expr: &Expression,
        is_fill: bool,
    ) -> Result<String, CodegenError> {
        let region_id = if is_fill {
            let rid = self.next_region_id;
            self.next_region_id += 1;
            self.current_region_id = Some(rid);
            Some(rid)
        } else {
            None
        };

        // Evaluate the SDF distance
        let dist = self.emit_expr(sdf_expr)?;
        let d = self.fresh_var();
        self.statements.push(self.declaration("float", &d, &dist));

        // AA mask
        let aa = self.fresh_var();
        let aa_expr = format!("max(fwidth({}), 0.001)", d);
        self.statements
            .push(self.declaration("float", &aa, &aa_expr));
        let mask = self.fresh_var();
        let mask_expr = format!("smoothstep({}, -({}), {})", aa, aa, d);
        self.statements
            .push(self.declaration("float", &mask, &mask_expr));

        let material = self.parse_material(material_expr)?;
        let mut scope_bindings = HashMap::from([("d".to_string(), d.clone())]);

        // Emit lighting contribution (normal estimation + optional diffuse/specular)
        // before pushing the scope, so lighting bindings are available in color expr
        let lighting_bindings = if let Some(ref lighting) = material.lighting {
            match self.options.lighting_quality {
                SdfLightingQuality::Full => self.emit_lighting_contribution(sdf_expr, lighting)?,
                SdfLightingQuality::Flat => self.emit_flat_lighting_contribution(lighting),
            }
        } else {
            HashMap::new()
        };
        scope_bindings.extend(lighting_bindings);

        self.scopes.push(scope_bindings);
        self.type_scopes.push(HashMap::new());
        // Register normal as float3 in type scope if present
        if material.lighting.is_some() {
            self.type_scopes
                .last_mut()
                .unwrap()
                .insert("normal".to_string(), "float3");
        }
        let shadow = self.emit_shadow_contribution(sdf_expr, &material, &d)?;
        let color = self.emit_color_expr(material.color_expr)?;
        self.type_scopes.pop();
        self.scopes.pop();
        let clr = self.fresh_var();
        self.statements
            .push(self.declaration("float4", &clr, &color));

        let fill_result = self.fresh_var();
        let fill_expr = format!(
            "{}({}.rgb * {}.a * {}, {}.a * {})",
            self.constructor("float4"),
            clr,
            clr,
            mask,
            clr,
            mask
        );
        self.statements
            .push(self.declaration("float4", &fill_result, &fill_expr));

        let result = self.fresh_var();
        if let Some(shadow) = shadow {
            let result_expr = format!("{} + {} * (1.0 - {}.a)", fill_result, shadow, fill_result);
            self.statements
                .push(self.declaration("float4", &result, &result_expr));
        } else {
            self.statements
                .push(self.declaration("float4", &result, &fill_result));
        }

        // Keep region context active for subsequent sdf/paint siblings
        let _ = region_id;

        Ok(result)
    }

    fn parse_material<'a>(&self, expr: &'a Expression) -> Result<MaterialSpec<'a>, CodegenError> {
        let Expression::List(items) = expr else {
            return Ok(MaterialSpec {
                color_expr: expr,
                shadow: None,
                lighting: None,
            });
        };
        let Some(Expression::Symbol(head)) = items.first() else {
            return Ok(MaterialSpec {
                color_expr: expr,
                shadow: None,
                lighting: None,
            });
        };
        if head != "material" {
            return Ok(MaterialSpec {
                color_expr: expr,
                shadow: None,
                lighting: None,
            });
        }

        let mut color_expr = None;
        let mut shadow_expr = None;
        let mut lighting_expr = None;
        let mut i = 1;
        while i + 1 < items.len() {
            if let Expression::Keyword(key) = &items[i] {
                match key.as_str() {
                    "color" => color_expr = Some(&items[i + 1]),
                    "shadow" => shadow_expr = Some(&items[i + 1]),
                    "lighting" => lighting_expr = Some(&items[i + 1]),
                    _ => {}
                }
                i += 2;
            } else {
                i += 1;
            }
        }

        let Some(color_expr) = color_expr else {
            return Err(CodegenError::UnsupportedExpression(
                "material requires :color".into(),
            ));
        };

        Ok(MaterialSpec {
            color_expr,
            shadow: shadow_expr.map(Self::parse_shadow).transpose()?,
            lighting: lighting_expr.map(Self::parse_lighting).transpose()?,
        })
    }

    fn parse_shadow<'a>(expr: &'a Expression) -> Result<ShadowSpec<'a>, CodegenError> {
        let Expression::List(items) = expr else {
            return Err(CodegenError::UnsupportedExpression(
                "shadow must be a form".into(),
            ));
        };
        let Some(Expression::Symbol(head)) = items.first() else {
            return Err(CodegenError::UnsupportedExpression(
                "shadow head must be a symbol".into(),
            ));
        };
        if head != "shadow" {
            return Err(CodegenError::UnsupportedExpression(
                "material :shadow must use shadow".into(),
            ));
        }

        let mut color_expr = None;
        let mut blur_expr = None;
        let mut offset_expr = None;
        let mut spread_expr = None;
        let mut i = 1;
        while i + 1 < items.len() {
            if let Expression::Keyword(key) = &items[i] {
                match key.as_str() {
                    "color" => color_expr = Some(&items[i + 1]),
                    "blur" => blur_expr = Some(&items[i + 1]),
                    "offset" => offset_expr = Some(&items[i + 1]),
                    "spread" => spread_expr = Some(&items[i + 1]),
                    _ => {}
                }
                i += 2;
            } else {
                i += 1;
            }
        }

        let Some(color_expr) = color_expr else {
            return Err(CodegenError::UnsupportedExpression(
                "shadow requires :color".into(),
            ));
        };
        let Some(blur_expr) = blur_expr else {
            return Err(CodegenError::UnsupportedExpression(
                "shadow requires :blur".into(),
            ));
        };

        Ok(ShadowSpec {
            color_expr,
            blur_expr,
            offset_expr,
            spread_expr,
        })
    }

    fn parse_lighting<'a>(expr: &'a Expression) -> Result<LightingSpec<'a>, CodegenError> {
        let Expression::List(items) = expr else {
            return Err(CodegenError::UnsupportedExpression(
                "lighting must be a form".into(),
            ));
        };
        let Some(Expression::Symbol(head)) = items.first() else {
            return Err(CodegenError::UnsupportedExpression(
                "lighting head must be a symbol".into(),
            ));
        };
        if head != "lighting" {
            return Err(CodegenError::UnsupportedExpression(
                "material :lighting must use lighting".into(),
            ));
        }

        let mut edge_min_expr = None;
        let mut edge_max_expr = None;
        let mut eps_expr = None;
        let mut light_expr = None;
        let mut shininess_expr = None;
        let mut bump_expr = None;
        let mut i = 1;
        while i + 1 < items.len() {
            if let Expression::Keyword(key) = &items[i] {
                match key.as_str() {
                    "edge-min" => edge_min_expr = Some(&items[i + 1]),
                    "edge-max" => edge_max_expr = Some(&items[i + 1]),
                    "eps" => eps_expr = Some(&items[i + 1]),
                    "light" => light_expr = Some(&items[i + 1]),
                    "shininess" => shininess_expr = Some(&items[i + 1]),
                    "bump" => bump_expr = Some(&items[i + 1]),
                    _ => {}
                }
                i += 2;
            } else {
                i += 1;
            }
        }

        let Some(edge_min_expr) = edge_min_expr else {
            return Err(CodegenError::UnsupportedExpression(
                "lighting requires :edge-min".into(),
            ));
        };
        let Some(edge_max_expr) = edge_max_expr else {
            return Err(CodegenError::UnsupportedExpression(
                "lighting requires :edge-max".into(),
            ));
        };

        Ok(LightingSpec {
            edge_min_expr,
            edge_max_expr,
            eps_expr,
            light_expr,
            shininess_expr,
            bump_expr,
        })
    }

    /// Supply neutral bindings for an authored lighting block without evaluating
    /// its field taps or light model. Keeping these names available means flat
    /// quality works for color expressions that use `normal`, `diffuse`, or
    /// `specular`, rather than requiring content-specific alternate materials.
    fn emit_flat_lighting_contribution(
        &mut self,
        lighting: &LightingSpec<'_>,
    ) -> HashMap<String, String> {
        let normal = self.fresh_var();
        let normal_expr = format!("{}(0.0, 0.0, 1.0)", self.constructor("float3"));
        self.statements
            .push(self.declaration("float3", &normal, &normal_expr));

        let mut bindings = HashMap::from([("normal".to_string(), normal)]);
        if lighting.light_expr.is_some() {
            let diffuse = self.fresh_var();
            self.statements
                .push(self.declaration("float", &diffuse, "1.0"));
            bindings.insert("diffuse".to_string(), diffuse);

            let specular = self.fresh_var();
            self.statements
                .push(self.declaration("float", &specular, "0.0"));
            bindings.insert("specular".to_string(), specular);
        }
        bindings
    }

    /// Emit normal estimation and optional diffuse/specular.
    /// Returns a HashMap of variable bindings to inject into the color scope.
    fn emit_lighting_contribution(
        &mut self,
        sdf_expr: &Expression,
        lighting: &LightingSpec<'_>,
    ) -> Result<HashMap<String, String>, CodegenError> {
        let mut bindings = HashMap::new();

        let edge_min = self.emit_expr(lighting.edge_min_expr)?;
        let edge_max = self.emit_expr(lighting.edge_max_expr)?;
        let eps = match lighting.eps_expr {
            Some(expr) => self.emit_expr(expr)?,
            None => "0.01".to_string(),
        };

        // Sample SDF at 4 offset positions, apply smoothstep to create height field.
        // If :bump is provided, evaluate it at each offset and add to the height.
        // This creates surface detail without changing the shape boundary.

        // Right: x + eps
        let right_x = self.fresh_var();
        let right_x_expr = format!("x + {}", eps);
        self.statements
            .push(self.declaration("float", &right_x, &right_x_expr));
        self.scopes
            .push(HashMap::from([("x".to_string(), right_x.clone())]));
        let right_sdf = self.emit_expr(sdf_expr)?;
        let right_bump = if let Some(bump) = lighting.bump_expr {
            Some(self.emit_expr(bump)?)
        } else {
            None
        };
        self.scopes.pop();
        let right = self.fresh_var();
        let right_expr = if let Some(ref rb) = right_bump {
            format!(
                "smoothstep({}, {}, {}) + {}",
                edge_min, edge_max, right_sdf, rb
            )
        } else {
            format!("smoothstep({}, {}, {})", edge_min, edge_max, right_sdf)
        };
        self.statements
            .push(self.declaration("float", &right, &right_expr));

        // Left: x - eps
        let left_x = self.fresh_var();
        let left_x_expr = format!("x - {}", eps);
        self.statements
            .push(self.declaration("float", &left_x, &left_x_expr));
        self.scopes
            .push(HashMap::from([("x".to_string(), left_x.clone())]));
        let left_sdf = self.emit_expr(sdf_expr)?;
        let left_bump = if let Some(bump) = lighting.bump_expr {
            Some(self.emit_expr(bump)?)
        } else {
            None
        };
        self.scopes.pop();
        let left = self.fresh_var();
        let left_expr = if let Some(ref lb) = left_bump {
            format!(
                "smoothstep({}, {}, {}) + {}",
                edge_min, edge_max, left_sdf, lb
            )
        } else {
            format!("smoothstep({}, {}, {})", edge_min, edge_max, left_sdf)
        };
        self.statements
            .push(self.declaration("float", &left, &left_expr));

        // Up: y + eps
        let up_y = self.fresh_var();
        let up_y_expr = format!("y + {}", eps);
        self.statements
            .push(self.declaration("float", &up_y, &up_y_expr));
        self.scopes
            .push(HashMap::from([("y".to_string(), up_y.clone())]));
        let up_sdf = self.emit_expr(sdf_expr)?;
        let up_bump = if let Some(bump) = lighting.bump_expr {
            Some(self.emit_expr(bump)?)
        } else {
            None
        };
        self.scopes.pop();
        let up = self.fresh_var();
        let up_expr = if let Some(ref ub) = up_bump {
            format!(
                "smoothstep({}, {}, {}) + {}",
                edge_min, edge_max, up_sdf, ub
            )
        } else {
            format!("smoothstep({}, {}, {})", edge_min, edge_max, up_sdf)
        };
        self.statements
            .push(self.declaration("float", &up, &up_expr));

        // Down: y - eps
        let down_y = self.fresh_var();
        let down_y_expr = format!("y - {}", eps);
        self.statements
            .push(self.declaration("float", &down_y, &down_y_expr));
        self.scopes
            .push(HashMap::from([("y".to_string(), down_y.clone())]));
        let down_sdf = self.emit_expr(sdf_expr)?;
        let down_bump = if let Some(bump) = lighting.bump_expr {
            Some(self.emit_expr(bump)?)
        } else {
            None
        };
        self.scopes.pop();
        let down = self.fresh_var();
        let down_expr = if let Some(ref db) = down_bump {
            format!(
                "smoothstep({}, {}, {}) + {}",
                edge_min, edge_max, down_sdf, db
            )
        } else {
            format!("smoothstep({}, {}, {})", edge_min, edge_max, down_sdf)
        };
        self.statements
            .push(self.declaration("float", &down, &down_expr));

        // Central differences → normal
        let dx = self.fresh_var();
        let dx_expr = format!("({} - {}) / (2.0 * {})", right, left, eps);
        self.statements
            .push(self.declaration("float", &dx, &dx_expr));
        let dy = self.fresh_var();
        let dy_expr = format!("({} - {}) / (2.0 * {})", up, down, eps);
        self.statements
            .push(self.declaration("float", &dy, &dy_expr));
        let normal = self.fresh_var();
        let normal_expr = format!(
            "normalize({}({}, {}, 1.0))",
            self.constructor("float3"),
            dx,
            dy
        );
        self.statements
            .push(self.declaration("float3", &normal, &normal_expr));
        self.type_scopes
            .last_mut()
            .map(|s| s.insert("normal".to_string(), "float3"));
        bindings.insert("normal".to_string(), normal.clone());

        // If :light is provided, also compute diffuse and specular
        if let Some(light_expr) = lighting.light_expr {
            let light = self.emit_expr(light_expr)?;
            let light_var = self.fresh_var();
            let light_expr = format!("normalize({})", light);
            self.statements
                .push(self.declaration("float3", &light_var, &light_expr));

            // Diffuse: max(0, dot(normal, light))
            let diffuse = self.fresh_var();
            let diffuse_expr = format!("max(0.0, dot({}, {}))", normal, light_var);
            self.statements
                .push(self.declaration("float", &diffuse, &diffuse_expr));
            bindings.insert("diffuse".to_string(), diffuse);

            // Specular: Blinn-Phong
            let shininess = match lighting.shininess_expr {
                Some(expr) => self.emit_expr(expr)?,
                None => "48.0".to_string(),
            };
            let half_vec = self.fresh_var();
            let half_expr = format!(
                "normalize({} + {}(0.0, 0.0, 1.0))",
                light_var,
                self.constructor("float3")
            );
            self.statements
                .push(self.declaration("float3", &half_vec, &half_expr));
            let specular = self.fresh_var();
            let specular_expr = format!(
                "pow(max(0.0, dot({}, {})), {})",
                normal, half_vec, shininess
            );
            self.statements
                .push(self.declaration("float", &specular, &specular_expr));
            bindings.insert("specular".to_string(), specular);
        }

        Ok(bindings)
    }

    fn emit_shadow_contribution(
        &mut self,
        sdf_expr: &Expression,
        material: &MaterialSpec<'_>,
        d: &str,
    ) -> Result<Option<String>, CodegenError> {
        let Some(shadow) = &material.shadow else {
            return Ok(None);
        };

        let default_offset_expr = Expression::List(vec![
            Expression::Symbol("vec2".into()),
            Expression::Number(0.0),
            Expression::Number(0.0),
        ]);
        let offset = match shadow.offset_expr {
            Some(expr) => self.emit_expr(expr)?,
            None => self.emit_expr(&default_offset_expr)?,
        };
        let offset_var = self.fresh_var();
        self.statements
            .push(self.declaration("float2", &offset_var, &offset));

        let shadow_x = self.fresh_var();
        let shadow_x_expr = format!("x - {}.x", offset_var);
        self.statements
            .push(self.declaration("float", &shadow_x, &shadow_x_expr));
        let shadow_y = self.fresh_var();
        let shadow_y_expr = format!("y - {}.y", offset_var);
        self.statements
            .push(self.declaration("float", &shadow_y, &shadow_y_expr));

        self.scopes.push(HashMap::from([
            ("x".to_string(), shadow_x.clone()),
            ("y".to_string(), shadow_y.clone()),
            ("d".to_string(), d.to_string()),
        ]));
        let shadow_dist_expr = self.emit_expr(sdf_expr)?;
        let shadow_color_expr = self.emit_color_expr(shadow.color_expr)?;
        let blur_expr = self.emit_expr(shadow.blur_expr)?;
        let spread_expr = match shadow.spread_expr {
            Some(expr) => self.emit_expr(expr)?,
            None => "0.0".to_string(),
        };
        self.scopes.pop();

        let shadow_d = self.fresh_var();
        let shadow_d_expr = format!("({} - {})", shadow_dist_expr, spread_expr);
        self.statements
            .push(self.declaration("float", &shadow_d, &shadow_d_expr));
        let shadow_soft = self.fresh_var();
        let shadow_soft_expr = format!("max(max({}, fwidth({})), 0.001)", blur_expr, shadow_d);
        self.statements
            .push(self.declaration("float", &shadow_soft, &shadow_soft_expr));
        let shadow_mask = self.fresh_var();
        let shadow_mask_expr = format!(
            "smoothstep({}, -({}), {})",
            shadow_soft, shadow_soft, shadow_d
        );
        self.statements
            .push(self.declaration("float", &shadow_mask, &shadow_mask_expr));
        let shadow_color = self.fresh_var();
        self.statements
            .push(self.declaration("float4", &shadow_color, &shadow_color_expr));
        let shadow_result = self.fresh_var();
        let shadow_result_expr = format!(
            "{}({}.rgb * {}.a * {}, {}.a * {})",
            self.constructor("float4"),
            shadow_color,
            shadow_color,
            shadow_mask,
            shadow_color,
            shadow_mask
        );
        self.statements
            .push(self.declaration("float4", &shadow_result, &shadow_result_expr));
        Ok(Some(shadow_result))
    }

    /// Named interactive shape with optional independent hit geometry.
    fn emit_sdf_region(&mut self, args: &[Expression]) -> Result<String, CodegenError> {
        if !(args.len() == 3 || args.len() == 4)
            || !matches!(args.first(), Some(Expression::Keyword(_))) {
            return Err(CodegenError::UnsupportedExpression(
                "sdf/region requires (:name visible-sdf material [hit-sdf])".into(),
            ));
        }
        // Validate hit geometry against the shader language too. The GPU
        // optimizer removes this unused calculation; CPU hit testing uses it.
        if let Some(hit_shape) = args.get(3) { self.emit_expr(hit_shape)?; }
        self.emit_sdf_shape_color(&args[1], &args[2], true)
    }

    fn emit_sdf_fill(&mut self, args: &[Expression]) -> Result<String, CodegenError> {
        if args.len() < 2 {
            return Err(CodegenError::UnsupportedExpression(
                "sdf/fill requires (sdf-expr color-expr)".into(),
            ));
        }
        self.emit_sdf_shape_color(&args[0], &args[1], true)
    }

    fn emit_sdf_paint(&mut self, args: &[Expression]) -> Result<String, CodegenError> {
        if args.len() < 2 {
            return Err(CodegenError::UnsupportedExpression(
                "sdf/paint requires (sdf-expr color-expr)".into(),
            ));
        }
        self.emit_sdf_shape_color(&args[0], &args[1], false)
    }

    fn emit_sdf_stroke(&mut self, args: &[Expression]) -> Result<String, CodegenError> {
        if args.len() < 3 {
            return Err(CodegenError::UnsupportedExpression(
                "sdf/stroke requires (sdf-expr width color-expr)".into(),
            ));
        }

        // Evaluate the SDF distance
        let dist = self.emit_expr(&args[0])?;
        let d = self.fresh_var();
        self.statements.push(self.declaration("float", &d, &dist));

        // Convert to stroke: abs(d) - width
        let width = self.emit_expr(&args[1])?;
        let stroke_d = self.fresh_var();
        let stroke_expr = format!("abs({}) - {}", d, width);
        self.statements
            .push(self.declaration("float", &stroke_d, &stroke_expr));

        // AA mask
        let aa = self.fresh_var();
        let aa_expr = format!("max(fwidth({}), 0.001)", stroke_d);
        self.statements
            .push(self.declaration("float", &aa, &aa_expr));
        let mask = self.fresh_var();
        let mask_expr = format!("smoothstep({}, -({}), {})", aa, aa, stroke_d);
        self.statements
            .push(self.declaration("float", &mask, &mask_expr));

        // Evaluate color
        let color = self.emit_color_expr(&args[2])?;
        let clr = self.fresh_var();
        self.statements
            .push(self.declaration("float4", &clr, &color));

        // Premultiplied alpha output
        let result = self.fresh_var();
        let result_expr = format!(
            "{}({}.rgb * {}.a * {}, {}.a * {})",
            self.constructor("float4"),
            clr,
            clr,
            mask,
            clr,
            mask
        );
        self.statements
            .push(self.declaration("float4", &result, &result_expr));

        Ok(result)
    }

    fn emit_let(&mut self, args: &[Expression]) -> Result<String, CodegenError> {
        if args.len() < 2 {
            return Err(CodegenError::UnsupportedExpression(
                "let needs bindings and body".into(),
            ));
        }
        let Expression::List(bindings) = &args[0] else {
            return Err(CodegenError::UnsupportedExpression(
                "let bindings must be a list".into(),
            ));
        };

        self.scopes.push(HashMap::new());
        self.type_scopes.push(HashMap::new());
        for binding in bindings {
            let Expression::List(pair) = binding else {
                return Err(CodegenError::UnsupportedExpression(
                    "let binding must be a pair".into(),
                ));
            };
            if pair.len() != 2 {
                return Err(CodegenError::UnsupportedExpression(
                    "let binding must have exactly 2 elements".into(),
                ));
            }
            let Expression::Symbol(name) = &pair[0] else {
                return Err(CodegenError::UnsupportedExpression(
                    "let binding name must be a symbol".into(),
                ));
            };

            // Emit value before inserting binding (sequential let: sees prior bindings only)
            let val = self.emit_expr(&pair[1])?;
            let var = self.fresh_var();
            let type_name = if self.language == ShaderLanguage::Wgsl && self.expr_is_bool(&pair[1])
            {
                "bool"
            } else {
                self.expr_type(&pair[1]).unwrap_or("float")
            };
            self.statements
                .push(self.declaration(type_name, &var, &val));
            self.scopes.last_mut().unwrap().insert(name.clone(), var);
            if type_name != "float" {
                self.type_scopes
                    .last_mut()
                    .unwrap()
                    .insert(name.clone(), type_name);
            }
        }

        let body = self.emit_body(&args[1..])?;
        self.scopes.pop();
        self.type_scopes.pop();
        Ok(body)
    }

    fn emit_if(&mut self, args: &[Expression]) -> Result<String, CodegenError> {
        if args.len() < 3 {
            return Err(CodegenError::UnsupportedExpression(
                "if needs 3 args".into(),
            ));
        }
        let cond = match self.language {
            ShaderLanguage::Metal => self.emit_expr(&args[0])?,
            ShaderLanguage::Wgsl => self.emit_condition(&args[0])?,
        };
        let then = self.emit_expr(&args[1])?;
        let else_ = self.emit_expr(&args[2])?;
        match self.language {
            ShaderLanguage::Metal => Ok(format!("(({}) ? ({}) : ({}))", cond, then, else_)),
            ShaderLanguage::Wgsl => Ok(format!("select(({}), ({}), ({}))", else_, then, cond)),
        }
    }

    fn emit_do(&mut self, args: &[Expression]) -> Result<String, CodegenError> {
        self.emit_body(args)
    }

    /// Bounded loop over an integer range `0 .. min(count, max_iters)`:
    /// `(sdf/fold (i count max-iters) (acc init-expr) step-expr)`
    ///
    /// Binds `i` as a `float` (so array indexing `(arr i)` and float math work
    /// seamlessly) and mutates `acc` (any `float`/`float2`/`float3`/`float4`
    /// inferred from `init-expr`) to the result of `step-expr` each iteration.
    fn emit_sdf_fold(&mut self, args: &[Expression]) -> Result<String, CodegenError> {
        const MAX_FOLD_ITERS: u32 = 256;
        if args.len() != 3 {
            return Err(CodegenError::UnsupportedExpression(
                "sdf/fold requires ((i count max-iters) (acc init) step)".into(),
            ));
        }
        let Expression::List(iter_spec) = &args[0] else {
            return Err(CodegenError::UnsupportedExpression(
                "sdf/fold iter spec must be (i count max-iters)".into(),
            ));
        };
        if iter_spec.len() != 3 {
            return Err(CodegenError::UnsupportedExpression(
                "sdf/fold iter spec must be (i count max-iters)".into(),
            ));
        }
        let Expression::Symbol(idx_name) = &iter_spec[0] else {
            return Err(CodegenError::UnsupportedExpression(
                "sdf/fold loop variable must be a symbol".into(),
            ));
        };
        let Expression::Number(max_raw) = &iter_spec[2] else {
            return Err(CodegenError::UnsupportedExpression(
                "sdf/fold max-iters must be a positive integer literal".into(),
            ));
        };
        if !max_raw.is_finite()
            || *max_raw < 1.0
            || max_raw.fract() != 0.0
            || *max_raw > MAX_FOLD_ITERS as f64
        {
            return Err(CodegenError::UnsupportedExpression(format!(
                "sdf/fold max-iters must be an integer in 1..={MAX_FOLD_ITERS}"
            )));
        }
        let max_iters = *max_raw as u32;

        let Expression::List(acc_spec) = &args[1] else {
            return Err(CodegenError::UnsupportedExpression(
                "sdf/fold accumulator spec must be (acc init)".into(),
            ));
        };
        if acc_spec.len() != 2 {
            return Err(CodegenError::UnsupportedExpression(
                "sdf/fold accumulator spec must be (acc init)".into(),
            ));
        }
        let Expression::Symbol(acc_name) = &acc_spec[0] else {
            return Err(CodegenError::UnsupportedExpression(
                "sdf/fold accumulator name must be a symbol".into(),
            ));
        };

        let count_expr = self.emit_expr(&iter_spec[1])?;
        let count_var = self.fresh_var();
        let uint = self.uint_cast();
        match self.language {
            ShaderLanguage::Metal => self.statements.push(format!(
                "uint {count_var} = min({uint}(max({count_expr}, 0.0)), {max_iters}u);"
            )),
            ShaderLanguage::Wgsl => self.statements.push(format!(
                "let {count_var}: u32 = min({uint}(max({count_expr}, 0.0)), {max_iters}u);"
            )),
        }

        let acc_type = self.expr_type(&acc_spec[1]).unwrap_or("float");
        let init_val = self.emit_expr(&acc_spec[1])?;
        let acc_var = self.fresh_var();
        self.statements
            .push(self.mutable_declaration(acc_type, &acc_var, &init_val));

        let loop_var = self.fresh_var();
        let idx_var = self.fresh_var();
        match self.language {
            ShaderLanguage::Metal => {
                self.statements.push(format!(
                    "for (uint {loop_var} = 0u; {loop_var} < {max_iters}u; {loop_var}++) {{"
                ));
                self.statements
                    .push(format!("if ({loop_var} >= {count_var}) {{ break; }}"));
                self.statements
                    .push(format!("float {idx_var} = float({loop_var});"));
            }
            ShaderLanguage::Wgsl => {
                self.statements.push(format!(
                    "for (var {loop_var}: u32 = 0u; {loop_var} < {max_iters}u; {loop_var} = {loop_var} + 1u) {{"
                ));
                self.statements
                    .push(format!("if ({loop_var} >= {count_var}) {{ break; }}"));
                self.statements
                    .push(format!("let {idx_var}: f32 = f32({loop_var});"));
            }
        }

        let mut scope = HashMap::new();
        scope.insert(idx_name.clone(), idx_var);
        scope.insert(acc_name.clone(), acc_var.clone());
        self.scopes.push(scope);

        let mut type_scope = HashMap::new();
        if acc_type != "float" {
            type_scope.insert(acc_name.clone(), acc_type);
        }
        self.type_scopes.push(type_scope);

        let step_val = self.emit_expr(&args[2])?;
        self.statements.push(format!("{acc_var} = {step_val};"));
        self.statements.push("}".to_string());

        self.scopes.pop();
        self.type_scopes.pop();

        Ok(acc_var)
    }

    fn emit_body(&mut self, exprs: &[Expression]) -> Result<String, CodegenError> {
        if exprs.is_empty() {
            return Ok("0.0".to_string());
        }
        // Emit all but last as statements (side effects only in let bindings)
        // Last expression is the return value
        let mut result = String::new();
        for expr in exprs {
            result = self.emit_expr(expr)?;
        }
        Ok(result)
    }

    fn emit_arithmetic(&mut self, op: &str, args: &[Expression]) -> Result<String, CodegenError> {
        if args.is_empty() {
            return Ok("0.0".to_string());
        }
        if args.len() == 1 && op == "-" {
            let a = self.emit_expr(&args[0])?;
            return Ok(format!("(-({}))", a));
        }
        let first = self.emit_expr(&args[0])?;
        if args.len() == 1 {
            return Ok(first);
        }
        let mut result = first;
        for arg in &args[1..] {
            let rhs = self.emit_expr(arg)?;
            result = format!("({} {} {})", result, op, rhs);
        }
        Ok(result)
    }

    fn emit_binary_op(&mut self, op: &str, args: &[Expression]) -> Result<String, CodegenError> {
        if args.len() != 2 {
            return Err(CodegenError::UnsupportedExpression(format!(
                "{} requires 2 args",
                op
            )));
        }
        let a = self.emit_expr(&args[0])?;
        let b = self.emit_expr(&args[1])?;
        Ok(format!("({} {} {})", a, op, b))
    }

    fn emit_variadic_func(
        &mut self,
        name: &str,
        args: &[Expression],
    ) -> Result<String, CodegenError> {
        if args.len() < 2 {
            if args.len() == 1 {
                return self.emit_expr(&args[0]);
            }
            return Err(CodegenError::UnsupportedExpression(format!(
                "{} needs at least 1 arg",
                name
            )));
        }
        let first = self.emit_expr(&args[0])?;
        let mut result = first;
        for arg in &args[1..] {
            let rhs = self.emit_expr(arg)?;
            result = format!("{}({}, {})", name, result, rhs);
        }
        Ok(result)
    }

    fn emit_func_call(
        &mut self,
        metal_name: &str,
        args: &[Expression],
    ) -> Result<String, CodegenError> {
        let mut parts = Vec::new();
        for arg in args {
            parts.push(self.emit_expr(arg)?);
        }
        Ok(format!("{}({})", metal_name, parts.join(", ")))
    }

    /// `(clamp v lo hi)`. WGSL has no overload for a vector between scalar
    /// bounds, so they are splatted to its width; Metal converts them.
    fn emit_clamp(&mut self, args: &[Expression]) -> Result<String, CodegenError> {
        let vector = args
            .first()
            .and_then(|value| self.expr_type(value))
            .filter(|type_name| vector_width(type_name) > 1);
        let (ShaderLanguage::Wgsl, Some(vector)) = (self.language, vector) else {
            return self.emit_func_call("clamp", args);
        };
        let mut parts = Vec::new();
        for (index, arg) in args.iter().enumerate() {
            let part = self.emit_expr(arg)?;
            let scalar = self.expr_type(arg).is_none_or(|type_name| vector_width(type_name) <= 1);
            parts.push(if index > 0 && scalar {
                format!("{}({part})", self.type_name(vector))
            } else {
                part
            });
        }
        Ok(format!("clamp({})", parts.join(", ")))
    }

    fn emit_mix(&mut self, args: &[Expression]) -> Result<String, CodegenError> {
        if args.len() != 3 {
            return Err(CodegenError::UnsupportedExpression(
                "mix requires 3 args".into(),
            ));
        }
        let a = self.emit_expr(&args[0])?;
        let b = self.emit_expr(&args[1])?;
        let t = self.emit_expr(&args[2])?;
        Ok(format!("(({}) + ((({}) - ({})) * ({})))", a, b, a, t))
    }
}

/// Format an f64 as a Metal float literal.
fn format_float(n: f64) -> String {
    if n == n.trunc() && n.abs() < 1e15 {
        // Integer-valued: emit as "1.0" not "1"
        format!("{:.1}", n)
    } else {
        // Use enough precision without trailing zeros
        let s = format!("{}", n);
        if s.contains('.') || s.contains('e') || s.contains('E') {
            s
        } else {
            format!("{}.0", s)
        }
    }
}

/// Components of a shader type: 1 for `float` (and anything else).
fn vector_width(type_name: &str) -> usize {
    match type_name {
        "float2" => 2,
        "float3" => 3,
        "float4" => 4,
        _ => 1,
    }
}

fn expr_returns_float4(expr: &Expression) -> bool {
    returns_float4_with(expr, &mut Vec::new())
}

/// [`expr_returns_float4`] with `scope` the `let` names in scope, innermost
/// last, each with whether it is bound to a colour.
fn returns_float4_with<'a>(expr: &'a Expression, scope: &mut Vec<(&'a str, bool)>) -> bool {
    match expr {
        Expression::Keyword(_) => true,
        Expression::Symbol(name) => match scope.iter().rev().find(|(bound, _)| bound == name) {
            Some(&(_, color)) => color,
            None => is_color_symbol(name),
        },
        Expression::List(items) if items.is_empty() => false,
        Expression::List(items) => {
            let Some(Expression::Symbol(head)) = items.first() else {
                return false;
            };
            match head.as_str() {
                "vec4" | "rgba" | "sdf/region" | "sdf/fill" | "sdf/paint" | "sdf/stroke" | "sdf/stroke-px" | "sdf/layer" => true,
                "let" => {
                    // Bindings are sequential: each sees the colours before it.
                    let outer = scope.len();
                    if let Some(Expression::List(bindings)) = items.get(1) {
                        for binding in bindings {
                            if let Expression::List(pair) = binding
                                && let [Expression::Symbol(name), value] = pair.as_slice()
                            {
                                let color = returns_float4_with(value, scope);
                                scope.push((name, color));
                            }
                        }
                    }
                    let returns = items.len() > 2
                        && items.last().is_some_and(|body| returns_float4_with(body, scope));
                    scope.truncate(outer);
                    returns
                }
                "do" => items.last().is_some_and(|body| returns_float4_with(body, scope)),
                "sdf/fold" => match items.get(2) {
                    Some(Expression::List(acc_pair)) if acc_pair.len() == 2 => {
                        returns_float4_with(&acc_pair[1], scope)
                    }
                    _ => false,
                },
                // As `expr_type`: the then branch or the else, the first
                // operand or (for `mix`) the second.
                "if" => items.iter().skip(2).take(2).any(|branch| returns_float4_with(branch, scope)),
                "mix" => items.iter().skip(1).take(2).any(|operand| returns_float4_with(operand, scope)),
                // A colour scaled or offset: `(* slot-color (rgba k k k 1))`.
                "+" | "-" | "*" | "/" => {
                    items.get(1).is_some_and(|first| returns_float4_with(first, scope))
                }
                head if shading::is_color_form(head) => true,
                _ => false,
            }
        }
        _ => false,
    }
}

/// Convert a runtime Value (from a quoted form) back into an Expression for codegen.
pub fn value_to_expression(val: &Value) -> Result<Expression, CodegenError> {
    match val {
        Value::Number(n) => Ok(Expression::Number(*n)),
        Value::Symbol(s) => Ok(Expression::Symbol(s.clone())),
        Value::Keyword(s) => Ok(Expression::Keyword(s.clone())),
        Value::String(s) => Ok(Expression::String(s.clone())),
        Value::List(items) => {
            let exprs: Result<Vec<_>, _> = items
                .iter()
                .map(|item| value_to_expression(&item.borrow()))
                .collect();
            Ok(Expression::List(exprs?))
        }
        Value::Bool(true) => Ok(Expression::Symbol("true".into())),
        Value::Bool(false) => Ok(Expression::Symbol("false".into())),
        Value::Nil => Ok(Expression::Symbol("nil".into())),
        _ => Err(CodegenError::UnsupportedExpression(format!(
            "cannot convert {:?} to expression",
            val
        ))),
    }
}

/// Result of SDF shader compilation.
pub struct SdfShaderOutput {
    pub shader_source: String,
    pub region_count: usize,
}

/// A shader identifier for a state uniform name: `-` becomes `_`, and the
/// `.` of an instance field (`step.active`, kind-bindings spec §7.3) `__`.
fn metal_safe_symbol(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for ch in name.chars() {
        match ch {
            '.' => out.push_str("__"),
            ch if ch.is_ascii_alphanumeric() || ch == '_' => out.push(ch),
            _ => out.push('_'),
        }
    }
    out
}

/// The three float uniforms an `:rgb` field takes, named `<base>|r`,
/// `<base>|g`, `<base>|b` (`|` never appears in a Lisp symbol). The shader
/// reads them together as the `float3` uniform `<base>` (`track.color`).
pub const RGB_UNIFORM_COMPONENTS: [&str; 3] = ["r", "g", "b"];
const RGB_UNIFORM_SEPARATOR: char = '|';

pub fn rgb_uniform_name(base: &str, component: &str) -> String {
    format!("{base}{RGB_UNIFORM_SEPARATOR}{component}")
}

/// The `float3` base of an `:rgb` field's first (`r`) uniform name:
/// `track.color` for `track.color|r`, `None` for any other name.
pub fn rgb_uniform_base(name: &str) -> Option<&str> {
    name.strip_suffix(RGB_UNIFORM_COMPONENTS[0])?
        .strip_suffix(RGB_UNIFORM_SEPARATOR)
}

/// The `float3` bases of the `:rgb` uniforms among `names`.
fn uniform_vec3_bases<'a>(names: impl Iterator<Item = &'a String>) -> impl Iterator<Item = String> {
    names.filter_map(|name| rgb_uniform_base(name).map(str::to_string))
}

/// Two state uniform names that compile to one shader identifier
/// (`sdf_state_<name>`): a scalar `a__b` and a field `a.b`, or
/// `lane.color|r` and `lane.color-r`. Checked over the float names and the
/// `float3` bases of `:rgb` fields.
pub fn uniform_identifier_collision(state_symbols: &[String]) -> Option<(String, String)> {
    let mut seen: HashMap<String, &str> = HashMap::new();
    let bases: Vec<String> = uniform_vec3_bases(state_symbols.iter()).collect();
    for name in state_symbols.iter().chain(&bases) {
        if let Some(previous) = seen.insert(metal_safe_symbol(name), name)
            && previous != name
        {
            return Some((previous.to_string(), name.clone()));
        }
    }
    None
}

fn uniform_layout(state_symbols: &[String]) -> HashMap<String, String> {
    let mut layout: HashMap<String, String> = state_symbols
        .iter()
        .map(|name| {
            (
                name.clone(),
                format!("sdf_state_{}", metal_safe_symbol(name)),
            )
        })
        .collect();
    for base in uniform_vec3_bases(state_symbols.iter()) {
        let identifier = format!("sdf_state_{}", metal_safe_symbol(&base));
        layout.insert(base, identifier);
    }
    layout
}

/// One `<type> sdf_state_<name> = <input>.uniform_<r>.<c>;` line per state
/// float, then one `float3` per `:rgb` uniform over its three components.
fn emit_uniform_declarations(
    shader: &mut String,
    state_symbols: &[String],
    language: ShaderLanguage,
) {
    let input = match language {
        ShaderLanguage::Metal => "in",
        ShaderLanguage::Wgsl => "input",
    };
    emit_uniform_declarations_from(shader, state_symbols, language, |idx| {
        let register = match idx / 4 {
            0 => "uniform_a",
            1 => "uniform_b",
            2 => "uniform_c",
            _ => "uniform_d",
        };
        format!("{input}.{register}.{}", ["x", "y", "z", "w"][idx % 4])
    });
}

/// [`emit_uniform_declarations`] with float `idx` read from `source(idx)`,
/// then one `float3` per `:rgb` uniform over its three components.
fn emit_uniform_declarations_from(
    shader: &mut String,
    state_symbols: &[String],
    language: ShaderLanguage,
    source: impl Fn(usize) -> String,
) {
    for (idx, name) in state_symbols.iter().enumerate() {
        let value = source(idx);
        let name = metal_safe_symbol(name);
        match language {
            ShaderLanguage::Metal => writeln!(shader, "    float sdf_state_{name} = {value};"),
            ShaderLanguage::Wgsl => writeln!(shader, "    let sdf_state_{name}: f32 = {value};"),
        }
        .unwrap();
    }
    for base in uniform_vec3_bases(state_symbols.iter()) {
        let [r, g, b] = RGB_UNIFORM_COMPONENTS
            .map(|component| metal_safe_symbol(&rgb_uniform_name(&base, component)));
        let base = metal_safe_symbol(&base);
        match language {
            ShaderLanguage::Metal => writeln!(
                shader,
                "    float3 sdf_state_{base} = float3(sdf_state_{r}, sdf_state_{g}, sdf_state_{b});"
            ),
            ShaderLanguage::Wgsl => writeln!(
                shader,
                "    let sdf_state_{base}: vec3<f32> = vec3<f32>(sdf_state_{r}, sdf_state_{g}, sdf_state_{b});"
            ),
        }
        .unwrap();
    }
}

/// Visit every symbol `expr` reads with the `let` scopes around it
/// (`scopes`, innermost last): `visit(name, scopes)` decides what a
/// binding shadows. A `let` binding's value is walked in the outer scope.
pub fn walk_free_symbols(
    expr: &Expression,
    scopes: &mut Vec<HashSet<String>>,
    visit: &mut impl FnMut(&str, &[HashSet<String>]),
) {
    match expr {
        Expression::Symbol(name) => visit(name, scopes),
        Expression::List(items) if !items.is_empty() => {
            if let Some(Expression::Symbol(head)) = items.first()
                && head == "let"
                && items.len() >= 3
                && let Expression::List(bindings) = &items[1]
            {
                let mut scope = HashSet::new();
                for binding in bindings {
                    let Expression::List(parts) = binding else {
                        continue;
                    };
                    if parts.len() != 2 {
                        continue;
                    }
                    walk_free_symbols(&parts[1], scopes, visit);
                    if let Expression::Symbol(name) = &parts[0] {
                        scope.insert(name.clone());
                    }
                }
                scopes.push(scope);
                for body in &items[2..] {
                    walk_free_symbols(body, scopes, visit);
                }
                scopes.pop();
                return;
            }
            if let Some(Expression::Symbol(head)) = items.first()
                && head == "sdf/fold"
                && items.len() == 4
                && let Expression::List(iter_spec) = &items[1]
                && iter_spec.len() == 3
                && let Expression::List(acc_spec) = &items[2]
                && acc_spec.len() == 2
            {
                walk_free_symbols(&iter_spec[1], scopes, visit);
                walk_free_symbols(&acc_spec[1], scopes, visit);
                let mut scope = HashSet::new();
                if let Expression::Symbol(idx_name) = &iter_spec[0] {
                    scope.insert(idx_name.clone());
                }
                if let Expression::Symbol(acc_name) = &acc_spec[0] {
                    scope.insert(acc_name.clone());
                }
                scopes.push(scope);
                walk_free_symbols(&items[3], scopes, visit);
                scopes.pop();
                return;
            }

            for arg in items.iter().skip(1) {
                walk_free_symbols(arg, scopes, visit);
            }
        }
        _ => {}
    }
}

/// The names every shader binds itself (coordinates, time, hit state),
/// which never name a state uniform.
pub fn builtin_shader_symbols() -> HashSet<String> {
    HashSet::from([
        "x".to_string(),
        "y".to_string(),
        "d".to_string(),
        "value_t".to_string(),
        "itime".to_string(),
        "aspect".to_string(),
        "design-px".to_string(),
        "hit/hover".to_string(),
        "hit/active".to_string(),
        "hit/region".to_string(),
        "input-color".to_string(),
        SLOT_COLOR_SYMBOL.to_string(),
        SECOND_COLOR_SYMBOL.to_string(),
    ])
}

pub fn collect_state_symbols(expr: &Expression, state_bindings: &HashSet<String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    walk_free_symbols(
        expr,
        &mut vec![builtin_shader_symbols()],
        &mut |name, scopes| {
            if state_bindings.contains(name)
                && !scopes.iter().any(|scope| scope.contains(name))
                && !out.iter().any(|existing| existing == name)
            {
                out.push(name.to_string());
            }
        },
    );
    out
}

/// Compile a macro-expanded SDF expression into a complete Metal fragment shader.
///
/// Supports both single-SDF expressions (returns distance-based rendering)
/// and `sdf/layer` expressions (returns composited multi-shape rendering with hit regions).
pub fn compile_sdf_to_metal(expr: &Expression) -> Result<SdfShaderOutput, CodegenError> {
    compile_sdf_to_metal_with_options(expr, SdfShaderOptions::default())
}

pub fn compile_sdf_to_metal_with_options(
    expr: &Expression,
    options: SdfShaderOptions,
) -> Result<SdfShaderOutput, CodegenError> {
    compile_sdf_to_metal_with_state_and_options(expr, &[], options)
}

pub fn compile_sdf_to_metal_with_state(
    expr: &Expression,
    state_symbols: &[String],
) -> Result<SdfShaderOutput, CodegenError> {
    compile_sdf_to_metal_with_state_and_options(expr, state_symbols, SdfShaderOptions::default())
}

pub fn compile_sdf_to_metal_with_state_and_options(
    expr: &Expression,
    state_symbols: &[String],
    options: SdfShaderOptions,
) -> Result<SdfShaderOutput, CodegenError> {
    compile_sdf_to_metal_with_state_theme_and_options(
        expr,
        state_symbols,
        theme::current(),
        options,
    )
}

/// A 2-D widget shader with array states (`arrays.rs`): `state_symbols` ends
/// with [`sdf_array_uniforms`].
pub fn compile_sdf_to_metal_with_arrays(
    expr: &Expression,
    state_symbols: &[String],
    arrays: &[MeshArrayState],
    options: SdfShaderOptions,
) -> Result<SdfShaderOutput, CodegenError> {
    compile_sdf_to_metal_full(expr, state_symbols, arrays, theme::current(), options)
}

/// The WGSL counterpart of [`compile_sdf_to_metal_with_arrays`].
pub fn compile_sdf_to_wgsl_with_arrays(
    expr: &Expression,
    state_symbols: &[String],
    arrays: &[MeshArrayState],
    options: SdfShaderOptions,
) -> Result<SdfShaderOutput, CodegenError> {
    compile_sdf_to_wgsl_full(expr, state_symbols, arrays, theme::current(), options)
}

/// Same as [`compile_sdf_to_metal_with_state`], but against an explicit theme
/// instead of the process-global one. Tests use this so a concurrently running
/// test that swaps the active theme cannot perturb their output.
fn compile_sdf_to_metal_with_state_and_theme(
    expr: &Expression,
    state_symbols: &[String],
    theme: theme::Theme,
) -> Result<SdfShaderOutput, CodegenError> {
    compile_sdf_to_metal_with_state_theme_and_options(
        expr,
        state_symbols,
        theme,
        SdfShaderOptions::default(),
    )
}

/// `box_mask`: 1, or for a widget painting a rounded box's background
/// (`box_clip` > 0, the box's normalized corner radius) the box's rounded
/// shape, with the box shader's own geometry and edge so the two line up.
/// Computed unconditionally: `fwidth` needs uniform control flow. With
/// `skip` it is just 1.
fn emit_box_clip_mask(shader: &mut String, language: ShaderLanguage, skip: bool) {
    let lines: &[&str] = match (language, skip) {
        (ShaderLanguage::Metal, true) => &["float box_mask = 1.0;"],
        (ShaderLanguage::Wgsl, true) => &["let box_mask: f32 = 1.0;"],
        (ShaderLanguage::Metal, false) => &[
            "float2 box_p = float2((logical_uv.x - 0.5) * 2.0 * aspect, (logical_uv.y - 0.5) * 2.0);",
            "float box_r = min(in.box_clip, min(aspect, 1.0));",
            "float box_d = sdf_rounded_rect(box_p, float2(aspect, 1.0), box_r);",
            "float box_edge = fwidth(box_d) * 1.2;",
            "float box_mask = in.box_clip > 0.0 ? smoothstep(box_edge, -box_edge, box_d) : 1.0;",
        ],
        (ShaderLanguage::Wgsl, false) => &[
            "let box_p: vec2<f32> = vec2<f32>((logical_uv.x - 0.5) * 2.0 * aspect, (logical_uv.y - 0.5) * 2.0);",
            "let box_r: f32 = min(input.box_clip, min(aspect, 1.0));",
            "let box_d: f32 = sdf_rounded_rect(box_p, vec2<f32>(aspect, 1.0), box_r);",
            "let box_edge: f32 = fwidth(box_d) * 1.2;",
            "let box_mask: f32 = select(1.0, smoothstep(box_edge, -box_edge, box_d), input.box_clip > 0.0);",
        ],
    };
    for line in lines {
        writeln!(shader, "    {line}").unwrap();
    }
}

fn compile_sdf_to_metal_with_state_theme_and_options(
    expr: &Expression,
    state_symbols: &[String],
    theme: theme::Theme,
    options: SdfShaderOptions,
) -> Result<SdfShaderOutput, CodegenError> {
    compile_sdf_to_metal_full(expr, state_symbols, &[], theme, options)
}

fn compile_sdf_to_metal_full(
    expr: &Expression,
    state_symbols: &[String],
    arrays: &[MeshArrayState],
    theme: theme::Theme,
    options: SdfShaderOptions,
) -> Result<SdfShaderOutput, CodegenError> {
    let returns_color = expr_returns_float4(expr);

    let mut emitter = ShaderEmitter::metal_with_theme_and_options(
        uniform_layout(state_symbols),
        theme,
        options,
    );
    emitter.arrays = arrays::array_layout(arrays, state_symbols)?;
    let result_expr = emitter.emit_expr(expr)?;
    let region_count = emitter.next_region_id;

    let mut shader = String::with_capacity(2048);
    shader.push_str(&shading::helper_sources(&emitter.helpers, ShaderLanguage::Metal));
    if arrays.is_empty() {
        writeln!(shader, "fragment float4 widget_frag(WidgetVaryings in [[stage_in]])").unwrap();
    } else {
        writeln!(
            shader,
            "fragment float4 widget_frag(WidgetVaryings in [[stage_in]],\n    \
             device const float* sdf_arrays [[buffer({})]])",
            arrays::SDF_ARRAYS_FRAGMENT_BUFFER_INDEX
        )
        .unwrap();
    }
    writeln!(shader, "{{").unwrap();
    writeln!(shader, "    float aspect = in.aspect;").unwrap();
    writeln!(
        shader,
        "    float2 logical_uv = (in.uv - in.color_c.xy) / max(in.color_c.zw - in.color_c.xy, float2(0.0001));"
    )
    .unwrap();
    writeln!(
        shader,
        "    float x = (logical_uv.x * 2.0 - 1.0) * max(aspect, 1.0);"
    )
    .unwrap();
    writeln!(
        shader,
        "    float y = (logical_uv.y * 2.0 - 1.0) * max(1.0 / max(aspect, 0.0001), 1.0);"
    )
    .unwrap();
    // Half-extents of the SDF coordinate space — use these to size shapes
    // that should fill the widget (e.g. sdf/rounded-rect (* width 0.98) (* height 0.98) r)
    writeln!(shader, "    float width = max(aspect, 1.0);").unwrap();
    writeln!(
        shader,
        "    float height = max(1.0 / max(aspect, 0.0001), 1.0);"
    )
    .unwrap();
    writeln!(shader, "    float value_t = in.value_t;").unwrap();
    writeln!(shader, "    float itime = in.itime;").unwrap();
    // SDF units per design pixel (`sdf_design_px`), for chrome sized like a
    // box's :corner-radius / :border-width.
    writeln!(shader, "    float design_px = in.corner_radius;").unwrap();
    emit_box_clip_mask(&mut shader, ShaderLanguage::Metal, options.skip_box_clip);

    if region_count > 0 {
        // Hit region uniforms packed into color_b
        writeln!(shader, "    int hit_region = int(in.color_b.x);").unwrap();
        writeln!(shader, "    int hit_pressed = int(in.color_b.y);").unwrap();
    }
    emit_uniform_declarations(&mut shader, state_symbols, ShaderLanguage::Metal);

    for stmt in &emitter.statements {
        writeln!(shader, "    {}", stmt).unwrap();
    }

    if returns_color {
        writeln!(shader, "    float4 result = {};", result_expr).unwrap();
        writeln!(
            shader,
            "    float style_brightness = in.color_b.w <= 0.0 ? 1.0 : in.color_b.w;"
        )
        .unwrap();
        writeln!(shader, "    result.rgb *= style_brightness;").unwrap();
        writeln!(shader, "    result.a *= box_mask;").unwrap();
        writeln!(shader, "    if (result.a < 0.001) discard_fragment();").unwrap();
        writeln!(shader, "    return result;").unwrap();
    } else {
        writeln!(shader, "    float d = {};", result_expr).unwrap();
        writeln!(shader, "    float aa = max(fwidth(d), 0.001);").unwrap();
        writeln!(shader, "    float mask = smoothstep(aa, -aa, d) * box_mask;").unwrap();
        writeln!(shader, "    if (mask < 0.001) discard_fragment();").unwrap();
        writeln!(shader, "    float4 fill_color = in.color_a;").unwrap();
        writeln!(
            shader,
            "    float style_brightness = in.color_b.w <= 0.0 ? 1.0 : in.color_b.w;"
        )
        .unwrap();
        writeln!(shader, "    fill_color.rgb *= style_brightness;").unwrap();
        writeln!(
            shader,
            "    return float4(fill_color.rgb, fill_color.a * mask);"
        )
        .unwrap();
    }
    writeln!(shader, "}}").unwrap();

    Ok(SdfShaderOutput {
        shader_source: shader,
        region_count,
    })
}

/// Compile a macro-expanded SDF expression into a complete WGSL fragment shader.
pub fn compile_sdf_to_wgsl(expr: &Expression) -> Result<SdfShaderOutput, CodegenError> {
    compile_sdf_to_wgsl_with_options(expr, SdfShaderOptions::default())
}

pub fn compile_sdf_to_wgsl_with_options(
    expr: &Expression,
    options: SdfShaderOptions,
) -> Result<SdfShaderOutput, CodegenError> {
    compile_sdf_to_wgsl_with_state_and_options(expr, &[], options)
}

pub fn compile_sdf_to_wgsl_with_state(
    expr: &Expression,
    state_symbols: &[String],
) -> Result<SdfShaderOutput, CodegenError> {
    compile_sdf_to_wgsl_with_state_and_options(expr, state_symbols, SdfShaderOptions::default())
}

pub fn compile_sdf_to_wgsl_with_state_and_options(
    expr: &Expression,
    state_symbols: &[String],
    options: SdfShaderOptions,
) -> Result<SdfShaderOutput, CodegenError> {
    compile_sdf_to_wgsl_with_state_theme_and_options(
        expr,
        state_symbols,
        theme::current(),
        options,
    )
}

/// Theme-pinned counterpart to [`compile_sdf_to_wgsl_with_state`]. See
/// [`compile_sdf_to_metal_with_state_and_theme`].
fn compile_sdf_to_wgsl_with_state_and_theme(
    expr: &Expression,
    state_symbols: &[String],
    theme: theme::Theme,
) -> Result<SdfShaderOutput, CodegenError> {
    compile_sdf_to_wgsl_with_state_theme_and_options(
        expr,
        state_symbols,
        theme,
        SdfShaderOptions::default(),
    )
}

fn compile_sdf_to_wgsl_with_state_theme_and_options(
    expr: &Expression,
    state_symbols: &[String],
    theme: theme::Theme,
    options: SdfShaderOptions,
) -> Result<SdfShaderOutput, CodegenError> {
    compile_sdf_to_wgsl_full(expr, state_symbols, &[], theme, options)
}

fn compile_sdf_to_wgsl_full(
    expr: &Expression,
    state_symbols: &[String],
    arrays: &[MeshArrayState],
    theme: theme::Theme,
    options: SdfShaderOptions,
) -> Result<SdfShaderOutput, CodegenError> {
    let returns_color = expr_returns_float4(expr);
    let mut emitter = ShaderEmitter::wgsl_with_theme_and_options(
        uniform_layout(state_symbols),
        theme,
        options,
    );
    emitter.arrays = arrays::array_layout(arrays, state_symbols)?;
    let result_expr = emitter.emit_expr(expr)?;
    let region_count = emitter.next_region_id;

    // `WidgetVaryings` is declared once by
    // `crate::ui::wgsl_shaders::WIDGET_SHADER_PREAMBLE_WGSL`, which every
    // widget module is assembled onto — exactly as the MSL emitter relies on
    // `WIDGET_SHADER_PREAMBLE`. Emitting a second copy here would make the
    // assembled module fail to compile on a duplicate struct.
    let mut shader = String::with_capacity(3072);
    if !arrays.is_empty() {
        shader.push_str(arrays::SDF_ARRAYS_WGSL_BINDING);
    }
    shader.push_str(&shading::helper_sources(&emitter.helpers, ShaderLanguage::Wgsl));
    writeln!(
        shader,
        "@fragment\nfn widget_frag(input: WidgetVaryings) -> @location(0) vec4<f32> {{"
    )
    .unwrap();
    writeln!(shader, "    let aspect: f32 = input.aspect;").unwrap();
    writeln!(
        shader,
        "    let logical_uv: vec2<f32> = (input.uv - input.color_c.xy) / max(input.color_c.zw - input.color_c.xy, vec2<f32>(0.0001));"
    )
    .unwrap();
    writeln!(
        shader,
        "    let x: f32 = (logical_uv.x * 2.0 - 1.0) * max(aspect, 1.0);"
    )
    .unwrap();
    writeln!(
        shader,
        "    let y: f32 = (logical_uv.y * 2.0 - 1.0) * max(1.0 / max(aspect, 0.0001), 1.0);"
    )
    .unwrap();
    writeln!(shader, "    let width: f32 = max(aspect, 1.0);").unwrap();
    writeln!(
        shader,
        "    let height: f32 = max(1.0 / max(aspect, 0.0001), 1.0);"
    )
    .unwrap();
    writeln!(shader, "    let value_t: f32 = input.value_t;").unwrap();
    writeln!(shader, "    let itime: f32 = input.itime;").unwrap();
    writeln!(shader, "    let design_px: f32 = input.corner_radius;").unwrap();
    emit_box_clip_mask(&mut shader, ShaderLanguage::Wgsl, options.skip_box_clip);

    if region_count > 0 {
        writeln!(shader, "    let hit_region: f32 = input.color_b.x;").unwrap();
        writeln!(
            shader,
            "    let hit_pressed: bool = input.color_b.y != 0.0;"
        )
        .unwrap();
    }
    emit_uniform_declarations(&mut shader, state_symbols, ShaderLanguage::Wgsl);

    for stmt in &emitter.statements {
        writeln!(shader, "    {}", stmt).unwrap();
    }

    if returns_color {
        writeln!(shader, "    var result: vec4<f32> = {};", result_expr).unwrap();
        writeln!(
            shader,
            "    let style_brightness: f32 = select(input.color_b.w, 1.0, input.color_b.w <= 0.0);"
        )
        .unwrap();
        writeln!(
            shader,
            "    result = vec4<f32>(result.rgb * style_brightness, result.a * box_mask);"
        )
        .unwrap();
        writeln!(shader, "    if (result.a < 0.001) {{ discard; }}").unwrap();
        writeln!(shader, "    return result;").unwrap();
    } else {
        writeln!(shader, "    let d: f32 = {};", result_expr).unwrap();
        writeln!(shader, "    let aa: f32 = max(fwidth(d), 0.001);").unwrap();
        writeln!(shader, "    let mask: f32 = smoothstep(aa, -aa, d) * box_mask;").unwrap();
        writeln!(shader, "    if (mask < 0.001) {{ discard; }}").unwrap();
        writeln!(shader, "    let fill_color: vec4<f32> = input.color_a;").unwrap();
        writeln!(
            shader,
            "    let style_brightness: f32 = select(input.color_b.w, 1.0, input.color_b.w <= 0.0);"
        )
        .unwrap();
        writeln!(
            shader,
            "    return vec4<f32>(fill_color.rgb * style_brightness, fill_color.a * mask);"
        )
        .unwrap();
    }
    writeln!(shader, "}}").unwrap();

    Ok(SdfShaderOutput {
        shader_source: shader,
        region_count,
    })
}

/// Compile a mesh widget's `:vertex` and `:shader` bodies (both
/// macro-expanded) into one Metal module with `mesh_vert` and `mesh_frag`:
/// see `sdf_codegen/mesh.rs` and docs/defwidget-vertex-stage.md.
pub fn compile_mesh_to_metal(
    vertex: &Expression,
    fragment: &Expression,
    state_symbols: &[String],
    arrays: &[MeshArrayState],
) -> Result<MeshShaderOutput, CodegenError> {
    mesh::compile_mesh_shader(
        ShaderLanguage::Metal, vertex, fragment, state_symbols, arrays, theme::current(),
    )
}

/// [`compile_mesh_to_metal`] for the wgpu backend.
pub fn compile_mesh_to_wgsl(
    vertex: &Expression,
    fragment: &Expression,
    state_symbols: &[String],
    arrays: &[MeshArrayState],
) -> Result<MeshShaderOutput, CodegenError> {
    mesh::compile_mesh_shader(
        ShaderLanguage::Wgsl, vertex, fragment, state_symbols, arrays, theme::current(),
    )
}

/// Compile only the Metal SDF expression (no shader wrapper).
pub fn compile_sdf_expr(expr: &Expression) -> Result<(Vec<String>, String), CodegenError> {
    compile_sdf_expr_with_theme(expr, theme::current())
}

/// Compile only the WGSL SDF expression (no shader wrapper).
pub fn compile_sdf_expr_to_wgsl(expr: &Expression) -> Result<(Vec<String>, String), CodegenError> {
    let mut emitter = ShaderEmitter::wgsl(HashMap::new());
    let result = emitter.emit_expr(expr)?;
    Ok((emitter.statements, result))
}

fn compile_sdf_expr_with_theme(
    expr: &Expression,
    theme: theme::Theme,
) -> Result<(Vec<String>, String), CodegenError> {
    let mut emitter = ShaderEmitter::metal_with_theme(HashMap::new(), theme);
    let result = emitter.emit_expr(expr)?;
    Ok((emitter.statements, result))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::Expression;

    fn parse_one_expr(src: &str) -> Expression {
        let tokens = crate::parser::Parser::new(src.to_string()).parse().unwrap();
        let mut ast = crate::parser::ASTParser::new(tokens);
        ast.parse().unwrap().into_iter().next().unwrap()
    }

    fn codegen_expr(src: &str) -> (Vec<String>, String) {
        compile_sdf_expr(&parse_one_expr(src)).unwrap()
    }

    /// Generated fragments are only half a module: they are written against
    /// the shared widget preamble's `WidgetVaryings` and are compiled
    /// concatenated onto it, so validate the same assembly the backend builds.
    fn assert_valid_wgsl(fragment_source: &str) {
        let assembled = crate::ui::wgsl_shaders::widget_shader_module(None, fragment_source);
        let source = assembled.as_str();
        let module = naga::front::wgsl::parse_str(source).unwrap_or_else(|error| {
            panic!(
                "WGSL parse failed:\n{}\n\n{}",
                error.emit_to_string(source),
                source
            )
        });
        naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::all(),
        )
        .validate(&module)
        .unwrap_or_else(|error| panic!("WGSL validation failed: {error:#?}\n\n{source}"));
    }

    fn expression_source(expr: &Expression) -> String {
        match expr {
            Expression::Symbol(value) => value.clone(),
            Expression::Keyword(value) => format!(":{value}"),
            Expression::String(value) => format!("{value:?}"),
            Expression::Number(value) => format_float(*value),
            Expression::List(items) => format!(
                "({})",
                items
                    .iter()
                    .map(expression_source)
                    .collect::<Vec<_>>()
                    .join(" ")
            ),
            Expression::QuoteSymbol(value) => format!("'{value}"),
            Expression::QuoteList(items) => format!(
                "'({})",
                items
                    .iter()
                    .map(expression_source)
                    .collect::<Vec<_>>()
                    .join(" ")
            ),
            Expression::Quasiquote(value) => format!("`{}", expression_source(value)),
            Expression::Unquote(value) => format!(",{}", expression_source(value)),
            Expression::UnquoteSplicing(value) => format!(",@{}", expression_source(value)),
        }
    }

    /// A corpus `defwidget`'s shader, its `:vertex` body (a mesh widget),
    /// its scalar state names and its `(name :floats n)` array states.
    struct CorpusWidget<'a> {
        shader: &'a Expression,
        vertex: Option<&'a Expression>,
        state: Vec<String>,
        arrays: Vec<MeshArrayState>,
    }

    fn shader_from_defwidget(expr: &Expression) -> Option<CorpusWidget<'_>> {
        let Expression::List(items) = expr else {
            return None;
        };
        if !matches!(items.first(), Some(Expression::Symbol(head)) if head == "defwidget") {
            return None;
        }

        let mut shader = None;
        let mut vertex = None;
        let mut state = Vec::new();
        let mut arrays = Vec::new();
        let mut index = 2;
        while index + 1 < items.len() {
            if let Expression::Keyword(key) = &items[index] {
                match key.as_str() {
                    "shader" => shader = Some(&items[index + 1]),
                    "vertex" => vertex = Some(&items[index + 1]),
                    "state" => {
                        if let Expression::List(symbols) = &items[index + 1] {
                            for entry in symbols {
                                match entry {
                                    Expression::Symbol(name) => state.push(name.clone()),
                                    Expression::List(parts) => {
                                        if let [Expression::Symbol(name), Expression::Keyword(kind), Expression::Number(len)] =
                                            parts.as_slice()
                                            && kind == "floats"
                                        {
                                            arrays.push(MeshArrayState { name: name.clone(), len: *len as usize });
                                        }
                                    }
                                    _ => {}
                                }
                            }
                        }
                    }
                    _ => {}
                }
                index += 2;
            } else {
                index += 1;
            }
        }
        shader.map(|shader| CorpusWidget { shader, vertex, state, arrays })
    }

    /// A complete WGSL module (a mesh widget's) that naga accepts.
    fn assert_valid_wgsl_module(source: &str) {
        let module = naga::front::wgsl::parse_str(source)
            .unwrap_or_else(|error| panic!("WGSL parse failed:\n{}\n\n{source}", error.emit_to_string(source)));
        naga::valid::Validator::new(naga::valid::ValidationFlags::all(), naga::valid::Capabilities::all())
            .validate(&module)
            .unwrap_or_else(|error| panic!("WGSL validation failed: {error:#?}\n\n{source}"));
    }

    fn content_lisp_files(path: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        for entry in std::fs::read_dir(path).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                content_lisp_files(&path, out);
            } else if path
                .extension()
                .is_some_and(|extension| extension == "lisp")
                && std::fs::read_to_string(&path).is_ok_and(|source| source.contains(":shader"))
            {
                out.push(path);
            }
        }
    }

    #[test]
    fn number_literal() {
        let (stmts, result) = codegen_expr("0.5");
        assert!(stmts.is_empty());
        assert_eq!(result, "0.5");
    }

    #[test]
    fn integer_as_float() {
        let (_, result) = codegen_expr("42");
        assert_eq!(result, "42.0");
    }

    #[test]
    fn symbol_passthrough() {
        let (_, result) = codegen_expr("x");
        assert_eq!(result, "x");
    }

    #[test]
    fn simple_subtraction() {
        let (_, result) = codegen_expr("(- x 0.5)");
        assert_eq!(result, "(x - 0.5)");
    }

    #[test]
    fn nested_arithmetic() {
        let (_, result) = codegen_expr("(+ (* x 2) y)");
        assert_eq!(result, "((x * 2.0) + y)");
    }

    #[test]
    fn unary_negation() {
        let (_, result) = codegen_expr("(- x)");
        assert_eq!(result, "(-(x))");
    }

    #[test]
    fn vec2_constructor() {
        let (_, result) = codegen_expr("(vec2 x y)");
        assert_eq!(result, "float2(x, y)");
    }

    #[test]
    fn length_of_vec2() {
        let (_, result) = codegen_expr("(length (vec2 x y))");
        assert_eq!(result, "length(float2(x, y))");
    }

    #[test]
    fn circle_sdf_expanded() {
        // The expanded form of (sdf/circle 0.5)
        let (stmts, result) = codegen_expr("(- (length (vec2 x y)) 0.5)");
        assert!(stmts.is_empty());
        assert_eq!(result, "(length(float2(x, y)) - 0.5)");
    }

    #[test]
    fn let_binding() {
        let (stmts, result) = codegen_expr("(let ((dx (- x 0.5))) dx)");
        assert_eq!(stmts.len(), 1);
        assert!(stmts[0].contains("_v0"));
        assert!(stmts[0].contains("(x - 0.5)"));
        assert_eq!(result, "_v0");
    }

    #[test]
    fn let_with_shadowing() {
        // Simulates what sdf/translate expands to
        let (stmts, result) =
            codegen_expr("(let ((x (- x 0.5)) (y (- y 0.3))) (length (vec2 x y)))");
        assert_eq!(stmts.len(), 2);
        // First binding uses original x
        assert!(stmts[0].contains("(x - 0.5)"));
        // Second binding uses original y (sequential let, but y hasn't been rebound yet)
        assert!(stmts[1].contains("(y - 0.3)"));
        // Body uses the shadowed x and y
        assert!(result.contains("_v0"));
        assert!(result.contains("_v1"));
    }

    #[test]
    fn if_expression() {
        let (_, result) = codegen_expr("(if (< x 0) 1 0)");
        assert!(result.contains("?"));
        assert!(result.contains("(x < 0.0)"));
    }

    #[test]
    fn min_max_variadic() {
        let (_, result) = codegen_expr("(min (max 0 x) 1)");
        assert_eq!(result, "min(max(0.0, x), 1.0)");
    }

    #[test]
    fn math_intrinsics() {
        let (_, result) = codegen_expr("(smoothstep 0 1 x)");
        assert_eq!(result, "smoothstep(0.0, 1.0, x)");
    }

    #[test]
    fn mix_uses_arithmetic_form() {
        let (_, result) = codegen_expr("(mix :accent :white (smoothstep -1 1 y))");
        assert!(!result.contains("mix("));
        assert!(result.contains("smoothstep(-1.0, 1.0, y)"));
    }

    #[test]
    fn clamp_call() {
        let (_, result) = codegen_expr("(clamp x 0 1)");
        assert_eq!(result, "clamp(x, 0.0, 1.0)");
    }

    #[test]
    fn full_shader_has_structure() {
        let expr = parse_one_expr("(- (length (vec2 x y)) 0.5)");
        let output = compile_sdf_to_metal(&expr).unwrap();
        let shader = &output.shader_source;
        assert!(shader.contains("fragment float4 widget_frag"));
        assert!(shader.contains("float x ="));
        assert!(shader.contains("float y ="));
        assert!(shader.contains("float d ="));
        assert!(shader.contains("fwidth"));
        assert!(shader.contains("smoothstep"));
        assert!(shader.contains("discard_fragment"));
        assert_eq!(output.region_count, 0);
    }

    /// Plan and compile one corpus `defwidget` as `defwidget` does
    /// ([`crate::vm::VM::plan_sdf_widget_state`], kinds loaded): its state
    /// within the uniform budget, both emitters agreeing on region count,
    /// WGSL that naga accepts. `false` when `expression` is not a
    /// `defwidget`.
    fn compile_corpus_defwidget(
        runtime: &mut crate::runtime::Runtime,
        label: &str,
        expression: &Expression,
    ) -> bool {
        let Some(widget) = shader_from_defwidget(expression) else {
            return false;
        };
        let state_names = widget.state;
        let expand = |runtime: &mut crate::runtime::Runtime, body: &Expression| {
            runtime
                .expand_macros_expression(body)
                .unwrap_or_else(|error| panic!("failed to expand shader from {label}: {error}"))
        };
        let expanded = expand(runtime, widget.shader);
        // A mesh widget's state is planned over both of its stages.
        let vertex = widget.vertex.map(|vertex| expand(runtime, vertex));
        let planned = match &vertex {
            Some(vertex) => Expression::List(vec![
                Expression::Symbol("do".into()),
                vertex.clone(),
                expanded.clone(),
            ]),
            None => expanded.clone(),
        };
        let plan = runtime
            .plan_sdf_widget_state(label, &state_names, &planned)
            .unwrap_or_else(|error| panic!("state plan failed for {label}: {error}"));
        // defwidget rejects a shader over the uniform budget.
        if let Some(error) = plan.budget_error(label) {
            panic!("{error}");
        }
        let state_symbols = plan.uniforms();
        if let Some(vertex) = vertex {
            for language in [ShaderLanguage::Metal, ShaderLanguage::Wgsl] {
                let output = mesh::compile_mesh_shader(
                    language, &vertex, &expanded, &state_symbols, &widget.arrays, theme::default_theme(),
                )
                .unwrap_or_else(|error| panic!("mesh codegen ({language:?}) failed for {label}: {error}"));
                if language == ShaderLanguage::Wgsl {
                    assert_valid_wgsl_module(&output.shader_source);
                }
            }
            return true;
        }
        // Array states take two more uniforms, as defwidget gives them.
        let mut state_symbols = state_symbols;
        if !widget.arrays.is_empty() {
            state_symbols.extend(sdf_array_uniforms());
        }
        let options = SdfShaderOptions::default();
        let metal = compile_sdf_to_metal_full(
            &expanded, &state_symbols, &widget.arrays, theme::default_theme(), options,
        )
        .unwrap_or_else(|error| panic!("MSL codegen failed for {label}: {error}"));
        let wgsl = compile_sdf_to_wgsl_full(
            &expanded, &state_symbols, &widget.arrays, theme::default_theme(), options,
        )
        .unwrap_or_else(|error| panic!("WGSL codegen failed for {label}: {error}"));
        assert_eq!(metal.region_count, wgsl.region_count, "{label}");
        assert_valid_wgsl(&wgsl.shader_source);
        true
    }

    #[test]
    fn a_2d_shader_reads_its_array_states_clamped_from_the_shared_buffer() {
        let expr = parse_one_expr(
            "(let ((n (size levels)) (v (levels (floor (* x n))))) (rgba v (marks 1) 0 1))",
        );
        let arrays = [
            MeshArrayState { name: "levels".into(), len: 64 },
            MeshArrayState { name: "marks".into(), len: 4 },
        ];
        let mut state = vec!["gain".to_string()];
        state.extend(sdf_array_uniforms());
        let options = SdfShaderOptions::default();
        let metal = compile_sdf_to_metal_full(&expr, &state, &arrays, theme::default_theme(), options)
            .unwrap()
            .shader_source;
        assert!(metal.contains("device const float* sdf_arrays [[buffer(30)]]"), "{metal}");
        // levels: past the 8-float header, clamped to its 64 floats.
        assert!(metal.contains("sdf_arrays[uint(max(sdf_state_sdf_array_base, 0.0)) + 8u + min(uint(max("), "{metal}");
        assert!(metal.contains(", 63u)]"), "{metal}");
        // marks follows levels; (size levels) is header slot 0.
        assert!(metal.contains(" + 72u + min(uint(max(1.0, 0.0)), 3u)]"), "{metal}");
        assert!(metal.contains("sdf_arrays[uint(max(sdf_state_sdf_array_base, 0.0)) + 0u]"), "{metal}");

        let wgsl = compile_sdf_to_wgsl_full(&expr, &state, &arrays, theme::default_theme(), options)
            .unwrap()
            .shader_source;
        assert!(wgsl.starts_with("@group(0) @binding(0) var<storage, read> sdf_arrays: array<f32>;"));
        assert_valid_wgsl(&wgsl);

        // A shader without array states declares no buffer.
        let plain = compile_sdf_to_metal_with_state(&parse_one_expr("(rgba gain 0 0 1)"), &state[..1]).unwrap();
        assert!(!plain.shader_source.contains("sdf_arrays"));
    }

    #[test]
    fn array_state_misuse_is_a_codegen_error() {
        let arrays = [MeshArrayState { name: "levels".into(), len: 8 }];
        let state: Vec<String> = sdf_array_uniforms().to_vec();
        let compile = |source: &str, arrays: &[MeshArrayState], state: &[String]| {
            compile_sdf_to_metal_full(
                &parse_one_expr(source), state, arrays, theme::default_theme(), SdfShaderOptions::default(),
            )
            .map(|output| output.shader_source)
        };
        // Two indices, and an array the widget never declared.
        assert!(compile("(rgba (levels 1 2) 0 0 1)", &arrays, &state).is_err());
        assert!(compile("(rgba (other 1) 0 0 1)", &arrays, &state).is_err());
        // Over the float budget; without the base uniform.
        let huge = [MeshArrayState { name: "levels".into(), len: MAX_MESH_ARRAY_FLOATS + 1 }];
        assert!(compile("(rgba (levels 1) 0 0 1)", &huge, &state).is_err());
        assert!(compile("(rgba (levels 1) 0 0 1)", &arrays, &[]).is_err());
        // A let binding of the array's name shadows it.
        let shadowed = compile("(let ((levels 0.5)) (rgba levels 0 0 1))", &arrays, &state).unwrap();
        assert!(!shadowed.contains("sdf_arrays["), "{shadowed}");
    }

    /// Every qualified symbol (`module/name`) in `expression`, quoted or not.
    fn qualified_symbols(expression: &Expression, out: &mut Vec<String>) {
        match expression {
            Expression::Symbol(name) | Expression::QuoteSymbol(name)
                if name.len() > 1 && name.contains('/') && !name.starts_with('/') =>
            {
                out.push(name.clone());
            }
            Expression::List(items) | Expression::QuoteList(items) => {
                for item in items {
                    qualified_symbols(item, out);
                }
            }
            Expression::Quasiquote(inner)
            | Expression::Unquote(inner)
            | Expression::UnquoteSplicing(inner) => qualified_symbols(inner, out),
            _ => {}
        }
    }

    /// Content files that call another module's macros without importing
    /// it, on purpose (none since eseq-0l17.74: the last, track-panels,
    /// calls no `eseq.materials` macro any more). Such a file may only use them in
    /// `:material` props, which expand at render time, after `ui/main.lisp`
    /// has loaded the materials, never in a `defwidget` shader. Delete an
    /// entry once the file imports the module (the corpus test then insists).
    const PENDING_MACRO_IMPORTS: &[&str] = &[];

    /// Every authored widget shader must survive the whole pipeline: parse,
    /// macro expansion, and both emitters, agreeing on region count and
    /// producing WGSL that naga accepts.
    ///
    /// The test registers every corpus macro up front, so it also checks what
    /// that hides: a file that calls another module's macro (`eseq.materials/
    /// color`) must import that module, or the call is unknown when the file
    /// loads first and its `defwidget` is an evaluation error (eseq-0l17.25).
    ///
    /// This deliberately does not digest the corpus. Hashing the live authored
    /// content made every ordinary widget edit fail a test that could only
    /// report two hex strings, never the shader that moved. Emitter drift is
    /// covered by the targeted tests around this one; if a corpus-wide tripwire
    /// is ever wanted back, it belongs over fixed fixtures that move only when
    /// the emitters do.
    #[test]
    fn content_shader_corpus_emits_valid_wgsl() {
        use crate::runtime::Runtime;

        let content = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../content");
        let mut files = Vec::new();
        content_lisp_files(&content, &mut files);
        files.sort_by_key(|path| {
            let is_materials = path.ends_with("ui/materials.lisp");
            (!is_materials, path.clone())
        });

        let mut runtime = Runtime::new();
        // The host kinds, so shaders that read them plan as they do in the
        // app (host kinds load before any view).
        runtime
            .eval_str(&std::fs::read_to_string(content.join("core/modules/kinds.lisp")).unwrap())
            .expect("host kinds");
        let mut shader_count = 0;
        let mut corpus_macros = std::collections::HashSet::new();
        // (file, its module, the modules it imports, its qualified symbols)
        let mut references = Vec::new();
        for path in files {
            let source = std::fs::read_to_string(&path).unwrap();
            let tokens = crate::parser::Parser::new(source).parse().unwrap();
            let expressions = crate::parser::ASTParser::new(tokens).parse().unwrap();
            let mut module_name = None;
            let mut imports = Vec::new();
            let mut symbols = Vec::new();
            for expression in &expressions {
                qualified_symbols(expression, &mut symbols);
                if let Expression::List(items) = expression
                    && matches!(items.first(), Some(Expression::Symbol(head)) if head == "import")
                    && let Some(Expression::Symbol(module)) = items.get(1)
                {
                    imports.push(module.clone());
                }
            }
            for expression in expressions {
                if let Expression::List(items) = &expression
                    && matches!(items.first(), Some(Expression::Symbol(head)) if head == "module")
                    && let Some(Expression::Symbol(name)) = items.get(1)
                {
                    module_name = Some(name.clone());
                    continue;
                }
                if let Expression::List(items) = &expression
                    && matches!(items.first(), Some(Expression::Symbol(head)) if head == "defmacro")
                {
                    let mut qualified = items.clone();
                    if let (Some(module), Some(Expression::Symbol(name))) =
                        (module_name.as_ref(), qualified.get_mut(1))
                    {
                        *name = format!("{module}/{name}");
                    }
                    if let Some(Expression::Symbol(name)) = qualified.get(1) {
                        corpus_macros.insert(name.clone());
                    }
                    let qualified = Expression::List(qualified);
                    runtime
                        .eval_str(&expression_source(&qualified))
                        .unwrap_or_else(|error| {
                            panic!(
                                "failed to register corpus macro from {}: {error:?}",
                                path.display()
                            )
                        });
                    continue;
                }

                if compile_corpus_defwidget(&mut runtime, &path.display().to_string(), &expression)
                {
                    shader_count += 1;
                }
            }
            let file = path
                .strip_prefix(&content)
                .unwrap_or(&path)
                .display()
                .to_string();
            references.push((file, module_name, imports, symbols));
        }
        let mut missing = Vec::new();
        for (file, module_name, imports, symbols) in &references {
            let pending = PENDING_MACRO_IMPORTS.contains(&file.as_str());
            let mut needs = Vec::new();
            for symbol in symbols
                .iter()
                .filter(|symbol| corpus_macros.contains(*symbol))
            {
                let (module, _) = symbol.rsplit_once('/').unwrap();
                // `sdf` is the core stdlib, loaded before any content.
                if module == "sdf"
                    || module_name.as_deref() == Some(module)
                    || imports.iter().any(|import| import == module)
                    || needs.contains(&module)
                {
                    continue;
                }
                needs.push(module);
            }
            match (pending, needs.is_empty()) {
                (false, false) => missing.push(format!("{file} calls {needs:?} without importing")),
                (true, true) => missing.push(format!(
                    "{file} imports its macros' modules now; drop it from PENDING_MACRO_IMPORTS"
                )),
                _ => {}
            }
        }
        assert!(
            missing.is_empty(),
            "content macro imports (eseq-0l17.25):\n{}",
            missing.join("\n")
        );
        // A widget with instance state (kind-bindings spec §7.3) over the
        // host kinds: a keyed step and track, and the transport singleton.
        let instance_state = parse_one_expr(
            "(defwidget corpus-step-cell
               :state (step track seed)
               :shader
               (sdf/layer
                 (sdf/fill (sdf/circle (+ 0.3 (* 0.2 step.active) seed))
                   (rgba track.color (if transport.playing 1 0.5)))
                 (sdf/stroke (sdf/circle 0.45) 0.05 track.color)))",
        );
        assert!(compile_corpus_defwidget(
            &mut runtime,
            "corpus-step-cell",
            &instance_state
        ));
        assert!(
            shader_count >= 60,
            "expected the full content shader corpus"
        );
    }

    #[test]
    fn and_or_not_join_conditions_a_number_counting_when_nonzero() {
        let (_, result) = codegen_expr("(and (> x 0) value_t)");
        assert_eq!(result, "((x > 0.0) && (value_t != 0.0))");
        let (_, result) = codegen_expr("(or (< x 0) (> y 0) (not itime))");
        assert_eq!(result, "((x < 0.0) || (y > 0.0) || (!(itime != 0.0)))");

        // Valid WGSL in a condition, a let and a select, as numbers and bools.
        let output = compile_sdf_to_wgsl(&parse_one_expr(
            "(let ((on (and (> x 0) value_t))
                   (edge (or on (not (< y 0.5)))))
               (if (and edge (or on itime)) (rgba 1 1 1 1) (rgba 0 0 0 0)))",
        ))
        .unwrap();
        assert_valid_wgsl(&output.shader_source);
    }

    #[test]
    fn wgsl_distance_shader_is_valid() {
        let output = compile_sdf_to_wgsl(&parse_one_expr(
            "(let ((wrapped (mod (+ value_t 1) 1))
                   (positive (> x 0)))
               (- (length (vec2 x y)) (if positive wrapped 0.5)))",
        ))
        .unwrap();
        assert_valid_wgsl(&output.shader_source);
        assert!(output.shader_source.contains("@fragment"));
        assert!(output.shader_source.contains("vec2<f32>(x, y)"));
        assert!(output.shader_source.contains("%"));
        assert!(output.shader_source.contains(": bool ="));
    }

    #[test]
    fn flat_lighting_quality_eliminates_offset_field_samples_in_both_emitters() {
        let expr = parse_one_expr(
            "(sdf/layer
               (sdf/fill (sin (+ (* x 7) (* y 11)))
                 (material
                   :lighting (lighting :edge-min -0.2
                                       :edge-max 0.2
                                       :light (vec3 0.2 -0.4 1)
                                       :shininess 32)
                   :color (rgba (+ 0.5 (* 0.5 diffuse)) specular
                                (dot normal (vec3 0 0 1)) 1))))",
        );
        let full = compile_sdf_to_wgsl(&expr).unwrap();
        let flat_options = SdfShaderOptions::flat_lighting();
        let flat_wgsl = compile_sdf_to_wgsl_with_options(&expr, flat_options).unwrap();
        let flat_metal = compile_sdf_to_metal_with_options(&expr, flat_options).unwrap();

        assert_eq!(full.shader_source.matches("sin(").count(), 5);
        assert_eq!(flat_wgsl.shader_source.matches("sin(").count(), 1);
        assert_eq!(flat_metal.shader_source.matches("sin(").count(), 1);
        assert!(!flat_wgsl.shader_source.contains("normalize("));
        assert!(!flat_wgsl.shader_source.contains("pow("));
        assert!(flat_wgsl.shader_source.contains("vec3<f32>(0.0, 0.0, 1.0)"));
        assert!(flat_metal.shader_source.contains("float3(0.0, 0.0, 1.0)"));
        assert_valid_wgsl(&flat_wgsl.shader_source);
    }

    #[test]
    fn lighting_quality_parser_rejects_unknown_tiers() {
        assert_eq!(SdfLightingQuality::parse("full"), Ok(SdfLightingQuality::Full));
        assert_eq!(SdfLightingQuality::parse("flat"), Ok(SdfLightingQuality::Flat));
        let error = SdfLightingQuality::parse("fast").unwrap_err();
        assert!(error.contains("expected 'full' or 'flat'"));
    }

    #[test]
    fn wgsl_color_shader_with_material_features_and_state_is_valid() {
        let expr = parse_one_expr(
            "(sdf/layer
               (sdf/fill (- (length (vec2 x y)) radius)
                 (material
                   :color (if hit/hover :accent (rgba diffuse specular 0.25 1))
                   :shadow (shadow :color (rgba 0 0 0 0.2)
                                   :blur 0.18
                                   :offset (vec2 0 0.05))
                   :lighting (lighting :edge-min -0.2
                                       :edge-max 0.2
                                       :light (vec3 0.2 -0.4 1)
                                       :shininess 32))))",
        );
        let output = compile_sdf_to_wgsl_with_state(&expr, &[String::from("radius")]).unwrap();
        assert_eq!(output.region_count, 1);
        assert_valid_wgsl(&output.shader_source);
        assert!(
            output
                .shader_source
                .contains("let sdf_state_radius: f32 = input.uniform_a.x;")
        );
        assert!(output.shader_source.contains("select("));
    }

    #[test]
    fn rect_sdf_expanded() {
        // Manually construct the expanded form of sdf/rect
        let (stmts, result) = codegen_expr(
            "(let ((dx (- (abs x) 2))
                  (dy (- (abs y) 1)))
               (+ (length (vec2 (max dx 0) (max dy 0)))
                  (min (max dx dy) 0)))",
        );
        assert_eq!(stmts.len(), 2);
        assert!(stmts[0].contains("abs(x)"));
        assert!(result.contains("length"));
        assert!(result.contains("min"));
    }

    #[test]
    fn theme_color_keyword() {
        let expr = parse_one_expr(":accent");
        let result = compile_sdf_expr(&expr);
        assert!(result.is_ok());
        let (_, s) = result.unwrap();
        assert!(s.starts_with("float4("));
    }

    #[test]
    fn rgba_constructor() {
        let (_, result) = codegen_expr("(rgba 1 0.5 0.25 0.75)");
        assert_eq!(result, "float4(1.0, 0.5, 0.25, 0.75)");
    }

    #[test]
    fn mod_becomes_fmod() {
        let (_, result) = codegen_expr("(mod x 1)");
        assert_eq!(result, "fmod(x, 1.0)");
    }

    #[test]
    fn hyphenated_symbols_become_underscores() {
        let (_, result) = codegen_expr("my-var");
        assert_eq!(result, "my_var");
    }

    // ── Integration tests: SDF macro → expand → codegen ─────────────────

    /// Expand SDF macros and return the expanded Expression.
    fn expand_sdf(src: &str) -> Expression {
        use crate::runtime::Runtime;

        let mut rt = Runtime::new();
        rt.expand_macros_expression(&parse_one_expr(src))
            .expect("expand SDF macro")
    }

    fn macro_to_metal(src: &str) -> (Vec<String>, String) {
        compile_sdf_expr(&expand_sdf(src)).unwrap()
    }

    #[test]
    fn ellipse_pixel_stroke_compiles_for_both_backends() {
        for source in [
            "(sdf/stroke-px (sdf/ellipse 4 0.25) 1 :white)",
            "(sdf/stroke-px (sdf/translate 0.3 0.2 (sdf/rotate 0.4 (sdf/ellipse 0.25 4))) 1.5 :white)",
            "(sdf/layer (sdf/stroke-px (sdf/ellipse 1 1) 0.5 :white) (sdf/stroke-px (sdf/ellipse 0 1) 2 :white))",
            "(sdf/stroke-px (sdf/circle 0.5) 0 :white)",
            "(let ((ink (sdf/stroke-px (sdf/ellipse 2 0.2) 1 :white))) (sdf/layer ink))",
        ] {
            let expr = expand_sdf(source);
            let metal = compile_sdf_to_metal(&expr).unwrap();
            let wgsl = compile_sdf_to_wgsl(&expr).unwrap();
            assert_valid_wgsl(&wgsl.shader_source);
            assert_eq!(metal.region_count, 0);
            assert_eq!(wgsl.region_count, 0);
            // The stroke itself is pixel-exact; only the box clip smooths.
            for shader in [&metal.shader_source, &wgsl.shader_source] {
                assert!(shader.lines().filter(|line| !line.contains("box_mask")).all(|line| !line.contains("smoothstep")));
            }
        }
    }

    /// Compile `fragment_source` onto the widget preamble with the real
    /// Metal compiler, as the backend does. Skips on a machine with no
    /// Metal device.
    #[cfg(target_os = "macos")]
    fn assert_valid_msl(fragment_source: &str) {
        use objc2_foundation::NSString;
        use objc2_metal::{MTLCreateSystemDefaultDevice, MTLDevice};
        let Some(device) = MTLCreateSystemDefaultDevice() else { return };
        let source = format!(
            "{}\n{}\n{}",
            crate::ui::metal_backend::WIDGET_SHADER_PREAMBLE,
            crate::ui::metal_backend::DEFAULT_WIDGET_VERTEX_SHADER,
            fragment_source
        );
        device
            .newLibraryWithSource_options_error(&NSString::from_str(&source), None)
            .unwrap_or_else(|error| panic!("MSL compile failed: {error:?}\n\n{source}"));
    }

    #[cfg(not(target_os = "macos"))]
    fn assert_valid_msl(_fragment_source: &str) {}

    #[test]
    fn procedural_shading_forms_compile_for_both_backends() {
        let state = vec!["orb-x".to_string(), "orb-y".to_string()];
        for source in [
            // Swizzles of let-bound vectors, including a swizzle of a swizzle.
            "(let ((p (vec3 x y 0.5)) (q p.xy)) (rgba q.x q.y p.z 1))",
            "(let ((c (rgba 0.2 0.4 0.6 1))) (rgba c.b c.g c.r c.a))",
            "(let ((v (vec4 x y 1 2)) (w v.zw)) (rgba w.x w.y 0 1))",
            // Extra intrinsics.
            "(rgba (acos (clamp x -1 1)) (step 0.5 y) (sign x) 1)",
            // A vector clamped between scalars.
            "(let ((c (clamp (vec3 x y 2) 0 1))) (rgba c.r c.g c.b 1))",
            "(rgba (distance (vec2 x y) (vec2 0.1 0.2)) (atan x) (tan 0.3) 1)",
            "(rgba (floor-mod (- x) 0.3) (log (+ 2 y)) (asin 0.2) 1)",
            // Noise, also fed from a uniform-derived vector.
            "(let ((n (perlin (vec3 (* x 4) (* y 4) (+ itime orb-x))))) (rgba n n n 1))",
            // HSL shifts of literals, theme colours and computed colours.
            "(hue-shift (rgba 0.07 0.59 0.14 1) (* orb-y 0.3))",
            "(light-shift :white -0.2)",
            "(saturate-by (hue-shift (light-shift (rgba 0.5 0.4 1 1) -0.05) 0.01) 0.5)",
            "(let ((c (light-shift (rgba 0.9 0.86 1 1) (perlin (vec3 x y 0))))) (mix c (rgba 0 0 0 1) 0.5))",
            // Inside a fill's material.
            "(sdf/fill (sdf/circle 0.5) (material :color (hue-shift :white (perlin (vec3 x y itime)))))",
        ] {
            let expr = expand_sdf(source);
            let metal = compile_sdf_to_metal_with_state(&expr, &state)
                .unwrap_or_else(|error| panic!("{source}: {error:?}"));
            let wgsl = compile_sdf_to_wgsl_with_state(&expr, &state)
                .unwrap_or_else(|error| panic!("{source}: {error:?}"));
            assert_valid_msl(&metal.shader_source);
            assert_valid_wgsl(&wgsl.shader_source);
        }
    }

    #[test]
    fn shading_helpers_are_emitted_once_and_only_when_used() {
        let plain = compile_sdf_to_metal(&expand_sdf("(rgba x y 0 1)")).unwrap();
        assert!(!plain.shader_source.contains("eseq_perlin3"));
        assert!(!plain.shader_source.contains("eseq_hue_shift"));

        let both = expand_sdf(
            "(let ((a (perlin (vec3 x y 0))) (b (perlin (vec3 y x 1)))) (hue-shift (light-shift (rgba a b 0 1) 0.1) 0.2))",
        );
        for shader in [
            compile_sdf_to_metal(&both).unwrap().shader_source,
            compile_sdf_to_wgsl(&both).unwrap().shader_source,
        ] {
            for helper in ["eseq_perlin3(", "eseq_hue_shift(", "eseq_light_shift(", "eseq_floor_mod3("] {
                // A definition is the line whose first call-paren follows the
                // helper's name and that has a body.
                let name = helper.trim_end_matches('(');
                let defined = shader.lines().filter(|line| {
                    let line = line.trim();
                    line.contains('{')
                        && line.split('(').next().is_some_and(|head| head.ends_with(&format!(" {name}")))
                }).count();
                assert_eq!(defined, 1, "{helper} defined {defined} times in\n{shader}");
            }
        }
    }

    #[test]
    fn swizzle_resolves_to_the_bound_variable_not_the_lisp_name() {
        let (statements, result) = macro_to_metal("(let ((p (vec2 x y))) (+ p.x p.y))");
        let bound = statements.iter().find(|line| line.contains("float2(x, y)")).expect("p bound");
        let var = bound.split_whitespace().nth(1).unwrap();
        assert_eq!(result, format!("({var}.x + {var}.y)"));
        // A dotted name that is not a swizzle of anything bound stays as is.
        let (_, result) = macro_to_metal("(+ step.active 1)");
        assert_eq!(result, "(step.active + 1.0)");
    }

    #[test]
    fn swizzle_types_flow_into_vector_arithmetic() {
        let state: Vec<String> = Vec::new();
        let expr = expand_sdf("(let ((c (rgba 0.1 0.2 0.3 1)) (rgb (* c.rgb 0.5))) (rgba rgb.x rgb.y rgb.z 1))");
        let wgsl = compile_sdf_to_wgsl_with_state(&expr, &state).unwrap();
        assert!(wgsl.shader_source.contains("vec3<f32>"), "{}", wgsl.shader_source);
        assert_valid_wgsl(&wgsl.shader_source);
    }

    #[test]
    fn ellipse_pixel_stroke_rejects_wrong_arity() {
        for source in ["(sdf/ellipse 1)", "(sdf/ellipse 1 2 3)",
            "(sdf/stroke-px (sdf/ellipse 1 2) 1)", "(sdf/stroke-px 0 1 :white 2)"] {
            let expr = parse_one_expr(source);
            assert!(compile_sdf_to_metal(&expr).is_err(), "{source}");
            assert!(compile_sdf_to_wgsl(&expr).is_err(), "{source}");
        }
    }

    #[test]
    fn e2e_sdf_circle_codegen() {
        let (stmts, result) = macro_to_metal("(sdf/circle 0.5)");
        assert!(stmts.is_empty());
        assert_eq!(result, "(length(float2(x, y)) - 0.5)");
    }

    #[test]
    fn e2e_sdf_rect_codegen() {
        let (stmts, result) = macro_to_metal("(sdf/rect 2 1)");
        assert_eq!(stmts.len(), 2);
        // dx = abs(x) - 2, dy = abs(y) - 1
        assert!(stmts[0].contains("abs(x)"));
        assert!(stmts[1].contains("abs(y)"));
        // body uses length, min, max
        assert!(result.contains("length"));
    }

    #[test]
    fn e2e_sdf_translate_circle_codegen() {
        let (stmts, result) = macro_to_metal("(sdf/translate 0.5 0.3 (sdf/circle 0.2))");
        // translate rebinds x, y; circle uses them
        assert!(stmts.len() >= 2);
        // The body should reference the rebound variables
        assert!(result.contains("length"));
    }

    #[test]
    fn e2e_sdf_union_codegen() {
        let (_, result) = macro_to_metal("(sdf/union (sdf/circle 1) (sdf/circle 0.5))");
        assert!(result.starts_with("min("));
    }

    #[test]
    fn e2e_full_shader_from_macro() {
        let output = compile_sdf_to_metal(&expand_sdf("(sdf/circle 0.5)")).unwrap();
        assert!(output.shader_source.contains("fragment float4 widget_frag"));
        assert!(output.shader_source.contains("length(float2(x, y)) - 0.5"));
        assert!(output.shader_source.contains("discard_fragment"));
    }

    // ── Milestone 2: sdf/layer, sdf/fill, sdf/paint, sdf/stroke ────────

    #[test]
    fn sdf_fill_basic() {
        let (stmts, result) = codegen_expr("(sdf/fill (- (length (vec2 x y)) 0.5) :accent)");
        // Should produce AA masking and premultiplied color output
        assert!(stmts.iter().any(|s| s.contains("smoothstep")));
        assert!(stmts.iter().any(|s| s.contains("fwidth")));
        assert!(stmts.iter().any(|s| s.contains("float4")));
        // Result should be a float4 variable
        assert!(result.starts_with("_v"));
    }

    #[test]
    fn sdf_fill_material_color() {
        let (stmts, result) =
            codegen_expr("(sdf/fill (- (length (vec2 x y)) 0.5) (material :color :accent))");
        assert!(stmts.iter().any(|s| s.contains("smoothstep")));
        assert!(stmts.iter().any(|s| s.contains("float4")));
        assert!(result.starts_with("_v"));
    }

    #[test]
    fn a_slot_widget_reads_its_own_coordinates_inside_an_outer_let() {
        let mut runtime = crate::runtime::Runtime::new();
        runtime
            .eval_str(
                "(defwidget splice-stripes :width 2 :height 2
                   :shader (rgba (* y 0.777) 0.0 0.0 1.0))",
            )
            .unwrap();
        theme::set_slot_widget_overrides([(
            "widget-knob-filled".to_string(),
            "splice-stripes".to_string(),
        )]);
        let result = compile_sdf_expr_with_theme(
            &parse_one_expr(
                "(let ((y (- y 0.5)))
                   (mix (rgba 0 0 0 0) :widget-knob-filled 1.0))",
            ),
            theme::current(),
        );
        theme::set_slot_widget_overrides(std::iter::empty());
        let (stmts, out) = result.unwrap();
        let all = format!("{}\n{out}", stmts.join("\n"));
        let line = all
            .lines()
            .find(|line| line.contains("0.777"))
            .unwrap_or_else(|| panic!("slot widget not inlined:\n{all}"));
        assert!(
            line.contains("(y * 0.777)"),
            "the splice reads the widget's y, not the outer rebinding: {line}"
        );
        assert!(!line.contains("_v0"), "the outer `let` leaked into the splice: {line}");
    }

    #[test]
    fn sdf_fill_legacy_color_is_material_sugar() {
        let theme = theme::current();
        let legacy = compile_sdf_expr_with_theme(
            &parse_one_expr("(sdf/fill (- (length (vec2 x y)) 0.5) :accent)"),
            theme,
        )
        .unwrap();
        let material = compile_sdf_expr_with_theme(
            &parse_one_expr("(sdf/fill (- (length (vec2 x y)) 0.5) (material :color :accent))"),
            theme,
        )
        .unwrap();
        assert_eq!(legacy.0, material.0);
        assert_eq!(legacy.1, material.1);
    }

    #[test]
    fn material_requires_color() {
        let err = compile_sdf_expr(&parse_one_expr(
            "(sdf/fill (- (length (vec2 x y)) 0.5) (material :alpha 0.5))",
        ))
        .unwrap_err();
        assert!(format!("{}", err).contains("material requires :color"));
    }

    #[test]
    fn shadow_requires_blur() {
        let err = compile_sdf_expr(&parse_one_expr(
            "(sdf/fill (- (length (vec2 x y)) 0.5)
               (material :color :accent
                         :shadow (shadow :color (rgba 0 0 0 0.2))))",
        ))
        .unwrap_err();
        assert!(format!("{}", err).contains("shadow requires :blur"));
    }

    #[test]
    fn sdf_fill_material_color_supports_rgba() {
        let (stmts, _result) = codegen_expr(
            "(sdf/fill (- (length (vec2 x y)) 0.5) (material :color (rgba 1 0.5 0.25 0.75)))",
        );
        let all = stmts.join("\n");
        assert!(all.contains("float4(1.0, 0.5, 0.25, 0.75)"));
    }

    #[test]
    fn sdf_fill_material_color_can_use_d() {
        let (stmts, _result) = codegen_expr(
            "(sdf/fill (- (length (vec2 x y)) 0.5)
               (material :color (rgba 1 1 1 (smoothstep 0.1 -0.1 d))))",
        );
        let all = stmts.join("\n");
        assert!(all.contains("smoothstep(0.1"));
        assert!(!all.contains(", d)"));
    }

    #[test]
    fn sdf_fill_material_color_can_use_x_y_and_d() {
        let (stmts, _result) = codegen_expr(
            "(sdf/fill (- (length (vec2 x y)) 0.5)
               (material :color (rgba (smoothstep -1 1 x) (smoothstep -1 1 y) 1 (smoothstep 0.1 -0.1 d))))",
        );
        let all = stmts.join("\n");
        assert!(all.contains("smoothstep(-1.0, 1.0, x)"));
        assert!(all.contains("smoothstep(-1.0, 1.0, y)"));
        assert!(all.contains("smoothstep(0.1"));
        assert!(!all.contains(", d)"));
    }

    #[test]
    fn let_infers_float4_for_mix_of_color_bindings() {
        let (stmts, _result) = codegen_expr(
            "(let ((track-color (mix :dim :primary 0.25))
                   (arc-color (mix track-color :red 0.5)))
               arc-color)",
        );
        let all = stmts.join("\n");
        assert!(all.contains("float4"));
        assert!(!all.contains("float _v0 = ((float4"));
        assert!(!all.contains("float _v1 = ((_v0) + (((float4"));
    }

    #[test]
    fn sdf_fill_material_shadow_compiles() {
        let (stmts, result) = codegen_expr(
            "(sdf/fill (- (length (vec2 x y)) 0.5)
               (material
                 :color :accent
                 :shadow (shadow :color (rgba 0 0 0 0.2)
                                 :blur 0.18
                                 :offset (vec2 0 0.05)
                                 :spread 0.02)))",
        );
        let all = stmts.join("\n");
        assert!(all.contains("float2"));
        assert!(all.contains("x -"));
        assert!(all.contains("y -"));
        assert!(all.contains("fwidth"));
        assert!(all.contains("smoothstep"));
        assert!(all.contains("1.0 -"));
        assert!(result.starts_with("_v"));
    }

    #[test]
    fn sdf_fill_shadow_does_not_create_extra_regions() {
        let output = compile_sdf_to_metal(&parse_one_expr(
            "(sdf/layer
               (sdf/fill (- (length (vec2 x y)) 0.5)
                 (material
                   :color :accent
                   :shadow (shadow :color (rgba 0 0 0 0.2)
                                   :blur 0.18
                                   :offset (vec2 0 0.05)))))",
        ))
        .unwrap();
        assert_eq!(output.region_count, 1);
    }

    #[test]
    fn sdf_paint_basic() {
        let (stmts, result) = codegen_expr("(sdf/paint (- (length (vec2 x y)) 0.3) :primary)");
        assert!(stmts.iter().any(|s| s.contains("smoothstep")));
        assert!(result.starts_with("_v"));
    }

    #[test]
    fn sdf_stroke_basic() {
        let (stmts, _result) =
            codegen_expr("(sdf/stroke (- (length (vec2 x y)) 0.5) 0.02 :accent)");
        // Stroke converts distance: abs(d) - width
        assert!(stmts.iter().any(|s| s.contains("abs(")));
        assert!(stmts.iter().any(|s| s.contains("0.02")));
    }

    #[test]
    fn sdf_fill_assigns_region() {
        let mut emitter = ShaderEmitter::metal(HashMap::new());
        let expr = parse_one_expr("(sdf/fill (- (length (vec2 x y)) 0.5) :accent)");
        let _ = emitter.emit_expr(&expr).unwrap();
        assert_eq!(emitter.next_region_id, 1);
    }

    #[test]
    fn sdf_paint_no_region() {
        let mut emitter = ShaderEmitter::metal(HashMap::new());
        let expr = parse_one_expr("(sdf/paint (- (length (vec2 x y)) 0.5) :accent)");
        let _ = emitter.emit_expr(&expr).unwrap();
        assert_eq!(emitter.next_region_id, 0);
    }

    #[test]
    fn sdf_fill_hit_hover() {
        let (stmts, _) =
            codegen_expr("(sdf/fill (- (length (vec2 x y)) 0.5) (if hit/hover :accent :primary))");
        // hit/hover should resolve to (hit_region == 0)
        let all = stmts.join("\n");
        assert!(all.contains("hit_region == 0"));
    }

    #[test]
    fn sdf_layer_single_fill() {
        let (stmts, result) =
            codegen_expr("(sdf/layer (sdf/fill (- (length (vec2 x y)) 0.5) :accent))");
        // Should have layer accumulator and alpha blend
        let all = stmts.join("\n");
        assert!(all.contains("float4"));
        assert!(all.contains("1.0 -"));
        assert!(result.starts_with("_v"));
    }

    #[test]
    fn sdf_layer_two_fills_get_different_regions() {
        let mut emitter = ShaderEmitter::metal(HashMap::new());
        let expr = parse_one_expr(
            "(sdf/layer
               (sdf/fill (- (length (vec2 x y)) 0.5) :accent)
               (sdf/fill (- (length (vec2 x y)) 0.3) :primary))",
        );
        let _ = emitter.emit_expr(&expr).unwrap();
        assert_eq!(emitter.next_region_id, 2);
    }

    #[test]
    fn sdf_layer_fill_then_paint_shares_region_context() {
        let (stmts, _) = codegen_expr(
            "(sdf/layer
               (sdf/fill (- (length (vec2 x y)) 0.8) :accent)
               (sdf/paint (- (length (vec2 x y)) 0.2) (if hit/active :accent :primary)))",
        );
        let all = stmts.join("\n");
        // The paint's hit/active should reference region 0 (from the preceding fill)
        assert!(all.contains("hit_region == 0"));
        assert!(all.contains("hit_pressed"));
    }

    #[test]
    fn sdf_layer_full_shader() {
        let output = compile_sdf_to_metal(&parse_one_expr(
            "(sdf/layer
               (sdf/fill (- (length (vec2 x y)) 0.8) :accent)
               (sdf/paint (- (length (vec2 x y)) 0.2) :primary))",
        ))
        .unwrap();
        let shader = &output.shader_source;
        assert!(shader.contains("int hit_region"));
        assert!(shader.contains("int hit_pressed"));
        assert!(shader.contains("discard_fragment"));
        assert_eq!(output.region_count, 1);
    }

    #[test]
    fn e2e_layer_with_macros() {
        let output = compile_sdf_to_metal(&expand_sdf(
            "(sdf/layer
               (sdf/fill (sdf/circle 0.8) :accent)
               (sdf/paint (sdf/circle 0.2) :primary))",
        ))
        .unwrap();
        assert!(output.shader_source.contains("fragment float4 widget_frag"));
        assert_eq!(output.region_count, 1);
    }

    #[test]
    fn top_level_let_returning_layer_uses_color_shader_path() {
        let output = compile_sdf_to_metal(&parse_one_expr(
            "(let ((shape (- (length (vec2 x y)) 0.5)))
               (sdf/layer
                 (sdf/fill shape (material :color :accent))))",
        ))
        .unwrap();
        let shader = &output.shader_source;
        assert!(shader.contains("float4 result ="));
        assert!(!shader.contains("float d = _v"));
        assert!(shader.contains("int hit_region"));
        assert!(shader.contains("int hit_pressed"));
        assert_eq!(output.region_count, 1);
    }

    #[test]
    fn captured_state_symbols_become_uniforms() {
        let expr = expand_sdf("(sdf/layer (sdf/fill (sdf/circle val) :accent))");
        let output = compile_sdf_to_metal_with_state(&expr, &[String::from("val")]).unwrap();
        assert!(
            output
                .shader_source
                .contains("float sdf_state_val = in.uniform_a.x;")
        );
        assert!(
            output
                .shader_source
                .contains("length(float2(x, y)) - sdf_state_val")
        );
    }

    #[test]
    fn captured_state_symbols_use_extended_uniform_slots() {
        let expr = expand_sdf("(sdf/layer (sdf/fill (sdf/circle s15) :accent))");
        let symbols = (0..16).map(|idx| format!("s{idx}")).collect::<Vec<_>>();
        let output = compile_sdf_to_metal_with_state(&expr, &symbols).unwrap();
        assert!(
            output
                .shader_source
                .contains("float sdf_state_s8 = in.uniform_c.x;")
        );
        assert!(
            output
                .shader_source
                .contains("float sdf_state_s15 = in.uniform_d.w;")
        );
    }

    #[test]
    fn collect_state_symbols_respects_shadowing() {
        let expr = parse_one_expr(
            "(let ((val 0.25)
                   (other amount))
               (sdf/layer
                 (sdf/fill (sdf/circle val) :accent)
                 (sdf/paint (sdf/circle amount) :primary)
                 (sdf/paint (sdf/circle other) :primary)))",
        );
        let states = HashSet::from([String::from("val"), String::from("amount")]);
        assert_eq!(
            collect_state_symbols(&expr, &states),
            vec![String::from("amount")]
        );
    }

    #[test]
    fn uniform_identifier_collisions_name_both_states() {
        let names = |names: &[&str]| {
            names
                .iter()
                .map(|name| name.to_string())
                .collect::<Vec<_>>()
        };
        let mut rgb = names(&["lane.color-r"]);
        rgb.extend(RGB_UNIFORM_COMPONENTS.map(|c| rgb_uniform_name("lane.color", c)));
        assert_eq!(
            uniform_identifier_collision(&rgb),
            Some(("lane.color-r".to_string(), "lane.color|r".to_string()))
        );
        assert_eq!(
            uniform_identifier_collision(&names(&["a__b", "a.b"])),
            Some(("a__b".to_string(), "a.b".to_string()))
        );
        assert_eq!(
            uniform_identifier_collision(&names(&["a", "a.b", "b"])),
            None
        );
        assert_eq!(rgb_uniform_base("lane.color|r"), Some("lane.color"));
        assert_eq!(rgb_uniform_base("lane.color|g"), None);
        assert_eq!(rgb_uniform_base("color-r"), None);
    }

    #[test]
    fn rgb_state_uniforms_read_as_a_vec3_color() {
        // kind-bindings spec §7.3: an `:rgb` field is three floats the
        // shader reads as one float3, widened to an opaque color where a
        // color is expected, or given an alpha with `rgba`.
        let expr = expand_sdf(
            "(sdf/layer
               (sdf/fill (sdf/circle 0.5) track.color)
               (sdf/paint (sdf/circle (* 0.5 step.active)) (rgba (* 0.5 track.color) 0.25)))",
        );
        let mut states = vec!["step.active".to_string()];
        states.extend(RGB_UNIFORM_COMPONENTS.map(|c| rgb_uniform_name("track.color", c)));
        let metal =
            compile_sdf_to_metal_with_state_and_theme(&expr, &states, theme::default_theme())
                .unwrap()
                .shader_source;
        assert!(
            metal.contains("float sdf_state_step__active = in.uniform_a.x;"),
            "{metal}"
        );
        assert!(
            metal.contains("float sdf_state_track__color_b = in.uniform_a.w;"),
            "{metal}"
        );
        assert!(
            metal.contains(
                "float3 sdf_state_track__color = float3(sdf_state_track__color_r, \
                 sdf_state_track__color_g, sdf_state_track__color_b);"
            ),
            "{metal}"
        );
        assert!(
            metal.contains("float4(sdf_state_track__color, 1.0)"),
            "{metal}"
        );
        let wgsl = compile_sdf_to_wgsl_with_state_and_theme(&expr, &states, theme::default_theme())
            .unwrap()
            .shader_source;
        assert!(
            wgsl.contains("vec4<f32>(sdf_state_track__color, 1.0)"),
            "{wgsl}"
        );
        assert_valid_wgsl(&wgsl);
    }

    #[test]
    fn itime_is_available_as_builtin_uniform() {
        let expr =
            expand_sdf("(sdf/layer (sdf/fill (sdf/circle (+ 0.4 (* 0.1 (sin itime)))) :accent))");
        let output = compile_sdf_to_metal(&expr).unwrap();
        assert!(output.shader_source.contains("float itime = in.itime;"));
        assert!(output.shader_source.contains("sin(itime)"));
    }

    #[test]
    fn sdf_fold_emits_bounded_loop_for_metal_and_wgsl_with_arrays() {
        let expr = expand_sdf(
            "(let ((acc (sdf/fold (i (size pts) 16) (best (vec4 0.0 0.0 0.0 0.0))
                          (let ((px (pts i))
                                (d (length (vec2 (- x px) y)))
                                (g (exp (* -20.0 d))))
                            (+ best (rgba g (* 0.5 g) 0.0 g))))))
               (rgba acc.r acc.g acc.b 1.0))",
        );
        let states = [
            "sdf-array-base".to_string(),
            "sdf-array-rev".to_string(),
        ];
        let arrays = [MeshArrayState {
            name: "pts".to_string(),
            len: 16,
        }];
        let metal = compile_sdf_to_metal_with_arrays(
            &expr,
            &states,
            &arrays,
            SdfShaderOptions::default(),
        )
        .unwrap()
        .shader_source;
        assert!(metal.contains("for (uint "), "{metal}");
        assert!(metal.contains("< 16u;"), "{metal}");
        assert!(metal.contains("sdf_arrays["), "{metal}");

        let wgsl = compile_sdf_to_wgsl_with_arrays(
            &expr,
            &states,
            &arrays,
            SdfShaderOptions::default(),
        )
        .unwrap()
        .shader_source;
        assert!(wgsl.contains("for (var "), "{wgsl}");
        assert!(wgsl.contains("< 16u;"), "{wgsl}");
        assert_valid_wgsl(&wgsl);
    }
}
